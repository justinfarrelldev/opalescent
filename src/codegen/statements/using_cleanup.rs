//! `using` statement lowering through existing lexical scope cleanup.

extern crate alloc;

use crate::ast::{Expr, LetBinding, Stmt};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::CodegenEnv;
use crate::type_system::types::CoreType;
use alloc::{format, string::String};
use inkwell::AddressSpace;
use inkwell::IntPredicate;
use inkwell::values::{FunctionValue, IntValue, PointerValue};

/// Lower `using` as a lexical scope-bound acquisition.
pub(super) fn codegen_using_statement<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    binding: &LetBinding,
    acquisition: &Expr,
    body: &Stmt,
) -> Result<(), CodegenError> {
    let _using_scope_depth = env.enter_scope();
    super::codegen_let_statement(
        codegen_context,
        env,
        binding,
        Some(acquisition),
        crate::type_system::rc_analysis::ReuseSources::default(),
    )?;
    register_using_cleanup_obligation(
        codegen_context,
        env,
        &binding.name,
        None,
        Some(acquisition),
    )?;
    super::codegen_statement(codegen_context, env, body)?;
    if let Some(current_block) = codegen_context.builder.get_insert_block() {
        if current_block.get_terminator().is_none() {
            crate::codegen::scope_tracker::cleanup_scopes_to_depth_with_malloc_string_release(
                codegen_context,
                env,
                env.current_scope_depth().saturating_sub(1),
                &[],
            )?;
        } else {
            super::unwind_scope_without_cleanup(env);
        }
    } else {
        super::unwind_scope_without_cleanup(env);
    }
    Ok(())
}

pub(super) fn prepare_flag<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expression: &Expr,
) -> Result<Option<inkwell::values::PointerValue<'context>>, CodegenError> {
    let Some(binding_name) = using_cleanup_close_binding(env, expression) else {
        return Ok(None);
    };
    env.close_authority(codegen_context, &binding_name)
        .map(Some)
}

pub(super) fn mark_using_cleanup_success<'context>(
    codegen_context: &CodegenContext<'context>,
    flag: PointerValue<'context>,
) -> Result<(), CodegenError> {
    codegen_context.builder.build_store(
        flag,
        codegen_context.context.bool_type().const_int(1, false),
    )?;
    Ok(())
}

pub(super) fn mark_success<'context>(
    codegen_context: &CodegenContext<'context>,
    flag: Option<PointerValue<'context>>,
) -> Result<(), CodegenError> {
    if let Some(flag) = flag {
        mark_using_cleanup_success(codegen_context, flag)?;
    }
    Ok(())
}

pub(super) fn using_cleanup_transfer_variant<'context>(
    env: &CodegenEnv<'context>,
    expression: &Expr,
) -> Option<String> {
    let binding_name = using_cleanup_close_binding(env, expression)?;
    env.using_cleanup_obligations
        .iter()
        .rev()
        .find(|obligation| obligation.binding_name == binding_name)
        .and_then(|obligation| obligation.transfer.as_ref())
        .filter(|transfer| {
            transfer.operation == "terminal_session_close_sync"
                && transfer.error_family == "TerminalSessionRestoreError"
        })
        .map(|transfer| transfer.variant.clone())
}

pub(super) fn mark_using_cleanup_transfer<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    error_ptr: PointerValue<'context>,
    flag: PointerValue<'context>,
    variant: &str,
) -> Result<(), CodegenError> {
    let current_block = codegen_context
        .builder
        .get_insert_block()
        .ok_or_else(|| CodegenError::new(String::from("using transfer missing insertion block")))?;
    let current_fn = current_block
        .get_parent()
        .ok_or_else(|| CodegenError::new(String::from("using transfer missing function")))?;
    let transfer_block = codegen_context
        .context
        .append_basic_block(current_fn, env.next_name("using.transfer.mark").as_str());
    let ordinary_block = codegen_context
        .context
        .append_basic_block(current_fn, env.next_name("using.transfer.keep").as_str());
    let continue_block = codegen_context
        .context
        .append_basic_block(current_fn, env.next_name("using.transfer.cont").as_str());
    let is_transfer = build_error_variant_match(codegen_context, env, error_ptr, variant)?;
    codegen_context.builder.build_conditional_branch(
        is_transfer,
        transfer_block,
        ordinary_block,
    )?;
    codegen_context.builder.position_at_end(transfer_block);
    mark_using_cleanup_success(codegen_context, flag)?;
    codegen_context
        .builder
        .build_unconditional_branch(continue_block)?;
    codegen_context.builder.position_at_end(ordinary_block);
    codegen_context
        .builder
        .build_unconditional_branch(continue_block)?;
    codegen_context.builder.position_at_end(continue_block);
    Ok(())
}

pub(super) fn mark_transfer<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expression: &Expr,
    error_ptr: PointerValue<'context>,
    flag: Option<PointerValue<'context>>,
) -> Result<(), CodegenError> {
    let Some(flag) = flag else {
        return Ok(());
    };
    if let Some(variant) = using_cleanup_transfer_variant(env, expression) {
        mark_using_cleanup_transfer(codegen_context, env, error_ptr, flag, variant.as_str())?;
    }
    Ok(())
}

fn using_cleanup_close_binding<'context>(
    env: &CodegenEnv<'context>,
    expression: &Expr,
) -> Option<String> {
    let Expr::Call {
        ref callee,
        ref args,
        ..
    } = *expression
    else {
        return None;
    };
    crate::codegen::functions_call::using_cleanup_close_binding(env, callee, args)
}

fn ensure_strcmp_function<'context>(
    codegen_context: &CodegenContext<'context>,
) -> FunctionValue<'context> {
    if let Some(function) = codegen_context.module.get_function("strcmp") {
        return function;
    }
    let i8_ptr = codegen_context
        .context
        .i8_type()
        .ptr_type(AddressSpace::default());
    codegen_context.module.add_function(
        "strcmp",
        codegen_context
            .context
            .i32_type()
            .fn_type(&[i8_ptr.into(), i8_ptr.into()], false),
        None,
    )
}

fn build_error_variant_match<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    error_ptr: PointerValue<'context>,
    variant: &str,
) -> Result<IntValue<'context>, CodegenError> {
    let variant_ptr = codegen_context
        .builder
        .build_global_string_ptr(variant, env.next_name("using.transfer.variant").as_str())?
        .as_pointer_value();
    let strcmp_call = codegen_context.builder.build_call(
        ensure_strcmp_function(codegen_context),
        &[error_ptr.into(), variant_ptr.into()],
        env.next_name("using.transfer.strcmp").as_str(),
    )?;
    let strcmp_result = strcmp_call
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new(String::from("strcmp returned void")))?
        .into_int_value();
    Ok(codegen_context.builder.build_int_compare(
        IntPredicate::EQ,
        strcmp_result,
        codegen_context.context.i32_type().const_zero(),
        env.next_name("using.transfer.matches").as_str(),
    )?)
}

/// A checked manual pair uses the acquisition's own lexical slot. No call,
/// allocation or checkpoint is emitted between acquisition and registration.
pub(super) fn register_defer<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    expr: &Expr,
) -> Result<(), CodegenError> {
    if let Expr::Call {
        ref callee,
        ref args,
        ..
    } = *expr
    {
        if let Some(crate::type_system::async_types::Consumer::Close(operation)) =
            crate::codegen::suspension::consumer(env, callee)
        {
            let [Expr::Identifier { ref name, .. }] = args[..] else {
                return Err(CodegenError::new("manual close requires a direct owner"));
            };
            return register_using_cleanup_obligation(cg, env, name, Some(operation), None);
        }
    }
    env.register_defer(cg, expr)
}

fn register_using_cleanup_obligation<'context>(
    cg: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    binding: &str,
    manual: Option<&str>,
    acquisition: Option<&Expr>,
) -> Result<(), CodegenError> {
    let Some(binding_info) = env.variables.get(binding) else {
        return Err(CodegenError::new(format!(
            "using binding '{binding}' was not registered before cleanup obligation setup"
        )));
    };
    let name = match &binding_info.core_type {
        CoreType::Generic { name, type_args } if type_args.is_empty() => name,
        _ => {
            return Err(CodegenError::new(format!(
                "using binding '{binding}' must lower to a direct cleanup-registered resource type"
            )));
        }
    };
    let Some((cleanup_operation, cleanup_errors, transfer)) =
        cleanup_registration_for_type(name.as_str())
    else {
        return Err(CodegenError::new(format!(
            "using binding '{binding}' has no compiler-visible cleanup registration for {name}"
        )));
    };
    if manual.is_some_and(|operation| operation != cleanup_operation || !cleanup_errors.is_empty())
    {
        return Err(CodegenError::new(
            "manual close does not match acquired handle",
        ));
    }
    // Registration is a compile-time association with the initialized owner
    // slot, not a fallible runtime allocation. Only after this association
    // can a pending stop unwind without either leaking or double closing.
    crate::codegen::suspension::ownership::register(cg, binding_info, cleanup_operation)?;
    let group_errors;
    let names;
    let cleanup_errors = if name == "TaskGroup" {
        let (_, errors) = acquisition
            .and_then(|expr| env.batch_layouts.member(expr))
            .and_then(crate::type_system::async_types::outcome)
            .ok_or_else(|| CodegenError::new("missing checked task group close signature"))?;
        group_errors = errors.iter().map(ToString::to_string).collect::<Vec<_>>();
        names = group_errors.iter().map(String::as_str).collect::<Vec<_>>();
        let handle = cg
            .builder
            .build_load(binding_info.alloca, "group.manager")?
            .into_pointer_value();
        crate::codegen::suspension::group::transfer(cg, handle, true)?;
        names.as_slice()
    } else {
        cleanup_errors
    };
    env.register_using_cleanup_obligation(binding, cleanup_operation, cleanup_errors, transfer);
    if transfer.is_some() {
        env.close_authority(cg, binding)?;
    }
    crate::codegen::suspension::loop_checkpoint(cg, env)
}

/// One semantic close registry for both delivery and cancellation.
pub(in crate::codegen) fn cleanup_registration_for_type(
    resource_type: &str,
) -> Option<(
    &'static str,
    &'static [&'static str],
    Option<(&'static str, &'static str, &'static str)>,
)> {
    match resource_type {
        "SystemWaitSet" => Some(("system_wait_set_drop", &[], None)),
        "SystemOwnedWaitRegistration" => Some(("system_owned_wait_registration_drop", &[], None)),
        "ProcessControlSource" => Some(("process_control_source_drop", &[], None)),
        crate::type_system::async_types::TCP_LISTENER
        | crate::type_system::async_types::HTTP_SERVER
        | crate::type_system::async_types::TCP_CONNECTION => {
            Some(("tcp_close", &["TcpCloseError"], None))
        }
        crate::type_system::async_types::HTTP_WRITER => Some(("http_abort", &[], None)),
        crate::type_system::async_types::DOWNLOAD => Some(("download_close", &[], None)),
        crate::type_system::async_types::files::READER => {
            Some(("file_close", &["ReadFailureError"], None))
        }
        crate::type_system::async_types::files::WRITER => {
            Some(("file_close", &["WriteFailureError"], None))
        }
        "TaskGroup" => Some(("task_group_close", &[], None)),
        "MonotonicTimer" => Some(("monotonic_timer_drop", &[], None)),
        "CancellationSource" => Some(("cancellation_source_drop", &[], None)),
        "TerminalSession" => Some((
            "terminal_session_close_sync",
            &["TerminalSessionRestoreError"],
            Some((
                "terminal_session_close_sync",
                "TerminalSessionRestoreError",
                "CloseRestorePending",
            )),
        )),
        "TerminalChordRouter" => Some(("terminal_chord_router_drop", &[], None)),
        "EditorChordRuntime" => Some(("editor_chord_runtime_close", &[], None)),
        #[cfg(test)]
        "TerminalAggregateFixture" => Some(("terminal_aggregate_fixture_close", &[], None)),
        "TerminalTestScenario" => Some(("terminal_test_scenario_drop", &[], None)),
        "TerminalTestBackendActivation" => {
            Some(("terminal_test_backend_activation_drop", &[], None))
        }
        _ => None,
    }
}
