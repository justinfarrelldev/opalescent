#![doc(hidden)]
#![allow(
    clippy::all,
    clippy::missing_docs_in_private_items,
    clippy::missing_const_for_fn,
    clippy::pattern_type_mismatch,
    clippy::too_many_lines,
    reason = "internal codegen implementation module"
)]

extern crate alloc;
use self::expressions_cast_helpers::ast_type_to_core_type_for_cast;
use crate::ast::{BinaryOp, Expr, LiteralValue, Type, UnaryOp};
use crate::codegen::adts::{
    adts_record_update::codegen_record_update_expression, codegen_constructor_expression,
    codegen_field_access_expression, codegen_match_expression,
};
use crate::codegen::context::CodegenContext;
use crate::codegen::control_flow::codegen_if_expression;
use crate::codegen::expressions_array::{
    codegen_array_access, codegen_array_literal, codegen_string_access, infer_expression_core_type,
};
use crate::codegen::expressions_numeric::{
    codegen_cmp, codegen_div, codegen_div_euclid, codegen_mod_euclid, codegen_numeric_binop,
    codegen_power, codegen_rem,
};
use crate::codegen::expressions_string::codegen_string_interpolation;
use crate::codegen::functions::{
    codegen_call_expression, codegen_guard_expression, codegen_propagate_expression,
};
use crate::codegen::types::{integer_literal_bits, is_signed_core_type};
use crate::type_system::types::CoreType;
use alloc::{collections::BTreeMap, format, string::String, vec::Vec};
use inkwell::values::{
    BasicMetadataValueEnum, BasicValue, BasicValueEnum, FunctionValue, IntValue, PointerValue,
};
use inkwell::{FloatPredicate, IntPredicate};

use self::expressions_cast_helpers::{
    float_type_for, integer_type_for, is_float_core_type, is_integer_core_type,
};
use crate::codegen::error::CodegenError;

#[derive(Debug, Clone)]
pub struct VariableBinding<'context> {
    pub alloca: PointerValue<'context>,
    pub core_type: CoreType,
    pub length: Option<u32>,
    pub capacity: Option<u32>,
    pub is_mutable: bool,
}

#[derive(Debug, Clone)]
pub struct ValueAccessorBinding {
    pub accessor_name: String,
    pub core_type: CoreType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsingCleanupTransfer {
    pub operation: String,
    pub error_family: String,
    pub variant: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsingCleanupObligation<'context> {
    pub binding_name: String,
    pub cleanup_operation: String,
    pub cleanup_errors: Vec<String>,
    pub transfer: Option<UsingCleanupTransfer>,
    pub consumed: bool,
    pub runtime_consumed_flag: Option<PointerValue<'context>>,
}

#[derive(Debug, Clone)]
pub struct LoopContext<'context> {
    pub continue_target: inkwell::basic_block::BasicBlock<'context>,
    pub break_target: inkwell::basic_block::BasicBlock<'context>,
    pub break_slots: Vec<PointerValue<'context>>,
    pub break_labels: Vec<String>,
    pub scope_depth: usize,
}

pub struct CodegenEnv<'context> {
    pub variables: BTreeMap<String, VariableBinding<'context>>,
    pub imported_functions: BTreeMap<String, String>,
    /// Source-safe labels for hidden callee slots in suspended cleanup.
    pub deferred_labels: BTreeMap<String, String>,
    pub value_accessors: BTreeMap<String, ValueAccessorBinding>,
    /// Type signatures for imported symbols keyed by import-visible symbol name.
    pub imported_signatures: BTreeMap<String, CoreType>,
    /// Passing modes of source ABI functions keyed by the call-site name.
    pub source_borrow_modes: BTreeMap<String, Vec<crate::ast::BorrowKind>>,
    /// Function names proven to return caller-owned malloc strings.
    pub owned_string_functions: BTreeMap<String, bool>,
    /// Normalized source path for the module currently being lowered.
    pub current_source_path: String,
    /// Original native declaration name before test-worker symbol mangling.
    pub native_source_label: Option<String>,
    /// Tab-normalized source text for the module currently being lowered.
    pub current_source_text: String,
    pub adt_field_indices: BTreeMap<String, BTreeMap<String, u32>>,
    pub adt_field_layouts: BTreeMap<String, Vec<(String, CoreType)>>,
    /// Explicit canonical product representations, including generated Worlds.
    pub adt_product_layouts: alloc::collections::BTreeSet<String>,
    /// Checked native assertion operands keyed by original source extent.
    pub native_assertion_types: BTreeMap<(usize, usize), CoreType>,
    /// Member signatures from the defining module, before guard shadows retire.
    pub batch_layouts: crate::type_system::async_types::batches::Layouts,
    /// Canonical nominal handles mapped to immutable native double descriptors.
    pub native_double_descriptors: BTreeMap<String, PointerValue<'context>>,
    /// Explicit import-edge overrides applied before compiler special lowering.
    pub native_double_calls: BTreeMap<String, String>,
    /// Generic native source templates indexed by canonical implementation symbol.
    pub native_generic_parameters: BTreeMap<String, Vec<crate::ast::Parameter>>,
    /// Concrete type bindings in the current specialized body.
    pub native_type_arguments: BTreeMap<String, CoreType>,
    /// Checked application signatures for compiler-generated rule payloads.
    pub native_double_signatures: BTreeMap<String, crate::type_system::NativeDoubleSignature>,
    /// Compiler-only assertion mismatch retry destinations.
    pub native_polling: Vec<crate::codegen::native_polling::NativePollingContext<'context>>,
    /// Module-local display names mapped to canonical manifest layout keys.
    pub adt_layout_aliases: BTreeMap<String, String>,
    /// Transitive layout lookup only; never use to resolve source annotations.
    pub transitive_layouts: BTreeMap<String, String>,
    /// Variant discriminants keyed by canonical manifest variant layout key.
    pub adt_variant_discriminants: BTreeMap<String, i64>,
    pub variable_field_indices: BTreeMap<String, BTreeMap<String, u32>>,
    pub variable_field_aliases: BTreeMap<String, BTreeMap<String, String>>,
    pub emitted_specializations: BTreeMap<(String, Vec<String>), FunctionValue<'context>>,
    /// Register every owned lexical variable (including guards and destructures)
    /// via `register_scope_binding`. Globals, function symbols and borrows are exempt.
    pub scope_stack: Vec<crate::codegen::scope_tracker::OwnershipFrame<'context>>,
    /// Lexical cleanup control state, local to this generated function.
    pub cleanup: super::native_abort::CleanupContext<'context>,
    pub using_cleanup_obligations: Vec<UsingCleanupObligation<'context>>,
    pub loop_stack: Vec<LoopContext<'context>>,
    pub current_function_return_types: Vec<Vec<CoreType>>,
    pub active_guard_error_slots: Vec<PointerValue<'context>>,
    pub debug_mode: bool,
    pub temp_counter: usize,
}

impl<'context> CodegenEnv<'context> {
    #[must_use]
    pub const fn new(debug_mode: bool) -> Self {
        Self {
            variables: BTreeMap::new(),
            imported_functions: BTreeMap::new(),
            deferred_labels: BTreeMap::new(),
            value_accessors: BTreeMap::new(),
            imported_signatures: BTreeMap::new(),
            source_borrow_modes: BTreeMap::new(),
            owned_string_functions: BTreeMap::new(),
            current_source_path: String::new(),
            native_source_label: None,
            current_source_text: String::new(),
            adt_field_indices: BTreeMap::new(),
            adt_field_layouts: BTreeMap::new(),
            adt_product_layouts: alloc::collections::BTreeSet::new(),
            native_assertion_types: BTreeMap::new(),
            batch_layouts: crate::type_system::async_types::batches::Layouts::empty(),
            native_double_descriptors: BTreeMap::new(),
            native_double_calls: BTreeMap::new(),
            native_generic_parameters: BTreeMap::new(),
            native_type_arguments: BTreeMap::new(),
            native_double_signatures: BTreeMap::new(),
            native_polling: Vec::new(),
            adt_layout_aliases: BTreeMap::new(),
            transitive_layouts: BTreeMap::new(),
            adt_variant_discriminants: BTreeMap::new(),
            variable_field_indices: BTreeMap::new(),
            variable_field_aliases: BTreeMap::new(),
            emitted_specializations: BTreeMap::new(),
            scope_stack: Vec::new(),
            cleanup: super::native_abort::CleanupContext::new(),
            using_cleanup_obligations: Vec::new(),
            loop_stack: Vec::new(),
            current_function_return_types: Vec::new(),
            active_guard_error_slots: Vec::new(),
            debug_mode,
            temp_counter: 0,
        }
    }

    pub fn next_name(&mut self, base: &str) -> String {
        let index = self.temp_counter;
        self.temp_counter = self.temp_counter.saturating_add(1);
        format!("{base}.{index}")
    }
}

#[path = "expressions_dispatch.rs"]
mod expressions_dispatch;
#[path = "expressions_variant.rs"]
pub(super) mod expressions_variant;

use self::expressions_variant::codegen_variant_tag_compare;

pub fn codegen_expression<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expr: &Expr,
    expected_type: Option<&CoreType>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    expressions_dispatch::codegen_expression(codegen_context, env, expr, expected_type)
}

fn codegen_literal<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    literal: &LiteralValue,
    expected_type: Option<&CoreType>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    match *literal {
        LiteralValue::Integer(number) => {
            let int_type = match expected_type {
                Some(core_type) => match *core_type {
                    CoreType::Int8 | CoreType::UInt8 => codegen_context.context.i8_type(),
                    CoreType::Int16 | CoreType::UInt16 => codegen_context.context.i16_type(),
                    CoreType::Int32 | CoreType::UInt32 => codegen_context.context.i32_type(),
                    CoreType::Int64 | CoreType::UInt64 => codegen_context.context.i64_type(),
                    _ => {
                        return Err(CodegenError::new(format!(
                            "integer literal cannot target type {core_type}"
                        )));
                    }
                },
                None => codegen_context.context.i64_type(),
            };
            let bits = integer_literal_bits(number)?;
            Ok(int_type.const_int(bits, true).as_basic_value_enum())
        }
        LiteralValue::Float(number) => expected_type.map_or_else(
            || {
                Ok(codegen_context
                    .context
                    .f64_type()
                    .const_float(number)
                    .as_basic_value_enum())
            },
            |core_type| match *core_type {
                CoreType::Float32 => Ok(codegen_context
                    .context
                    .f32_type()
                    .const_float(number)
                    .as_basic_value_enum()),
                CoreType::Float64 => Ok(codegen_context
                    .context
                    .f64_type()
                    .const_float(number)
                    .as_basic_value_enum()),
                _ => Err(CodegenError::new(format!(
                    "float literal cannot target type {core_type}"
                ))),
            },
        ),
        LiteralValue::Boolean(value) => Ok(codegen_context
            .context
            .bool_type()
            .const_int(u64::from(value), false)
            .as_basic_value_enum()),
        LiteralValue::String(ref text) => {
            let name = env.next_name("str");
            let ptr = codegen_context
                .builder
                .build_global_string_ptr(text, &name)?
                .as_pointer_value();
            Ok(ptr.as_basic_value_enum())
        }
        LiteralValue::Void => Ok(codegen_context
            .context
            .struct_type(&[], false)
            .const_zero()
            .as_basic_value_enum()),
    }
}

/// Convert integer values at loads and call boundaries using the source signedness.
pub(super) fn coerce_loaded_value_to_expected_type<'context>(
    codegen_context: &CodegenContext<'context>,
    value: BasicValueEnum<'context>,
    source_type: &CoreType,
    expected_type: Option<&CoreType>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let Some(expected_type) = expected_type else {
        return Ok(value);
    };
    if !value.is_int_value() || !is_integer_core_type(expected_type) {
        return Ok(value);
    }

    let int_value = value.into_int_value();
    let target_type = integer_type_for(codegen_context, expected_type)?;
    let in_bits = int_value.get_type().get_bit_width();
    let out_bits = target_type.get_bit_width();
    let coerced = match in_bits.cmp(&out_bits) {
        core::cmp::Ordering::Greater => {
            codegen_context
                .builder
                .build_int_truncate(int_value, target_type, "load.trunc")?
        }
        core::cmp::Ordering::Less => {
            if is_signed_core_type(source_type) {
                codegen_context
                    .builder
                    .build_int_s_extend(int_value, target_type, "load.sext")?
            } else {
                codegen_context
                    .builder
                    .build_int_z_extend(int_value, target_type, "load.zext")?
            }
        }
        core::cmp::Ordering::Equal => int_value,
    };
    Ok(coerced.as_basic_value_enum())
}

pub(super) fn codegen_identifier<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    name: &str,
    expected_type: Option<&CoreType>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if let Some(binding) = env.variables.get(name) {
        if env.moves_on_read(&binding.core_type) {
            return super::suspension::captures::take(codegen_context, binding.alloca, name);
        }
        let loaded = codegen_context.builder.build_load(binding.alloca, name)?;
        return coerce_loaded_value_to_expected_type(
            codegen_context,
            loaded,
            &binding.core_type,
            expected_type,
        );
    }

    let Some(accessor_binding) = env.value_accessors.get(name).cloned() else {
        return Err(CodegenError::new(format!("unknown variable '{name}'")));
    };
    let accessor_function = codegen_context
        .module
        .get_function(accessor_binding.accessor_name.as_str())
        .ok_or_else(|| {
            CodegenError::new(format!(
                "missing imported value accessor '{}' for '{name}'",
                accessor_binding.accessor_name
            ))
        })?;
    let call = codegen_context.builder.build_call(
        accessor_function,
        &[],
        &env.next_name(format!("{name}.value.access").as_str()),
    )?;
    let result = call.try_as_basic_value().basic().ok_or_else(|| {
        CodegenError::new(format!(
            "imported value accessor '{}' did not return a value",
            accessor_binding.accessor_name
        ))
    })?;
    // Imported accessors can be defined in another LLVM module. Check the
    // stop bit before inspecting a native outcome or using a returned share.
    super::suspension::after_helper(codegen_context, env)?;
    if let Some(outcome) = codegen_context.native_function_outcome(accessor_function) {
        let result = result.into_struct_value();
        let branches = outcome.branch_after_call(codegen_context, result)?;
        codegen_context.builder.position_at_end(branches.aborted);
        super::native_abort::emit_native_abort(
            codegen_context,
            env,
            branches.failure_identity,
            &[],
        )?;
        codegen_context.builder.position_at_end(branches.completed);
        let value = outcome
            .completed_application_value(codegen_context, result)?
            .ok_or_else(|| CodegenError::new("native value accessor has no completed value"))?;
        return coerce_loaded_value_to_expected_type(
            codegen_context,
            value,
            &accessor_binding.core_type,
            expected_type,
        );
    }
    Ok(result)
}

fn identifier_core_type(env: &CodegenEnv<'_>, name: &str) -> Option<CoreType> {
    env.variables
        .get(name)
        .map(|binding| binding.core_type.clone())
        .or_else(|| {
            env.value_accessors
                .get(name)
                .map(|binding| binding.core_type.clone())
        })
}

/// Infer the `CoreType` of an expression for comparison purposes.
/// Returns None if type cannot be determined (fallback to strcmp).
fn infer_operand_type<'ctx>(
    codegen_context: &CodegenContext<'ctx>,
    expr: &Expr,
    env: &CodegenEnv<'ctx>,
) -> Option<CoreType> {
    match *expr {
        Expr::Parenthesized { ref expr, .. } => infer_operand_type(codegen_context, expr, env),
        Expr::Unary {
            operator: UnaryOp::Await,
            ..
        }
        | Expr::Propagate { .. }
        | Expr::Guard { .. } => Some(
            crate::codegen::statements::inference::infer_core_type_from_expr(
                codegen_context,
                env,
                expr,
            ),
        ),
        Expr::Identifier { ref name, .. } => identifier_core_type(env, name),
        Expr::Literal { ref value, .. } => Some(match *value {
            LiteralValue::String(_) => CoreType::String,
            LiteralValue::Integer(_) => CoreType::Int64,
            LiteralValue::Float(_) => CoreType::Float64,
            LiteralValue::Boolean(_) => CoreType::Boolean,
            LiteralValue::Void => CoreType::Unit,
        }),
        _ => None,
    }
}

fn infer_cast_source_core_type(expr: &Expr, env: &CodegenEnv<'_>) -> Option<CoreType> {
    match *expr {
        Expr::Identifier { ref name, .. } => identifier_core_type(env, name),
        Expr::Literal {
            value: LiteralValue::Integer(_),
            ..
        } => Some(CoreType::Int64),
        Expr::Cast {
            ref target_type, ..
        } => ast_type_to_core_type_for_cast(target_type).ok(),
        _ => None,
    }
}

fn codegen_refinement<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    value: &Expr,
    variant: &Expr,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    codegen_variant_tag_compare(codegen_context, env, value, variant, false)?.ok_or_else(|| {
        CodegenError::new(String::from(
            "nominal refinement variant does not have a runtime tag",
        ))
    })
}

fn codegen_binary<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    left: &Expr,
    operator: &BinaryOp,
    right: &Expr,
    expected_type: Option<&CoreType>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    if matches!(*operator, BinaryOp::Is | BinaryOp::IsNot) {
        if let Some(comparison) = codegen_variant_tag_compare(
            codegen_context,
            env,
            left,
            right,
            matches!(*operator, BinaryOp::IsNot),
        )? {
            return Ok(comparison);
        }
    }

    let operand_expected_type = match *operator {
        BinaryOp::Equal
        | BinaryOp::NotEqual
        | BinaryOp::Is
        | BinaryOp::IsNot
        | BinaryOp::Less
        | BinaryOp::LessEqual
        | BinaryOp::Greater
        | BinaryOp::GreaterEqual => infer_operand_type(codegen_context, left, env),
        BinaryOp::And | BinaryOp::Or | BinaryOp::Xor => Some(CoreType::Boolean),
        _ => expected_type.cloned(),
    };
    // Pin the first operand before evaluating the second (which may replace
    // its owner or propagate an error). A comparison never consumes its inputs.
    env.enter_operand_scope();
    let expected = operand_expected_type.as_ref();
    let lhs = super::binding_store::lower_held_operand(codegen_context, env, left, expected)?;
    if matches!(*operator, BinaryOp::And | BinaryOp::Or) {
        let condition = normalize_boolean_operand(codegen_context, lhs.into_int_value())?;
        env.exit_scope_cleanup(codegen_context, &[])?;
        return short_circuit(
            codegen_context,
            env,
            condition,
            right,
            *operator == BinaryOp::And,
        );
    }
    if operator.is_shift() {
        let shifted = expressions_shift::emit(codegen_context, env, lhs, right, operator)?;
        env.exit_scope_cleanup(codegen_context, &[])?;
        return Ok(shifted);
    }
    let rhs = super::binding_store::lower_held_operand(codegen_context, env, right, expected)?;

    let result = match *operator {
        BinaryOp::Add => {
            codegen_numeric_binop(codegen_context, env, lhs, rhs, expected_type, "add")
        }
        BinaryOp::Subtract => {
            codegen_numeric_binop(codegen_context, env, lhs, rhs, expected_type, "sub")
        }
        BinaryOp::Multiply => {
            codegen_numeric_binop(codegen_context, env, lhs, rhs, expected_type, "mul")
        }
        BinaryOp::Divide => codegen_div(codegen_context, env, lhs, rhs, expected_type),
        BinaryOp::Modulo => codegen_rem(codegen_context, env, lhs, rhs, expected_type),
        BinaryOp::Equal
        | BinaryOp::NotEqual
        | BinaryOp::Is
        | BinaryOp::IsNot
        | BinaryOp::Less
        | BinaryOp::LessEqual
        | BinaryOp::Greater
        | BinaryOp::GreaterEqual => codegen_cmp(codegen_context, env, lhs, rhs, operator, expected),
        BinaryOp::And | BinaryOp::Or | BinaryOp::Xor => {
            codegen_bool(codegen_context, lhs, rhs, operator)
        }
        BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor => {
            codegen_bitwise(codegen_context, lhs, rhs, operator)
        }
        BinaryOp::BitShiftLeft | BinaryOp::BitShiftRight | BinaryOp::BitUnsignedShiftRight => {
            Err(CodegenError::new("shift count was evaluated as a peer"))
        }
        BinaryOp::Power => codegen_power(codegen_context, env, lhs, rhs, expected_type),
        BinaryOp::DivEuclid => codegen_div_euclid(codegen_context, env, lhs, rhs, expected_type),
        BinaryOp::ModEuclid => codegen_mod_euclid(codegen_context, env, lhs, rhs, expected_type),
        BinaryOp::Assign => Err(CodegenError::new("assignment is not a binary expression")),
    }?;
    env.exit_scope_cleanup(codegen_context, &[])?;
    Ok(result)
}

fn codegen_unary<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    operator: &UnaryOp,
    operand: &Expr,
    expected_type: Option<&CoreType>,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let value = codegen_expression(codegen_context, env, operand, expected_type)?;
    match *operator {
        UnaryOp::Negate => {
            if value.is_float_value() {
                Ok(codegen_context
                    .builder
                    .build_float_neg(value.into_float_value(), "fneg")?
                    .as_basic_value_enum())
            } else {
                Ok(codegen_context
                    .builder
                    .build_int_neg(value.into_int_value(), "ineg")?
                    .as_basic_value_enum())
            }
        }
        UnaryOp::Not => {
            let int_value = value.into_int_value();
            Ok(codegen_context
                .builder
                .build_int_compare(
                    IntPredicate::EQ,
                    int_value,
                    int_value.get_type().const_zero(),
                    "lnot",
                )?
                .as_basic_value_enum())
        }
        UnaryOp::BitNot => Ok(codegen_context
            .builder
            .build_not(value.into_int_value(), "inot")?
            .as_basic_value_enum()),
        UnaryOp::Threaded | UnaryOp::Isolated | UnaryOp::Await | UnaryOp::Start(_) => {
            Err(CodegenError::new("missing async frame"))
        }
        UnaryOp::Plus => Ok(value),
    }
}

#[expect(
    clippy::too_many_lines,
    clippy::cast_precision_loss,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_lossless,
    clippy::arithmetic_side_effects,
    clippy::let_underscore_untyped,
    reason = "Float-to-int cast range checking requires complex arithmetic and type conversions"
)]
fn codegen_cast<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    expr: &Expr,
    target: &Type,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let target_type = ast_type_to_core_type_for_cast(target)?;
    let value = codegen_expression(codegen_context, env, expr, None)?;

    if value.is_int_value() {
        let int_value = value.into_int_value();
        if is_integer_core_type(&target_type) {
            let out_type = integer_type_for(codegen_context, &target_type)?;
            let in_bits = int_value.get_type().get_bit_width();
            let out_bits = out_type.get_bit_width();
            let source_core_type = infer_cast_source_core_type(expr, env);
            let source_signed = source_core_type.as_ref().is_none_or(is_signed_core_type);
            let target_signed = is_signed_core_type(&target_type);

            let needs_guard = matches!(in_bits.cmp(&out_bits), core::cmp::Ordering::Greater)
                || (in_bits == out_bits && source_signed != target_signed);

            if needs_guard {
                crate::codegen::expressions_cast::emit_integer_cast_range_guard(
                    codegen_context,
                    env,
                    expr,
                    int_value,
                    in_bits,
                    out_bits,
                    source_signed,
                    target_signed,
                    source_core_type.as_ref(),
                    &target_type,
                )?;
            }

            let casted = match in_bits.cmp(&out_bits) {
                core::cmp::Ordering::Greater => codegen_context
                    .builder
                    .build_int_truncate(int_value, out_type, "trunc")?,
                core::cmp::Ordering::Less => {
                    // Unsigned octets must zero-extend even into a wider signed type.
                    if source_signed && target_signed {
                        codegen_context
                            .builder
                            .build_int_s_extend(int_value, out_type, "sext")?
                    } else {
                        codegen_context
                            .builder
                            .build_int_z_extend(int_value, out_type, "zext")?
                    }
                }
                core::cmp::Ordering::Equal => int_value,
            };
            return Ok(casted.as_basic_value_enum());
        }

        if is_float_core_type(&target_type) {
            let float_type = float_type_for(codegen_context, &target_type)?;
            let source_core_type = infer_cast_source_core_type(expr, env);
            let source_signed = source_core_type.as_ref().is_none_or(is_signed_core_type);
            let casted = if source_signed {
                codegen_context
                    .builder
                    .build_signed_int_to_float(int_value, float_type, "sitofp")?
            } else {
                codegen_context
                    .builder
                    .build_unsigned_int_to_float(int_value, float_type, "uitofp")?
            };
            return Ok(casted.as_basic_value_enum());
        }
    }

    if value.is_float_value() {
        let float_value = value.into_float_value();
        if is_float_core_type(&target_type) {
            let out_type = float_type_for(codegen_context, &target_type)?;
            let in_bits = float_value.get_type().get_bit_width();
            let out_bits = out_type.get_bit_width();
            let casted = match in_bits.cmp(&out_bits) {
                core::cmp::Ordering::Greater => {
                    codegen_context
                        .builder
                        .build_float_trunc(float_value, out_type, "fptrunc")?
                }
                core::cmp::Ordering::Less => {
                    codegen_context
                        .builder
                        .build_float_ext(float_value, out_type, "fpext")?
                }
                core::cmp::Ordering::Equal => float_value,
            };
            return Ok(casted.as_basic_value_enum());
        }

        if is_integer_core_type(&target_type) {
            let int_type = integer_type_for(codegen_context, &target_type)?;
            let float_bits = float_value.get_type().get_bit_width();

            // NaN check: fcmp uno value, value (true if value is NaN)
            let isnan = codegen_context.builder.build_float_compare(
                FloatPredicate::UNO,
                float_value,
                float_value,
                &env.next_name("cast.nan"),
            )?;
            let current_fn = current_function(codegen_context)?;
            let trap_block = codegen_context
                .context
                .append_basic_block(current_fn, &env.next_name("cast.trap"));
            let cont_block = codegen_context
                .context
                .append_basic_block(current_fn, &env.next_name("cast.cont"));
            let _branch_nan = codegen_context
                .builder
                .build_conditional_branch(isnan, trap_block, cont_block)?;

            // Position trap block: call runtime error
            codegen_context.builder.position_at_end(trap_block);
            let msg = codegen_context
                .builder
                .build_global_string_ptr(
                    "float-to-integer cast out of range",
                    &env.next_name("cast.msg"),
                )?
                .as_pointer_value();
            let runtime_fn = crate::codegen::functions_stdlib::declare_stdlib_function(
                codegen_context,
                "opal_runtime_error",
            )
            .ok_or_else(|| {
                CodegenError::new(String::from("opal_runtime_error declaration missing"))
            })?;
            let _ = codegen_context.builder.build_call(
                runtime_fn,
                &[msg.into()],
                &env.next_name("cast.trap.call"),
            )?;
            let _ = codegen_context.builder.build_unreachable()?;

            // Continue block: perform range comparisons
            codegen_context.builder.position_at_end(cont_block);

            // Compute integer min/max as float constants based on target bit width and signedness
            let bits = int_type.get_bit_width();
            let (min_int, max_int) = if is_signed_core_type(&target_type) {
                let min = -(1_i128 << (bits - 1));
                let max = (1_i128 << (bits - 1)) - 1;
                (min as f64, max as f64)
            } else {
                let min = 0_f64;
                let max = ((1_u128 << bits) - 1) as f64;
                (min, max)
            };

            // Create float constants of appropriate width (f32/f64)
            let min_fp_const = if float_bits == 32 {
                codegen_context
                    .context
                    .f32_type()
                    .const_float((min_int as f32) as f64)
                    .as_basic_value_enum()
            } else {
                codegen_context
                    .context
                    .f64_type()
                    .const_float(min_int)
                    .as_basic_value_enum()
            };
            let max_fp_const = if float_bits == 32 {
                codegen_context
                    .context
                    .f32_type()
                    .const_float((max_int as f32) as f64)
                    .as_basic_value_enum()
            } else {
                codegen_context
                    .context
                    .f64_type()
                    .const_float(max_int)
                    .as_basic_value_enum()
            };

            // Compare value >= min && value <= max
            let ge_min = codegen_context.builder.build_float_compare(
                FloatPredicate::OGE,
                float_value,
                min_fp_const.into_float_value(),
                &env.next_name("cast.ge_min"),
            )?;
            let lt_max = codegen_context.builder.build_float_compare(
                FloatPredicate::OLT,
                float_value,
                max_fp_const.into_float_value(),
                &env.next_name("cast.lt_max"),
            )?;
            let in_range = codegen_context.builder.build_and(
                ge_min,
                lt_max,
                &env.next_name("cast.in_range"),
            )?;

            let ok_block = codegen_context
                .context
                .append_basic_block(current_fn, &env.next_name("cast.ok"));
            let trap_block2 = codegen_context
                .context
                .append_basic_block(current_fn, &env.next_name("cast.trap2"));
            let _branch = codegen_context.builder.build_conditional_branch(
                in_range,
                ok_block,
                trap_block2,
            )?;

            // Position trap_block2: call runtime error (same as NaN trap)
            codegen_context.builder.position_at_end(trap_block2);
            let msg2 = codegen_context
                .builder
                .build_global_string_ptr(
                    "float-to-integer cast out of range",
                    &env.next_name("cast.msg2"),
                )?
                .as_pointer_value();
            let _ = codegen_context.builder.build_call(
                runtime_fn,
                &[msg2.into()],
                &env.next_name("cast.trap.call2"),
            )?;
            let _ = codegen_context.builder.build_unreachable()?;

            // Position ok_block: perform the actual conversion
            codegen_context.builder.position_at_end(ok_block);

            let casted = if is_signed_core_type(&target_type) {
                codegen_context.builder.build_float_to_signed_int(
                    float_value,
                    int_type,
                    "fptosi",
                )?
            } else {
                codegen_context.builder.build_float_to_unsigned_int(
                    float_value,
                    int_type,
                    "fptoui",
                )?
            };
            return Ok(casted.as_basic_value_enum());
        }
    }

    Err(CodegenError::new(format!(
        "unsupported cast to type {target_type}"
    )))
}

fn normalize_boolean_operand<'context>(
    codegen_context: &CodegenContext<'context>,
    value: inkwell::values::IntValue<'context>,
) -> Result<inkwell::values::IntValue<'context>, CodegenError> {
    if value.get_type().get_bit_width() == 1 {
        return Ok(value);
    }

    codegen_context
        .builder
        .build_int_compare(
            inkwell::IntPredicate::NE,
            value,
            value.get_type().const_zero(),
            "bool.norm",
        )
        .map_err(CodegenError::from)
}

#[path = "logical.rs"]
mod logical;
use logical::short_circuit;

fn codegen_bool<'context>(
    codegen_context: &CodegenContext<'context>,
    lhs: BasicValueEnum<'context>,
    rhs: BasicValueEnum<'context>,
    operator: &BinaryOp,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let l = normalize_boolean_operand(codegen_context, lhs.into_int_value())?;
    let r = normalize_boolean_operand(codegen_context, rhs.into_int_value())?;
    let value = match *operator {
        BinaryOp::Xor => codegen_context.builder.build_xor(l, r, "lxor")?,
        _ => return Err(CodegenError::new(String::from("unsupported logical op"))),
    };
    Ok(value.as_basic_value_enum())
}

fn codegen_bitwise<'context>(
    codegen_context: &CodegenContext<'context>,
    lhs: BasicValueEnum<'context>,
    rhs: BasicValueEnum<'context>,
    operator: &BinaryOp,
) -> Result<BasicValueEnum<'context>, CodegenError> {
    let l = lhs.into_int_value();
    let r = rhs.into_int_value();
    let value = match *operator {
        BinaryOp::BitAnd => codegen_context.builder.build_and(l, r, "band")?,
        BinaryOp::BitOr => codegen_context.builder.build_or(l, r, "bor")?,
        BinaryOp::BitXor => codegen_context.builder.build_xor(l, r, "bxor")?,
        _ => return Err(CodegenError::new(String::from("unsupported bitwise op"))),
    };
    Ok(value.as_basic_value_enum())
}

#[path = "expressions_shift.rs"]
mod expressions_shift;

pub fn emit_div_by_zero_check<'context>(
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    divisor: IntValue<'context>,
) -> Result<(), CodegenError> {
    let zero = divisor.get_type().const_zero();
    let is_zero = codegen_context.builder.build_int_compare(
        IntPredicate::EQ,
        divisor,
        zero,
        &env.next_name("div.zero"),
    )?;
    let current_fn = current_function(codegen_context)?;
    let trap_block = codegen_context
        .context
        .append_basic_block(current_fn, &env.next_name("div.trap"));
    let cont_block = codegen_context
        .context
        .append_basic_block(current_fn, &env.next_name("div.cont"));
    let _branch = codegen_context
        .builder
        .build_conditional_branch(is_zero, trap_block, cont_block)?;

    codegen_context.builder.position_at_end(trap_block);
    emit_trap_call(codegen_context)?;
    let _unreachable = codegen_context.builder.build_unreachable()?;

    codegen_context.builder.position_at_end(cont_block);
    Ok(())
}

pub fn emit_trap_call<'context>(
    codegen_context: &CodegenContext<'context>,
) -> Result<(), CodegenError> {
    let trap_fn = codegen_context
        .module
        .get_function("llvm.trap")
        .map_or_else(
            || {
                let fn_type = codegen_context.context.void_type().fn_type(&[], false);
                codegen_context
                    .module
                    .add_function("llvm.trap", fn_type, None)
            },
            |existing| existing,
        );
    let args: [BasicMetadataValueEnum<'context>; 0] = [];
    let _call = codegen_context
        .builder
        .build_call(trap_fn, &args, "trap.call")?;
    Ok(())
}

pub fn current_function<'context>(
    codegen_context: &CodegenContext<'context>,
) -> Result<FunctionValue<'context>, CodegenError> {
    let Some(block) = codegen_context.builder.get_insert_block() else {
        return Err(CodegenError::new(String::from(
            "builder is not positioned in a block",
        )));
    };
    let Some(function) = block.get_parent() else {
        return Err(CodegenError::new(String::from(
            "insert block does not have a parent function",
        )));
    };
    Ok(function)
}

#[cfg(test)]
#[path = "expressions_loop_stack_tests.rs"]
mod loop_stack_tests;

#[path = "expressions_loop.rs"]
mod expressions_loop;

#[path = "expressions_cast_helpers.rs"]
mod expressions_cast_helpers;
