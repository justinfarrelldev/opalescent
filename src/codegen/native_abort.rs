//! Shared abort exits for assertions and instrumented source calls.
use super::context::CodegenContext;
use super::error::CodegenError;
use super::expressions::CodegenEnv;
use super::scope_tracker::cleanup_return_scopes_preserving_codegen_env_with_error;
use inkwell::values::{IntValue, PointerValue};

/// Exit only existing lexical scopes, then preserve the originating test abort.
/// No external-resource registry, discovery or automatic World cleanup is added.
///
/// # Errors
/// Rejects an uninstrumented source boundary or invalid LLVM scope emission.
pub fn emit_native_abort<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    failure: IntValue<'context>,
    transferred: &[String],
) -> Result<(), CodegenError> {
    let current = codegen
        .builder
        .get_insert_block()
        .and_then(inkwell::basic_block::BasicBlock::get_parent)
        .ok_or_else(|| CodegenError::new("native abort has no enclosing function"))?;
    let outcome = codegen.native_function_outcome(current).ok_or_else(|| {
        CodegenError::new(
            "native test abort cannot propagate through an uninstrumented source call boundary",
        )
    })?;
    // The abort branch bypasses the normal end of this action. Later
    // registrations establish their own shields as the prefix unwinds.
    if env.shielded_cleanup {
        super::suspension::shield(codegen, false)?;
    }
    let checked = env.has_checked_cleanup(0);
    let has_cleanup_errors = checked
        || env
            .using_cleanup_obligations
            .iter()
            .any(|obligation| !obligation.consumed);
    let cleanup_error = if checked {
        env.checked_return(codegen, transferred, None)?
    } else {
        cleanup_return_scopes_preserving_codegen_env_with_error(codegen, env, transferred)?
    };
    if has_cleanup_errors {
        record_secondary_cleanup_error(codegen, failure, cleanup_error, checked)?;
    }
    if super::suspension::needs_frame(current) {
        let _secondary = super::suspension::supervision::take_joined_failure(codegen, true)?;
    }
    let aborted = outcome.build_aborted(codegen, failure)?;
    codegen.builder.build_return(Some(&aborted))?;
    Ok(())
}

/// Check a scalar C runtime outcome before reading any completed output storage.
///
/// # Errors
/// Rejects missing native boundaries or invalid cleanup/LLVM emission.
pub fn propagate_runtime_failure<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    identity: IntValue<'context>,
) -> Result<(), CodegenError> {
    let function = codegen
        .builder
        .get_insert_block()
        .and_then(inkwell::basic_block::BasicBlock::get_parent)
        .ok_or_else(|| CodegenError::new("native runtime outcome has no function"))?;
    let failed = codegen
        .context
        .append_basic_block(function, "test.runtime.aborted");
    let ready = codegen
        .context
        .append_basic_block(function, "test.runtime.completed");
    let has_failure = codegen.builder.build_int_compare(
        inkwell::IntPredicate::NE,
        identity,
        identity.get_type().const_zero(),
        "test.runtime.has_failure",
    )?;
    codegen
        .builder
        .build_conditional_branch(has_failure, failed, ready)?;
    codegen.builder.position_at_end(failed);
    emit_native_abort(codegen, env, identity, &[])?;
    codegen.builder.position_at_end(ready);
    Ok(())
}

/// Keep a declared lexical cleanup error secondary to the original test failure.
fn record_secondary_cleanup_error<'context>(
    codegen: &CodegenContext<'context>,
    failure: IntValue<'context>,
    error: PointerValue<'context>,
    accumulated: bool,
) -> Result<(), CodegenError> {
    let current = codegen
        .builder
        .get_insert_block()
        .and_then(inkwell::basic_block::BasicBlock::get_parent)
        .ok_or_else(|| CodegenError::new("cleanup error has no caller"))?;
    let failed = codegen
        .context
        .append_basic_block(current, "test.cleanup.failed");
    let continuation = codegen
        .context
        .append_basic_block(current, "test.cleanup.continue");
    let has_error = codegen
        .builder
        .build_is_not_null(error, "test.cleanup.has_error")?;
    codegen
        .builder
        .build_conditional_branch(has_error, failed, continuation)?;
    codegen.builder.position_at_end(failed);
    let signature = codegen.context.void_type().fn_type(
        &[codegen.context.i64_type().into(), error.get_type().into()],
        false,
    );
    let name = "opal_test_record_secondary_application_error";
    let record = codegen
        .module
        .get_function(name)
        .unwrap_or_else(|| codegen.module.add_function(name, signature, None));
    codegen
        .builder
        .build_call(record, &[failure.into(), error.into()], "")?;
    if accumulated {
        let callback = record.as_global_value().as_pointer_value();
        let visit = "opal_error_visit_cleanup_notes";
        let visitor = codegen.module.get_function(visit).unwrap_or_else(|| {
            let params = [
                failure.get_type().into(),
                error.get_type().into(),
                callback.get_type().into(),
            ];
            codegen.module.add_function(
                visit,
                codegen.context.void_type().fn_type(&params, false),
                None,
            )
        });
        codegen.builder.build_call(
            visitor,
            &[failure.into(), error.into(), callback.into()],
            "",
        )?;
    }
    // The worker copies its diagnostic; it never takes the lexical share.
    super::string_ownership::emit_string_release_pointer(codegen, error, "cleanup.secondary")?;
    codegen.builder.build_unconditional_branch(continuation)?;
    codegen.builder.position_at_end(continuation);
    Ok(())
}
