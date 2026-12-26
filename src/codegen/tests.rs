#![allow(
    clippy::too_many_lines,
    reason = "codegen regression tests keep full IR assertions inline for blocker coverage"
)]
use crate::codegen::adts::{
    codegen_field_access_expression, codegen_match_expression, instantiate_generic_adt_name,
};
use crate::codegen::context::CodegenContext;
use crate::codegen::control_flow::{
    codegen_if_expression, codegen_if_statement, codegen_loop_statement, codegen_return_statement,
};
use crate::codegen::expressions::{CodegenEnv, VariableBinding, codegen_expression};
use crate::codegen::functions::{
    codegen_call_expression, codegen_function_declaration, codegen_guard_expression,
    codegen_import_declaration, codegen_propagate_expression, emit_default_return,
};
use crate::codegen::functions_stdlib::declare_stdlib_function;
use crate::codegen::monomorphization::monomorphized_function_name;
use crate::codegen::statements::codegen_statement;
use crate::codegen::types::core_type_to_llvm;
use crate::compiler::compile_to_module;
use crate::type_system::types::{CoreType, GenericTypeParameter, TypeVar};
use crate::{
    ast::{
        BinaryOp, BorrowKind, Decl, Expr, HotReloadMetadata, ImportItem, ImportStatement,
        LabeledValue, LambdaBody, LetBinding, LiteralValue, NodeId, Parameter, Stmt, StringPart,
        Type, UnaryOp, Visibility,
    },
    token::{Position, Span},
};
extern crate alloc;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use inkwell::AddressSpace;
use inkwell::context::Context;
use inkwell::types::AnyType;
use inkwell::values::AnyValue;
use std::path::Path;

#[test]
fn perceus_ir_moves_last_reads_and_drops_before_unrelated_work() {
    let context = Context::create();
    let source = "
let measure = f(ref a: int64[]): int64 =>
    return a.length

let indexed = f(ref args: int64[]): int64 errors IndexOutOfBoundsError =>
    return propagate args.at(0)

##
  Description: Inspect ownership operations before LLVM optimization.
##
entry main = f(): void =>
    let first: int64[] = [1, 2]
    let last = first
    print(measure(ref last))
    print(123)
    print(456)
    return void
";
    let module = compile_to_module(&context, Path::new("ownership.op"), source)
        .expect("lower ownership fixture");
    for name in ["measure", "indexed"] {
        let borrowed = module
            .get_function(name)
            .expect("borrowed function")
            .print_to_string()
            .to_string();
        assert!(
            !borrowed.contains("@opal_rc_") && !borrowed.contains("@opal_array_alloc"),
            "{borrowed}"
        );
    }
    let ir = module
        .get_function("__opalescent_entry_main")
        .expect("entry")
        .print_to_string()
        .to_string();
    assert!(
        !ir.contains("call void @opal_rc_inc"),
        "dead slot must move: {ir}"
    );
    let (before_last_print, _) = ir.split_once("i64 123").expect("unrelated work");
    let (_, after_use) = before_last_print
        .split_once("call i64 @measure")
        .expect("borrowed call");
    assert!(
        after_use.contains("call void @opal_rc_dec"),
        "expected a last-use release: {ir}"
    );
}

#[test]
fn perceus_ir_passes_dead_array_storage_to_allocator() {
    let context = Context::create();
    let source = "
##
  Description: Exercise storage donation before optimization.
##
entry main = f(): void =>
    let first: int64[] = [1, 2]
    print(first.length)
    let second: int64[] = [3, 4]
    print(second.length)
    return void
";
    let module =
        compile_to_module(&context, Path::new("reuse.op"), source).expect("lower reuse fixture");
    let ir = module
        .get_function("__opalescent_entry_main")
        .expect("entry")
        .print_to_string()
        .to_string();
    assert!(ir.lines().any(|line| line.contains("@opal_array_alloc_reusing(") && line.contains("reuse.donor")), "{ir}");
}

const TEST_LINE: usize = 1;
const TEST_COLUMN: usize = 1;

fn test_span() -> Span {
    Span::single(Position::new(TEST_LINE, TEST_COLUMN, 0))
}

fn test_node_id(id: usize) -> NodeId {
    NodeId(id)
}

fn int_lit(id: usize, value: i64) -> Expr {
    Expr::Literal {
        value: LiteralValue::Integer(value),
        span: test_span(),
        id: test_node_id(id),
    }
}

fn float_lit(id: usize, value: f64) -> Expr {
    Expr::Literal {
        value: LiteralValue::Float(value),
        span: test_span(),
        id: test_node_id(id),
    }
}

fn bool_lit(id: usize, value: bool) -> Expr {
    Expr::Literal {
        value: LiteralValue::Boolean(value),
        span: test_span(),
        id: test_node_id(id),
    }
}

fn string_lit(id: usize, value: &str) -> Expr {
    Expr::Literal {
        value: LiteralValue::String(value.to_owned()),
        span: test_span(),
        id: test_node_id(id),
    }
}

fn void_lit(id: usize) -> Expr {
    Expr::Literal {
        value: LiteralValue::Void,
        span: test_span(),
        id: test_node_id(id),
    }
}

fn ident(id: usize, name: &str) -> Expr {
    Expr::Identifier {
        name: name.to_owned(),
        span: test_span(),
        id: test_node_id(id),
    }
}

fn binary(id: usize, left: Expr, op: BinaryOp, right: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(left),
        operator: op,
        right: Box::new(right),
        span: test_span(),
        id: test_node_id(id),
    }
}

fn unary(id: usize, op: UnaryOp, operand: Expr) -> Expr {
    Expr::Unary {
        operator: op,
        operand: Box::new(operand),
        span: test_span(),
        id: test_node_id(id),
    }
}

fn cast(id: usize, expr: Expr, target_name: &str) -> Expr {
    Expr::Cast {
        expr: Box::new(expr),
        target_type: Type::Basic {
            name: target_name.to_owned(),
            span: test_span(),
        },
        span: test_span(),
        id: test_node_id(id),
    }
}

fn call_expr(id: usize, callee: Expr, args: Vec<Expr>) -> Expr {
    Expr::Call {
        callee: Box::new(callee),
        generic_args: None,
        args,
        span: test_span(),
        id: test_node_id(id),
    }
}

fn return_stmt(id: usize, values: Vec<LabeledValue>) -> Stmt {
    Stmt::Return {
        values,
        span: test_span(),
        id: test_node_id(id),
    }
}

fn labeled_value(id: usize, label: &str, value: Expr) -> LabeledValue {
    LabeledValue {
        label: label.to_owned(),
        value,
        span: test_span(),
        id: test_node_id(id),
    }
}

fn simple_void_function_decl(id: usize, name: &str, body: Stmt, is_entry: bool) -> Decl {
    Decl::Function {
        name: name.to_owned(),
        generic_params: None,
        generic_constraints: None,
        parameters: Vec::new(),
        return_types: Some(vec![Type::Basic {
            name: String::from("void"),
            span: test_span(),
        }]),
        error_types: Vec::new(),
        body,
        visibility: Visibility::Public,
        is_entry,
        modifiers: vec![],
        doc_comment: None,
        span: test_span(),
        id: test_node_id(id),
        metadata: HotReloadMetadata::default(),
    }
}

fn simple_i64_function_decl(id: usize, name: &str, param: &str, body: Stmt) -> Decl {
    Decl::Function {
        name: name.to_owned(),
        generic_params: None,
        generic_constraints: None,
        parameters: vec![Parameter {
            name: param.to_owned(),
            param_type: Type::Basic {
                name: String::from("int64"),
                span: test_span(),
            },
            borrow_kind: BorrowKind::Owned,
            span: test_span(),
        }],
        return_types: Some(vec![Type::Basic {
            name: String::from("int64"),
            span: test_span(),
        }]),
        error_types: Vec::new(),
        body,
        visibility: Visibility::Public,
        is_entry: false,
        modifiers: vec![],
        doc_comment: None,
        span: test_span(),
        id: test_node_id(id),
        metadata: HotReloadMetadata::default(),
    }
}

fn create_codegen_function<'context>(
    codegen_context: &CodegenContext<'context>,
    function_name: &str,
) -> inkwell::values::FunctionValue<'context> {
    let function_type = codegen_context.context.void_type().fn_type(&[], false);
    let function = codegen_context
        .module
        .add_function(function_name, function_type, None);
    let entry_block = codegen_context
        .context
        .append_basic_block(function, "entry");
    codegen_context.builder.position_at_end(entry_block);
    function
}

fn proposal_import_decl(source: &str, symbol_name: &str) -> Decl {
    Decl::Import {
        statement: ImportStatement {
            names: vec![symbol_name.to_owned()],
            module: source.to_owned(),
        },
        items: vec![ImportItem::Named {
            name: symbol_name.to_owned(),
            alias: None,
            span: test_span(),
        }],
        source: source.to_owned(),
        span: test_span(),
        id: test_node_id(12_000),
        metadata: HotReloadMetadata::for_import(),
    }
}

fn assert_terminal_proposal_import_codegen_gate(source: &str, symbol_name: &str) {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "terminal_proposal_codegen_gate");
    let mut env = CodegenEnv::new(true);
    let declaration = proposal_import_decl(source, symbol_name);

    let result = codegen_import_declaration(&codegen_context, &mut env, &declaration);
    assert!(
        result.is_err(),
        "gated proposal import {symbol_name} from {source} should fail before runtime declaration"
    );
    let err_msg = result.expect_err("checked above").to_string();
    assert!(
        err_msg.contains("runtime lowering")
            && err_msg.contains("prerequisites are satisfied")
            && !err_msg.contains("terminal proposal gate not complete"),
        "gated proposal import should use the runtime-readiness diagnostic, got: {err_msg}"
    );
    assert!(
        err_msg.contains(symbol_name) && err_msg.contains(source),
        "gated proposal diagnostic should name the symbol and module, got: {err_msg}"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        !ir.contains(&format!("@{symbol_name}")),
        "gated proposal import must not emit an unresolved LLVM external: {ir}"
    );
}

#[test]
fn emit_default_return_for_error_bearing_unit_function_returns_success_aggregate() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "implicit_error_unit_return");
    let function_type =
        crate::codegen::error_abi::build_error_return_type(&context, None).fn_type(&[], false);
    let function =
        codegen_context
            .module
            .add_function("implicit_error_unit_return_fn", function_type, None);
    let entry_block = codegen_context
        .context
        .append_basic_block(function, "entry");
    codegen_context.builder.position_at_end(entry_block);
    let mut env = CodegenEnv::new(true);

    emit_default_return(&codegen_context, &mut env, &[CoreType::Unit])
        .expect("implicit default return for unit errors function should lower");

    let verification = codegen_context.module.verify();
    assert!(
        verification.is_ok(),
        "module with implicit error-bearing unit default return should verify: {verification:?}"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        !ir.contains("ret { i8*, i8* } undef") && !ir.contains("ret { ptr, ptr } undef"),
        "implicit error-bearing unit return should not lower to undef aggregate: {ir}"
    );
    assert!(
        ir.contains("ret { i8*, i8* } zeroinitializer")
            || ir.contains("ret { ptr, ptr } zeroinitializer"),
        "implicit error-bearing unit return should lower to a zero-initialized success aggregate: {ir}"
    );
}

#[test]
fn test_core_type_mapping_covers_all_variants() {
    let context = Context::create();

    let type_variable = TypeVar {
        id: 1,
        name: "T".to_owned(),
    };
    let generic_param = GenericTypeParameter {
        name: "T".to_owned(),
        type_var: type_variable.clone(),
        constraints: Vec::new(),
    };

    let cases = [
        (CoreType::Int8, "i8"),
        (CoreType::Int16, "i16"),
        (CoreType::Int32, "i32"),
        (CoreType::Int64, "i64"),
        (CoreType::UInt8, "i8"),
        (CoreType::UInt16, "i16"),
        (CoreType::UInt32, "i32"),
        (CoreType::UInt64, "i64"),
        (CoreType::Float32, "float"),
        (CoreType::Float64, "double"),
        (CoreType::Boolean, "i1"),
        (CoreType::String, "i8*"),
        (CoreType::Array(Box::new(CoreType::Int32)), "i8*"),
        (CoreType::Unit, "{}"),
        (CoreType::Variable(type_variable), "i8*"),
        (
            CoreType::Function {
                generic_params: vec![generic_param],
                parameters: vec![CoreType::Int32],
                return_types: vec![CoreType::Int32],
                error_types: Vec::new(),
            },
            "i8*",
        ),
        (
            CoreType::Generic {
                name: "List".to_owned(),
                type_args: vec![CoreType::Int32],
            },
            "i8*",
        ),
    ];

    for (core_type, expected_llvm_text) in cases {
        let llvm_type = core_type_to_llvm(&context, &core_type);
        let llvm_type_text = llvm_type.as_any_type_enum().print_to_string().to_string();
        assert_eq!(
            llvm_type_text, expected_llvm_text,
            "unexpected LLVM type mapping for {core_type}"
        );
    }
}

#[test]
fn test_codegen_context_new_creates_module_and_builder() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "task21_module");

    assert_eq!(
        codegen_context.module.get_name().to_str(),
        Ok("task21_module"),
        "module name should match constructor input"
    );
    assert!(
        codegen_context.target_machine.is_some(),
        "target machine should be created for the default target triple"
    );
}

#[test]
fn test_codegen_context_sets_target_triple() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "triple_module");
    let configured_triple = codegen_context.target_triple();
    let host_triple = crate::build_system::targets::TargetTriple {
        arch: if cfg!(target_arch = "aarch64") {
            crate::build_system::targets::Architecture::Aarch64
        } else {
            crate::build_system::targets::Architecture::X86_64
        },
        platform: if cfg!(target_os = "windows") {
            crate::build_system::targets::Platform::Windows
        } else if cfg!(target_os = "macos") {
            crate::build_system::targets::Platform::MacOs
        } else {
            crate::build_system::targets::Platform::Linux
        },
        env: if cfg!(target_env = "msvc") {
            Some(crate::build_system::targets::TripleEnv::Msvc)
        } else if cfg!(target_env = "musl") {
            Some(crate::build_system::targets::TripleEnv::Musl)
        } else {
            Some(crate::build_system::targets::TripleEnv::Gnu)
        },
    };
    let expected_triple_str = host_triple.to_llvm_string();
    let expected_triple = inkwell::targets::TargetTriple::create(&expected_triple_str);

    assert_eq!(
        configured_triple, expected_triple,
        "module target triple must match host target triple"
    );
}

#[test]
fn test_codegen_integer_and_float_literals_with_type_hints() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "expr_literals");
    let _function = create_codegen_function(&codegen_context, "expr_literals_fn");
    let mut env = CodegenEnv::new(true);

    let int_expr = int_lit(1, 42);
    let int_result = codegen_expression(
        &codegen_context,
        &mut env,
        &int_expr,
        Some(&CoreType::UInt8),
    );
    assert!(
        int_result.is_ok(),
        "integer literal codegen should succeed for uint8 hint"
    );

    let float_expr = float_lit(2, 3.5);
    let float_result = codegen_expression(
        &codegen_context,
        &mut env,
        &float_expr,
        Some(&CoreType::Float32),
    );
    assert!(
        float_result.is_ok(),
        "float literal codegen should succeed for float32 hint"
    );

    let int_bits = int_result
        .ok()
        .map(|value| value.into_int_value().print_to_string().to_string())
        .unwrap_or_default();
    assert!(
        int_bits.contains("i8 42"),
        "integer literal should lower to i8 constant when hinted: {int_bits}"
    );

    let float_bits = float_result
        .ok()
        .map(|value| value.into_float_value().print_to_string().to_string())
        .unwrap_or_default();
    assert!(
        float_bits.contains("float 0x") || float_bits.contains("float 3.500000e+00"),
        "float literal should lower to float constant when hinted: {float_bits}"
    );
}

#[test]
fn test_codegen_boolean_string_and_unit_literals() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "misc_literals");
    let _function = create_codegen_function(&codegen_context, "misc_literals_fn");
    let mut env = CodegenEnv::new(true);

    let bool_result = codegen_expression(
        &codegen_context,
        &mut env,
        &bool_lit(3, true),
        Some(&CoreType::Boolean),
    );
    assert!(
        bool_result.is_ok(),
        "boolean literal codegen should succeed"
    );

    let string_result = codegen_expression(
        &codegen_context,
        &mut env,
        &string_lit(4, "hello"),
        Some(&CoreType::String),
    );
    assert!(
        string_result.is_ok(),
        "string literal codegen should succeed"
    );

    let unit_result = codegen_expression(
        &codegen_context,
        &mut env,
        &void_lit(5),
        Some(&CoreType::Unit),
    );
    assert!(unit_result.is_ok(), "unit literal codegen should succeed");

    let ir = codegen_context.module.print_to_string().to_string();
    let bool_bits = bool_result
        .ok()
        .map(|value| value.into_int_value().print_to_string().to_string())
        .unwrap_or_default();
    assert!(
        bool_bits.contains("i1 true") || bool_bits.contains("i1 1"),
        "boolean should lower to i1 true constant: {bool_bits}"
    );
    assert!(
        ir.contains("@str.") || ir.contains("c\"hello\\00\""),
        "string literal should materialize as global constant: {ir}"
    );
}

#[test]
fn codegen_string_interpolation_pure_literal() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "interp_pure_literal");
    let _function = create_codegen_function(&codegen_context, "interp_pure_literal_fn");
    let mut env = CodegenEnv::new(true);

    let interpolation_expr = Expr::StringInterpolation {
        parts: vec![StringPart::Literal(String::from("Hello world"))],
        span: test_span(),
        id: test_node_id(800),
    };

    let interpolation_result = codegen_expression(
        &codegen_context,
        &mut env,
        &interpolation_expr,
        Some(&CoreType::String),
    );
    assert!(
        interpolation_result.is_ok(),
        "pure literal interpolation should lower successfully"
    );

    let Ok(lowered_value) = interpolation_result else {
        return;
    };
    assert!(
        lowered_value.is_pointer_value(),
        "pure literal interpolation should lower to i8*"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("Hello world") || ir.contains("c\"Hello world\\00\""),
        "pure literal interpolation should materialize global constant text: {ir}"
    );
}

#[test]
fn codegen_string_interpolation_with_variable() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "interp_with_variable");
    let _function = create_codegen_function(&codegen_context, "interp_with_variable_fn");
    let mut env = CodegenEnv::new(true);

    let name_binding = Stmt::Let {
        binding: LetBinding {
            name: String::from("name"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("string"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(801),
        },
        initializer: Some(string_lit(802, "world")),
        span: test_span(),
        id: test_node_id(803),
    };
    let binding_result = codegen_statement(&codegen_context, &mut env, &name_binding);
    assert!(
        binding_result.is_ok(),
        "string variable binding should lower before interpolation"
    );

    let interpolation_expr = Expr::StringInterpolation {
        parts: vec![
            StringPart::Literal(String::from("Hello ")),
            StringPart::Expression(ident(804, "name")),
        ],
        span: test_span(),
        id: test_node_id(805),
    };

    let interpolation_result = codegen_expression(
        &codegen_context,
        &mut env,
        &interpolation_expr,
        Some(&CoreType::String),
    );
    assert!(
        interpolation_result.is_ok(),
        "interpolation with variable should lower successfully"
    );

    let Ok(lowered_value) = interpolation_result else {
        return;
    };
    assert!(
        lowered_value.is_pointer_value(),
        "interpolation result should lower to i8* for puts"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("snprintf"),
        "interpolation with variable should emit snprintf call in LLVM IR: {ir}"
    );
}

#[test]
fn codegen_string_interpolation_frees_to_string_temporary_arguments() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "interp_with_to_string_temp");
    let _function = create_codegen_function(&codegen_context, "interp_with_to_string_temp_fn");
    let mut env = CodegenEnv::new(true);

    let interpolation_expr = Expr::StringInterpolation {
        parts: vec![
            StringPart::Literal(String::from("value: ")),
            StringPart::Expression(call_expr(
                8_060,
                ident(8_061, "int64_to_string"),
                vec![int_lit(8_062, 42)],
            )),
        ],
        span: test_span(),
        id: test_node_id(8_063),
    };

    let interpolation_result = codegen_expression(
        &codegen_context,
        &mut env,
        &interpolation_expr,
        Some(&CoreType::String),
    );
    assert!(
        interpolation_result.is_ok(),
        "interpolation with int64_to_string temporary should lower successfully"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("@int64_to_string"),
        "interpolation should call int64_to_string for temporary string expression: {ir}"
    );
    assert!(
        ir.contains("@opal_string_adopt"),
        "interpolation should adopt temporary string returned by *_to_string: {ir}"
    );
    assert!(
        ir.contains("call void @opal_string_release(i8*"),
        "interpolation should release temporary string returned by *_to_string after snprintf: {ir}"
    );
}

#[test]
fn codegen_nested_string_interpolation_frees_inner_temporary_buffer() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "interp_nested_temp");
    let _function = create_codegen_function(&codegen_context, "interp_nested_temp_fn");
    let mut env = CodegenEnv::new(true);

    let nested_expr = Expr::StringInterpolation {
        parts: vec![
            StringPart::Literal(String::from("inner ")),
            StringPart::Expression(int_lit(8_070, 7)),
        ],
        span: test_span(),
        id: test_node_id(8_071),
    };
    let interpolation_expr = Expr::StringInterpolation {
        parts: vec![
            StringPart::Literal(String::from("outer ")),
            StringPart::Expression(nested_expr),
        ],
        span: test_span(),
        id: test_node_id(8_072),
    };

    let interpolation_result = codegen_expression(
        &codegen_context,
        &mut env,
        &interpolation_expr,
        Some(&CoreType::String),
    );
    assert!(
        interpolation_result.is_ok(),
        "nested interpolation should lower successfully"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.matches("call i8* @opal_string_alloc(i64").count() >= 2,
        "nested interpolation should allocate separate outer and inner buffers: {ir}"
    );
    assert!(
        ir.contains("call void @opal_string_release(i8*"),
        "outer interpolation should release inner temporary interpolation buffer: {ir}"
    );
}

#[test]
fn test_codegen_arithmetic_overflow_and_division_traps() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "trap_ops");
    let _function = create_codegen_function(&codegen_context, "trap_ops_fn");
    let mut env = CodegenEnv::new(true);

    let overflow_expr = binary(10, int_lit(11, i64::MAX), BinaryOp::Add, int_lit(12, 1));
    let overflow_result = codegen_expression(
        &codegen_context,
        &mut env,
        &overflow_expr,
        Some(&CoreType::Int64),
    );
    assert!(
        overflow_result.is_ok(),
        "overflow-checking add codegen should succeed"
    );

    let division_expr = binary(13, int_lit(14, 42), BinaryOp::Divide, int_lit(15, 0));
    let division_result = codegen_expression(
        &codegen_context,
        &mut env,
        &division_expr,
        Some(&CoreType::Int64),
    );
    assert!(
        division_result.is_ok(),
        "division expression with runtime zero-check should codegen"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("llvm.sadd.with.overflow.i64"),
        "debug overflow path should call LLVM overflow intrinsic: {ir}"
    );
    assert!(
        ir.contains("llvm.trap"),
        "division by zero checks should emit llvm.trap path: {ir}"
    );
}

#[test]
fn test_codegen_is_operator_on_int64_emits_icmp_eq() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "is_cmp_int64");
    let _function = create_codegen_function(&codegen_context, "is_cmp_int64_fn");
    let mut env = CodegenEnv::new(true);

    let x_binding = Stmt::Let {
        binding: LetBinding {
            name: String::from("x"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("int64"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(8001),
        },
        initializer: Some(int_lit(8002, 5)),
        span: test_span(),
        id: test_node_id(8003),
    };
    let binding_result = codegen_statement(&codegen_context, &mut env, &x_binding);
    assert!(
        binding_result.is_ok(),
        "int64 let binding should lower before is comparison"
    );

    let is_expr = binary(8004, ident(8005, "x"), BinaryOp::Is, int_lit(8006, 5));
    let result = codegen_expression(&codegen_context, &mut env, &is_expr, Some(&CoreType::Int64));
    assert!(
        result.is_ok(),
        "int64 is comparison should lower successfully"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("icmp eq i64"),
        "is operator on int64 should lower to icmp eq i64 in LLVM IR: {ir}"
    );
}

#[test]
fn test_fibonacci_if_n_is_zero_compiles_to_valid_llvm_ir() {
    let source = "
##
    Description: Public recursive fibonacci helper for test module
##
public fib_recursive = f(n: int64): int64 =>
    if n is 0 { return 0 }
    if n is 1 { return 1 }
    return fib_recursive(n - 1) + fib_recursive(n - 2)

##
    Description: Entry function for fibonacci recursion codegen test
##
entry main = f(): void =>
    let n: int64 = 10
    let _result: int64 = fib_recursive(n)
    return void
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "fib recursion source using 'if n is 0' should compile to LLVM module"
    );

    let Ok(module) = module_result else {
        return;
    };

    let verification = module.verify();
    assert!(
        verification.is_ok(),
        "generated LLVM module should verify for fib recursion with 'is' guard: {verification:?}"
    );

    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("icmp eq i64"),
        "fib recursion source should emit integer equality compare for 'n is 0': {ir}"
    );
}

#[test]
fn test_codegen_unary_logical_not_emits_i1_compare() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "logical_not");
    let _function = create_codegen_function(&codegen_context, "logical_not_fn");
    let mut env = CodegenEnv::new(true);

    let raw_bool_slot = codegen_context
        .builder
        .build_alloca(context.i8_type(), "raw_bool")
        .expect("i8 guard-style boolean slot should allocate");
    codegen_context
        .builder
        .build_store(raw_bool_slot, context.i8_type().const_int(1, false))
        .expect("i8 guard-style boolean slot should initialize");
    env.variables.insert(
        String::from("raw_bool"),
        VariableBinding {
            alloca: raw_bool_slot,
            core_type: CoreType::Boolean,
            length: None,
            capacity: None,
            is_mutable: false,
        },
    );

    let unary_result = codegen_expression(
        &codegen_context,
        &mut env,
        &unary(21, UnaryOp::Not, ident(22, "raw_bool")),
        Some(&CoreType::Boolean),
    );
    assert!(unary_result.is_ok(), "unary boolean not should codegen");

    let value = unary_result.expect("checked above");
    assert_eq!(
        value.into_int_value().get_type().get_bit_width(),
        1,
        "logical not should return an i1 boolean, not an integer-width bitwise complement"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("icmp eq i8"),
        "logical not should lower to a zero equality comparison for non-i1 boolean carriers, got IR: {ir}"
    );
    assert!(
        !ir.contains("xor i8"),
        "logical not should not lower through LLVM bitwise not/xor, got IR: {ir}"
    );
}

#[test]
fn test_codegen_unary_and_cast_operations() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "unary_cast");
    let _function = create_codegen_function(&codegen_context, "unary_cast_fn");
    let mut env = CodegenEnv::new(true);

    let unary_result = codegen_expression(
        &codegen_context,
        &mut env,
        &unary(21, UnaryOp::Not, bool_lit(22, false)),
        Some(&CoreType::Boolean),
    );
    assert!(unary_result.is_ok(), "unary boolean not should codegen");

    let cast_expr = cast(23, ident(24, "x"), "float64");
    let source_stmt = Stmt::Let {
        binding: LetBinding {
            name: String::from("x"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("int64"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(25),
        },
        initializer: Some(int_lit(26, 7)),
        span: test_span(),
        id: test_node_id(27),
    };
    let source_result = codegen_statement(&codegen_context, &mut env, &source_stmt);
    assert!(source_result.is_ok(), "source integer let should codegen");

    let cast_stmt = Stmt::Let {
        binding: LetBinding {
            name: String::from("casted"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("float64"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(28),
        },
        initializer: Some(cast_expr),
        span: test_span(),
        id: test_node_id(29),
    };
    let cast_result = codegen_statement(&codegen_context, &mut env, &cast_stmt);
    assert!(cast_result.is_ok(), "int-to-float cast should codegen");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("sitofp") || ir.contains("uitofp"),
        "cast should emit numeric conversion instruction: {ir}"
    );
}

#[test]
fn test_codegen_unsigned_int_to_float_cast_uses_uitofp() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "uint_to_float_cast");
    let _function = create_codegen_function(&codegen_context, "uint_to_float_cast_fn");
    let mut env = CodegenEnv::new(true);

    let source_stmt = Stmt::Let {
        binding: LetBinding {
            name: String::from("u"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("uint64"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(7_300),
        },
        initializer: Some(int_lit(7_301, 7)),
        span: test_span(),
        id: test_node_id(7_302),
    };
    let source_result = codegen_statement(&codegen_context, &mut env, &source_stmt);
    assert!(source_result.is_ok(), "unsigned integer let should codegen");

    let cast_stmt = Stmt::Let {
        binding: LetBinding {
            name: String::from("casted"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("float64"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(7_303),
        },
        initializer: Some(cast(7_304, ident(7_305, "u"), "float64")),
        span: test_span(),
        id: test_node_id(7_306),
    };
    let cast_result = codegen_statement(&codegen_context, &mut env, &cast_stmt);
    assert!(cast_result.is_ok(), "uint64-to-float64 cast should codegen");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("uitofp"),
        "unsigned int-to-float cast should emit uitofp: {ir}"
    );
}

#[test]
fn test_codegen_narrowing_signed_int_cast_emits_runtime_range_trap() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "narrowing_i64_to_i8_cast");
    let _function = create_codegen_function(&codegen_context, "narrowing_i64_to_i8_cast_fn");
    let mut env = CodegenEnv::new(true);

    let source_stmt = Stmt::Let {
        binding: LetBinding {
            name: String::from("x"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("int64"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(7_320),
        },
        initializer: Some(int_lit(7_321, 300)),
        span: test_span(),
        id: test_node_id(7_322),
    };
    let source_result = codegen_statement(&codegen_context, &mut env, &source_stmt);
    assert!(source_result.is_ok(), "source int64 let should codegen");

    let cast_stmt = Stmt::Let {
        binding: LetBinding {
            name: String::from("narrowed"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("int8"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(7_323),
        },
        initializer: Some(cast(7_324, ident(7_325, "x"), "int8")),
        span: test_span(),
        id: test_node_id(7_326),
    };
    let cast_result = codegen_statement(&codegen_context, &mut env, &cast_stmt);
    assert!(cast_result.is_ok(), "int64-to-int8 cast should codegen");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("call void @opal_runtime_error"),
        "narrowing int cast should emit runtime trap call: {ir}"
    );
    assert!(
        ir.contains("cast out of range: int64 to int8"),
        "narrowing int cast trap should contain source/target message: {ir}"
    );
}

#[test]
fn test_codegen_widening_signed_int_cast_emits_no_range_trap() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "widening_i8_to_i64_cast");
    let _function = create_codegen_function(&codegen_context, "widening_i8_to_i64_cast_fn");
    let mut env = CodegenEnv::new(true);

    let source_stmt = Stmt::Let {
        binding: LetBinding {
            name: String::from("small"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("int8"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(7_330),
        },
        initializer: Some(int_lit(7_331, 7)),
        span: test_span(),
        id: test_node_id(7_332),
    };
    let source_result = codegen_statement(&codegen_context, &mut env, &source_stmt);
    assert!(source_result.is_ok(), "source int8 let should codegen");

    let cast_stmt = Stmt::Let {
        binding: LetBinding {
            name: String::from("widened"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("int64"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(7_333),
        },
        initializer: Some(cast(7_334, ident(7_335, "small"), "int64")),
        span: test_span(),
        id: test_node_id(7_336),
    };
    let cast_result = codegen_statement(&codegen_context, &mut env, &cast_stmt);
    assert!(cast_result.is_ok(), "int8-to-int64 cast should codegen");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        !ir.contains("cast out of range:"),
        "widening int cast should not emit cast range trap message: {ir}"
    );
}

#[test]
fn test_codegen_same_width_signed_to_unsigned_cast_emits_runtime_range_trap() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "reinterpret_i64_to_u64_cast");
    let _function = create_codegen_function(&codegen_context, "reinterpret_i64_to_u64_cast_fn");
    let mut env = CodegenEnv::new(true);

    let source_stmt = Stmt::Let {
        binding: LetBinding {
            name: String::from("x"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("int64"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(7_340),
        },
        initializer: Some(int_lit(7_341, -1)),
        span: test_span(),
        id: test_node_id(7_342),
    };
    let source_result = codegen_statement(&codegen_context, &mut env, &source_stmt);
    assert!(source_result.is_ok(), "source int64 let should codegen");

    let cast_stmt = Stmt::Let {
        binding: LetBinding {
            name: String::from("as_unsigned"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("uint64"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(7_343),
        },
        initializer: Some(cast(7_344, ident(7_345, "x"), "uint64")),
        span: test_span(),
        id: test_node_id(7_346),
    };
    let cast_result = codegen_statement(&codegen_context, &mut env, &cast_stmt);
    assert!(cast_result.is_ok(), "int64-to-uint64 cast should codegen");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("call void @opal_runtime_error"),
        "same-width signed-to-unsigned cast should emit runtime trap call: {ir}"
    );
    assert!(
        ir.contains("cast out of range: int64 to uint64"),
        "same-width signed-to-unsigned cast trap should contain source/target message: {ir}"
    );
}

#[test]
fn test_codegen_same_width_unsigned_to_signed_cast_emits_runtime_range_trap() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "reinterpret_u64_to_i64_cast");
    let _function = create_codegen_function(&codegen_context, "reinterpret_u64_to_i64_cast_fn");
    let mut env = CodegenEnv::new(true);

    let source_stmt = Stmt::Let {
        binding: LetBinding {
            name: String::from("x"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("uint64"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(7_350),
        },
        initializer: Some(int_lit(7_351, 1)),
        span: test_span(),
        id: test_node_id(7_352),
    };
    let source_result = codegen_statement(&codegen_context, &mut env, &source_stmt);
    assert!(source_result.is_ok(), "source uint64 let should codegen");

    let cast_stmt = Stmt::Let {
        binding: LetBinding {
            name: String::from("as_signed"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("int64"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(7_353),
        },
        initializer: Some(cast(7_354, ident(7_355, "x"), "int64")),
        span: test_span(),
        id: test_node_id(7_356),
    };
    let cast_result = codegen_statement(&codegen_context, &mut env, &cast_stmt);
    assert!(cast_result.is_ok(), "uint64-to-int64 cast should codegen");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("call void @opal_runtime_error"),
        "same-width unsigned-to-signed cast should emit runtime trap call: {ir}"
    );
    assert!(
        ir.contains("cast out of range: uint64 to int64"),
        "same-width unsigned-to-signed cast trap should contain source/target message: {ir}"
    );
}

#[test]
fn test_codegen_assignment_to_immutable_variable_returns_error() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "immutable_assignment");
    let _function = create_codegen_function(&codegen_context, "immutable_assignment_fn");
    let mut env = CodegenEnv::new(true);

    let let_stmt = Stmt::Let {
        binding: LetBinding {
            name: String::from("x"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("int32"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(7_310),
        },
        initializer: Some(int_lit(7_311, 1)),
        span: test_span(),
        id: test_node_id(7_312),
    };
    let let_result = codegen_statement(&codegen_context, &mut env, &let_stmt);
    assert!(let_result.is_ok(), "immutable let binding should codegen");

    let assign_stmt = Stmt::Assignment {
        target: ident(7_313, "x"),
        value: int_lit(7_314, 2),
        span: test_span(),
        id: test_node_id(7_315),
    };
    let assign_result = codegen_statement(&codegen_context, &mut env, &assign_stmt);
    assert!(
        assign_result.is_err(),
        "assignment to immutable variable should return CodegenError"
    );
    let error_text = assign_result
        .err()
        .map_or_else(String::new, |error| error.to_string());
    assert!(
        error_text.contains("cannot assign to immutable variable: x"),
        "error should clearly describe immutable assignment failure: {error_text}"
    );
}

#[test]
fn test_codegen_let_assignment_array_and_access_statements() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "stmt_codegen");
    let _function = create_codegen_function(&codegen_context, "stmt_codegen_fn");
    let mut env = CodegenEnv::new(true);

    let let_stmt = Stmt::Let {
        binding: LetBinding {
            name: String::from("x"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("int32"),
                span: test_span(),
            }),
            is_mutable: true,
            span: test_span(),
            id: test_node_id(30),
        },
        initializer: Some(int_lit(31, 5)),
        span: test_span(),
        id: test_node_id(32),
    };
    let let_result = codegen_statement(&codegen_context, &mut env, &let_stmt);
    assert!(let_result.is_ok(), "let statement codegen should succeed");

    let assign_stmt = Stmt::Assignment {
        target: ident(33, "x"),
        value: int_lit(34, 9),
        span: test_span(),
        id: test_node_id(35),
    };
    let assign_result = codegen_statement(&codegen_context, &mut env, &assign_stmt);
    assert!(
        assign_result.is_ok(),
        "assignment statement codegen should succeed"
    );

    let array_expr = Expr::Array {
        elements: vec![int_lit(36, 1), int_lit(37, 2), int_lit(38, 3)],
        span: test_span(),
        id: test_node_id(39),
    };
    let array_result = codegen_expression(
        &codegen_context,
        &mut env,
        &array_expr,
        Some(&CoreType::Array(Box::new(CoreType::Int64))),
    );
    assert!(array_result.is_ok(), "array literal codegen should succeed");

    let array_let = Stmt::Let {
        binding: LetBinding {
            name: String::from("arr"),
            returned_label: None,
            type_annotation: Some(Type::Array {
                element_type: Box::new(Type::Basic {
                    name: String::from("int64"),
                    span: test_span(),
                }),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(40),
        },
        initializer: Some(array_expr),
        span: test_span(),
        id: test_node_id(41),
    };
    let array_let_result = codegen_statement(&codegen_context, &mut env, &array_let);
    assert!(
        array_let_result.is_ok(),
        "array let statement codegen should succeed"
    );

    let access_expr = Expr::Index {
        object: Box::new(ident(42, "arr")),
        index: Box::new(int_lit(43, 1)),
        span: test_span(),
        id: test_node_id(44),
    };
    let access_result = codegen_expression(
        &codegen_context,
        &mut env,
        &access_expr,
        Some(&CoreType::Int64),
    );
    assert!(access_result.is_ok(), "array access codegen should succeed");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("alloca") && ir.contains("store"),
        "let and assignment should lower to alloca/store: {ir}"
    );
    assert!(
        ir.contains("getelementptr"),
        "array literal/access should emit gep instructions: {ir}"
    );
}

#[test]
fn test_codegen_function_declaration_lowers_function_definition() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "fn_decl");
    let mut env = CodegenEnv::new(true);
    let body = Stmt::Block {
        statements: vec![return_stmt(
            601,
            vec![labeled_value(602, "", void_lit(603))],
        )],
        span: test_span(),
        id: test_node_id(604),
    };
    let decl = simple_void_function_decl(605, "main", body, true);

    let result = codegen_function_declaration(&codegen_context, &mut env, &decl);
    assert!(
        result.is_ok(),
        "function declaration codegen should succeed for simple entry function"
    );
}

#[test]
fn test_entry_function_with_string_array_parameter_emits_callable_main_wrapper() {
    let source = "
##
    Description: Entry function wrapper shape validation for args
##
entry main = f(args: string[]): void => {
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "entry main(args: string[]) should compile successfully"
    );

    let Ok(module) = module_result else {
        return;
    };

    let verification = module.verify();
    assert!(
        verification.is_ok(),
        "module containing entry args parameter should verify: {verification:?}"
    );

    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("define i32 @main(i32"),
        "codegen should emit C ABI main wrapper with argc param: {ir}"
    );
    assert!(
        ir.contains("call void @__opalescent_entry_main("),
        "main wrapper should call lowered entry function with args: {ir}"
    );
}

#[test]
fn test_entry_main_wrapper_has_argc_argv_params() {
    let source = "
##
    Description: Entry wrapper signature validation in codegen tests
##
entry main = f(args: string[]): void => {
    return void
}
";
    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "entry main(args: string[]) should compile: {:?}",
        module_result.err()
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("define i32 @main(i32"),
        "C main wrapper must declare argc (i32) as first param: {ir}"
    );
    assert!(
        ir.contains("i8**") || ir.contains("ptr"),
        "C main wrapper must declare argv (i8** or ptr) as second param: {ir}"
    );
}

#[test]
fn test_entry_main_wrapper_calls_runtime_init_before_entrypoint() {
    let source = "
##
    Description: Entry wrapper calls runtime init before entrypoint dispatch
##
entry main = f(args: string[]): void => {
    return void
}
";
    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "entry main(args: string[]) should compile: {:?}",
        module_result.err()
    );
    let Ok(module) = module_result else {
        return;
    };

    let ir = module.print_to_string().to_string();
    let runtime_init_call = "call void @opal_runtime_init()";
    let entry_call = "call void @__opalescent_entry_main(";

    assert!(
        ir.contains(runtime_init_call),
        "C main wrapper should call opal_runtime_init: {ir}"
    );
    assert_eq!(
        ir.matches(runtime_init_call).count(),
        1,
        "C main wrapper should emit exactly one opal_runtime_init call: {ir}"
    );

    let runtime_init_index = ir
        .find(runtime_init_call)
        .expect("runtime init call must be present");
    let entry_call_index = ir.find(entry_call).expect("entry call must be present");
    assert!(
        runtime_init_index < entry_call_index,
        "runtime init call must appear before entrypoint call: {ir}"
    );
}

#[test]
fn test_entry_main_wrapper_consumes_error_before_teardown() {
    let source = "
import path_from, read_text_sync from standard

##
    Description: Entry wrapper should surface propagated entry errors instead of silently returning success
##
entry main = f(args: string[]): void errors InvalidPathError, ReadFailureError, InvalidUtf8Error, IsADirectoryError, FileNotFoundError, PermissionDeniedError =>
    let text = propagate read_text_sync(path_from('missing.txt'))
    print(text)
    return void
";
    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "error-bearing entry main should compile: {:?}",
        module_result.err()
    );
    let Ok(module) = module_result else {
        return;
    };

    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("call { i8*, i8* } @__opalescent_entry_main(")
            || ir.contains("call { ptr, ptr } @__opalescent_entry_main("),
        "main wrapper should capture the error-bearing entry return aggregate: {ir}"
    );
    assert!(
        ir.contains("extractvalue { i8*, i8* }") || ir.contains("extractvalue { ptr, ptr }"),
        "main wrapper should inspect the entry error field: {ir}"
    );
    assert!(
        ir.split_once("call i32 @opal_std_entry_status(")
            .is_some_and(
                |(_, tail)| tail.contains("call void @opal_rc_release_module_roots(")
                    && tail.contains("ret i32 %entry.status")
            ),
        "main wrapper must consume entry errors, retire roots and return the checked status: {ir}"
    );
    let product = "## Description: Managed labeled entry result. ##\nentry main = f(): x: int32, y: string =>\n    return x: 7, y: 'value {42}'\n";
    for fallible in [false, true] {
        let program = if fallible {
            product.replace("y: string =>", "y: string errors ParseError =>")
        } else {
            product.to_owned()
        };
        let compiled = compile_to_module(&context, Path::new("entry.op"), &program)
            .expect("the declared success shape must be independent of fallibility");
        let text = compiled.print_to_string().to_string();
        assert_eq!(
            text.contains("call i32 @opal_std_entry_status("),
            fallible,
            "{text}"
        );
        assert!(
            text.contains("cancel.field"),
            "retire the managed product field: {text}"
        );
    }
}

#[test]
fn test_import_take_input_emits_take_input_declaration() {
    let source = "
import take_input from standard

##
    Description: Entry function validates imported take_input declaration
##
entry main = f(): void errors StandardInputReadError => {
    let user_input = propagate take_input()
    print(user_input)
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "imported take_input should compile and be callable in subsequent code"
    );

    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare { i8*, i8* } @take_input()")
            || ir.contains("declare { ptr, ptr } @take_input()"),
        "import take_input from standard should emit a string result wrapper declaration: {ir}"
    );
}

#[test]
fn codegen_terminal_proposal_imports_emit_runtime_declarations_or_test_gate() {
    let source = "standard.terminal";
    let symbol_name = "terminal_session_pause_sync";
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "terminal_proposal_codegen_ready");
    let mut env = CodegenEnv::new(true);
    let declaration = proposal_import_decl(source, symbol_name);
    let result = codegen_import_declaration(&codegen_context, &mut env, &declaration);
    assert!(
        result.is_ok(),
        "runtime-ready proposal import {symbol_name} from {source} should lower: {result:?}"
    );
    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains(&format!("@{symbol_name}")),
        "runtime-ready proposal import should emit declaration for {symbol_name}: {ir}"
    );

    assert_terminal_proposal_import_codegen_gate(
        "standard.testing.terminal",
        "test_runner_terminal_authority",
    );
}

#[test]
fn codegen_terminal_data_model_imports_emit_runtime_declarations() {
    let source = "
import terminal_session_options_default, terminal_session_options_with_feature_policy, terminal_session_options_with_resource_limits, terminal_session_options_validate, trusted_terminal_output_from_application_text from 'standard.terminal'
import type TerminalInputSequenceTimeoutMilliseconds, TerminalCommittedTextByteLimit, TerminalCompositionPreeditByteLimit, TerminalPasteChunkByteLimit, TerminalUnknownByteChunkLimit, TerminalPendingSequenceByteLimit, TerminalRetainedEventLimit, TerminalRetainedByteLimit, TerminalCorrelatedEventLimit, TerminalCorrelatedByteLimit, TerminalDiagnosticCountLimit, TerminalDiagnosticCollectionByteLimit, TerminalMouseTracking, TerminalSessionOptionsError, TerminalSessionFeaturePolicy, TerminalSessionResourceLimits from 'standard.terminal'

##
    Description: Entry point exercising generated terminal option setters and trust conversion
##
entry main = f(): void errors AllocationFailureError, ConstraintViolationError, TerminalSessionOptionsError =>
    let defaults = terminal_session_options_default()
    let policy = new TerminalSessionFeaturePolicy:
        use_alternate_screen: true
        hide_cursor: false
        enable_bracketed_paste: true
        require_trusted_paste_framing: false
        enable_enhanced_key_identity: true
        enable_focus_events: true
        mouse_tracking: new TerminalMouseTracking.AllMotion
        capture_control_keys: true
        require_requested_features: false
    let limits = new TerminalSessionResourceLimits:
        input_sequence_timeout: propagate constrain TerminalInputSequenceTimeoutMilliseconds from 25 as int32
        maximum_committed_text_bytes: propagate constrain TerminalCommittedTextByteLimit from 4096 as int32
        maximum_composition_preedit_bytes: propagate constrain TerminalCompositionPreeditByteLimit from 4096 as int32
        maximum_paste_chunk_bytes: propagate constrain TerminalPasteChunkByteLimit from 4096 as int32
        maximum_unknown_chunk_bytes: propagate constrain TerminalUnknownByteChunkLimit from 1024 as int32
        maximum_pending_sequence_bytes: propagate constrain TerminalPendingSequenceByteLimit from 1024 as int32
        maximum_retained_events: propagate constrain TerminalRetainedEventLimit from 1024 as int32
        maximum_retained_bytes: propagate constrain TerminalRetainedByteLimit from 1048576 as int32
        maximum_correlated_events: propagate constrain TerminalCorrelatedEventLimit from 64 as int32
        maximum_correlated_bytes: propagate constrain TerminalCorrelatedByteLimit from 65536 as int32
        maximum_diagnostics: propagate constrain TerminalDiagnosticCountLimit from 16 as int32
        maximum_diagnostic_bytes: propagate constrain TerminalDiagnosticCollectionByteLimit from 65536 as int32
    let updated = propagate terminal_session_options_with_resource_limits(propagate terminal_session_options_with_feature_policy(defaults, policy), limits)
    let _checked = propagate terminal_session_options_validate(updated)
    let _trusted = propagate trusted_terminal_output_from_application_text('hello')
    return void
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("terminal-data-model.op"), source);
    assert!(
        module_result.is_ok(),
        "runtime-ready terminal data-model imports should compile through codegen: {module_result:?}"
    );

    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    for runtime_name in [
        "terminal_session_options_default",
        "terminal_session_options_with_feature_policy",
        "terminal_session_options_with_resource_limits",
        "terminal_session_options_validate",
        "trusted_terminal_output_from_application_text",
    ] {
        assert!(
            ir.contains(&format!("@{runtime_name}")),
            "terminal data-model import should emit runtime declaration for {runtime_name}: {ir}"
        );
    }
    assert!(
        ir.contains("store i64 4") && ir.contains("sum.tag.ptr"),
        "terminal mouse tracking constructor should store the authoritative AllMotion variant tag: {ir}"
    );
    assert!(
        !ir.contains("runtime lowering for 'terminal_session_options_with_feature_policy'"),
        "runtime-ready terminal setter imports should not hit the runtime-readiness gate: {ir}"
    );
}

#[test]
fn codegen_core_prerequisite_imports_emit_runtime_declarations() {
    let source = "
import system_wait_set_new, system_wait_set_register, system_wait_set_remove, system_wait_set_wait_sync, cancellation_source_new, cancellation_token, cancellation_request, monotonic_timer_new, monotonic_timer_readiness_source, monotonic_timer_arm, monotonic_timer_disarm, monotonic_timer_generation, monotonic_timer_deadline, monotonic_clock_now, process_control_source_new, process_control_readiness_source, process_control_poll, process_control_acknowledge_suspend, process_control_resume_application from 'standard.system'

##
    Description: Entry point exercising generated core prerequisite runtime lowering
##
entry main = f(): void errors AllocationFailureError, SystemWaitSetError, MonotonicTimerError, MonotonicTimerNotArmedError, ProcessControlUnavailableError, ProcessControlError, ProcessControlAcknowledgementError, ProcessControlResumeError =>
    let mutable wait_set = propagate system_wait_set_new()
    let mutable cancellation_source = propagate cancellation_source_new()
    let token = cancellation_token(ref cancellation_source)
    let mutable timer = propagate monotonic_timer_new()
    let deadline = monotonic_clock_now()
    let timer_source = monotonic_timer_readiness_source(ref timer)
    let registration = propagate system_wait_set_register(mutable ref wait_set, timer_source)
    propagate system_wait_set_remove(mutable ref wait_set, registration)
    let mutable arm_generation = propagate monotonic_timer_arm(mutable ref timer, deadline)
    let current_generation = monotonic_timer_generation(ref timer)
    let current_deadline = propagate monotonic_timer_deadline(ref timer)
    cancellation_request(mutable ref cancellation_source)
    let wake = propagate system_wait_set_wait_sync(mutable ref wait_set, token)
    let mutable process_source = propagate process_control_source_new()
    let process_readiness = process_control_readiness_source(ref process_source)
    let poll_result = propagate process_control_poll(mutable ref process_source)
    let assumed_process_generation: uint64 = 1 as uint64
    propagate process_control_acknowledge_suspend(mutable ref process_source, assumed_process_generation)
    propagate process_control_resume_application(mutable ref process_source, assumed_process_generation)
    let disarm_generation = propagate monotonic_timer_disarm(mutable ref timer)
    return void
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("core-prerequisites.op"), source);
    assert!(
        module_result.is_ok(),
        "implemented core prerequisites should compile through codegen: {module_result:?}"
    );

    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    for runtime_name in [
        "system_wait_set_new",
        "system_wait_set_register",
        "system_wait_set_wait_sync",
        "cancellation_source_new",
        "cancellation_token",
        "cancellation_request",
        "monotonic_timer_new",
        "monotonic_timer_arm",
        "monotonic_timer_disarm",
        "monotonic_timer_generation",
        "monotonic_timer_deadline",
        "monotonic_clock_now",
        "process_control_source_new",
        "process_control_readiness_source",
        "process_control_poll",
        "process_control_acknowledge_suspend",
        "process_control_resume_application",
    ] {
        assert!(
            ir.contains(&format!("@{runtime_name}")),
            "implemented core prerequisite import should emit runtime declaration for {runtime_name}: {ir}"
        );
    }
    assert!(
        !ir.contains("terminal public API prerequisites are satisfied, but runtime lowering"),
        "implemented core prerequisite imports should not hit the runtime-readiness gate: {ir}"
    );
}

#[test]
fn codegen_terminal_proposal_direct_call_mapping_emits_runtime_declaration() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "terminal_proposal_direct_call_ready");
    let _function = create_codegen_function(&codegen_context, "terminal_proposal_direct_call_fn");
    let mut env = CodegenEnv::new(true);
    env.imported_functions.insert(
        String::from("default_options"),
        String::from("terminal_session_options_default"),
    );

    let result = codegen_call_expression(
        &codegen_context,
        &mut env,
        &ident(12_010, "default_options"),
        None,
        &[],
        None,
    );
    assert!(
        result.is_ok(),
        "directly mapped runtime-ready proposal call should lower: {result:?}"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("@terminal_session_options_default"),
        "runtime-ready direct call should emit terminal proposal external: {ir}"
    );
}

#[test]
fn codegen_error_attachment_inspector_imports_emit_runtime_declarations() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "error_attachment_inspector_imports");
    let mut env = CodegenEnv::new(true);

    for symbol in [
        "error_cause",
        "error_suppressed_at",
        "error_suppressed_length",
        "error_attachment_truncation",
        "error_attachment_truncation_cause_depth",
    ] {
        let import = proposal_import_decl("standard.system", symbol);
        let result = codegen_import_declaration(&codegen_context, &mut env, &import);
        assert!(result.is_ok(), "{symbol} should import cleanly: {result:?}");
    }

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("declare { i8*, i8* } @error_cause(i8*)")
            || ir.contains("declare { ptr, ptr } @error_cause(ptr)"),
        "error_cause should use fallible pointer-result ABI: {ir}"
    );
    assert!(
        ir.contains("declare { i8*, i8* } @error_suppressed_at(i8*, i64)")
            || ir.contains("declare { ptr, ptr } @error_suppressed_at(ptr, i64)"),
        "error_suppressed_at should use indexed fallible pointer-result ABI: {ir}"
    );
    assert!(
        ir.contains("declare i64 @error_suppressed_length(i8*)")
            || ir.contains("declare i64 @error_suppressed_length(ptr)"),
        "error_suppressed_length should return an int64 count: {ir}"
    );
    assert!(
        ir.contains("declare i8* @error_attachment_truncation(i8*)")
            || ir.contains("declare ptr @error_attachment_truncation(ptr)"),
        "error_attachment_truncation should return nullable text: {ir}"
    );
    assert!(
        ir.contains("declare i8 @error_attachment_truncation_cause_depth(i8*)")
            || ir.contains("declare i8 @error_attachment_truncation_cause_depth(ptr)"),
        "truncation bit helper should return byte boolean: {ir}"
    );
}

#[test]
fn codegen_propagate_error_value_cause_attaches_before_return() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "propagate_error_value_cause");
    let _host = create_codegen_function(&codegen_context, "host");
    let mut env = CodegenEnv::new(true);
    let i8_ptr = context.i8_type().ptr_type(AddressSpace::default());

    for name in ["primary", "cause"] {
        let slot = codegen_context
            .builder
            .build_alloca(i8_ptr, name)
            .expect("error slot alloca should build");
        codegen_context
            .builder
            .build_store(slot, i8_ptr.const_null())
            .expect("error slot store should build");
        env.variables.insert(
            String::from(name),
            VariableBinding {
                alloca: slot,
                core_type: CoreType::Generic {
                    name: String::from("Error"),
                    type_args: Vec::new(),
                },
                length: None,
                capacity: None,
                is_mutable: false,
            },
        );
    }

    let result = codegen_propagate_expression(
        &codegen_context,
        &mut env,
        &ident(12_020, "primary"),
        Some(&ident(12_021, "cause")),
        None,
    );
    assert!(
        result.is_ok(),
        "propagate error value with cause should lower: {result:?}"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("@opal_error_attach_cause"),
        "cause propagation should attach before returning primary error: {ir}"
    );
}

#[test]
fn codegen_propagate_parenthesized_error_value_cause_attaches_before_return() {
    let context = Context::create();
    let codegen_context =
        CodegenContext::new(&context, "propagate_parenthesized_error_value_cause");
    let _host = create_codegen_function(&codegen_context, "host");
    let mut env = CodegenEnv::new(true);
    let i8_ptr = context.i8_type().ptr_type(AddressSpace::default());

    for name in ["primary", "cause"] {
        let slot = codegen_context
            .builder
            .build_alloca(i8_ptr, name)
            .expect("error slot alloca should build");
        codegen_context
            .builder
            .build_store(slot, i8_ptr.const_null())
            .expect("error slot store should build");
        env.variables.insert(
            String::from(name),
            VariableBinding {
                alloca: slot,
                core_type: CoreType::Generic {
                    name: String::from("Error"),
                    type_args: Vec::new(),
                },
                length: None,
                capacity: None,
                is_mutable: false,
            },
        );
    }

    let wrapped_primary = Expr::Parenthesized {
        expr: Box::new(ident(12_030, "primary")),
        span: test_span(),
        id: test_node_id(12_031),
    };
    let result = codegen_propagate_expression(
        &codegen_context,
        &mut env,
        &wrapped_primary,
        Some(&ident(12_032, "cause")),
        None,
    );
    assert!(
        result.is_ok(),
        "propagate parenthesized error value with cause should lower: {result:?}"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("@opal_error_attach_cause"),
        "wrapped direct error propagation should attach cause before returning: {ir}"
    );
}

#[test]
fn codegen_propagate_borrow_wrapped_error_value_cause_attaches_before_return() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "propagate_borrow_error_value_cause");
    let _host = create_codegen_function(&codegen_context, "host");
    let mut env = CodegenEnv::new(true);
    let i8_ptr = context.i8_type().ptr_type(AddressSpace::default());

    for name in ["primary", "cause"] {
        let slot = codegen_context
            .builder
            .build_alloca(i8_ptr, name)
            .expect("error slot alloca should build");
        codegen_context
            .builder
            .build_store(slot, i8_ptr.const_null())
            .expect("error slot store should build");
        env.variables.insert(
            String::from(name),
            VariableBinding {
                alloca: slot,
                core_type: CoreType::Generic {
                    name: String::from("Error"),
                    type_args: Vec::new(),
                },
                length: None,
                capacity: None,
                is_mutable: false,
            },
        );
    }

    let wrapped_primary = Expr::BorrowArgument {
        target: Box::new(ident(12_040, "primary")),
        borrow_kind: BorrowKind::Ref,
        span: test_span(),
        id: test_node_id(12_041),
    };
    let result = codegen_propagate_expression(
        &codegen_context,
        &mut env,
        &wrapped_primary,
        Some(&ident(12_042, "cause")),
        None,
    );
    assert!(
        result.is_ok(),
        "propagate borrow-wrapped error value with cause should lower: {result:?}"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("@opal_error_attach_cause"),
        "borrow-wrapped direct error propagation should attach cause before returning: {ir}"
    );
}

#[test]
fn test_import_random_int32_emits_random_int32_declaration() {
    let source = "
import random_int32 from math

##
    Description: Entry function validates random_int32 declaration
##
entry main = f(): void => {
    let roll = random_int32(1, 10)
    print('roll: {roll}')
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "imported random_int32 should compile and be callable in subsequent code"
    );

    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare i32 @random_int32(i32, i32)"),
        "import random_int32 from math should emit declare i32 @random_int32(i32, i32): {ir}"
    );
}

#[test]
fn test_import_random_int64_emits_correct_declaration() {
    let source = "
import random_int64 from math

##
    Description: Entry function validates random_int64 declaration
##
entry main = f(): void => {
    let roll = random_int64(1, 100)
    print('roll: {roll}')
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "imported random_int64 should compile and be callable"
    );

    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare i64 @random_int64(i64, i64)"),
        "import random_int64 from math should emit declare i64 @random_int64(i64, i64): {ir}"
    );
}

#[test]
fn test_import_string_to_int64_emits_correct_declaration() {
    let source = "
import string_to_int64 from standard

##
    Description: Entry function validates imported string_to_int64 usage
##
let parse_i64 = f(): int64 errors ParseError =>
    return propagate string_to_int64('42')

##
    Description: Entry function keeps this import declaration test runnable
##
entry main = f(): void =>
    return void
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "imported string_to_int64 should compile and be callable"
    );

    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("@string_to_int64"),
        "import string_to_int64 from standard should emit string_to_int64 declaration: {ir}"
    );
}

#[test]
fn test_import_standard_multiple_symbols_emit_all_runtime_declarations() {
    let source = "
import take_input, string_to_int32 from standard

##
    Description: Entry validates multiple standard import declarations
##
let parse_text = f(text: string): int32 errors ParseError =>
    return propagate string_to_int32(text)

##
    Description: Entry function keeps this standard import declaration test runnable
##
entry main = f(): void errors StandardInputReadError =>
    let text = propagate take_input()
    print(text)
    return void
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "multiple imports from the same module should compile and be callable"
    );

    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare { i8*, i8* } @take_input()")
            || ir.contains("declare { ptr, ptr } @take_input()"),
        "take_input declaration should exist when imported from standard: {ir}"
    );
    assert!(
        ir.contains("@string_to_int32"),
        "string_to_int32 declaration should exist when imported from standard: {ir}"
    );
}

#[test]
fn test_guard_statement_compiles_to_valid_llvm_ir() {
    let source = "
import string_to_int32 from standard

##
    Description: Entry function validates guard statement codegen path
##
let guard_worker = f(): void errors ParseError =>
    guard string_to_int32('5') into n else parse_err =>
        print('UNEXPECTED_GUARD_ERROR={parse_err}')
        propagate parse_err

    print('guarded-number={n}')
    return void

##
    Description: Entry function keeps the module runnable
##
entry main = f(): void =>
    return void
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "guard statement source should compile successfully"
    );

    let Ok(module) = module_result else {
        return;
    };

    let verification = module.verify();
    assert!(
        verification.is_ok(),
        "module containing guard statement should verify: {verification:?}"
    );

    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("extractvalue"),
        "guard statement should emit extractvalue for struct-return parse function: {ir}"
    );
    assert!(
        ir.contains("declare { i32, i8* } @string_to_int32"),
        "guard statement should emit struct-return declaration signature for string_to_int32: {ir}"
    );
}

#[test]
fn test_guard_statement_coerces_runtime_boolean_success_to_i1() {
    let source = "
import path_from, path_exists_sync from standard

##
    Description: Entry function validates filesystem boolean guard success lowering
##
let guard_boolean_worker = f(): void errors PermissionDeniedError, InvalidPathError =>
    guard path_exists_sync(path_from('/tmp')) into path_exists else fs_err =>
        print('UNEXPECTED_FS_ERROR={fs_err}')
        propagate fs_err

    if not path_exists:
        print('missing')
    else:
        print('exists')
    return void

##
    Description: Entry function keeps the module runnable
##
entry main = f(): void =>
    return void
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "guard statement over path_exists_sync should compile successfully"
    );

    let Ok(module) = module_result else {
        return;
    };

    let verification = module.verify();
    assert!(
        verification.is_ok(),
        "module containing filesystem boolean guard should verify: {verification:?}"
    );

    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("alloca i1"),
        "guard binding for path_exists_sync should allocate an i1 boolean slot, got IR: {ir}"
    );
    assert!(
        ir.contains("icmp ne i8"),
        "guard binding should coerce runtime i8 boolean success field to i1, got IR: {ir}"
    );
    assert!(
        ir.contains("icmp eq i1"),
        "logical not on guard boolean should compare the i1 binding with false, got IR: {ir}"
    );
    assert!(
        ir.contains("declare { i8, i8* } @path_exists_sync"),
        "path_exists_sync should keep the runtime i8 boolean result ABI: {ir}"
    );
}

#[test]
fn test_guard_expression_coerces_runtime_boolean_success_to_i1() {
    let source = "
import environment_variable_exists from process

##
    Description: Entry function validates process boolean guard expression lowering
##
let guard_boolean_expression_worker = f(): boolean =>
    let exists: boolean = guard environment_variable_exists('PATH') into value: boolean else false
    return exists

##
    Description: Entry function keeps the module runnable
##
entry main = f(): void =>
    return void
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "guard expression over environment_variable_exists should compile successfully"
    );

    let Ok(module) = module_result else {
        return;
    };

    let verification = module.verify();
    assert!(
        verification.is_ok(),
        "module containing process boolean guard expression should verify: {verification:?}"
    );

    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("guard.expr.phi") && ir.contains("phi i1"),
        "guard expression boolean merge should use an i1 phi, got IR: {ir}"
    );
    assert!(
        ir.contains("icmp ne i8"),
        "guard expression should coerce runtime i8 boolean success field to i1, got IR: {ir}"
    );
    assert!(
        ir.contains("declare { i8, i8* } @environment_variable_exists"),
        "environment_variable_exists should keep the runtime i8 boolean result ABI: {ir}"
    );
}

#[test]
fn test_builtin_calls_emit_runtime_declarations_without_imports() {
    let source = "
##
    Description: Entry validates builtin runtime declarations without imports
##
let parse_roll = f(raw: string): int32 errors ParseError =>
    return propagate string_to_int32(raw)

##
    Description: Entry function keeps builtin declaration coverage runnable
##
entry main = f(): void errors StandardInputReadError =>
    let raw = propagate take_input()
    let roll = random_int32(1, 6)
    print('raw: {raw}, roll: {roll}')
    return void
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "builtin calls should compile and emit runtime declarations without import statements"
    );

    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare { i8*, i8* } @take_input()")
            || ir.contains("declare { ptr, ptr } @take_input()"),
        "take_input builtin should emit take_input declaration: {ir}"
    );
    assert!(
        ir.contains("@string_to_int32"),
        "string_to_int32 builtin should emit string_to_int32 declaration: {ir}"
    );
    assert!(
        ir.contains("declare i32 @random_int32(i32, i32)"),
        "random_int32 builtin should emit random_int32 declaration: {ir}"
    );
}

#[test]
fn test_codegen_call_expression_lowers_function_call() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "fn_call");
    let _host = create_codegen_function(&codegen_context, "host");
    let mut env = CodegenEnv::new(true);

    let callee_decl = simple_i64_function_decl(
        610,
        "inc",
        "value",
        return_stmt(611, vec![labeled_value(612, "", ident(613, "value"))]),
    );
    let decl_result = codegen_function_declaration(&codegen_context, &mut env, &callee_decl);
    assert!(
        decl_result.is_ok(),
        "callee declaration codegen should succeed"
    );

    let result = codegen_call_expression(
        &codegen_context,
        &mut env,
        &ident(614, "inc"),
        None,
        &[int_lit(615, 41)],
        None,
    );
    assert!(
        result.is_ok(),
        "call expression codegen should succeed for known callee"
    );
}

#[test]
fn test_codegen_propagate_and_guard_expressions_lower_error_flow() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "guard_propagate");
    let _host = create_codegen_function(&codegen_context, "host");
    let fallible_type = codegen_context
        .context
        .i64_type()
        .fn_type(&[codegen_context.context.i64_type().into()], false);
    let _fallible = codegen_context
        .module
        .add_function("fallible", fallible_type, None);
    let mut env = CodegenEnv::new(true);

    let guard_result = codegen_guard_expression(
        &codegen_context,
        &mut env,
        &call_expr(620, ident(621, "fallible"), vec![int_lit(622, 1)]),
        "ok_value",
        &Stmt::Expression {
            expr: int_lit(626, 0),
            span: test_span(),
            id: test_node_id(627),
        },
        None,
    );
    assert!(
        guard_result.is_ok(),
        "guard codegen should lower to branch-based error handling"
    );

    let propagate_result = codegen_propagate_expression(
        &codegen_context,
        &mut env,
        &call_expr(623, ident(624, "fallible"), vec![int_lit(625, 2)]),
        None,
        None,
    );
    assert!(
        propagate_result.is_ok(),
        "propagate codegen should lower to early-return error path"
    );
}

#[test]
fn test_codegen_if_statement_and_if_expression_lower_control_flow() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "if_codegen");
    let _host = create_codegen_function(&codegen_context, "host");
    let mut env = CodegenEnv::new(true);

    let if_stmt_result = codegen_if_statement(
        &codegen_context,
        &mut env,
        &bool_lit(630, true),
        &Stmt::Expression {
            expr: int_lit(631, 1),
            span: test_span(),
            id: test_node_id(632),
        },
        Some(&Stmt::Expression {
            expr: int_lit(633, 2),
            span: test_span(),
            id: test_node_id(634),
        }),
        [&[], &[]],
    );
    assert!(
        if_stmt_result.is_ok(),
        "if statement codegen should emit conditional branches"
    );

    let if_expr_result = codegen_if_expression(
        &codegen_context,
        &mut env,
        &bool_lit(635, true),
        &Stmt::Expression {
            expr: int_lit(636, 10),
            span: test_span(),
            id: test_node_id(637),
        },
        Some(&Stmt::Expression {
            expr: int_lit(638, 20),
            span: test_span(),
            id: test_node_id(639),
        }),
    );
    assert!(
        if_expr_result.is_ok(),
        "if expression codegen should emit phi-backed merged value"
    );
}

#[test]
fn test_codegen_loop_forms_and_return_multi_value() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "loop_return");
    let _host = create_codegen_function(&codegen_context, "host");
    let mut env = CodegenEnv::new(true);

    let while_stmt = Stmt::While {
        condition: bool_lit(640, true),
        body: Box::new(Stmt::Block {
            statements: vec![Stmt::Break {
                values: Vec::new(),
                span: test_span(),
                id: test_node_id(641),
            }],
            span: test_span(),
            id: test_node_id(642),
        }),
        span: test_span(),
        id: test_node_id(643),
    };

    let while_result = codegen_loop_statement(&codegen_context, &mut env, &while_stmt);
    assert!(
        while_result.is_ok(),
        "while loop codegen should emit condition and back-edge blocks"
    );

    let loop_stmt = Stmt::Loop {
        body: Box::new(Stmt::Block {
            statements: vec![Stmt::Continue {
                values: Vec::new(),
                span: test_span(),
                id: test_node_id(644),
            }],
            span: test_span(),
            id: test_node_id(645),
        }),
        span: test_span(),
        id: test_node_id(646),
    };

    let loop_result = codegen_loop_statement(&codegen_context, &mut env, &loop_stmt);
    assert!(
        loop_result.is_ok(),
        "loop codegen should emit unconditional back-edge and break target"
    );

    let destructured_loop = Stmt::LetDestructure {
        bindings: vec![
            LetBinding {
                returned_label: None,
                name: String::from("user_input"),
                type_annotation: Some(Type::Basic {
                    name: String::from("int64"),
                    span: test_span(),
                }),
                is_mutable: false,
                span: test_span(),
                id: test_node_id(651),
            },
            LetBinding {
                returned_label: None,
                name: String::from("user_number"),
                type_annotation: Some(Type::Basic {
                    name: String::from("int64"),
                    span: test_span(),
                }),
                is_mutable: false,
                span: test_span(),
                id: test_node_id(652),
            },
        ],
        initializer: Expr::Loop {
            body: Box::new(Stmt::Block {
                statements: vec![Stmt::Break {
                    values: vec![
                        labeled_value(653, "user_input", int_lit(654, 11)),
                        labeled_value(655, "user_number", int_lit(656, 22)),
                    ],
                    span: test_span(),
                    id: test_node_id(657),
                }],
                span: test_span(),
                id: test_node_id(658),
            }),
            span: test_span(),
            id: test_node_id(659),
        },
        span: test_span(),
        id: test_node_id(660),
    };
    let destructure_result = codegen_statement(&codegen_context, &mut env, &destructured_loop);
    assert!(
        destructure_result.is_ok(),
        "let destructure from loop expression should lower with break payload slots"
    );

    let return_result = codegen_return_statement(
        &codegen_context,
        &mut env,
        &[
            labeled_value(647, "lhs", int_lit(648, 1)),
            labeled_value(649, "rhs", int_lit(650, 2)),
        ],
    );
    assert!(
        return_result.is_ok(),
        "return statement codegen should support aggregate multi-value return"
    );
}

#[test]
fn test_codegen_lambda_closure_as_function_value() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "lambda_codegen");
    let _host = create_codegen_function(&codegen_context, "host");
    let mut env = CodegenEnv::new(true);

    let lambda_expr = Expr::Lambda {
        generic_params: None,
        generic_constraints: None,
        params: vec![Parameter {
            name: String::from("value"),
            param_type: Type::Basic {
                name: String::from("int64"),
                span: test_span(),
            },
            borrow_kind: BorrowKind::Owned,
            span: test_span(),
        }],
        return_types: vec![Type::Basic {
            name: String::from("int64"),
            span: test_span(),
        }],
        error_types: Vec::new(),
        body: LambdaBody::Expression(Box::new(ident(661, "value"))),
        captured_variables: vec![String::from("capture")],
        metadata: Box::new(HotReloadMetadata::default()),
        span: test_span(),
        id: test_node_id(662),
    };

    let call_result = codegen_call_expression(
        &codegen_context,
        &mut env,
        &lambda_expr,
        None,
        &[int_lit(663, 3)],
        None,
    );
    assert!(
        call_result.is_ok(),
        "lambda/closure codegen should lower captured lambda as callable function value"
    );
}

#[test]
fn test_codegen_adt_constructor_emits_tagged_union_layout_for_sum_variant() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "adt_constructor_sum");
    let _host = create_codegen_function(&codegen_context, "host");
    let mut env = CodegenEnv::new(true);

    let constructor_expr = Expr::Constructor {
        callee: Box::new(Expr::Member {
            object: Box::new(ident(700, "Result")),
            member: String::from("Ok"),
            span: test_span(),
            id: test_node_id(701),
        }),
        fields: vec![crate::ast::ConstructorField {
            name: String::from("value"),
            value: int_lit(702, 42),
            span: test_span(),
        }],
        span: test_span(),
        id: test_node_id(703),
    };

    let result = codegen_expression(&codegen_context, &mut env, &constructor_expr, None);
    assert!(result.is_ok(), "sum constructor codegen should succeed");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("{ i64, [64 x i8] }") || ir.contains("{i64, [64 x i8]}"),
        "sum constructor should lower to tagged-union style struct layout: {ir}"
    );
}

#[test]
fn test_codegen_match_expression_lowers_to_switch() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "match_lowering");
    let _host = create_codegen_function(&codegen_context, "host");
    let mut env = CodegenEnv::new(true);

    let match_expr = Expr::Match {
        scrutinee: Box::new(int_lit(710, 2)),
        arms: vec![
            crate::ast::MatchArm {
                pattern: crate::ast::Pattern::Literal {
                    value: LiteralValue::Integer(1),
                    span: test_span(),
                },
                guard: None,
                body: int_lit(711, 10),
                span: test_span(),
            },
            crate::ast::MatchArm {
                pattern: crate::ast::Pattern::Wildcard { span: test_span() },
                guard: None,
                body: int_lit(712, 20),
                span: test_span(),
            },
        ],
        span: test_span(),
        id: test_node_id(713),
    };

    let lowered = codegen_match_expression(&codegen_context, &mut env, &match_expr);
    assert!(lowered.is_ok(), "match lowering should succeed");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("switch i64"),
        "match lowering should emit switch-based decision tree: {ir}"
    );
}

#[test]
fn test_codegen_monomorphization_name_generation_and_generic_adt_instantiation() {
    let mono_name = monomorphized_function_name(
        "identity",
        &[
            CoreType::Int64,
            CoreType::Generic {
                name: String::from("Result"),
                type_args: vec![CoreType::Int32, CoreType::String],
            },
        ],
    );
    assert_eq!(
        mono_name, "identity__int64__Result_int32_string",
        "generic function calls should dispatch using deterministic monomorphized symbol names"
    );

    let instantiated = instantiate_generic_adt_name("Pair", &[CoreType::Int32, CoreType::Boolean]);
    assert_eq!(
        instantiated, "Pair__int32__boolean",
        "generic ADT instantiation should produce deterministic concrete type name"
    );
}

#[test]
fn test_codegen_product_field_access_loads_named_field() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "product_field_access");
    let _host = create_codegen_function(&codegen_context, "host");
    let mut env = CodegenEnv::new(true);

    let point_constructor = Expr::Constructor {
        callee: Box::new(ident(720, "Point")),
        fields: vec![
            crate::ast::ConstructorField {
                name: String::from("x"),
                value: int_lit(721, 5),
                span: test_span(),
            },
            crate::ast::ConstructorField {
                name: String::from("y"),
                value: int_lit(722, 6),
                span: test_span(),
            },
        ],
        span: test_span(),
        id: test_node_id(723),
    };

    let point_decl = Stmt::Let {
        binding: LetBinding {
            name: String::from("point"),
            returned_label: None,
            type_annotation: None,
            is_mutable: false,
            span: test_span(),
            id: test_node_id(724),
        },
        initializer: Some(point_constructor),
        span: test_span(),
        id: test_node_id(725),
    };
    let decl_result = codegen_statement(&codegen_context, &mut env, &point_decl);
    assert!(
        decl_result.is_ok(),
        "product constructor let should codegen"
    );

    let field_expr = Expr::Member {
        object: Box::new(ident(726, "point")),
        member: String::from("y"),
        span: test_span(),
        id: test_node_id(727),
    };
    let field_result = codegen_field_access_expression(&codegen_context, &mut env, &field_expr);
    assert!(
        field_result.is_ok(),
        "field access on product should codegen"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("getelementptr"),
        "field access should emit gep into product struct: {ir}"
    );
}

#[test]
fn test_codegen_local_nominal_field_access_uses_pointer_backed_payload_path() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "nominal_product_field_access");
    let _host = create_codegen_function(&codegen_context, "host");
    let mut env = CodegenEnv::new(true);
    env.adt_field_layouts.insert(
        String::from("Point"),
        vec![
            (String::from("x"), CoreType::Int64),
            (String::from("y"), CoreType::Int64),
        ],
    );
    env.adt_field_indices.insert(
        String::from("Point"),
        [(String::from("x"), 0_u32), (String::from("y"), 1_u32)]
            .into_iter()
            .collect(),
    );

    let point_constructor = Expr::Constructor {
        callee: Box::new(ident(728, "Point")),
        fields: vec![
            crate::ast::ConstructorField {
                name: String::from("x"),
                value: int_lit(729, 5),
                span: test_span(),
            },
            crate::ast::ConstructorField {
                name: String::from("y"),
                value: int_lit(730, 6),
                span: test_span(),
            },
        ],
        span: test_span(),
        id: test_node_id(731),
    };

    let point_decl = Stmt::Let {
        binding: LetBinding {
            name: String::from("point"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("Point"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(732),
        },
        initializer: Some(point_constructor),
        span: test_span(),
        id: test_node_id(733),
    };
    let decl_result = codegen_statement(&codegen_context, &mut env, &point_decl);
    assert!(
        decl_result.is_ok(),
        "nominal product constructor let should codegen"
    );

    let field_expr = Expr::Member {
        object: Box::new(ident(734, "point")),
        member: String::from("y"),
        span: test_span(),
        id: test_node_id(735),
    };
    let field_result = codegen_field_access_expression(&codegen_context, &mut env, &field_expr);
    assert!(
        field_result.is_ok(),
        "field access on local nominal product should codegen"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("field.ptr.gep") && ir.contains("product.payload.cast"),
        "local nominal field access should use pointer-backed payload path: {ir}"
    );
    assert!(
        !ir.contains("field.gep"),
        "local nominal field access must not reuse inline stack-slot field indexing: {ir}"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "test covers a nested nominal field-access regression"
)]
fn test_codegen_nested_nominal_field_access_infers_intermediate_receiver_type() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "nested_nominal_product_field_access");
    let _host = create_codegen_function(&codegen_context, "host");
    let mut env = CodegenEnv::new(true);
    env.adt_field_layouts.insert(
        String::from("Point"),
        vec![
            (String::from("x"), CoreType::Int64),
            (String::from("y"), CoreType::Int64),
        ],
    );
    env.adt_field_indices.insert(
        String::from("Point"),
        [(String::from("x"), 0_u32), (String::from("y"), 1_u32)]
            .into_iter()
            .collect(),
    );
    env.adt_field_layouts.insert(
        String::from("Rect"),
        vec![
            (
                String::from("top_left"),
                CoreType::Generic {
                    name: String::from("Point"),
                    type_args: vec![],
                },
            ),
            (String::from("width"), CoreType::Int64),
        ],
    );
    env.adt_field_indices.insert(
        String::from("Rect"),
        [
            (String::from("top_left"), 0_u32),
            (String::from("width"), 1_u32),
        ]
        .into_iter()
        .collect(),
    );

    let point_decl = Stmt::Let {
        binding: LetBinding {
            name: String::from("origin"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("Point"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(9_710),
        },
        initializer: Some(Expr::Constructor {
            callee: Box::new(ident(9_711, "Point")),
            fields: vec![
                crate::ast::ConstructorField {
                    name: String::from("x"),
                    value: int_lit(9_712, 1),
                    span: test_span(),
                },
                crate::ast::ConstructorField {
                    name: String::from("y"),
                    value: int_lit(9_713, 2),
                    span: test_span(),
                },
            ],
            span: test_span(),
            id: test_node_id(9_714),
        }),
        span: test_span(),
        id: test_node_id(9_715),
    };
    assert!(
        codegen_statement(&codegen_context, &mut env, &point_decl).is_ok(),
        "nested nominal field access setup should codegen point binding"
    );

    let rect_decl = Stmt::Let {
        binding: LetBinding {
            name: String::from("rect"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("Rect"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(9_716),
        },
        initializer: Some(Expr::Constructor {
            callee: Box::new(ident(9_717, "Rect")),
            fields: vec![
                crate::ast::ConstructorField {
                    name: String::from("top_left"),
                    value: ident(9_718, "origin"),
                    span: test_span(),
                },
                crate::ast::ConstructorField {
                    name: String::from("width"),
                    value: int_lit(9_719, 10),
                    span: test_span(),
                },
            ],
            span: test_span(),
            id: test_node_id(9_720),
        }),
        span: test_span(),
        id: test_node_id(9_721),
    };
    assert!(
        codegen_statement(&codegen_context, &mut env, &rect_decl).is_ok(),
        "nested nominal field access setup should codegen rect binding"
    );

    let nested_field_expr = Expr::Member {
        object: Box::new(Expr::Member {
            object: Box::new(ident(9_722, "rect")),
            member: String::from("top_left"),
            span: test_span(),
            id: test_node_id(9_723),
        }),
        member: String::from("x"),
        span: test_span(),
        id: test_node_id(9_724),
    };
    let field_result =
        codegen_field_access_expression(&codegen_context, &mut env, &nested_field_expr);
    assert!(
        field_result.is_ok(),
        "nested nominal field access should infer the intermediate receiver type"
    );
}

#[test]
fn source_product_array_elements_need_iterative_drop_hooks() {
    let context = Context::create();
    let codegen = CodegenContext::new(&context, "nominal_array_drop");
    codegen.set_managed_nominals(core::iter::once(String::from("Boxed")).collect());
    let _host = create_codegen_function(&codegen, "host");
    let mut env = CodegenEnv::new(false);
    let element = CoreType::Generic {
        name: String::from("Boxed"),
        type_args: vec![],
    };
    let array = CoreType::Array(Box::new(element));
    let result = crate::codegen::expressions_array::codegen_array_literal(
        &codegen,
        &mut env,
        &[],
        Some(&array),
    );
    assert!(
        result.is_ok(),
        "array of nominal owners should lower: {result:?}"
    );
    let ir = codegen.module.print_to_string().to_string();
    assert!(
        ir.contains("@opal_array_drop_children") && ir.contains("call void @opal_rc_drop_child"),
        "the array must enqueue its nominal child owners: {ir}"
    );
}

#[test]
fn managed_string_array_drop_queues_elements_on_the_iterative_worklist() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "string_children_drop");
    let result =
        crate::codegen::expressions_array_string::declare_or_get_string_array_drop_children_fn(
            &codegen_context,
        );
    assert!(
        result.is_ok(),
        "string array drop callback should lower: {result:?}"
    );
    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("call void @opal_string_drop_child")
            && !ir.contains("call void @opal_string_release"),
        "a drop callback should queue string children, not decrement them itself: {ir}"
    );
}

#[test]
fn test_codegen_nominal_product_with_array_child_emits_drop_callback() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "nominal_product_array_child_drop");
    let _host = create_codegen_function(&codegen_context, "host");
    let mut env = CodegenEnv::new(true);
    env.adt_field_layouts.insert(
        String::from("Boxed"),
        vec![(
            String::from("items"),
            CoreType::Array(Box::new(CoreType::Int64)),
        )],
    );

    let constructor_expr = Expr::Constructor {
        callee: Box::new(ident(736, "Boxed")),
        fields: vec![crate::ast::ConstructorField {
            name: String::from("items"),
            value: Expr::Array {
                elements: vec![int_lit(737, 1), int_lit(738, 2), int_lit(739, 3)],
                span: test_span(),
                id: test_node_id(740),
            },
            span: test_span(),
        }],
        span: test_span(),
        id: test_node_id(741),
    };
    let nominal_type = CoreType::Generic {
        name: String::from("Boxed"),
        type_args: vec![],
    };

    let result = codegen_expression(
        &codegen_context,
        &mut env,
        &constructor_expr,
        Some(&nominal_type),
    );
    assert!(
        result.is_ok(),
        "nominal product with array child should codegen"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("@__opalescent_drop_children_Boxed") && ir.contains("@opal_rc_drop_child"),
        "nominal product with RC-bearing child should emit a dedicated child-drop callback: {ir}"
    );
    assert!(
        ir.contains("call i8* @opal_rc_alloc")
            && ir.contains(
                "bitcast (void (i8*, i8***, i64*, i64*)* @__opalescent_drop_children_Boxed to i8*)"
            ),
        "nominal product allocation should pass the child-drop callback to opal_rc_alloc: {ir}"
    );
    assert!(
        !ir.contains("call void @opal_rc_inc"),
        "a fresh array literal must transfer its reference without a retain: {ir}"
    );
}

#[test]
fn test_codegen_power_operator_int_computes_correct_value() {
    // Verify that the `^` (power) binary operator lowers to correct LLVM IR for integers.
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "power_int_test");
    let _function = create_codegen_function(&codegen_context, "power_int_fn");
    let mut env = CodegenEnv::new(false);

    // 2 ^ 10 — must produce a value (not an error)
    let expr = binary(9001, int_lit(9002, 2), BinaryOp::Power, int_lit(9003, 10));
    let result = codegen_expression(&codegen_context, &mut env, &expr, Some(&CoreType::Int64));
    assert!(
        result.is_ok(),
        "integer power expression 2^10 should lower successfully, got: {result:?}"
    );
}

#[test]
fn test_codegen_power_operator_float_computes_correct_value() {
    // Verify that the `^` operator lowers to `pow` intrinsic for float types.
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "power_float_test");
    let _function = create_codegen_function(&codegen_context, "power_float_fn");
    let mut env = CodegenEnv::new(false);

    // 2.0 ^ 3.0
    let expr = binary(
        9010,
        float_lit(9011, 2.0),
        BinaryOp::Power,
        float_lit(9012, 3.0),
    );
    let result = codegen_expression(&codegen_context, &mut env, &expr, Some(&CoreType::Float64));
    assert!(
        result.is_ok(),
        "float power expression 2.0^3.0 should lower successfully, got: {result:?}"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("llvm.pow"),
        "float power should emit llvm.pow intrinsic call in LLVM IR: {ir}"
    );
}

#[test]
fn test_codegen_div_euclid_operator() {
    // Verify that `div_euclid` binary operator lowers to correct LLVM IR.
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "div_euclid_test");
    let _function = create_codegen_function(&codegen_context, "div_euclid_fn");
    let mut env = CodegenEnv::new(false);

    // -7 div_euclid 2 should produce floor division (result = -4)
    let expr = binary(
        9020,
        int_lit(9021, -7),
        BinaryOp::DivEuclid,
        int_lit(9022, 2),
    );
    let result = codegen_expression(&codegen_context, &mut env, &expr, Some(&CoreType::Int64));
    assert!(
        result.is_ok(),
        "div_euclid expression should lower successfully, got: {result:?}"
    );
}

#[test]
fn test_codegen_mod_euclid_operator() {
    // Verify that `mod_euclid` binary operator lowers to always-positive remainder LLVM IR.
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "mod_euclid_test");
    let _function = create_codegen_function(&codegen_context, "mod_euclid_fn");
    let mut env = CodegenEnv::new(false);

    // -7 mod_euclid 2 should produce positive remainder (result = 1, since -7 = (-4)*2 + 1)
    let expr = binary(
        9030,
        int_lit(9031, -7),
        BinaryOp::ModEuclid,
        int_lit(9032, 2),
    );
    let result = codegen_expression(&codegen_context, &mut env, &expr, Some(&CoreType::Int64));
    assert!(
        result.is_ok(),
        "mod_euclid expression should lower successfully, got: {result:?}"
    );
}

#[test]
fn test_codegen_unsupported_expression_kind_error_message() {
    // Verify that unsupported expression kinds produce the correct error message (no "task 22").
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "unsupported_expr_test");
    let _function = create_codegen_function(&codegen_context, "unsupported_expr_fn");
    let mut env = CodegenEnv::new(false);

    // Expr::TypeOf is currently unsupported — hits the catch-all arm.
    let expr = Expr::TypeOf {
        expr: Box::new(int_lit(9100, 42)),
        span: test_span(),
        id: test_node_id(9101),
    };
    let result = codegen_expression(&codegen_context, &mut env, &expr, None);
    assert!(result.is_err(), "TypeOf expression should produce an error");
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("unsupported expression kind"),
        "error should say 'unsupported expression kind', got: {err_msg}"
    );
    assert!(
        !err_msg.contains("task 22"),
        "error must not reference 'task 22', got: {err_msg}"
    );
}

#[test]
fn test_codegen_cast_function_type_error_message() {
    // Verify that casting to a function type produces the correct error (no "task 22").
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "cast_fn_type_test");
    let _function = create_codegen_function(&codegen_context, "cast_fn_type_fn");
    let mut env = CodegenEnv::new(false);

    // Cast to a function type — unsupported as a cast target.
    let expr = Expr::Cast {
        expr: Box::new(int_lit(9110, 1)),
        target_type: Type::Function {
            is_async: false,
            parameters: Vec::new(),
            return_types: vec![Type::Basic {
                name: String::from("int64"),
                span: test_span(),
            }],
            errors: None,
            span: test_span(),
        },
        span: test_span(),
        id: test_node_id(9111),
    };
    let result = codegen_expression(&codegen_context, &mut env, &expr, None);
    assert!(
        result.is_err(),
        "cast to function type should produce an error"
    );
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("function and generic types cannot be cast targets"),
        "error should say 'function and generic types cannot be cast targets', got: {err_msg}"
    );
    assert!(
        !err_msg.contains("task 22"),
        "error must not reference 'task 22', got: {err_msg}"
    );
}

#[test]
fn test_codegen_cast_unknown_basic_type_error_message() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "cast_unknown_type_test");
    let _function = create_codegen_function(&codegen_context, "cast_unknown_type_fn");
    let mut env = CodegenEnv::new(false);

    let expr = cast(9_112, int_lit(9_113, 1), "nonexistent");
    let result = codegen_expression(&codegen_context, &mut env, &expr, None);
    assert!(
        result.is_err(),
        "cast to unknown basic type should produce an error"
    );

    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("unsupported type 'nonexistent'"),
        "error should say unsupported type for unknown cast targets, got: {err_msg}"
    );
}

#[test]
fn test_string_array_literal_does_not_emit_rc_child_hooks() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "string_array_literal_test");
    let _function = create_codegen_function(&codegen_context, "string_array_literal_fn");
    let mut env = CodegenEnv::new(false);

    let array_expr = Expr::Array {
        elements: vec![string_lit(9_090, "a"), string_lit(9_091, "b")],
        span: test_span(),
        id: test_node_id(9_092),
    };
    let result = codegen_expression(
        &codegen_context,
        &mut env,
        &array_expr,
        Some(&CoreType::Array(Box::new(CoreType::String))),
    );
    assert!(result.is_ok(), "string array literal should codegen");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("@opal_array_alloc"),
        "string array literal should still allocate payload-backed array storage: {ir}"
    );
    assert!(
        !ir.contains("@opal_array_drop_children") && !ir.contains("@opal_rc_inc"),
        "string array literal should not emit RC child-drop or retain hooks for static i8* string storage: {ir}"
    );
}

#[test]
fn test_codegen_identifier_backed_indexed_assignment_emits_array_clone_and_rebind() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "assign_indexed_array_test");
    let _function = create_codegen_function(&codegen_context, "assign_indexed_array_fn");
    let mut env = CodegenEnv::new(false);

    let array_let = Stmt::Let {
        binding: LetBinding {
            name: String::from("xs"),
            returned_label: None,
            type_annotation: Some(Type::Array {
                element_type: Box::new(Type::Basic {
                    name: String::from("int64"),
                    span: test_span(),
                }),
                span: test_span(),
            }),
            is_mutable: true,
            span: test_span(),
            id: test_node_id(9_120),
        },
        initializer: Some(Expr::Array {
            elements: vec![int_lit(9_121, 1), int_lit(9_122, 2), int_lit(9_123, 3)],
            span: test_span(),
            id: test_node_id(9_124),
        }),
        span: test_span(),
        id: test_node_id(9_125),
    };
    assert!(
        codegen_statement(&codegen_context, &mut env, &array_let).is_ok(),
        "mutable array let should codegen"
    );

    let stmt = Stmt::Assignment {
        target: Expr::Index {
            object: Box::new(ident(9_126, "xs")),
            index: Box::new(int_lit(9_127, 1)),
            span: test_span(),
            id: test_node_id(9_128),
        },
        value: int_lit(9_129, 9),
        span: test_span(),
        id: test_node_id(9_130),
    };
    let result = codegen_statement(&codegen_context, &mut env, &stmt);
    assert!(
        result.is_ok(),
        "identifier-backed index assignment should codegen"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("@opal_array_alloc")
            && ir.contains("@opal_array_len")
            && ir.contains("@opal_array_cap"),
        "indexed assignment should allocate a cloned payload and read payload len/cap: {ir}"
    );
    assert!(
        ir.contains("@opal_array_data") && ir.contains("@opal_array_bounds_error"),
        "indexed assignment should read payload data and emit bounds checks: {ir}"
    );
}

#[test]
fn test_rc_emitter_uniqueness_predicates_declare_runtime_helpers_once() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "rc_predicates_test");
    let _function = create_codegen_function(&codegen_context, "rc_predicates_fn");

    let i8_ptr_type = context.i8_type().ptr_type(AddressSpace::default());
    let pointer_alloca = codegen_context
        .builder
        .build_alloca(i8_ptr_type, "rc_obj")
        .expect("predicate test should allocate rc object storage");
    let pointer_value = codegen_context
        .builder
        .build_load(pointer_alloca, "rc_obj.load")
        .expect("predicate test should load rc object storage")
        .into_pointer_value();
    let emitter = crate::codegen::rc_emitter::RcEmitter::new(
        &codegen_context.builder,
        &codegen_context.module,
    );

    let unique_result = emitter.emit_is_unique(pointer_value);
    assert!(
        unique_result.is_ok(),
        "unique predicate emission should succeed"
    );
    let reuse_result = emitter.emit_is_reuse_eligible(pointer_value);
    assert!(
        reuse_result.is_ok(),
        "reuse-eligibility predicate emission should succeed"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("@opal_rc_is_unique") && ir.contains("@opal_rc_is_reuse_eligible"),
        "RC predicate emission should declare both runtime helpers: {ir}"
    );
    assert_eq!(
        ir.matches("@opal_rc_is_unique").count(),
        2,
        "unique helper should appear once as declaration and once as call site in IR: {ir}"
    );
    assert_eq!(
        ir.matches("@opal_rc_is_reuse_eligible").count(),
        2,
        "reuse helper should appear once as declaration and once as call site in IR: {ir}"
    );
}

#[test]
fn test_codegen_assignment_non_identifier_target_error_message() {
    // Verify that assigning to a non-identifier produces the correct error (no "task 22").
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "assign_non_ident_test");
    let _function = create_codegen_function(&codegen_context, "assign_non_ident_fn");
    let mut env = CodegenEnv::new(false);

    // Assignment where the target is a literal (not an identifier) — must error.
    let stmt = Stmt::Assignment {
        target: int_lit(9120, 99),
        value: int_lit(9121, 1),
        span: test_span(),
        id: test_node_id(9122),
    };
    let result = codegen_statement(&codegen_context, &mut env, &stmt);
    assert!(
        result.is_err(),
        "assignment to non-identifier should produce an error"
    );
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains(
            "assignment target must be an identifier or identifier-backed index expression"
        ),
        "error should mention identifier-only supported assignment targets, got: {err_msg}"
    );
    assert!(
        !err_msg.contains("task 22"),
        "error must not reference 'task 22', got: {err_msg}"
    );
}

#[test]
fn test_codegen_unsupported_let_type_annotation_error_message() {
    // Verify that a let binding with a function-type annotation produces the correct error.
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "unsupported_let_type_test");
    let _function = create_codegen_function(&codegen_context, "unsupported_let_type_fn");
    let mut env = CodegenEnv::new(false);

    // Let binding with a function-type annotation — not supported for let bindings.
    let stmt = Stmt::Let {
        binding: LetBinding {
            name: String::from("callback"),
            returned_label: None,
            type_annotation: Some(Type::Function {
                is_async: false,
                parameters: vec![Type::Basic {
                    name: String::from("int64"),
                    span: test_span(),
                }],
                return_types: vec![Type::Basic {
                    name: String::from("int64"),
                    span: test_span(),
                }],
                errors: None,
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(9130),
        },
        initializer: Some(int_lit(9131, 0)),
        span: test_span(),
        id: test_node_id(9132),
    };
    let result = codegen_statement(&codegen_context, &mut env, &stmt);
    assert!(
        result.is_err(),
        "let with function-type annotation should produce an error"
    );
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("unsupported type annotation in let binding"),
        "error should say 'unsupported type annotation in let binding', got: {err_msg}"
    );
    assert!(
        !err_msg.contains("task 22"),
        "error must not reference 'task 22', got: {err_msg}"
    );
}

#[test]
fn test_codegen_string_is_comparison_emits_strcmp() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "str_is_cmp");
    let _function = create_codegen_function(&codegen_context, "str_is_cmp_fn");
    let mut env = CodegenEnv::new(true);

    let x_binding = Stmt::Let {
        binding: LetBinding {
            name: String::from("x"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("string"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(9200),
        },
        initializer: Some(string_lit(9201, "hello")),
        span: test_span(),
        id: test_node_id(9202),
    };
    let binding_result = codegen_statement(&codegen_context, &mut env, &x_binding);
    assert!(
        binding_result.is_ok(),
        "string let binding should lower before is comparison"
    );

    let is_expr = binary(
        9203,
        ident(9204, "x"),
        BinaryOp::Is,
        string_lit(9205, "hello"),
    );
    let result = codegen_expression(
        &codegen_context,
        &mut env,
        &is_expr,
        Some(&CoreType::String),
    );
    assert!(
        result.is_ok(),
        "string is comparison should lower successfully"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("strcmp"),
        "is operator on string should lower to strcmp in LLVM IR: {ir}"
    );
}

#[test]
fn test_codegen_string_is_not_comparison_emits_strcmp() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "str_is_not_cmp");
    let _function = create_codegen_function(&codegen_context, "str_is_not_cmp_fn");
    let mut env = CodegenEnv::new(true);

    let x_binding = Stmt::Let {
        binding: LetBinding {
            name: String::from("x"),
            returned_label: None,
            type_annotation: Some(Type::Basic {
                name: String::from("string"),
                span: test_span(),
            }),
            is_mutable: false,
            span: test_span(),
            id: test_node_id(9210),
        },
        initializer: Some(string_lit(9211, "hello")),
        span: test_span(),
        id: test_node_id(9212),
    };
    let binding_result = codegen_statement(&codegen_context, &mut env, &x_binding);
    assert!(
        binding_result.is_ok(),
        "string let binding should lower before is not comparison"
    );

    let is_not_expr = binary(
        9213,
        ident(9214, "x"),
        BinaryOp::IsNot,
        string_lit(9215, "hello"),
    );
    let result = codegen_expression(
        &codegen_context,
        &mut env,
        &is_not_expr,
        Some(&CoreType::String),
    );
    assert!(
        result.is_ok(),
        "string is not comparison should lower successfully"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("strcmp"),
        "is not operator on string should lower to strcmp in LLVM IR: {ir}"
    );
    assert!(
        ir.contains("icmp ne"),
        "is not operator on string should lower to icmp ne in LLVM IR: {ir}"
    );
}

#[test]
fn test_codegen_function_pointer_is_comparison_emits_icmp() {
    use inkwell::AddressSpace;

    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "fn_ptr_is_cmp");
    let _function = create_codegen_function(&codegen_context, "fn_ptr_is_cmp_fn");
    let mut env = CodegenEnv::new(true);

    let i8_ptr_type = context.i8_type().ptr_type(AddressSpace::default());
    let f1_alloca = codegen_context
        .builder
        .build_alloca(i8_ptr_type, "f1")
        .expect("function-pointer is-comparison test should allocate storage for f1");
    env.variables.insert(
        String::from("f1"),
        VariableBinding {
            alloca: f1_alloca,
            core_type: CoreType::Function {
                generic_params: Vec::new(),
                parameters: Vec::new(),
                return_types: vec![CoreType::Unit],
                error_types: Vec::new(),
            },
            length: None,
            capacity: None,
            is_mutable: false,
        },
    );

    let f2_alloca = codegen_context
        .builder
        .build_alloca(i8_ptr_type, "f2")
        .expect("function-pointer is-comparison test should allocate storage for f2");
    env.variables.insert(
        String::from("f2"),
        VariableBinding {
            alloca: f2_alloca,
            core_type: CoreType::Function {
                generic_params: Vec::new(),
                parameters: Vec::new(),
                return_types: vec![CoreType::Unit],
                error_types: Vec::new(),
            },
            length: None,
            capacity: None,
            is_mutable: false,
        },
    );

    let is_expr = binary(9220, ident(9221, "f1"), BinaryOp::Is, ident(9222, "f2"));
    let result = codegen_expression(
        &codegen_context,
        &mut env,
        &is_expr,
        Some(&CoreType::Function {
            generic_params: Vec::new(),
            parameters: Vec::new(),
            return_types: vec![CoreType::Unit],
            error_types: Vec::new(),
        }),
    );
    assert!(
        result.is_ok(),
        "function pointer is comparison should lower successfully"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("icmp eq"),
        "is operator on function pointer should lower to icmp eq in LLVM IR: {ir}"
    );
    assert!(
        !ir.contains("strcmp"),
        "is operator on function pointer should NOT use strcmp: {ir}"
    );
}

#[test]
fn test_codegen_function_pointer_is_not_comparison_emits_icmp() {
    use inkwell::AddressSpace;

    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "fn_ptr_is_not_cmp");
    let _function = create_codegen_function(&codegen_context, "fn_ptr_is_not_cmp_fn");
    let mut env = CodegenEnv::new(true);

    let i8_ptr_type = context.i8_type().ptr_type(AddressSpace::default());
    let f1_alloca = codegen_context
        .builder
        .build_alloca(i8_ptr_type, "f1")
        .expect("function-pointer non-comparison test should allocate storage for f1");
    env.variables.insert(
        String::from("f1"),
        VariableBinding {
            alloca: f1_alloca,
            core_type: CoreType::Function {
                generic_params: Vec::new(),
                parameters: Vec::new(),
                return_types: vec![CoreType::Unit],
                error_types: Vec::new(),
            },
            length: None,
            capacity: None,
            is_mutable: false,
        },
    );

    let f2_alloca = codegen_context
        .builder
        .build_alloca(i8_ptr_type, "f2")
        .expect("function-pointer non-comparison test should allocate storage for f2");
    env.variables.insert(
        String::from("f2"),
        VariableBinding {
            alloca: f2_alloca,
            core_type: CoreType::Function {
                generic_params: Vec::new(),
                parameters: Vec::new(),
                return_types: vec![CoreType::Unit],
                error_types: Vec::new(),
            },
            length: None,
            capacity: None,
            is_mutable: false,
        },
    );

    let is_not_expr = binary(9230, ident(9231, "f1"), BinaryOp::IsNot, ident(9232, "f2"));
    let result = codegen_expression(
        &codegen_context,
        &mut env,
        &is_not_expr,
        Some(&CoreType::Function {
            generic_params: Vec::new(),
            parameters: Vec::new(),
            return_types: vec![CoreType::Unit],
            error_types: Vec::new(),
        }),
    );
    assert!(
        result.is_ok(),
        "function pointer is not comparison should lower successfully"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("icmp ne"),
        "is not operator on function pointer should lower to icmp ne in LLVM IR: {ir}"
    );
    assert!(
        !ir.contains("strcmp"),
        "is not operator on function pointer should NOT use strcmp: {ir}"
    );
}

// -----------------------------------------------------------------------------
// Bytes stdlib codegen tests.
//
// Pin down the LLVM declarations emitted when importing the `Bytes` and
// `StringBuilder` stdlib surface. The runtime representation of both opaque
// handles is a heap pointer (`i8*`); fallible operations use `{value, err_ptr}`
// structs identical in shape to the existing parse helpers.
// -----------------------------------------------------------------------------

#[test]
fn codegen_explicit_new_bytes_lowers_to_bytes_new() {
    let source = "
##
    Description: Entry function validates explicitly typed new Bytes lowering
##
entry main = f(): void => {
    let buffer: Bytes = new Bytes
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "explicit new Bytes should compile without codegen errors"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare i8* @bytes_new()"),
        "explicit new Bytes should emit declare i8* @bytes_new(): {ir}"
    );
    assert!(
        ir.contains("call i8* @bytes_new()"),
        "explicit new Bytes should lower to call i8* @bytes_new(): {ir}"
    );
}

#[test]
fn codegen_inferred_new_bytes_lowers_to_bytes_new() {
    let source = "
##
    Description: Entry function validates inferred new Bytes lowering
##
entry main = f(): void => {
    let buffer = new Bytes
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "inferred new Bytes should compile without codegen errors"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare i8* @bytes_new()"),
        "inferred new Bytes should emit declare i8* @bytes_new(): {ir}"
    );
    assert!(
        ir.contains("call i8* @bytes_new()"),
        "inferred new Bytes should lower to call i8* @bytes_new(): {ir}"
    );
}

#[test]
fn codegen_new_string_builder_and_helpers_emit_expected_abi_declarations() {
    let source = "
import string_builder_push, string_builder_finish from standard

##
    Description: Entry function validates StringBuilder propertyless constructor lowering
##
entry main = f(): void errors BuilderFinishedError, AllocationFailureError => {
    let builder: StringBuilder = new StringBuilder
    propagate string_builder_push(builder, 'abc')
    let rendered = propagate string_builder_finish(builder)
    print(rendered)
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "StringBuilder declarations should compile without errors: {module_result:?}"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare i8* @string_builder_new()"),
        "new StringBuilder should emit declare i8* @string_builder_new(): {ir}"
    );
    assert!(
        ir.contains("call i8* @string_builder_new()"),
        "new StringBuilder should lower to call i8* @string_builder_new(): {ir}"
    );
    assert!(
        ir.contains("declare { i8*, i8* } @string_builder_push(i8*, i8*)")
            || ir.contains(
                "declare void @string_builder_push({ i8*, i8* }* sret({ i8*, i8* }), i8*, i8*)"
            ),
        "string_builder_push should declare with the two-field void error ABI: {ir}"
    );
    assert!(
        ir.contains("declare { i8*, i8* } @string_builder_finish(i8*)")
            || ir.contains(
                "declare void @string_builder_finish({ i8*, i8* }* sret({ i8*, i8* }), i8*)"
            ),
        "string_builder_finish should declare with the two-field string error ABI: {ir}"
    );
}

#[test]
fn codegen_stdout_text_functions_emit_void_error_abi_declarations() {
    let source = "
import print_text_sync, flush_standard_output_sync from standard

##
    Description: Entry function guards stdout text APIs to pin void error ABI lowering
##
let write_stdout = f(): void errors WriteFailureError, FlushFailureError, SinkClosedError =>
    propagate print_text_sync('abc')
    return propagate flush_standard_output_sync()

##
    Description: Entry function keeps stdout text declaration test runnable
##
entry main = f(): void => {
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "stdout text declarations should compile without errors: {module_result:?}"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare { i8*, i8* } @print_text_sync(i8*)")
            || ir.contains("declare void @print_text_sync({ i8*, i8* }* sret({ i8*, i8* }), i8*)"),
        "print_text_sync should declare with the two-field void error ABI: {ir}"
    );
    assert!(
        ir.contains("declare { i8*, i8* } @flush_standard_output_sync()")
            || ir.contains(
                "declare void @flush_standard_output_sync({ i8*, i8* }* sret({ i8*, i8* }) )"
            )
            || ir.contains(
                "declare void @flush_standard_output_sync({ i8*, i8* }* sret({ i8*, i8* }))"
            ),
        "flush_standard_output_sync should declare with the two-field void error ABI: {ir}"
    );
}

#[test]
fn codegen_sleep_ms_sync_emits_void_error_abi_declaration() {
    let source = "
import sleep_ms_sync from standard

##
    Description: Entry function guards sleep_ms_sync to pin void error ABI lowering
##
let wait_once = f(): void errors InvalidDurationError =>
    return propagate sleep_ms_sync(50)

##
    Description: Entry function keeps sleep_ms_sync declaration test runnable
##
entry main = f(): void => {
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "sleep_ms_sync declarations should compile without errors: {module_result:?}"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare { i8*, i8* } @sleep_ms_sync(i32)")
            || ir.contains("declare void @sleep_ms_sync({ i8*, i8* }* sret({ i8*, i8* }), i32)"),
        "sleep_ms_sync should declare with the two-field void error ABI: {ir}"
    );
}

#[test]
fn codegen_new_frameclock_uses_registered_runtime_symbol() {
    let source = "
import frame_clock_wait_next_sync from standard

##
    Description: Entry function should lower registered fallible constructors through frame_clock_new
##
let wait_ten_frames = f(): void errors InvalidFrameRateError =>
    let clock = propagate new FrameClock:
        frames_per_second: 30
    return propagate frame_clock_wait_next_sync(clock)

##
    Description: Entry function keeps frame clock declaration test runnable
##
entry main = f(): void => {
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "registered fallible FrameClock constructors should compile for codegen lowering: {module_result:?}"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare { i8*, i8* } @frame_clock_new(i32)")
            || ir.contains("declare void @frame_clock_new({ i8*, i8* }* sret({ i8*, i8* }), i32)"),
        "registered fallible constructor lowering should reuse frame_clock_new: {ir}"
    );
}

#[test]
fn codegen_fallible_constructor_alias_name_uses_canonical_registry_entry() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "fallible_constructor_alias");
    let _function = create_codegen_function(&codegen_context, "fallible_constructor_alias_fn");
    let mut env = CodegenEnv::new(true);
    env.imported_signatures.insert(
        String::from("FrameClockAlias"),
        CoreType::Generic {
            name: String::from("FrameClock"),
            type_args: vec![],
        },
    );

    let constructor_expr = Expr::Constructor {
        callee: Box::new(ident(9_701, "FrameClockAlias")),
        fields: vec![crate::ast::ConstructorField {
            name: String::from("frames_per_second"),
            value: int_lit(9_702, 24),
            span: test_span(),
        }],
        span: test_span(),
        id: test_node_id(9_703),
    };

    let result = codegen_expression(&codegen_context, &mut env, &constructor_expr, None);
    assert!(
        result.is_ok(),
        "imported alias should lower through the canonical frame_clock_new registry entry: {result:?}"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("declare { i8*, i8* } @frame_clock_new(i32)")
            || ir.contains("declare void @frame_clock_new({ i8*, i8* }* sret({ i8*, i8* }), i32)"),
        "canonical constructor lookup should reuse frame_clock_new: {ir}"
    );
}

#[test]
fn codegen_fallible_constructor_test_second_entry_uses_registry_path() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "fallible_constructor_second_entry");
    let _function =
        create_codegen_function(&codegen_context, "fallible_constructor_second_entry_fn");
    let mut env = CodegenEnv::new(true);

    let constructor_expr = Expr::Constructor {
        callee: Box::new(ident(9_701, "TestFrameClock")),
        fields: vec![crate::ast::ConstructorField {
            name: String::from("seed"),
            value: int_lit(9_702, 11),
            span: test_span(),
        }],
        span: test_span(),
        id: test_node_id(9_703),
    };

    let result = codegen_expression(&codegen_context, &mut env, &constructor_expr, None);
    assert!(
        result.is_ok(),
        "registered test fallible constructor should lower in codegen path: {result:?}"
    );

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("declare { i8*, i8* } @test_frame_clock_new(i32)")
            || ir.contains(
                "declare void @test_frame_clock_new({ i8*, i8* }* sret({ i8*, i8* }), i32)"
            ),
        "registered test constructor lowering should use test_frame_clock_new: {ir}"
    );
}

#[test]
fn codegen_frame_clock_functions_emit_handle_and_void_error_abi_declarations() {
    let source = "
import frame_clock_new, frame_clock_wait_next_sync from standard

##
    Description: Entry function guards frame clock APIs to pin handle and error ABI lowering
##
let wait_ten_frames = f(): void errors InvalidFrameRateError =>
    let clock = propagate frame_clock_new(30)
    return propagate frame_clock_wait_next_sync(clock)

##
    Description: Entry function keeps frame clock declaration test runnable
##
entry main = f(): void => {
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "frame clock declarations should compile without errors: {module_result:?}"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare { i8*, i8* } @frame_clock_new(i32)")
            || ir.contains("declare void @frame_clock_new({ i8*, i8* }* sret({ i8*, i8* }), i32)"),
        "frame_clock_new should declare with the two-field pointer error ABI: {ir}"
    );
    assert!(
        ir.contains("declare { i8*, i8* } @frame_clock_wait_next_sync(i8*)")
            || ir.contains(
                "declare void @frame_clock_wait_next_sync({ i8*, i8* }* sret({ i8*, i8* }), i8*)"
            ),
        "frame_clock_wait_next_sync should declare with the two-field void error ABI: {ir}"
    );
}

#[test]
fn codegen_stdout_writer_functions_emit_handle_and_void_error_abi_declarations() {
    let source = "
import stdout_writer, writer_write_sync, writer_flush_sync from standard

##
    Description: Entry function guards stdout writer APIs to pin handle and error ABI lowering
##
let write_via_writer = f(): void errors StandardOutputHandleError, WriteFailureError, FlushFailureError, SinkClosedError =>
    let writer = propagate stdout_writer()
    propagate writer_write_sync(writer, 'frame')
    return propagate writer_flush_sync(writer)

##
    Description: Entry function keeps stdout writer declaration test runnable
##
entry main = f(): void => {
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "stdout writer declarations should compile without errors: {module_result:?}"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare { i8*, i8* } @stdout_writer()")
            || ir.contains("declare { ptr, ptr } @stdout_writer()"),
        "stdout_writer should declare with the handle result wrapper: {ir}"
    );
    assert!(
        ir.contains("declare { i8*, i8* } @writer_write_sync(i8*, i8*)")
            || ir.contains(
                "declare void @writer_write_sync({ i8*, i8* }* sret({ i8*, i8* }), i8*, i8*)"
            ),
        "writer_write_sync should declare with the two-field void error ABI: {ir}"
    );
    assert!(
        ir.contains("declare { i8*, i8* } @writer_flush_sync(i8*)")
            || ir
                .contains("declare void @writer_flush_sync({ i8*, i8* }* sret({ i8*, i8* }), i8*)"),
        "writer_flush_sync should declare with the two-field void error ABI: {ir}"
    );
}

#[test]
fn codegen_terminal_functions_emit_handle_boolean_and_void_error_abi_declarations() {
    let source = "
import stdout_terminal, terminal_supports_ansi, terminal_clear_screen_on_sync, terminal_move_cursor_on_sync, terminal_draw_rows_sync, terminal_clear_screen_sync, terminal_move_cursor_sync from standard

##
    Description: Entry function guards terminal APIs to pin handle, bool, and error ABI lowering
##
let draw_frame = f(): void errors StandardOutputHandleError, StandardOutputCapabilityError, TerminalWriteFailureError, InvalidCursorPositionError, SinkClosedError =>
    let terminal = propagate stdout_terminal()
    let supports = propagate terminal_supports_ansi(terminal)
    if supports:
        propagate terminal_clear_screen_on_sync(terminal)
    propagate terminal_move_cursor_on_sync(terminal, 0, 0)
    propagate terminal_draw_rows_sync(terminal, ['##', '..'])
    propagate terminal_clear_screen_sync()
    return propagate terminal_move_cursor_sync(0, 0)

##
    Description: Entry function keeps terminal declaration test runnable
##
entry main = f(): void => {
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "terminal declarations should compile without errors: {module_result:?}"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare { i8*, i8* } @stdout_terminal()")
            || ir.contains("declare { ptr, ptr } @stdout_terminal()"),
        "stdout_terminal should declare with the handle result wrapper: {ir}"
    );
    assert!(
        ir.contains("declare { i8, i8* } @terminal_supports_ansi(i8*)")
            || ir.contains("declare { i8, ptr } @terminal_supports_ansi(ptr)"),
        "terminal_supports_ansi should declare with the boolean result wrapper: {ir}"
    );
    assert!(
        ir.contains("declare { i8*, i8* } @terminal_clear_screen_on_sync(i8*)")
            || ir.contains(
                "declare void @terminal_clear_screen_on_sync({ i8*, i8* }* sret({ i8*, i8* }), i8*)"
            ),
        "terminal_clear_screen_on_sync should declare with the two-field void error ABI: {ir}"
    );
    assert!(
        ir.contains("declare { i8*, i8* } @terminal_move_cursor_on_sync(i8*, i32, i32)")
            || ir.contains(
                "declare void @terminal_move_cursor_on_sync({ i8*, i8* }* sret({ i8*, i8* }), i8*, i32, i32)"
            ),
        "terminal_move_cursor_on_sync should declare with the two-field void error ABI: {ir}"
    );
    assert!(
        ir.contains("declare { i8*, i8* } @terminal_draw_rows_sync(i8*, i8**, i64)")
            || ir.contains(
                "declare void @terminal_draw_rows_sync({ i8*, i8* }* sret({ i8*, i8* }), i8*, i8**, i64)"
            ),
        "terminal_draw_rows_sync should declare with the array-accepting void error ABI: {ir}"
    );
    assert!(
        ir.contains("declare { i8*, i8* } @terminal_clear_screen_sync()")
            || ir.contains(
                "declare void @terminal_clear_screen_sync({ i8*, i8* }* sret({ i8*, i8* }))"
            ),
        "terminal_clear_screen_sync should declare with the two-field void error ABI: {ir}"
    );
    assert!(
        ir.contains("declare { i8*, i8* } @terminal_move_cursor_sync(i32, i32)")
            || ir.contains(
                "declare void @terminal_move_cursor_sync({ i8*, i8* }* sret({ i8*, i8* }), i32, i32)"
            ),
        "terminal_move_cursor_sync should declare with the two-field void error ABI: {ir}"
    );
}

#[test]
fn codegen_inferred_new_bytes_member_access_uses_bytes_type() {
    let source = "
##
    Description: Entry function validates inferred new Bytes member access typing
##
entry main = f(): void => {
    let buffer = new Bytes
    let len: int32 = buffer.length
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "inferred new Bytes member access should compile without codegen errors"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare i32 @bytes_length(i8*)"),
        "inferred new Bytes member access should emit i32 bytes_length declaration: {ir}"
    );
    assert!(
        ir.contains("call i32 @bytes_length(i8*"),
        "inferred new Bytes member access should lower to i32 bytes_length call: {ir}"
    );
}

#[test]
fn legacy_bytes_new_codegen_still_calls_bytes_new() {
    let source = "
import bytes_new from standard

##
    Description: Entry function validates bytes_new declaration emission
##
entry main = f(): void => {
    let buffer: Bytes = bytes_new()
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "imported bytes_new should compile without errors"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare i8* @bytes_new()"),
        "import bytes_new from standard should emit declare i8* @bytes_new(): {ir}"
    );
    assert!(
        ir.contains("call i8* @bytes_new()"),
        "bytes_new() should continue lowering to call i8* @bytes_new(): {ir}"
    );
}

#[test]
fn test_import_bytes_length_emits_i32_return() {
    let source = "
import bytes_new from standard

##
    Description: Entry function validates bytes .length member lowering
##
entry main = f(): void => {
    let buffer: Bytes = bytes_new()
    let len: int32 = buffer.length
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "bytes .length member access should compile without errors"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare i32 @bytes_length(i8*)"),
        "bytes_length should declare as 'i32 @bytes_length(i8*)': {ir}"
    );
    assert!(
        ir.contains("call i32 @bytes_length(i8*"),
        "bytes .length member should lower to call i32 @bytes_length(i8*): {ir}"
    );
}

#[test]
fn test_import_bytes_to_hex_emits_string_return() {
    let source = "
import bytes_new, bytes_to_hex from standard

##
    Description: Entry function validates bytes_to_hex declaration shape
##
entry main = f(): void => {
    let buffer: Bytes = bytes_new()
    let hex: string = bytes_to_hex(buffer)
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "imported bytes_to_hex should compile without errors"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare i8* @bytes_to_hex(i8*)"),
        "bytes_to_hex should declare as 'i8* @bytes_to_hex(i8*)': {ir}"
    );
}

#[test]
fn test_string_length_member_emits_i64_return() {
    let source = "
##
    Description: Entry function validates string .length member lowering
##
entry main = f(): void => {
    let message = 'hello'
    let len: int64 = message.length
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "string .length member access should compile without errors"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare i64 @string_length(i8*)"),
        "string_length should declare as 'i64 @string_length(i8*)': {ir}"
    );
    assert!(
        ir.contains("call i64 @string_length(i8*"),
        "string .length member should lower to call i64 @string_length(i8*): {ir}"
    );
}

#[test]
fn string_indexing() {
    test_string_indexing_lowering_emits_runtime_helper();
}

#[test]
fn test_string_indexing_lowering_emits_runtime_helper() {
    let source = "
import print from standard

##
    Description: Entry function validates string at lowering
##
entry main = f(): void errors IndexOutOfBoundsError => {
    let message = 'hé🙂'
    let first: string = propagate message.at(0)
    let middle: string = propagate message.at(1)
    let last: string = propagate message.at(message.length - 1)
    print('{first}{middle}{last}')
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "string .at(...) should compile and lower both message.at(0) and message.at(message.length - 1): {module_result:?}"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare i8* @string_index(i8*, i64)"),
        "string .at(...) lowering should declare string_index as 'i8* @string_index(i8*, i64)': {ir}"
    );
    assert!(
        ir.contains("call i8* @string_index(i8*"),
        "string .at(...) lowering should emit calls to the runtime string_index helper: {ir}"
    );
    assert!(
        ir.contains("call i64 @string_length(i8*"),
        "last-character .at(...) lowering should continue to use string_length scalar semantics: {ir}"
    );
    assert!(
        !ir.contains("@opal_runtime_string_index_span_start")
            && !ir.contains("@opal_runtime_string_index_span_len")
            && !ir.contains("@opal_runtime_string_index_source_path")
            && !ir.contains("@opal_runtime_string_index_source_text"),
        "string .at(...) success lowering should not rely on legacy runtime trap metadata globals: {ir}"
    );
    assert!(
        ir.contains("IndexOutOfBoundsError")
            && ir.contains("extractvalue { i8*, i8* }")
            && ir.contains("propagate.is_err"),
        "string .at(...) success lowering should thread IndexOutOfBoundsError through the error ABI with propagate checks: {ir}"
    );
}

#[test]
fn test_string_at_lowering_uses_error_abi_without_trap_metadata() {
    let source = "
import print from standard

##
    Description: Entry function validates string .at(...) success and OOB lowering through guard/error ABI paths
##
entry main = f(): void => {
    let message = 'hé🙂'
    let first: string = guard message.at(0) into scalar: string else 'fallback-first'
    let dynamic_index: int64 = 1
    let middle: string = guard message.at(dynamic_index) into scalar: string else 'fallback-middle'
    let last: string = guard message.at(message.length - 1) into scalar: string else 'fallback-last'
    let one_past_end: string = guard message.at(message.length) into scalar: string else 'oob'
    let negative: string = guard message.at(-1) into scalar: string else 'negative-oob'
    let empty = ''
    let empty_zero: string = guard empty.at(0) into scalar: string else 'empty-oob'
    print('{first}{middle}{last}{one_past_end}{negative}{empty_zero}')
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "string .at(...) lowering should compile through guard/error ABI success and OOB paths: {module_result:?}"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare i8* @string_index(i8*, i64)"),
        "string .at(...) lowering should still reuse the Unicode-scalar string_index helper for successful reads: {ir}"
    );
    assert!(
        ir.contains("call i8* @string_index(i8*"),
        "string .at(...) lowering should emit string_index calls for successful reads: {ir}"
    );
    assert!(
        ir.contains("call i64 @string_length(i8*"),
        "string .at(...) lowering should still consult string_length for last-index and one-past-end checks: {ir}"
    );
    assert!(
        !ir.contains("@opal_runtime_string_index_span_start")
            && !ir.contains("@opal_runtime_string_index_span_len")
            && !ir.contains("@opal_runtime_string_index_source_path")
            && !ir.contains("@opal_runtime_string_index_source_text"),
        "string .at(...) should lower through the error ABI instead of trap-only runtime span metadata globals: {ir}"
    );
    assert!(
        !ir.contains("@opal_array_bounds_error") && !ir.contains("llvm.trap"),
        "string .at(...) should return IndexOutOfBoundsError through the Opalescent error ABI instead of trap-based bounds failures: {ir}"
    );
}

#[test]
fn test_array_at_lowering_is_compiler_lowered_without_generic_array_at_abi() {
    let source = "
import print from standard

##
    Description: Entry function validates array .at(...) success and OOB lowering without a generic array_at<T> ABI
##
entry main = f(): void => {
    let values: int32[] = [10 as int32, 20 as int32, 30 as int32]
    let first: int32 = guard values.at(0) into value: int32 else -1 as int32
    let dynamic_index: int64 = 1
    let middle: int32 = guard values.at(dynamic_index) into value: int32 else -1 as int32
    let last: int32 = guard values.at(values.length - 1) into value: int32 else -1 as int32
    let one_past_end: int32 = guard values.at(values.length) into value: int32 else -1 as int32
    let negative: int32 = guard values.at(-1) into value: int32 else -1 as int32
    let empty: int32[] = []
    let empty_zero: int32 = guard empty.at(0) into value: int32 else -1 as int32
    print('{first},{middle},{last},{one_past_end},{negative},{empty_zero}')
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "array .at(...) lowering should compile through guard/error ABI success and OOB paths: {module_result:?}"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("@opal_array_len") && ir.contains("@opal_array_data"),
        "array .at(...) should be compiler-lowered with payload length/data access instead of a black-box ABI helper: {ir}"
    );
    assert!(
        !ir.contains("@array_at")
            && !ir.contains("@opal_array_bounds_error")
            && !ir.contains("llvm.trap"),
        "array .at(...) should not declare a generic array_at<T> ABI or trap-based bounds path; it must lower through the Opalescent error ABI: {ir}"
    );
}

#[test]
fn test_array_insert_allocation_failure_lowers_to_error_abi() {
    let source = "
import print from standard

##
    Description: Entry function validates array insert allocation failure lowering uses error ABI.
##
entry main = f(): void errors IndexOutOfBoundsError, AllocationFailureError => {
    let values: int32[] = [1 as int32, 2 as int32]
    let updated = propagate values.insert(1 as int64, 9 as int32)
    print('{updated.length}')
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "array insert lowering should compile: {module_result:?}"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("AllocationFailureError"),
        "array insert should materialize AllocationFailureError for allocation failure: {ir}"
    );
    assert!(
        !ir.contains("insert array allocation failed"),
        "array insert allocation failure should return through the error ABI instead of trapping: {ir}"
    );
}

#[test]
fn test_array_remove_string_retains_only_after_result_allocation() {
    let source = "
import print from standard

##
    Description: An owned string result does not require an additional allocation.
##
entry main = f(): void errors IndexOutOfBoundsError, AllocationFailureError =>
    let values: string[] = ['alpha', 'beta']
    let updated, removed = propagate values.remove_at(0 as int64)
    print('{updated.length}:{removed}')
    return void
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "array remove_at string lowering should compile: {module_result:?}"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        !ir.contains("array.remove_at.duplicate")
            && ir.contains("array.remove_at.removed.string.retain"),
        "the removed string should transfer an independent reference without being duplicated: {ir}"
    );
    let allocation_error_block = ir
        .split("\narray.remove_at.alloc.error.")
        .nth(1)
        .and_then(|block| block.split("\n\n").next());
    assert!(
        allocation_error_block.is_some_and(|block| !block.contains("opal_string_retain"))
            && ir.contains("AllocationFailureError"),
        "a failed result allocation must not take ownership of the removed string: {ir}"
    );
    assert!(
        !ir.contains("remove_at array allocation failed"),
        "array remove_at allocation failure should return through the error ABI instead of trapping: {ir}"
    );
}

#[test]
fn test_array_length_member_emits_i64_return() {
    let source = "
##
    Description: Entry function validates array .length member lowering
##
entry main = f(): void => {
    let values = ['a', 'b', 'c']
    let len: int64 = values.length
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "array .length member access should compile without errors"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare i64 @opal_array_len(i8*)"),
        "array .length lowering should declare opal_array_len for payload-header length reads: {ir}"
    );
    assert!(
        ir.contains("call i64 @opal_array_len(i8* %values.array.load."),
        "array literal .length should lower to an opal_array_len payload-header read: {ir}"
    );
}

#[test]
fn codegen_guard_shorthand_does_not_register_underscore_metadata() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "guard_stmt_shorthand_no_metadata");
    let _function =
        create_codegen_function(&codegen_context, "guard_stmt_shorthand_no_metadata_fn");
    let mut env = CodegenEnv::new(true);

    let stmt = Stmt::Guard {
        expression: Box::new(call_expr(
            9700,
            ident(9701, "read_lines_sync"),
            vec![call_expr(
                9702,
                ident(9703, "path_from"),
                vec![string_lit(9704, "/tmp/sample.txt")],
            )],
        )),
        success_binding: None,
        success_binding_type: None,
        success_binding_is_mutable: false,
        success_bindings: vec![],
        error_binding: String::from("err"),
        else_body: Box::new(Stmt::Return {
            values: vec![labeled_value(9705, "", void_lit(9706))],
            span: test_span(),
            id: test_node_id(9707),
        }),
        span: test_span(),
        id: test_node_id(9708),
    };

    let result = codegen_statement(&codegen_context, &mut env, &stmt);
    assert!(
        result.is_ok(),
        "guard shorthand statement codegen should succeed without creating success binding metadata"
    );
    assert!(
        !env.variables.contains_key("_len"),
        "guard shorthand should not register synthesized '_len' metadata variable"
    );
    assert!(
        !env.variables.contains_key("_cap"),
        "guard shorthand should not register synthesized '_cap' metadata variable"
    );
}

#[test]
fn test_guard_bound_read_lines_length_emits_count_extract_and_runtime_call() {
    let source = "
import path_from, read_lines_sync from standard

##
    Description: Entry function validates guard-bound read_lines length lowering
##
entry main = f(): void errors FileNotFoundError, PermissionDeniedError, ReadFailureError, IsADirectoryError, InvalidPathError, InvalidUtf8Error =>
    guard read_lines_sync(path_from('/tmp/sample.txt')) into lines else err =>
        print(err)
        propagate err
    let len: int64 = lines.length
    return void
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "guard-bound read_lines .length source should compile without errors: {module_result:?}"
    );
    let Ok(module) = module_result else {
        return;
    };
    let verification = module.verify();
    assert!(
        verification.is_ok(),
        "module containing guard-bound read_lines .length should verify: {verification:?}"
    );
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("extractvalue { i8**, i64, i8* }"),
        "guard-bound read_lines lowering should extract from the string-array result struct: {ir}"
    );
    assert!(
        ir.contains("store i64 %lines.len."),
        "guard-bound read_lines lowering should store the computed array length into the local len binding: {ir}"
    );
    assert!(
        ir.contains("call i64 @opal_array_len(i8* %lines.payload.cast.")
            || ir.contains("call i64 @opal_array_len(i8* %lines.array.load."),
        "guard-bound read_lines .length should lower to opal_array_len over the payload pointer: {ir}"
    );
}

#[test]
fn test_linux_target_uses_direct_fs_small_results_and_sret_for_array_results() {
    use crate::build_system::targets::parse_target_triple;

    let context = Context::create();
    let linux_target =
        parse_target_triple("x86_64-unknown-linux-gnu").expect("valid Linux GNU triple");
    let codegen_ctx = CodegenContext::for_triple(&context, "linux_fs_abi", &linux_target)
        .expect("should create context for Linux target");

    let read_text = declare_stdlib_function(&codegen_ctx, "read_text_sync")
        .expect("read_text_sync declaration should exist");
    let current_executable_path =
        declare_stdlib_function(&codegen_ctx, "current_executable_path_sync")
            .expect("current_executable_path_sync declaration should exist");
    let list_directory = declare_stdlib_function(&codegen_ctx, "list_directory_sync")
        .expect("list_directory_sync declaration should exist");

    let ir = codegen_ctx.module.print_to_string().to_string();
    assert!(
        ir.contains("declare { i8*, i8* } @read_text_sync(i8*)"),
        "Linux should return two-field filesystem results directly: {ir}"
    );
    assert!(
        ir.contains("declare { i8*, i8* } @current_executable_path_sync()"),
        "Linux should keep process path results as direct two-field returns: {ir}"
    );
    assert!(
        ir.contains(
            "declare void @list_directory_sync({ i8**, i64, i8* }* sret({ i8**, i64, i8* }), i8*)"
        ),
        "Linux should keep sret only for larger array filesystem results: {ir}"
    );
    assert!(
        read_text.get_type().get_return_type().is_some()
            && current_executable_path
                .get_type()
                .get_return_type()
                .is_some(),
        "Linux two-field filesystem-style results should keep direct struct returns"
    );
    assert!(
        list_directory.get_type().get_return_type().is_none(),
        "Linux list_directory_sync should lower through a hidden sret pointer"
    );
}

#[test]
fn test_windows_helper_aggregate_results_use_sret() {
    use crate::build_system::targets::parse_target_triple;
    let context = Context::create();
    for triple in ["x86_64-pc-windows-msvc", "x86_64-pc-windows-gnu"] {
        let target = parse_target_triple(triple).expect("Windows target");
        let ctx =
            CodegenContext::for_triple(&context, "helper_abi", &target).expect("Windows context");
        for name in [
            "string_to_int64",
            "string_to_float32",
            "local_civil_seconds",
            "take_input",
            "string_extract_range",
            "string_to_uint8",
            "bytes_from_hex",
            "bytes_slice",
            "bytes_at",
            "file_size_sync",
            "string_split",
            "string_repeat",
        ] {
            let function = declare_stdlib_function(&ctx, name).expect("runtime declaration");
            let kind = inkwell::attributes::Attribute::get_named_enum_kind_id("sret");
            assert!(
                function.get_type().get_return_type().is_none()
                    && function
                        .get_enum_attribute(inkwell::attributes::AttributeLoc::Param(0), kind)
                        .is_some(),
                "{name} requires a hidden result pointer on {triple}"
            );
        }
    }
}

#[test]
fn test_windows_msvc_target_uses_sret_for_filesystem_results() {
    use crate::build_system::targets::parse_target_triple;

    let context = Context::create();
    let windows_target =
        parse_target_triple("x86_64-pc-windows-msvc").expect("valid Windows MSVC triple");
    let codegen_ctx = CodegenContext::for_triple(&context, "windows_fs_abi", &windows_target)
        .expect("should create context for Windows MSVC target");

    let read_text = declare_stdlib_function(&codegen_ctx, "read_text_sync")
        .expect("read_text_sync declaration should exist");
    let current_executable_path =
        declare_stdlib_function(&codegen_ctx, "current_executable_path_sync")
            .expect("current_executable_path_sync declaration should exist");
    let is_directory = declare_stdlib_function(&codegen_ctx, "is_directory_sync")
        .expect("is_directory_sync declaration should exist");
    let list_directory = declare_stdlib_function(&codegen_ctx, "list_directory_sync")
        .expect("list_directory_sync declaration should exist");

    let ir = codegen_ctx.module.print_to_string().to_string();
    assert!(
        ir.contains("declare void @read_text_sync({ i8*, i8* }* sret({ i8*, i8* }), i8*)"),
        "Windows MSVC should lower two-field filesystem string results with sret: {ir}"
    );
    assert!(
        ir.contains("declare void @current_executable_path_sync({ i8*, i8* }* sret({ i8*, i8* }))"),
        "Windows MSVC should lower process path results with sret: {ir}"
    );
    assert!(
        ir.contains("declare void @is_directory_sync({ i8, i8* }* sret({ i8, i8* }), i8*)"),
        "Windows MSVC should lower filesystem boolean results with sret: {ir}"
    );
    assert!(
        ir.contains(
            "declare void @list_directory_sync({ i8**, i64, i8* }* sret({ i8**, i64, i8* }), i8*)"
        ),
        "Windows MSVC should lower array filesystem results with sret: {ir}"
    );
    assert!(
        read_text.get_type().get_return_type().is_none()
            && current_executable_path
                .get_type()
                .get_return_type()
                .is_none()
            && is_directory.get_type().get_return_type().is_none()
            && list_directory.get_type().get_return_type().is_none(),
        "Windows MSVC filesystem-style result declarations should all use a hidden sret pointer"
    );
}

#[test]
fn test_import_bytes_concatenate_emits_two_arg_declaration() {
    let source = "
import bytes_new, bytes_concatenate from standard

##
    Description: Entry function validates bytes_concatenate declaration shape
##
entry main = f(): void => {
    let a: Bytes = bytes_new()
    let b: Bytes = bytes_new()
    let c: Bytes = bytes_concatenate(a, b)
    return void
}
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "imported bytes_concatenate should compile without errors"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare i8* @bytes_concatenate(i8*, i8*)"),
        "bytes_concatenate should declare as 'i8* @bytes_concatenate(i8*, i8*)': {ir}"
    );
}

#[test]
fn test_import_bytes_from_hex_emits_struct_result_declaration() {
    let source = "
import bytes_from_hex from standard

##
    Description: Entry function guards bytes_from_hex to pin its struct return
##
let decode_hex = f(hex: string): int32 errors HexDecodeError =>
    guard bytes_from_hex(hex) into buffer else err =>
        print(err)
        propagate err
    let len: int32 = buffer.length
    return len

##
    Description: Entry function keeps bytes_from_hex declaration test runnable
##
entry main = f(hex: string): void =>
    return void
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "imported bytes_from_hex with guard should compile without errors: {module_result:?}"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare { i8*, i8* } @bytes_from_hex(i8*)"),
        "bytes_from_hex should declare as 'declare {{ i8*, i8* }} @bytes_from_hex(i8*)': {ir}"
    );
}

#[test]
fn test_import_bytes_slice_emits_struct_result_declaration() {
    let source = "
import bytes_new, bytes_slice from standard

##
    Description: Entry function guards bytes_slice to pin its struct return
##
let slice_empty = f(): int32 errors SliceRangeError =>
    let buffer: Bytes = bytes_new()
    guard bytes_slice(buffer, 0, 0) into sub else err =>
        print(err)
        propagate err
    let len: int32 = sub.length
    return len

##
    Description: Entry function keeps bytes_slice declaration test runnable
##
entry main = f(): void =>
    return void
";

    let context = Context::create();
    let module_result = compile_to_module(&context, Path::new("test.op"), source);
    assert!(
        module_result.is_ok(),
        "imported bytes_slice with guard should compile without errors: {module_result:?}"
    );
    let Ok(module) = module_result else {
        return;
    };
    let ir = module.print_to_string().to_string();
    assert!(
        ir.contains("declare { i8*, i8* } @bytes_slice(i8*, i32, i32)"),
        "bytes_slice should declare as 'declare {{ i8*, i8* }} @bytes_slice(i8*, i32, i32)': {ir}"
    );
}

#[test]
fn test_windows_target_uses_dllexport_linkage() {
    use crate::build_system::targets::{Platform, parse_target_triple};

    let context = Context::create();
    let windows_target =
        parse_target_triple("x86_64-pc-windows-msvc").expect("valid Windows MSVC triple");
    assert_eq!(
        windows_target.platform,
        Platform::Windows,
        "parsed target should be Windows"
    );

    let codegen_ctx = CodegenContext::for_triple(&context, "test_module", &windows_target)
        .expect("should create context for Windows target");

    let func_decl = simple_void_function_decl(1, "test_func", return_stmt(2, vec![]), false);
    let mut env = CodegenEnv::new(false);

    let result = codegen_function_declaration(&codegen_ctx, &mut env, &func_decl);
    assert!(
        result.is_ok(),
        "function declaration should codegen successfully: {result:?}"
    );

    let _func = result.expect("Windows dllexport codegen test should produce a function value");

    let ir = codegen_ctx.module.print_to_string().to_string();

    assert!(
        ir.contains("define dllexport void @test_func()"),
        "public function on Windows target should have dllexport in LLVM IR: {ir}"
    );
}

fn seed_using_cleanup_resource<'context>(
    context: &'context Context,
    codegen_context: &CodegenContext<'context>,
    env: &mut CodegenEnv<'context>,
    name: &str,
    cleanup_operation: &str,
    cleanup_errors: &[&str],
    transfer: Option<(&str, &str, &str)>,
) {
    let pointer_type = context.i8_type().ptr_type(AddressSpace::default());
    let alloca = codegen_context
        .builder
        .build_alloca(pointer_type, name)
        .expect("using cleanup test should allocate opaque resource binding");
    codegen_context
        .builder
        .build_store(alloca, pointer_type.const_null())
        .expect("using cleanup test should initialize opaque resource binding");
    env.variables.insert(
        name.to_owned(),
        VariableBinding {
            alloca,
            core_type: CoreType::Generic {
                name: name.to_owned(),
                type_args: Vec::new(),
            },
            length: None,
            capacity: None,
            is_mutable: true,
        },
    );
    env.register_scope_binding(name);
    env.register_using_cleanup_obligation(name, cleanup_operation, cleanup_errors, transfer);
}

#[test]
fn using_cleanup_scope_exit_emits_reverse_order_scaffold_calls() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "using_cleanup_reverse_order");
    let _function = create_codegen_function(&codegen_context, "using_cleanup_reverse_order_fn");
    let mut env = CodegenEnv::new(true);
    let _scope = env.enter_scope();
    seed_using_cleanup_resource(
        &context,
        &codegen_context,
        &mut env,
        "outer_wait_set",
        "system_wait_set_drop",
        &[],
        None,
    );
    seed_using_cleanup_resource(
        &context,
        &codegen_context,
        &mut env,
        "inner_timer",
        "monotonic_timer_drop",
        &[],
        None,
    );

    crate::codegen::scope_tracker::cleanup_scopes_to_depth_with_malloc_string_release(
        &codegen_context,
        &mut env,
        0,
        &[],
    )
    .expect("using cleanup scope exit should lower");

    let ir = codegen_context.module.print_to_string().to_string();
    let inner_call = ir
        .find("call void @__opal_using_cleanup_monotonic_timer_drop")
        .expect("inner using cleanup call should be emitted");
    let outer_call = ir
        .find("call void @__opal_using_cleanup_system_wait_set_drop")
        .expect("outer using cleanup call should be emitted");
    assert!(
        inner_call < outer_call,
        "nested using cleanup must run in reverse acquisition order: {ir}"
    );
}

#[test]
fn using_cleanup_preserving_exit_helpers_emit_cleanup_scaffolds() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "using_cleanup_preserving_exits");
    let _function = create_codegen_function(&codegen_context, "using_cleanup_preserving_exits_fn");
    let mut env = CodegenEnv::new(true);
    let _scope = env.enter_scope();
    seed_using_cleanup_resource(
        &context,
        &codegen_context,
        &mut env,
        "session",
        "terminal_session_close_sync",
        &["TerminalSessionRestoreError"],
        Some((
            "terminal_session_close_sync",
            "TerminalSessionRestoreError",
            "CloseRestorePending",
        )),
    );

    crate::codegen::scope_tracker::cleanup_return_scopes_preserving_codegen_env(
        &codegen_context,
        &mut env,
        &[],
    )
    .expect("return/propagate cleanup helper should lower using cleanup");
    crate::codegen::scope_tracker::cleanup_scopes_to_depth_preserving_codegen_env(
        &codegen_context,
        &mut env,
        0,
        &[],
    )
    .expect("break/continue cleanup helper should lower using cleanup");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("declare i8* @__opal_using_cleanup_terminal_session_close_sync(i8*)"),
        "fallible terminal cleanup scaffold should return an error pointer for primary/cause/suppressed ordering: {ir}"
    );
    assert_eq!(
        ir.matches("call i8* @__opal_using_cleanup_terminal_session_close_sync")
            .count(),
        2,
        "return/propagate and break/continue cleanup helpers should each emit the registered cleanup scaffold: {ir}"
    );
}

#[test]
fn using_cleanup_consumed_obligation_skips_lexical_cleanup() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "using_cleanup_consumed");
    let _function = create_codegen_function(&codegen_context, "using_cleanup_consumed_fn");
    let mut env = CodegenEnv::new(true);
    let _scope = env.enter_scope();
    seed_using_cleanup_resource(
        &context,
        &codegen_context,
        &mut env,
        "session",
        "terminal_session_close_sync",
        &["TerminalSessionRestoreError"],
        Some((
            "terminal_session_close_sync",
            "TerminalSessionRestoreError",
            "CloseRestorePending",
        )),
    );
    env.consume_using_cleanup_obligation("session");

    crate::codegen::scope_tracker::cleanup_scopes_to_depth_with_malloc_string_release(
        &codegen_context,
        &mut env,
        0,
        &[],
    )
    .expect("consumed using cleanup scope exit should lower");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        !ir.contains("__opal_using_cleanup_terminal_session_close_sync"),
        "successful explicit close consumption must prevent duplicate lexical cleanup: {ir}"
    );
}

#[test]
fn using_cleanup_propagate_close_consumes_only_success_and_transfers_exact_error() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "using_cleanup_propagate_close");
    let i8_ptr = context.i8_type().ptr_type(AddressSpace::default());
    let result_type = context.struct_type(&[i8_ptr.into(), i8_ptr.into()], false);
    let close_type = result_type.fn_type(&[i8_ptr.into()], false);
    codegen_context
        .module
        .add_function("terminal_session_close_sync", close_type, None);
    let function_type = result_type.fn_type(&[], false);
    let function = codegen_context.module.add_function(
        "using_cleanup_propagate_close_fn",
        function_type,
        None,
    );
    let entry = context.append_basic_block(function, "entry");
    codegen_context.builder.position_at_end(entry);
    let mut env = CodegenEnv::new(true);
    let _scope = env.enter_scope();
    seed_using_cleanup_resource(
        &context,
        &codegen_context,
        &mut env,
        "session",
        "terminal_session_close_sync",
        &["TerminalSessionRestoreError"],
        Some((
            "terminal_session_close_sync",
            "TerminalSessionRestoreError",
            "CloseRestorePending",
        )),
    );

    let close_call = call_expr(
        46_000,
        ident(46_001, "terminal_session_close_sync"),
        vec![Expr::BorrowArgument {
            target: Box::new(ident(46_002, "session")),
            borrow_kind: BorrowKind::MutableRef,
            span: test_span(),
            id: test_node_id(46_003),
        }],
    );
    let _success_value = codegen_propagate_expression(
        &codegen_context,
        &mut env,
        &close_call,
        None,
        Some(&CoreType::Generic {
            name: String::from("TerminalCloseOutcome"),
            type_args: Vec::new(),
        }),
    )
    .expect("using close propagate should lower");
    crate::codegen::scope_tracker::cleanup_return_scopes_preserving_codegen_env(
        &codegen_context,
        &mut env,
        &[],
    )
    .expect("success continuation cleanup should lower after consumed close");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("CloseRestorePending"),
        "exact transfer variant must be materialized for runtime comparison: {ir}"
    );
    assert!(
        ir.contains("strcmp"),
        "transfer detection must compare the actual cleanup error result, not consume unconditionally: {ir}"
    );
    assert_eq!(
        ir.matches("call i8* @__opal_using_cleanup_terminal_session_close_sync")
            .count(),
        1,
        "non-transfer close failures must retain lexical cleanup while transfer and success paths skip duplicate cleanup: {ir}"
    );
}

#[test]
fn using_cleanup_guard_statement_close_uses_success_flag_for_lexical_cleanup() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "using_cleanup_guard_stmt_close");
    let i8_ptr = context.i8_type().ptr_type(AddressSpace::default());
    let result_type = context.struct_type(&[i8_ptr.into(), i8_ptr.into()], false);
    let close_type = result_type.fn_type(&[i8_ptr.into()], false);
    codegen_context
        .module
        .add_function("terminal_session_close_sync", close_type, None);
    let function_type = context.void_type().fn_type(&[], false);
    let function = codegen_context.module.add_function(
        "using_cleanup_guard_stmt_close_fn",
        function_type,
        None,
    );
    let entry = context.append_basic_block(function, "entry");
    codegen_context.builder.position_at_end(entry);
    let mut env = CodegenEnv::new(true);
    let _scope = env.enter_scope();
    seed_using_cleanup_resource(
        &context,
        &codegen_context,
        &mut env,
        "session",
        "terminal_session_close_sync",
        &["TerminalSessionRestoreError"],
        Some((
            "terminal_session_close_sync",
            "TerminalSessionRestoreError",
            "CloseRestorePending",
        )),
    );

    let close_call = call_expr(
        46_100,
        ident(46_101, "terminal_session_close_sync"),
        vec![Expr::BorrowArgument {
            target: Box::new(ident(46_102, "session")),
            borrow_kind: BorrowKind::MutableRef,
            span: test_span(),
            id: test_node_id(46_103),
        }],
    );
    let guard = Stmt::Guard {
        expression: Box::new(close_call),
        success_binding: None,
        success_binding_type: None,
        success_binding_is_mutable: false,
        success_bindings: Vec::new(),
        error_binding: String::from("close_error"),
        else_body: Box::new(Stmt::Block {
            statements: Vec::new(),
            span: test_span(),
            id: test_node_id(46_104),
        }),
        span: test_span(),
        id: test_node_id(46_105),
    };

    codegen_statement(&codegen_context, &mut env, &guard)
        .expect("guard statement close should lower");
    crate::codegen::scope_tracker::cleanup_return_scopes_preserving_codegen_env(
        &codegen_context,
        &mut env,
        &[],
    )
    .expect("lexical cleanup after guarded close should lower");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("using.cleanup.consumed"),
        "guard close success must record a runtime consumed flag: {ir}"
    );
    assert!(
        ir.contains("using.cleanup.skip") && ir.contains("using.cleanup.run"),
        "lexical cleanup must branch on the guarded close success flag: {ir}"
    );
    assert!(
        ir.contains("CloseRestorePending") && ir.contains("strcmp"),
        "guard close failure must compare the exact registered transfer variant: {ir}"
    );
    assert!(
        ir.contains("using.transfer.mark") && ir.contains("using.transfer.keep"),
        "guard close failure must split transfer and ordinary failure cleanup paths: {ir}"
    );
    assert_eq!(
        ir.matches("call i8* @__opal_using_cleanup_terminal_session_close_sync")
            .count(),
        1,
        "failed guarded close paths must retain one lexical cleanup while success skips duplicate cleanup: {ir}"
    );
}

#[test]
fn using_cleanup_guard_expression_close_uses_success_flag_for_lexical_cleanup() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "using_cleanup_guard_expr_close");
    let i8_ptr = context.i8_type().ptr_type(AddressSpace::default());
    let result_type = context.struct_type(&[i8_ptr.into(), i8_ptr.into()], false);
    let close_type = result_type.fn_type(&[i8_ptr.into()], false);
    codegen_context
        .module
        .add_function("terminal_session_close_sync", close_type, None);
    let function_type = i8_ptr.fn_type(&[], false);
    let function = codegen_context.module.add_function(
        "using_cleanup_guard_expr_close_fn",
        function_type,
        None,
    );
    let entry = context.append_basic_block(function, "entry");
    codegen_context.builder.position_at_end(entry);
    let mut env = CodegenEnv::new(true);
    let _scope = env.enter_scope();
    seed_using_cleanup_resource(
        &context,
        &codegen_context,
        &mut env,
        "session",
        "terminal_session_close_sync",
        &["TerminalSessionRestoreError"],
        Some((
            "terminal_session_close_sync",
            "TerminalSessionRestoreError",
            "CloseRestorePending",
        )),
    );

    let close_call = call_expr(
        46_200,
        ident(46_201, "terminal_session_close_sync"),
        vec![Expr::BorrowArgument {
            target: Box::new(ident(46_202, "session")),
            borrow_kind: BorrowKind::MutableRef,
            span: test_span(),
            id: test_node_id(46_203),
        }],
    );
    let _guard_value = codegen_guard_expression(
        &codegen_context,
        &mut env,
        &close_call,
        "closed_session",
        &Stmt::Expression {
            expr: ident(46_204, "session"),
            span: test_span(),
            id: test_node_id(46_205),
        },
        None,
    )
    .expect("guard expression close should lower");
    crate::codegen::scope_tracker::cleanup_return_scopes_preserving_codegen_env(
        &codegen_context,
        &mut env,
        &[],
    )
    .expect("lexical cleanup after guard expression close should lower");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("using.cleanup.consumed"),
        "guard expression close success must record a runtime consumed flag: {ir}"
    );
    assert!(
        ir.contains("using.cleanup.skip") && ir.contains("using.cleanup.run"),
        "lexical cleanup must remain active for guard expression fallback paths: {ir}"
    );
    assert!(
        ir.contains("CloseRestorePending") && ir.contains("strcmp"),
        "guard expression failure must compare the exact registered transfer variant: {ir}"
    );
    assert!(
        ir.contains("using.transfer.mark") && ir.contains("using.transfer.keep"),
        "guard expression failure must split transfer and ordinary fallback cleanup paths: {ir}"
    );
    assert_eq!(
        ir.matches("call i8* @__opal_using_cleanup_terminal_session_close_sync")
            .count(),
        1,
        "guard expression fallback paths must retain one lexical cleanup while success skips duplicate cleanup: {ir}"
    );
}

#[test]
fn fallible_using_break_stages_both_managed_destinations() {
    let context = Context::create();
    let cg = CodegenContext::new(&context, "using_break");
    let ptr = context.i8_type().ptr_type(AddressSpace::default());
    let result = context.struct_type(&[ptr.into(), ptr.into()], false);
    let function = cg
        .module
        .add_function("break_owner", result.fn_type(&[], false), None);
    cg.builder
        .position_at_end(context.append_basic_block(function, "entry"));
    let mut env = CodegenEnv::new(false);
    env.enter_function_frame(true);
    let handle = cg.builder.build_alloca(ptr, "handle").expect("handle");
    cg.builder
        .build_store(handle, ptr.const_null())
        .expect("initialize");
    env.variables.insert(
        "handle".to_owned(),
        VariableBinding {
            alloca: handle,
            core_type: CoreType::Generic {
                name: "TerminalSession".to_owned(),
                type_args: Vec::new(),
            },
            length: None,
            capacity: None,
            is_mutable: false,
        },
    );
    let body = super::native_function_tests::body(
        "let test = f(): void =>\n    let value, suffix = loop =>\n        using session = handle:\n            break value: 'staged {42}', suffix: 'next {1}'\n",
    );
    super::statements::codegen_statement(&cg, &mut env, &body).expect("managed break");
    env.cleanup_void(&cg)
        .expect("retire successful destinations");
    cg.builder
        .build_return(Some(&result.const_zero()))
        .expect("complete");
    cg.module
        .verify()
        .expect("valid managed break destinations");
    for exit in ["loop.exit.", "cleanup.failed"] {
        use inkwell::values::AnyValue;
        let block = function
            .get_basic_block_iter()
            .find(|block| {
                let name = block.get_name().to_string_lossy();
                if exit == "cleanup.failed" {
                    name == exit
                } else {
                    name.starts_with(exit)
                }
            })
            .expect("exit block");
        let ir = block
            .get_instructions()
            .map(|instruction| instruction.print_to_string().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        for slot in ["%value", "%suffix"] {
            assert!(
                ir.contains(&format!("load i8*, i8** {slot}")),
                "missing {slot} retirement on {exit}: {ir}"
            );
        }
        assert_eq!(
            ir.matches("call void @opal_string_release").count(),
            2,
            "{exit}: {ir}"
        );
    }
}

#[test]
fn using_alone_selects_checked_exits_by_registered_storage() {
    let context = Context::create();
    let cg = CodegenContext::new(&context, "using_only");
    let _function = create_codegen_function(&cg, "using_only_fn");
    let mut env = CodegenEnv::new(false);
    let _outer = env.enter_scope();
    seed_using_cleanup_resource(
        &context,
        &cg,
        &mut env,
        "session",
        "close",
        &["CloseError"],
        None,
    );
    let _inner = env.enter_scope();
    env.prepare_binding_shadow("session");
    seed_using_cleanup_resource(&context, &cg, &mut env, "session", "drop", &[], None);
    assert!(!env.has_checked_cleanup(1));
    assert!(env.has_checked_cleanup(0));
    env.discard_scope();
    assert!(env.has_checked_cleanup(0));
    env.consume_using_cleanup_obligation("session");
    assert!(!env.has_checked_cleanup(0));
}

#[test]
fn using_alone_stages_fallthrough_and_reports_cancellation_failures() {
    let context = Context::create();
    let cg = CodegenContext::new(&context, "using_exit");
    let _function = create_codegen_function(&cg, "using_exit_fn");
    let mut env = CodegenEnv::new(false);
    let _outer = env.enter_scope();
    let _inner = env.enter_scope();
    seed_using_cleanup_resource(
        &context,
        &cg,
        &mut env,
        "session",
        "close",
        &["CloseError"],
        None,
    );
    crate::codegen::scope_tracker::cleanup_return_scopes_preserving_codegen_env(&cg, &mut env, &[])
        .expect("cancel");
    env.cleanup_scopes_to_depth(&cg, 1, &[])
        .expect("fallthrough");
    cg.builder.build_return(None).expect("end");
    cg.module.verify().expect("valid cleanup edges");
    let ir = cg.module.print_to_string().to_string();
    assert!(ir.contains("call void @opal_error_stage_cleanup"), "{ir}");
    assert!(ir.contains("call void @opal_error_commit_cleanup"), "{ir}");
    assert!(
        ir.contains("call void @opal_async_suppress_cleanup"),
        "{ir}"
    );
    assert!(ir.contains("using.close.failed"), "{ir}");
}

#[test]
fn using_failure_before_defer_enters_the_pending_accumulator() {
    let context = Context::create();
    let cg = CodegenContext::new(&context, "pending_using");
    let _function = create_codegen_function(&cg, "pending_using_fn");
    let mut env = CodegenEnv::new(false);
    let _outer = env.enter_scope();
    let ptr = context.i8_type().ptr_type(AddressSpace::default());
    let slot = cg.builder.build_alloca(ptr, "primary").expect("slot");
    cg.builder
        .build_store(slot, ptr.const_null())
        .expect("initialize");
    env.scope_stack
        .last_mut()
        .expect("outer frame")
        .pending_cleanup = Some(slot);
    let _inner = env.enter_scope();
    seed_using_cleanup_resource(
        &context,
        &cg,
        &mut env,
        "session",
        "terminal_session_close_sync",
        &["TerminalSessionRestoreError"],
        None,
    );
    env.cleanup_scopes_to_depth_with_error_slot(&cg, 1, &[], Some(slot))
        .expect("pending close");
    let ir = cg.module.print_to_string().to_string();
    assert!(
        ir.contains("call void @opal_error_stage_cleanup"),
        "a static close failure cannot be used as a private sibling accumulator: {ir}"
    );
}

#[test]
fn using_cleanup_error_result_is_observed_as_primary_candidate() {
    let context = Context::create();
    let codegen_context = CodegenContext::new(&context, "using_cleanup_error_observed");
    let _function = create_codegen_function(&codegen_context, "using_cleanup_error_observed_fn");
    let mut env = CodegenEnv::new(true);
    let _scope = env.enter_scope();
    seed_using_cleanup_resource(
        &context,
        &codegen_context,
        &mut env,
        "session",
        "terminal_session_close_sync",
        &["TerminalSessionRestoreError"],
        Some((
            "terminal_session_close_sync",
            "TerminalSessionRestoreError",
            "CloseRestorePending",
        )),
    );

    let _cleanup_error =
        crate::codegen::scope_tracker::cleanup_return_scopes_preserving_codegen_env_with_error(
            &codegen_context,
            &mut env,
            &[],
        )
        .expect("cleanup-aware return helper should lower");

    let ir = codegen_context.module.print_to_string().to_string();
    assert!(
        ir.contains("using.cleanup.primary"),
        "fallible cleanup result must be stored as a primary cleanup-error candidate: {ir}"
    );
    assert!(
        ir.contains("call void @opal_error_record_cleanup"),
        "use the owned accumulator so later failures don't displace the first: {ir}"
    );
}
