//! Unwrap internal test outcomes before ordinary application result handling.
extern crate alloc;
use super::call_arg_cleanup::{CallArgCleanupDisposition, CallArgCleanupRecord};
use crate::ast::{Expr, Type};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::CodegenEnv;
use crate::codegen::native_abort::emit_native_abort;
use crate::type_system::types::CoreType;
use inkwell::values::{
    BasicMetadataValueEnum, BasicValue, BasicValueEnum, FunctionValue, StructValue,
};
#[path = "native_indirect.rs"]
pub(in crate::codegen) mod indirect;

/// Resolve edge interception and concrete generic calls before ordinary call lowering.
pub(super) fn redirect<'ctx>(
    ctx: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    callee: &Expr,
    generic_args: Option<&[Type]>,
    args: &[Expr],
    expected: Option<&CoreType>,
) -> Result<Option<BasicValueEnum<'ctx>>, CodegenError> {
    // Direct consumers precede both native interception and ordinary calls.
    // Discard transfers its operand once; there is no callee argument cleanup.
    use crate::type_system::async_types::Consumer;
    let consumer = crate::codegen::suspension::consumer(env, callee);
    if let Some(result) = env.batch_layouts.response_method(callee) {
        return crate::codegen::suspension::scans::inspect_response(ctx, env, callee, result)
            .map(Some);
    }
    if env.batch_layouts.peer_operation(callee).is_some() {
        return crate::codegen::suspension::tcp::operation(ctx, env, callee, args).map(Some);
    }
    if let Some(result) = env.batch_layouts.shutdown_method(callee) {
        return crate::codegen::suspension::tcp::shutdown(ctx, env, callee, result).map(Some);
    }
    if env.batch_layouts.bound_address(callee) {
        return crate::codegen::suspension::tcp::address(ctx, env, callee).map(Some);
    }
    if env.batch_layouts.group_request(callee).is_some() {
        return crate::codegen::suspension::group::request(ctx, env, callee, args).map(Some);
    }
    if consumer == Some(Consumer::Blocking) {
        let (target, inputs) = args
            .split_first()
            .ok_or_else(|| CodegenError::new("missing blocking target"))?;
        return super::worker::submission(
            ctx,
            env,
            target.direct_callee(),
            None,
            inputs,
            super::worker::Destination::Blocking,
        )
        .map(Some);
    }
    if consumer == Some(Consumer::Group) {
        return crate::codegen::suspension::group::acquire(ctx, env, args).map(Some);
    }
    if let Some(kind @ (Consumer::Map | Consumer::MapThreaded | Consumer::Each)) = consumer {
        return crate::codegen::suspension::mapper::emit(ctx, env, args, kind).map(Some);
    }
    if let Some(Consumer::Batch(mode)) = consumer {
        return crate::codegen::suspension::start::batch(ctx, env, args, mode).map(Some);
    }
    if consumer == Some(Consumer::Timeout) {
        return crate::codegen::suspension::start::timeout(ctx, env, args).map(Some);
    }
    if consumer == Some(Consumer::Discard) {
        let [arg] = args else {
            return Err(CodegenError::new("discard requires one promise"));
        };
        let task = crate::codegen::expressions::codegen_expression(ctx, env, arg, None)?;
        crate::codegen::suspension::captures::drop_cold(ctx, task)?;
        return Ok(Some(
            ctx.context.struct_type(&[], false).const_zero().into(),
        ));
    }
    let mut literal = callee;
    while let Expr::Parenthesized { ref expr, .. } = *literal {
        literal = expr;
    }
    if crate::codegen::native_callable::lift_immediate(ctx, literal) {
        return crate::codegen::native_callable::immediate(ctx, env, literal, args, expected)
            .map(Some);
    }
    let Expr::Identifier { ref name, span, id } = *callee else {
        if matches!(*callee, Expr::Call { .. } | Expr::Parenthesized { .. }) {
            let signature =
                crate::codegen::statements::inference::infer_core_type_from_expr(ctx, env, callee);
            if matches!(signature, CoreType::Function { .. }) {
                let value = crate::codegen::expressions::codegen_expression(
                    ctx,
                    env,
                    callee,
                    Some(&signature),
                )?;
                return indirect::invoke(
                    ctx,
                    env,
                    callee,
                    &signature,
                    value.into_pointer_value(),
                    args,
                )
                .map(Some);
            }
        }
        return Ok(None);
    };
    if let Some(result) = indirect::lower(ctx, env, callee, name, args)? {
        return Ok(Some(result));
    }
    let (alias, remaining) = if let Some(target) = env.native_double_calls.get(name).cloned() {
        // Compiler-private names contain a dot, preventing source shadowing.
        let alias = env.next_name("__native_double_call");
        if let Some(signature) = env.imported_signatures.get(name).cloned() {
            env.imported_signatures.insert(alias.clone(), signature);
        }
        env.imported_functions.insert(alias.clone(), target);
        (alias, generic_args)
    } else if let Some(alias) =
        crate::codegen::native_generics::call_alias(ctx, env, name, generic_args, args, expected)?
    {
        (alias, None)
    } else {
        return Ok(None);
    };
    super::codegen_call_expression(
        ctx,
        env,
        &Expr::Identifier {
            name: alias,
            span,
            id,
        },
        remaining,
        args,
        expected,
    )
    .map(Some)
}

/// Native reference arguments preserve lvalue addresses; ordinary owned values
/// use the existing expression/temporary ownership lowering.
pub(super) fn lower_native_argument<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    callee: &Expr,
    index: usize,
    argument: &Expr,
    expected: Option<&CoreType>,
    cleanup_records: &mut Vec<CallArgCleanupRecord>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if let Expr::BorrowArgument { ref target, .. } = *argument {
        if let Expr::Identifier { ref name, .. } = **target {
            return env
                .variables
                .get(name)
                .map(|binding| binding.alloca.as_basic_value_enum())
                .ok_or_else(|| {
                    CodegenError::new("native borrow target has no original value storage")
                });
        }
        return crate::codegen::adts::codegen_product_field_address(codegen, env, target)
            .map(|address| address.as_basic_value_enum());
    }
    super::call_arg_cleanup::lower_call_argument(
        codegen,
        env,
        callee,
        index,
        argument,
        expected,
        cleanup_records,
    )
}

/// Existing source ownership scopes exit on the abort edge. This is not an
/// external-resource registry: only already-declared lexical cleanups execute.
pub(in crate::codegen::functions_call) fn lower_native_call<'context>(
    codegen: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    function: FunctionValue<'context>,
    arguments: &[BasicMetadataValueEnum<'context>],
    cleanup_records: &[CallArgCleanupRecord],
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let callee = codegen
        .native_function_outcome(function)
        .ok_or_else(|| CodegenError::new("native call has no declared outcome ABI"))?;
    let current = codegen
        .builder
        .get_insert_block()
        .and_then(inkwell::basic_block::BasicBlock::get_parent)
        .ok_or_else(|| CodegenError::new("native call has no caller"))?;
    if codegen.native_function_outcome(current).is_none() {
        return Err(CodegenError::new(
            "native test abort cannot propagate through an uninstrumented source call boundary",
        ));
    }
    let result = codegen
        .builder
        .build_call(function, arguments, &env.next_name("native.call"))?
        .try_as_basic_value()
        .basic()
        .ok_or_else(|| CodegenError::new("native call did not produce its declared outcome"))?
        .into_struct_value();
    unwrap(codegen, env, callee, result, cleanup_records)
}

/// Apply identical abort propagation to direct and typed indirect outcomes.
fn unwrap<'ctx>(
    codegen: &CodegenContext<'ctx>,
    env: &mut CodegenEnv<'ctx>,
    callee: crate::codegen::native_outcome::NativeOutcomeType<'ctx>,
    result: StructValue<'ctx>,
    cleanup_records: &[CallArgCleanupRecord],
) -> Result<BasicValueEnum<'ctx>, CodegenError> {
    for record in cleanup_records {
        if record.disposition == CallArgCleanupDisposition::Transferred {
            env.commit_call_transfer(codegen, &record.binding_name)?;
        }
    }
    let branch = callee.branch_after_call(codegen, result)?;
    codegen.builder.position_at_end(branch.aborted);
    emit_native_abort(codegen, env, branch.failure_identity, &[])?;
    codegen.builder.position_at_end(branch.completed);
    // An assertion abort already took its own edge. Test cooperative stop
    // before extracting the application field of a placeholder outcome.
    crate::codegen::suspension::after_helper(codegen, env)?;
    Ok(callee
        .completed_application_value(codegen, result)?
        .unwrap_or_else(|| {
            codegen
                .context
                .struct_type(&[], false)
                .get_undef()
                .as_basic_value_enum()
        }))
}
