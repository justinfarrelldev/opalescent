#![allow(
    clippy::all,
    clippy::needless_pass_by_ref_mut,
    clippy::pattern_type_mismatch,
    reason = "internal codegen implementation module"
)]
extern crate alloc;

use super::runtime_type_info::{
    known_guard_success_type, known_runtime_return_type, llvm_return_type_to_core_type,
};
use crate::ast::{Expr, Type};
use crate::codegen::context::CodegenContext;
use crate::codegen::error::CodegenError;
use crate::codegen::expressions::CodegenEnv;
use crate::type_system::propertyless_constructors::lookup_propertyless_constructor;
use crate::type_system::type_mapping::{AstTypeMappingError, ast_type_to_core_type};
use crate::type_system::types::CoreType;
use inkwell::types::BasicTypeEnum;

/// Map a let-binding annotation into the lowered core type used during code generation.
pub(super) fn ast_type_to_core_type_for_let(ast_type: &Type) -> Result<CoreType, CodegenError> {
    if matches!(*ast_type, Type::Generic { ref name, .. } if name != "Pair" && !crate::type_system::async_types::channels::ENDPOINTS.contains(&name.as_str()))
    {
        return Err(CodegenError::new(String::from(
            "unsupported type annotation in let binding",
        )));
    }

    match ast_type_to_core_type(ast_type) {
        Ok(core_type) => Ok(core_type),
        Err(AstTypeMappingError::TypeNotFound { type_name, .. }) => Ok(CoreType::Generic {
            name: type_name,
            type_args: alloc::vec::Vec::new(),
        }),
    }
}

/// A call to an async alias creates a cold operation, not its eventual payload.
fn callable_results(signature: &CoreType) -> Option<Vec<CoreType>> {
    let CoreType::Function { return_types, .. } = signature else {
        return None;
    };
    let mut results = return_types.clone();
    crate::type_system::async_types::construct(&mut results);
    Some(results)
}

/// Loop destinations are allocated before body slots exist. Resolve local
/// reads through observation, start and grouping without emitting operands.
pub(super) fn loop_local_type<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    expression: &Expr,
    locals: &alloc::collections::BTreeMap<String, CoreType>,
) -> Option<CoreType> {
    use crate::ast::UnaryOp;
    use crate::type_system::async_types;
    let infer = |operand: &Expr| super::infer_loop_break_value_type(cg, env, operand, locals);
    match expression {
        Expr::Identifier { name, .. } => locals.get(name).cloned(),
        Expr::Call { callee, .. } => {
            let Expr::Identifier { name, .. } = callee.direct_callee() else {
                return None;
            };
            callable_results(locals.get(name)?)?.into_iter().next()
        }
        Expr::Propagate { call, .. }
        | Expr::Parenthesized { expr: call, .. }
        | Expr::Constrain { value: call, .. } => loop_local_type(cg, env, call, locals),
        Expr::Unary {
            operator: UnaryOp::Await,
            operand,
            ..
        } => {
            let operation = infer(operand);
            async_types::outcome(&operation)?.0.first().cloned()
        }
        Expr::Unary {
            operator: UnaryOp::Start(policy),
            operand,
            ..
        } => async_types::started(infer(operand), *policy),
        _ => None,
    }
}

/// Resolve specialized local annotations without changing production annotation rules.
pub(super) fn lower_let_annotation(
    env: &CodegenEnv<'_>,
    annotation: &Type,
) -> Result<CoreType, CodegenError> {
    if env.native_type_arguments.is_empty() {
        // Non-generic callbacks still import nominal owners. The slot and
        // its destructor must agree with the canonical initializer layout.
        let ty = ast_type_to_core_type_for_let(annotation)?;
        Ok(crate::codegen::native_generics::resolve(env, ty))
    } else {
        crate::codegen::native_generics::annotation(env, annotation)
    }
}

/// Resolve a checked member or mapper in its defining specialization.
pub(in crate::codegen) fn batch_operand(env: &CodegenEnv<'_>, item: &Expr) -> Option<CoreType> {
    let ty = env.batch_layouts.member(item)?;
    Some(crate::codegen::native_generics::resolve(env, ty.clone()))
}

/// Guard-bound callables may exist only between two member evaluations.
/// Resolve the checked producer type in the current concrete specialization,
/// never by consulting the outer variables before lowering the arm.
pub(in crate::codegen) fn batch_members(
    env: &CodegenEnv<'_>,
    input: crate::type_system::async_types::batches::Input<'_>,
) -> Option<Vec<CoreType>> {
    input
        .members()
        .map(|item| batch_operand(env, item))
        .collect()
}

/// Infer the lowered core type for an expression when statement lowering must allocate storage.
pub(in crate::codegen) fn infer_core_type_from_expr<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    expr: &Expr,
) -> CoreType {
    if matches!(expr, Expr::If { .. } | Expr::Constructor { .. }) {
        if let Some(result) = batch_operand(env, expr) {
            return result;
        }
    }
    match *expr {
        Expr::Literal { ref value, .. } => match *value {
            crate::ast::LiteralValue::Integer(_) => CoreType::Int64,
            crate::ast::LiteralValue::Float(_) => CoreType::Float64,
            crate::ast::LiteralValue::String(_) => CoreType::String,
            crate::ast::LiteralValue::Boolean(_) => CoreType::Boolean,
            crate::ast::LiteralValue::Void => CoreType::Unit,
        },
        Expr::Cast {
            ref target_type, ..
        } => lower_let_annotation(env, target_type).unwrap_or(CoreType::Int64),
        Expr::Array { ref elements, .. } => {
            // A leading literal takes its width from the first typed peer.
            // The resulting stride must also be used by indirect consumers.
            let representative = elements
                .iter()
                .find(|item| !matches!(item, Expr::Literal { .. }))
                .or_else(|| elements.first());
            let element = representative.map_or(CoreType::Int64, |item| {
                infer_core_type_from_expr(codegen_context, env, item)
            });
            CoreType::Array(alloc::boxed::Box::new(element))
        }
        Expr::StringInterpolation { .. } => CoreType::String,
        Expr::Unary {
            operator: crate::ast::UnaryOp::Threaded | crate::ast::UnaryOp::Isolated,
            ref operand,
            ..
        } => batch_operand(env, operand).unwrap_or(CoreType::Unit),
        Expr::Unary {
            operator: crate::ast::UnaryOp::Start(policy),
            ref operand,
            ..
        } => {
            let cold = infer_core_type_from_expr(codegen_context, env, operand);
            crate::type_system::async_types::started(cold, policy).unwrap_or(CoreType::Unit)
        }
        Expr::Unary {
            operator: crate::ast::UnaryOp::Await,
            ref operand,
            ..
        } => {
            let promise = infer_core_type_from_expr(codegen_context, env, operand);
            crate::type_system::async_types::outcome(&promise)
                .and_then(|(results, _)| results.first().cloned())
                .unwrap_or(CoreType::Unit)
        }
        Expr::Lambda { ref metadata, .. }
            if metadata.is_async
                || crate::codegen::native_callable::lift_immediate(codegen_context, expr) =>
        {
            crate::codegen::native_callable::signature(env, expr).unwrap_or(CoreType::Int64)
        }
        Expr::Call { .. } => producer_types(codegen_context, env, expr)
            .and_then(|types| types.into_iter().next())
            .unwrap_or(CoreType::Int64),
        Expr::BorrowArgument { ref target, .. }
        | Expr::Parenthesized {
            expr: ref target, ..
        } => infer_core_type_from_expr(codegen_context, env, target.as_ref()),
        Expr::Constrain { ref value, .. } => {
            infer_core_type_from_expr(codegen_context, env, value.as_ref())
        }
        Expr::Refinement { .. }
        | Expr::Unary {
            operator: crate::ast::UnaryOp::Not,
            ..
        } => CoreType::Boolean,
        Expr::Unary { ref operand, .. } => infer_core_type_from_expr(codegen_context, env, operand),
        Expr::Binary {
            ref left,
            ref right,
            ref operator,
            ..
        } => {
            use crate::ast::BinaryOp;
            match *operator {
                BinaryOp::Equal
                | BinaryOp::NotEqual
                | BinaryOp::Less
                | BinaryOp::LessEqual
                | BinaryOp::Greater
                | BinaryOp::GreaterEqual
                | BinaryOp::Is
                | BinaryOp::IsNot
                | BinaryOp::And
                | BinaryOp::Or
                | BinaryOp::Xor => CoreType::Boolean,
                _ => {
                    let peer = if !operator.is_shift() && matches!(**left, Expr::Literal { .. }) {
                        right
                    } else {
                        left
                    };
                    infer_core_type_from_expr(codegen_context, env, peer)
                }
            }
        }
        Expr::RecordUpdate { ref receiver, .. } => {
            infer_core_type_from_expr(codegen_context, env, receiver)
        }
        Expr::Guard { ref expr, .. } => infer_guard_result(codegen_context, env, expr),
        Expr::Propagate { ref call, .. } => {
            if let Expr::Call { ref callee, .. } = *call.as_ref() {
                if let Expr::Identifier { ref name, .. } = *callee.as_ref() {
                    if env.shadows_import(name) {
                        return infer_core_type_from_expr(codegen_context, env, call);
                    }
                    if let Some(runtime_name) = env.imported_functions.get(name) {
                        if let Some(success_type) = known_guard_success_type(runtime_name.as_str())
                        {
                            return success_type;
                        }
                    }
                    if let Some(success_type) = known_guard_success_type(name.as_str()) {
                        return success_type;
                    }
                }
            }
            infer_core_type_from_expr(codegen_context, env, call)
        }
        Expr::Identifier { ref name, .. } => env
            .variables
            .get(name)
            .map(|binding| binding.core_type.clone())
            .or_else(|| {
                env.value_accessors
                    .get(name)
                    .map(|binding| binding.core_type.clone())
            })
            .or_else(|| {
                env.imported_signatures
                    .get(name)
                    .filter(|signature| {
                        crate::codegen::native_callable::active(codegen_context)
                            || matches!(**signature, CoreType::Function { .. })
                    })
                    .cloned()
            })
            .unwrap_or(CoreType::Int64),
        Expr::Member {
            ref object,
            ref member,
            ..
        } => {
            let object_type = infer_core_type_from_expr(codegen_context, env, object);
            match object_type {
                CoreType::String | CoreType::Array(_) if member == "length" => CoreType::Int64,
                CoreType::Generic {
                    ref name,
                    ref type_args,
                } if name == "Bytes" && type_args.is_empty() && member == "length" => {
                    CoreType::Int32
                }
                CoreType::Generic {
                    ref name,
                    ref type_args,
                } if name == "Pair" && type_args.len() == 2 => match member.as_str() {
                    "first" => type_args[0].clone(),
                    "second" => type_args[1].clone(),
                    _ => CoreType::Int64,
                },
                CoreType::Generic { ref name, .. } => env
                    .adt_field_layout(name)
                    .and_then(|layout| layout.iter().find(|field| field.0 == *member))
                    .map_or(CoreType::Int64, |field| field.1.clone()),
                _ => CoreType::Int64,
            }
        }
        Expr::Constructor {
            ref callee,
            ref fields,
            ..
        } => {
            if let Expr::Identifier { ref name, .. } = **callee {
                use crate::type_system::fallible_constructors::{
                    CanonicalTypeIdentity, lookup_fallible_constructor,
                };
                if let Some(entry) = lookup_fallible_constructor(CanonicalTypeIdentity::new(name)) {
                    return entry.success_type;
                }
                let owner = env.adt_layout_key(name);
                if env.adt_product_layouts.contains(owner)
                    || owner == crate::type_system::async_types::HTTP_REQUEST
                    || codegen_context.is_managed_nominal(owner)
                    || env.native_double_descriptors.contains_key(owner)
                {
                    return CoreType::Generic {
                        name: owner.to_owned(),
                        type_args: alloc::vec::Vec::new(),
                    };
                }
                if (fields.is_empty() && lookup_propertyless_constructor(name.as_str()).is_some())
                    || crate::type_system::is_terminal_proposal_constructible_product_type(
                        name.as_str(),
                    )
                {
                    return CoreType::Generic {
                        name: name.clone(),
                        type_args: alloc::vec::Vec::new(),
                    };
                }
            }
            if let Expr::Member {
                ref object,
                ref member,
                ..
            } = **callee
            {
                if let Expr::Identifier {
                    name: ref type_name,
                    ..
                } = **object
                {
                    let owner = env.adt_layout_key(type_name);
                    if codegen_context.is_managed_nominal(owner)
                        && env
                            .adt_field_layout(&alloc::format!("{type_name}.{member}"))
                            .is_some()
                    {
                        return CoreType::Generic {
                            name: owner.to_owned(),
                            type_args: alloc::vec::Vec::new(),
                        };
                    }
                    if crate::type_system::terminal_proposal_variant_id(
                        type_name.as_str(),
                        member.as_str(),
                    )
                    .is_some()
                    {
                        return CoreType::Generic {
                            name: type_name.clone(),
                            type_args: alloc::vec::Vec::new(),
                        };
                    }
                }
            }
            CoreType::Int64
        }
        _ => crate::codegen::expressions_array::infer_expression_core_type(env, expr)
            .unwrap_or(CoreType::Int64),
    }
}

/// A weak-valued fallible call yields its handle on success; a plain weak
/// value yields the referent. Do not conflate the two ownership types.
fn infer_guard_result<'context>(
    codegen: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    mut subject: &Expr,
) -> CoreType {
    while let Expr::Parenthesized { ref expr, .. } = *subject {
        subject = expr;
    }
    let subject_type = infer_core_type_from_expr(codegen, env, subject);
    if let Some(([value], _)) = crate::type_system::async_types::settled_fields(&subject_type) {
        return value.clone();
    }
    let Some(target) = crate::type_system::heap_class::weak_target_type(&subject_type) else {
        return subject_type;
    };
    if let Expr::Unary {
        operator: crate::ast::UnaryOp::Await,
        ref operand,
        ..
    } = *subject
    {
        let task = infer_core_type_from_expr(codegen, env, operand);
        if crate::type_system::async_types::outcome(&task)
            .is_some_and(|(_, errors)| !errors.is_empty())
        {
            return subject_type;
        }
    }
    if let Expr::Call { ref callee, .. } = *subject {
        if let Expr::Identifier { ref name, .. } = **callee {
            let signature = env.imported_signatures.get(name);
            let runtime_name = env
                .imported_functions
                .get(name)
                .map_or(name.as_str(), String::as_str);
            let has_error_return = matches!(signature, Some(&CoreType::Function { ref error_types, .. }) if !error_types.is_empty())
                || codegen
                    .module
                    .get_function(runtime_name)
                    .and_then(|function| function.get_type().get_return_type())
                    .is_some_and(|llvm_type| {
                        llvm_type.is_struct_type()
                            && crate::codegen::error_abi::is_error_abi_struct_type(
                                llvm_type.into_struct_type(),
                            )
                    });
            if has_error_return {
                return subject_type;
            }
        }
    }
    target.clone()
}

#[expect(
    clippy::pattern_type_mismatch,
    reason = "matching borrowed signatures is clearer than manual dereferencing"
)]
pub(super) fn producer_types<'ctx>(
    cg: &CodegenContext<'ctx>,
    env: &CodegenEnv<'ctx>,
    producer: &Expr,
) -> Option<Vec<CoreType>> {
    match crate::codegen::reuse::allocation_root(producer) {
        Expr::Call {
            callee,
            args,
            generic_args,
            ..
        } => {
            let callee = callee.direct_callee();
            if let Some(operation) =
                crate::codegen::suspension::channel::reply::operation(env, callee)
            {
                return Some(vec![crate::codegen::suspension::channel::reply::result(
                    cg, env, args, operation,
                )?]);
            }
            if let Some(reply) = crate::codegen::suspension::channel::factory(env, callee) {
                let element = crate::codegen::native_generics::annotation(
                    env,
                    generic_args.as_ref()?.first()?,
                )
                .ok()?;
                return Some(crate::type_system::async_types::channels::endpoints(
                    &element, reply,
                ));
            }
            let consumer = crate::codegen::suspension::consumer(env, callee);
            if env.batch_layouts.bound_address(callee) {
                return Some(vec![CoreType::String]);
            }
            if let Some(request) = env
                .batch_layouts
                .group_request(callee)
                .or_else(|| env.batch_layouts.peer_operation(callee))
                .or_else(|| env.batch_layouts.shutdown_method(callee))
                .or_else(|| env.batch_layouts.response_method(callee))
            {
                return Some(vec![request.clone()]);
            }
            if consumer == Some(crate::type_system::async_types::Consumer::Group) {
                return Some(vec![crate::type_system::async_types::group(args.first()?)]);
            }
            if consumer == Some(crate::type_system::async_types::Consumer::Each) {
                let [source, limit, mapper] = args.as_slice() else {
                    return None;
                };
                return Some(vec![crate::type_system::async_types::channels::each(
                    &batch_operand(env, source)?,
                    &batch_operand(env, mapper)?,
                    limit,
                )?]);
            }
            if matches!(
                consumer,
                Some(
                    crate::type_system::async_types::Consumer::MapThreaded
                        | crate::type_system::async_types::Consumer::Blocking
                )
            ) {
                return Some(vec![batch_operand(env, callee)?]);
            }
            if consumer == Some(crate::type_system::async_types::Consumer::Map) {
                let [_, limit, mapper] = args.as_slice() else {
                    return None;
                };
                let signature = batch_operand(env, mapper)?;
                return Some(vec![crate::type_system::async_types::batches::mapped(
                    &signature, limit,
                )?]);
            }
            if let Some(crate::type_system::async_types::Consumer::Batch(mode)) = consumer {
                let input = crate::type_system::async_types::batches::Input::parse(args.first()?)?;
                let members = batch_members(env, input)?;
                return Some(vec![input.signature(&members, mode)?]);
            }
            if consumer == Some(crate::type_system::async_types::Consumer::Timeout) {
                let ty = infer_core_type_from_expr(cg, env, args.first()?);
                return Some(vec![crate::type_system::async_types::deadline(ty)?]);
            }
            if let Expr::Identifier { name, .. } = callee {
                if let Ok(Some(concrete)) = crate::codegen::native_generics::specialize(
                    cg,
                    env,
                    name,
                    generic_args.as_deref(),
                    args,
                    None,
                ) {
                    if let CoreType::Function {
                        mut return_types, ..
                    } = concrete.signature
                    {
                        crate::type_system::async_types::construct(&mut return_types);
                        return Some(return_types);
                    }
                }
            }
            infer_call_return_types(cg, env, callee, args)
        }
        Expr::Unary {
            operator: crate::ast::UnaryOp::Await,
            operand,
            ..
        } => {
            let ty = infer_core_type_from_expr(cg, env, operand);
            crate::type_system::async_types::outcome(&ty).map(|(success, _)| success.to_vec())
        }
        _ => None,
    }
}

pub(super) fn infer_call_return_types<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &CodegenEnv<'context>,
    callee: &Expr,
    args: &[Expr],
) -> Option<Vec<CoreType>> {
    let callee = callee.direct_callee();
    if let Expr::Member {
        ref object,
        ref member,
        ..
    } = *callee
    {
        let receiver_type = infer_core_type_from_expr(codegen_context, env, object);
        if let Some(return_types) =
            infer_member_call_return_types(env, &receiver_type, member.as_str(), args)
        {
            return Some(return_types);
        }
        return infer_member_call_return_type(env, &receiver_type, member.as_str(), args)
            .map(|core_type| vec![core_type]);
    }

    let Expr::Identifier { ref name, .. } = *callee else {
        let CoreType::Function {
            mut return_types, ..
        } = infer_core_type_from_expr(codegen_context, env, callee)
        else {
            return None;
        };
        crate::type_system::async_types::construct(&mut return_types);
        return Some(return_types);
    };

    if env
        .imported_functions
        .get(name)
        .is_some_and(|symbol| symbol == "weak_ref")
    {
        return args.first().map(|subject| {
            vec![CoreType::Generic {
                name: "Weak".to_owned(),
                type_args: vec![infer_core_type_from_expr(codegen_context, env, subject)],
            }]
        });
    }
    let resolved = env
        .imported_functions
        .get(name)
        .map_or(name.as_str(), String::as_str);
    if matches!(resolved, "append" | "reserve" | "clear") {
        return args.first().and_then(|array_expr| {
            let array_type = infer_core_type_from_expr(codegen_context, env, array_expr);
            matches!(array_type, CoreType::Array(_)).then_some(vec![array_type])
        });
    }
    if resolved == "array_filled" {
        return args
            .get(1)
            .map(|element_expr| infer_core_type_from_expr(codegen_context, env, element_expr))
            .map(|element_type| vec![CoreType::Array(alloc::boxed::Box::new(element_type))]);
    }

    if let Some(imported_signature) = env
        .variables
        .get(name)
        .map(|binding| &binding.core_type)
        .or_else(|| env.imported_signatures.get(name))
    {
        if let Some(results) = callable_results(imported_signature) {
            return Some(results);
        }
    }

    if let Some(runtime_name) = env.imported_functions.get(name) {
        if runtime_name == "terminal_text_clip_to_cells" {
            return Some(vec![CoreType::String, CoreType::Int64]);
        }
        if let Some(runtime_return_type) = known_runtime_return_type(runtime_name.as_str()) {
            return Some(vec![runtime_return_type]);
        }
    }
    if name == "terminal_text_clip_to_cells" {
        return Some(vec![CoreType::String, CoreType::Int64]);
    }
    if let Some(runtime_return_type) = known_runtime_return_type(name) {
        return Some(vec![runtime_return_type]);
    }

    if let Some(function) = codegen_context.module.get_function(name) {
        return llvm_function_return_types(function);
    }

    env.imported_functions.get(name).and_then(|runtime_name| {
        codegen_context
            .module
            .get_function(runtime_name.as_str())
            .and_then(llvm_function_return_types)
    })
}

fn llvm_function_return_types(
    function: inkwell::values::FunctionValue<'_>,
) -> Option<Vec<CoreType>> {
    let return_type = function.get_type().get_return_type();
    match return_type {
        None => Some(vec![CoreType::Unit]),
        Some(BasicTypeEnum::StructType(struct_type)) => Some(
            struct_type
                .get_field_types()
                .iter()
                .map(llvm_basic_type_to_core_type)
                .collect(),
        ),
        Some(other) => llvm_return_type_to_core_type(Some(other)).map(|core_type| vec![core_type]),
    }
}

fn llvm_basic_type_to_core_type(llvm_type: &BasicTypeEnum<'_>) -> CoreType {
    match llvm_type {
        BasicTypeEnum::IntType(int_type) => match int_type.get_bit_width() {
            1 => CoreType::Boolean,
            8 => CoreType::Int8,
            16 => CoreType::Int16,
            32 => CoreType::Int32,
            _ => CoreType::Int64,
        },
        BasicTypeEnum::FloatType(float_type) => {
            if float_type.get_bit_width() == 32 {
                CoreType::Float32
            } else {
                CoreType::Float64
            }
        }
        BasicTypeEnum::PointerType(_) => CoreType::String,
        BasicTypeEnum::ArrayType(_) => CoreType::Array(alloc::boxed::Box::new(CoreType::Int64)),
        BasicTypeEnum::StructType(_)
        | BasicTypeEnum::VectorType(_)
        | BasicTypeEnum::ScalableVectorType(_) => CoreType::Unit,
    }
}

#[expect(
    clippy::pattern_type_mismatch,
    reason = "matching borrowed receiver core types is clearer than manual dereferencing"
)]
/// Infer multiple result types of collection-style member calls used by destructuring.
fn infer_member_call_return_types(
    _env: &CodegenEnv<'_>,
    receiver_type: &CoreType,
    member: &str,
    _args: &[Expr],
) -> Option<Vec<CoreType>> {
    match (receiver_type, member) {
        (CoreType::Array(element_type), "remove_at") => Some(vec![
            CoreType::Array(Box::new(element_type.as_ref().clone())),
            element_type.as_ref().clone(),
        ]),
        _ => None,
    }
}

#[expect(
    clippy::pattern_type_mismatch,
    reason = "matching borrowed receiver core types is clearer than manual dereferencing"
)]
/// Infer the result type of collection-style member calls used by let bindings.
fn infer_member_call_return_type(
    env: &CodegenEnv<'_>,
    receiver_type: &CoreType,
    member: &str,
    args: &[Expr],
) -> Option<CoreType> {
    match (receiver_type, member) {
        (ty, "clone_sender")
            if crate::type_system::async_types::channels::clone_sender(ty, member).is_some() =>
        {
            Some(ty.clone())
        }
        (ty, "send")
            if crate::type_system::async_types::channels::message(ty, member).is_some() =>
        {
            Some(crate::type_system::async_types::channels::send_result())
        }
        (ty, "seal_admission") if crate::type_system::async_types::channels::seal(ty, member) => {
            Some(CoreType::Unit)
        }
        (ty, "close") if crate::type_system::async_types::channels::close(ty, member) => {
            Some(CoreType::Unit)
        }
        (&CoreType::Array(_), "length") => Some(CoreType::Int64),
        (CoreType::Array(_), "push") => Some(CoreType::Unit),
        (CoreType::Array(element_type), "pop" | "at") => Some(element_type.as_ref().clone()),
        (&CoreType::String, "at") => Some(CoreType::String),
        (CoreType::Array(element_type), "insert" | "filter") => {
            Some(CoreType::Array(Box::new(element_type.as_ref().clone())))
        }
        (CoreType::Array(_), "map") => infer_callback_return_core_type(env, args.first()?)
            .map(|callback_return| CoreType::Array(Box::new(callback_return))),
        (CoreType::Array(_), "reduce") => infer_callback_return_core_type(env, args.get(1)?),
        (CoreType::Array(left_type), "zip") => {
            let Expr::Identifier { ref name, .. } = *args.first()? else {
                return None;
            };
            let right_type = env.variables.get(name)?.core_type.clone();
            let CoreType::Array(right_element_type) = right_type else {
                return None;
            };
            Some(CoreType::Array(alloc::boxed::Box::new(CoreType::Generic {
                name: String::from("Pair"),
                type_args: vec![
                    left_type.as_ref().clone(),
                    right_element_type.as_ref().clone(),
                ],
            })))
        }
        (CoreType::Generic { name, type_args }, "length")
            if name == "Bytes" && type_args.is_empty() =>
        {
            Some(CoreType::Int32)
        }
        _ => None,
    }
}

#[expect(
    clippy::pattern_type_mismatch,
    reason = "matching borrowed function signatures is clearer than manual dereferencing"
)]
/// Infer the callback return type for higher-order collection methods.
fn infer_callback_return_core_type(env: &CodegenEnv<'_>, callback: &Expr) -> Option<CoreType> {
    match *callback {
        Expr::Lambda {
            ref return_types, ..
        } => return_types
            .first()
            .and_then(|return_type| ast_type_to_core_type_for_let(return_type).ok()),
        Expr::Identifier { ref name, .. } => env
            .variables
            .get(name.as_str())
            .and_then(|binding| match &binding.core_type {
                CoreType::Function { return_types, .. } => return_types.first().cloned(),
                _ => None,
            })
            .or_else(|| {
                env.imported_signatures
                    .get(name.as_str())
                    .and_then(|signature| match signature {
                        CoreType::Function { return_types, .. } => return_types.first().cloned(),
                        _ => None,
                    })
            }),
        _ => None,
    }
}
