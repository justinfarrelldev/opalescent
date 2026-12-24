//! Shared abort exits for assertions and instrumented source calls.
use super::context::CodegenContext;
use super::error::CodegenError;
use super::expressions::CodegenEnv;
use super::scope_tracker::cleanup_return_scopes_preserving_codegen_env_with_error;
use inkwell::values::{IntValue, PointerValue};

/// During assertion unwind, another failed call must finish the current
/// action without recursively duplicating or replacing the outer unwind.
#[derive(Clone, Copy)]
pub struct CleanupContext<'ctx> {
    /// Mask inherited task stops only while actually executing a cleanup.
    shielded: bool,
    /// An earlier native assertion owns the callback's control outcome.
    aborting: bool,
    /// Operand scopes above this depth belong to the active action.
    depth: Option<usize>,
    /// Lazily created at the first fallible native edge of an action.
    action: Option<Action<'ctx>>,
}

/// Only an initial assertion needs a new outcome. Subsequent failures have
/// already been recorded by the lifecycle and continue the original unwind.
#[derive(Clone, Copy)]
struct Action<'ctx> {
    /// The shared post-action block after temporary retirement.
    target: inkwell::basic_block::BasicBlock<'ctx>,
    /// Failure identity selected by the first aborting edge only.
    primary: Option<inkwell::values::PhiValue<'ctx>>,
}

impl CleanupContext<'_> {
    /// An active assertion requires exceptional rather than normal group close.
    pub(super) const fn aborting(self) -> bool {
        self.aborting
    }

    /// Pending cancellation cannot interrupt a protected action.
    pub(super) const fn shielded(self) -> bool {
        self.shielded
    }

    /// Ordinary productive execution has no active cleanup invocation.
    pub(super) const fn new() -> Self {
        Self {
            shielded: false,
            aborting: false,
            depth: None,
            action: None,
        }
    }
}

/// Join failed construction, synchronous callback and resumed child edges
/// before emitting the remaining cleanup prefix. Only operand scopes may
/// differ between these predecessors; their owners retire before the join.
pub(super) fn invoke_action<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    invoke: impl FnOnce(&mut CodegenEnv<'ctx>) -> Result<(), CodegenError>,
) -> Result<(), CodegenError> {
    let function = super::expressions::current_function(cg)?;
    env.cleanup.shielded = super::suspension::can_unwind(function);
    if cg.native_function_outcome(function).is_none() {
        return invoke(env);
    }
    env.cleanup.depth = Some(env.current_scope_depth());
    let result = invoke(env);
    env.cleanup.depth = None;
    result?;
    let Some(Action { target, primary }) = env.cleanup.action.take() else {
        return Ok(());
    };
    if let Some(identity) = primary {
        let normal = cg
            .builder
            .get_insert_block()
            .ok_or_else(|| CodegenError::new("missing cleanup result"))?;
        cg.builder.position_at_end(target);
        emit_native_abort(cg, env, identity.as_basic_value().into_int_value(), &[])?;
        cg.builder.position_at_end(normal);
    } else {
        cg.builder.build_unconditional_branch(target)?;
        cg.builder.position_at_end(target);
    }
    Ok(())
}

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
    if let Some(depth) = env.cleanup.depth {
        super::scope_tracker::cleanup_scopes_to_depth_preserving_codegen_env(
            codegen,
            env,
            depth,
            transferred,
        )?;
        let block = codegen
            .builder
            .get_insert_block()
            .ok_or_else(|| CodegenError::new("missing cleanup predecessor"))?;
        let action = if let Some(existing) = env.cleanup.action {
            existing
        } else {
            let target = codegen
                .context
                .append_basic_block(current, "cleanup.action.exit");
            let primary = if env.cleanup.aborting {
                None
            } else {
                codegen.builder.position_at_end(target);
                let phi = codegen
                    .builder
                    .build_phi(failure.get_type(), "cleanup.assertion")?;
                codegen.builder.position_at_end(block);
                Some(phi)
            };
            let created = Action { target, primary };
            env.cleanup.action = Some(created);
            created
        };
        if let Some(phi) = action.primary {
            phi.add_incoming(&[(&failure, block)]);
        }
        codegen.builder.build_unconditional_branch(action.target)?;
        return Ok(());
    }
    // The abort branch bypasses the normal end of this action. Later
    // registrations establish their own shields as the prefix unwinds.
    if env.cleanup.shielded {
        super::suspension::shield(codegen, false)?;
    }
    let checked = env.has_checked_cleanup(0);
    let has_cleanup_errors = checked
        || env
            .using_cleanup_obligations
            .iter()
            .any(|obligation| !obligation.consumed);
    let previous = env.cleanup;
    env.cleanup.aborting = true;
    let cleanup_error = if checked {
        env.checked_return(codegen, transferred, None)?
    } else {
        cleanup_return_scopes_preserving_codegen_env_with_error(codegen, env, transferred)?
    };
    env.cleanup = previous;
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
