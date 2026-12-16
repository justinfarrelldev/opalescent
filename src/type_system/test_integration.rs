//! End-to-end integration tests for the full parse → type check pipeline.
//!
//! These tests exercise the complete compiler front-end: source string → lexer →
//! parser → type checker → `Result`. They serve as regression guards for
//! language-spec programs and for error-reporting quality (span accuracy,
//! error codes, multi-error collection).
//!
//! ## Source format note
//!
//! The Opalescent `.op` language spec files (`language-spec/*.op`) use
//! colon-based block syntax (`if cond:` / `while cond:`) and tab indentation,
//! which the current parser does not yet support — blocks require `{` / `}`.
//! Brace-syntax equivalents of the spec files are tested here; the raw
//! spec-file `#[ignore]` tests track the colon-block feature once it lands.
//!
//! ## Integer literal sizing
//!
//! Integer literals (e.g. `0`, `1`, `10`) are inferred as `int64` by default.
//! All arithmetic fib sources therefore use `int64` for parameters and return
//! types so that `is` comparisons and return-type checks remain consistent.
//! This matches the spec intention (language decides default numeric type).

extern crate alloc;

use crate::ast::{Decl, Documentation, Program, Visibility};
use crate::lexer::Lexer;
use crate::parser::Parser;
use crate::type_system::checker::TypeChecker;
mod async_signatures;
mod borrow_boundaries;
use crate::type_system::errors::TypeError;

/// Inject required doc comments for public/entry functions in inline test sources.
fn with_required_function_docs(source: &str) -> String {
    const DOC_COMMENT_BLOCK: &str =
        "##\n    Description: Test helper generated function documentation text\n##\n";

    let mut rewritten_source = String::new();
    let mut last_non_empty_line: Option<String> = None;

    for line in source.lines() {
        let trimmed_start = line.trim_start();
        let is_public_or_entry_function = (trimmed_start.starts_with("entry ")
            || trimmed_start.starts_with("public "))
            && (trimmed_start.contains("= f(") || trimmed_start.contains("= f<"));
        let has_doc_block_before = last_non_empty_line
            .as_deref()
            .is_some_and(|previous_line| previous_line.trim_start().starts_with("##"));

        if is_public_or_entry_function && !has_doc_block_before {
            rewritten_source.push_str(DOC_COMMENT_BLOCK);
        }

        rewritten_source.push_str(line);
        rewritten_source.push('\n');

        if !trimmed_start.is_empty() {
            last_non_empty_line = Some(trimmed_start.to_owned());
        }
    }

    rewritten_source
}

// ── Shared helpers ────────────────────────────────────────────────────────────

/// Lex and parse `source`, asserting that both stages succeed.
///
/// Panics with a descriptive message on any lex or parse failure so that
/// integration-test failures are immediately actionable.
#[expect(
    clippy::panic,
    reason = "Integration-test helper: unrecoverable lex/parse failures should abort the test"
)]
fn parse_pipeline(source: &str) -> Program {
    let source_with_docs = with_required_function_docs(source);
    let lexer = Lexer::new(&source_with_docs);
    let (tokens, lex_errors) = lexer.tokenize();
    assert!(
        lex_errors.is_empty(),
        "integration source must lex without errors; lex errors: {:?}",
        lex_errors.errors,
    );

    let parser = Parser::new(tokens);
    let (program_opt, parse_errors) = parser.parse();
    assert!(
        parse_errors.is_empty(),
        "integration source must parse without errors; parse errors: {:?}",
        parse_errors.errors,
    );

    let mut program =
        program_opt.unwrap_or_else(|| panic!("parser produced no program for valid source"));
    for declaration in &mut program.declarations {
        if let &mut Decl::Function {
            visibility: ref function_visibility,
            is_entry,
            doc_comment: ref mut function_doc_comment,
            span,
            ..
        } = declaration
        {
            let requires_doc = is_entry || matches!(function_visibility, &Visibility::Public);
            if requires_doc && function_doc_comment.is_none() {
                *function_doc_comment = Some(Documentation::from_raw(
                    "Description: Generated integration test function documentation".to_owned(),
                    span,
                ));
            }
        }
    }
    program
}

/// Lex and parse `source` after normalising tab characters to four spaces.
///
/// The Opalescent spec files use hard tabs; normalising them ensures that
/// the lexer does not reject mixed-whitespace input.
fn parse_pipeline_with_spaces(source: &str) -> Program {
    let normalised = source.replace('\t', "    ");
    parse_pipeline(&normalised)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Language-spec: hello_world ────────────────────────────────────────────

    const HELLO_WORLD_SOURCE: &str = include_str!("../../language-spec/hello_world.op");

    #[test]
    fn test_hello_world_full_pipeline_parses_and_type_checks() {
        let program = parse_pipeline_with_spaces(HELLO_WORLD_SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(
            result.is_ok(),
            "hello_world.op must pass the full parse → type-check pipeline: {result:?}",
        );
    }

    #[test]
    fn test_entry_function_with_args_string_array_type_checks() {
        const SOURCE: &str = "
entry main = f(args: string[]): void =>
    return void
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(
            result.is_ok(),
            "entry main(args: string[]) should type check successfully: {result:?}",
        );
    }

    #[test]
    fn test_entry_function_without_args_remains_backward_compatible() {
        const SOURCE: &str = "
entry main = f(): void =>
    return void
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(
            result.is_ok(),
            "entry main() should remain backward compatible: {result:?}",
        );
    }

    // ── Language-spec: fib_recursive (brace-syntax equivalent) ───────────────

    const FIB_RECURSIVE_BRACE_SOURCE: &str = "
public fib_recursive = f(n: int64): int64 =>
    if n is 0 { return 0 }
    if n is 1 { return 1 }
    return fib_recursive(n - 1) + fib_recursive(n - 2)

entry main = f(args: string[]): void =>
    let n: int64 = 10
    let result: int64 = fib_recursive(n)
    print(result)
    return void
";

    #[test]
    fn test_fib_recursive_equivalent_parses_and_type_checks() {
        let program = parse_pipeline(FIB_RECURSIVE_BRACE_SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(
            result.is_ok(),
            "fib_recursive brace-syntax equivalent must pass the full pipeline: {result:?}",
        );
    }

    #[test]
    fn test_fib_recursive_spec_file_parses_and_type_checks() {
        const FIB_RECURSIVE_SOURCE: &str = include_str!("../../language-spec/fib_recursive.op");
        let program = parse_pipeline_with_spaces(FIB_RECURSIVE_SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(
            result.is_ok(),
            "fib_recursive.op must pass the full pipeline: {result:?}",
        );
    }

    // ── Language-spec: fib_iterative (brace-syntax equivalent) ───────────────

    const FIB_ITERATIVE_BRACE_SOURCE: &str = "
public fib_iter = f(n: int64): int64 =>
    if n is 0 { return 0 }
    if n is 1 { return 1 }
    let mutable a: int64 = 0
    let mutable b: int64 = 1
    let mutable i: int64 = 2
    let mutable result: int64 = 0
    while i <= n { result = a + b
        a = b
        b = result
        i = i + 1 }
    return result

entry main = f(args: string[]): void =>
    let n: int64 = 10
    let result: int64 = fib_iter(n)
    print(result)
    return void
";

    #[test]
    fn test_fib_iterative_equivalent_parses_and_type_checks() {
        let program = parse_pipeline(FIB_ITERATIVE_BRACE_SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(
            result.is_ok(),
            "fib_iterative brace-syntax equivalent must pass the full pipeline: {result:?}",
        );
    }

    #[test]
    fn test_fib_iterative_spec_file_parses_and_type_checks() {
        const FIB_ITERATIVE_SOURCE: &str = include_str!("../../language-spec/fib_iterative.op");
        let program = parse_pipeline_with_spaces(FIB_ITERATIVE_SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(
            result.is_ok(),
            "fib_iterative.op must pass the full pipeline: {result:?}",
        );
    }

    // ── Multi-error reporting ─────────────────────────────────────────────────

    #[test]
    fn test_multi_error_reporting_returns_all_errors() {
        const SOURCE: &str = "
let bad_return_string = f(): int32 =>
    return 'not an int'

let bad_return_bool = f(): int32 =>
    return true
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        let errors =
            result.expect_err("program with two type-mismatched functions must fail type checking");

        assert!(
            errors.len() >= 2,
            "type checker must report at least two errors for two erroneous declarations; \
             got {} error(s): {errors:?}",
            errors.len(),
        );
    }

    #[test]
    fn test_multi_error_reporting_errors_have_type_mismatch_kind() {
        const SOURCE: &str = "
let wrong_a = f(): int32 =>
    return 'string_a'

let wrong_b = f(): int32 =>
    return 'string_b'
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        let errors = result.expect_err("two type-mismatched functions must fail type checking");

        let has_type_mismatch = errors
            .iter()
            .any(|err| matches!(*err, TypeError::TypeMismatch { .. }));

        assert!(
            has_type_mismatch,
            "at least one error must be a TypeMismatch diagnostic; got: {errors:?}",
        );
    }

    #[test]
    fn test_multi_error_correct_and_bad_declarations_all_checked() {
        const SOURCE: &str = "
let first_bad = f(): int32 =>
    return 'wrong type'

let correct = f(): int32 =>
    return 42

let third_bad = f(): string =>
    return true
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        let errors =
            result.expect_err("program with two erroneous functions must fail type checking");

        assert!(
            errors.len() >= 2,
            "all erroneous declarations must be reported; \
             expected at least 2 errors, got {}: {errors:?}",
            errors.len(),
        );
    }

    // ── Error span accuracy ───────────────────────────────────────────────────

    #[test]
    fn test_error_span_is_non_zero_for_type_mismatch() {
        const SOURCE: &str = "let typed_fn = f(): int32 => return 'oops'";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        let errors = result.expect_err("type-mismatch source must fail type checking");

        let mismatch = errors
            .iter()
            .find(|err| matches!(**err, TypeError::TypeMismatch { .. }));

        assert!(
            mismatch.is_some(),
            "expected a TypeMismatch error; got: {errors:?}",
        );

        let span_is_located = mismatch.is_some_and(|err| {
            if let TypeError::TypeMismatch { found_span, .. } = *err {
                found_span.offset() > 0 || !found_span.is_empty()
            } else {
                false
            }
        });

        assert!(
            span_is_located,
            "TypeMismatch error must carry a non-trivial source span to aid IDE diagnostics",
        );
    }

    #[test]
    fn test_error_span_for_undefined_symbol_is_non_zero() {
        const SOURCE: &str = "let caller = f(): int32 => return undefined_function()";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        let errors = result.expect_err("calling undefined function must fail type checking");

        let symbol_error = errors
            .iter()
            .find(|err| matches!(**err, TypeError::SymbolNotFound { .. }));

        assert!(
            symbol_error.is_some(),
            "expected a SymbolNotFound error for undefined_function; got: {errors:?}",
        );

        let span_is_located = symbol_error.is_some_and(|err| {
            if let TypeError::SymbolNotFound { span, .. } = *err {
                span.offset() > 0 || !span.is_empty()
            } else {
                false
            }
        });

        assert!(
            span_is_located,
            "SymbolNotFound must carry a meaningful source span for IDE integration",
        );
    }

    // ── Pipeline isolation: parse-only ────────────────────────────────────────

    #[test]
    fn test_parse_succeeds_on_semantically_invalid_program() {
        const SOURCE: &str = "let bad = f(): int32 => return 'bad'";

        let lexer = Lexer::new(SOURCE);
        let (tokens, lex_errors) = lexer.tokenize();
        assert!(
            lex_errors.is_empty(),
            "source must lex without errors: {:?}",
            lex_errors.errors,
        );

        let parser = Parser::new(tokens);
        let (program_opt, parse_errors) = parser.parse();
        assert!(
            parse_errors.is_empty(),
            "parser must succeed on syntactically valid program: {:?}",
            parse_errors.errors,
        );

        assert!(
            program_opt.is_some(),
            "parser must return a program for valid source",
        );
    }

    #[test]
    fn test_clean_program_produces_zero_errors_and_zero_warnings() {
        const SOURCE: &str = "
entry add = f(x: int32, y: int32): int32 =>
    return x + y
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        assert!(
            result.is_ok(),
            "clean program must pass type checking: {result:?}",
        );

        assert!(
            checker.warnings().is_empty(),
            "clean program must produce zero warnings; got: {:?}",
            checker.warnings(),
        );
    }

    #[test]
    fn test_program_without_entry_reports_missing_entry_point() {
        const SOURCE: &str = "
public helper = f(): int32 =>
    return 1
";

        let program = parse_pipeline(SOURCE);
        let result = TypeChecker::validate_entry_points(&program);

        let has_missing_entry = matches!(result, Err(TypeError::MissingEntryPoint { .. }));
        assert!(
            has_missing_entry,
            "expected MissingEntryPoint error, got: {result:?}",
        );
    }

    #[test]
    fn test_program_with_duplicate_entry_reports_duplicate_entry_point() {
        const SOURCE: &str = "
entry first = f(): int32 =>
    return 1

entry second = f(): int32 =>
    return 2
";

        let program = parse_pipeline(SOURCE);
        let result = TypeChecker::validate_entry_points(&program);

        let has_duplicate_entry = matches!(result, Err(TypeError::DuplicateEntryPoint { .. }));
        assert!(
            has_duplicate_entry,
            "expected DuplicateEntryPoint error, got: {result:?}",
        );
    }

    #[test]
    fn test_call_with_uninferable_generic_reports_cannot_infer_generic_type() {
        const SOURCE: &str = "
public passthrough = f<T>(value: int32): int32 =>
    return value

entry main = f(): int32 =>
    return passthrough(1)
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        let errors = result.expect_err("uninferable generic call must fail type checking");

        let has_cannot_infer = errors
            .iter()
            .any(|error| matches!(*error, TypeError::CannotInferGenericType { .. }));
        assert!(
            has_cannot_infer,
            "expected CannotInferGenericType error, got: {errors:?}",
        );
    }

    #[test]
    fn test_lambda_closure_captures_outer_scope_variable() {
        const SOURCE: &str = "
entry main = f(): int64 => {
    let base: int64 = 41
    let add_one: f(): int64 = f(): int64 => { return base + 1 }
    return add_one()
}
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        assert!(
            result.is_ok(),
            "lambda closure should capture outer variable: {result:?}",
        );
    }

    #[test]
    fn test_generic_lambda_identity_type_checks() {
        const SOURCE: &str = "
entry main = f(): int64 => {
    let id = f<T>(x: T): T => { return x }
    return id(42)
}
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        assert!(
            result.is_ok(),
            "generic lambda identity should type check successfully: {result:?}",
        );
    }

    #[test]
    fn test_guard_propagate_and_multiple_returns_integrate() {
        const SOURCE: &str = "
entry main = f(): int32 errors ParseError => {
    guard string_to_int32('7') into parsed else _e =>
        let handled: ParseError = _e
        propagate _e
    return parsed
}
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        assert!(
            result.is_ok(),
            "guard/propagate integration should pass with guarded error-producing call: {result:?}",
        );
    }

    #[test]
    fn test_assignment_to_immutable_variable_reports_immutable_assignment_error() {
        const SOURCE: &str = "
entry main = f(): int64 => {
    let value: int64 = 5
    value = 6
    return value
}
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        let errors = result.expect_err("assigning to immutable binding must fail");
        let has_immutable_assignment = errors
            .iter()
            .any(|error| matches!(*error, TypeError::ImmutableAssignment { .. }));

        assert!(
            has_immutable_assignment,
            "expected ImmutableAssignment error, got: {errors:?}",
        );
    }

    #[test]
    fn test_assignment_to_mutable_variable_succeeds() {
        const SOURCE: &str = "
entry main = f(): int64 => {
    let mutable value: int64 = 5
    value = 6
    return value
}
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        assert!(
            result.is_ok(),
            "assigning to mutable binding should type check: {result:?}",
        );
    }

    #[test]
    fn test_unused_variable_emits_warning_not_error() {
        const SOURCE: &str = "
entry main = f(): int64 => {
    let value: int64 = 5
    return 1
}
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        assert!(result.is_ok(), "unused variable must not be a hard error");

        let has_unused_warning = checker.warnings().iter().any(|warning| {
            matches!(
                *warning,
                crate::type_system::errors::Warning::UnusedVariable { .. }
            )
        });
        assert!(
            has_unused_warning,
            "expected UnusedVariable warning, got: {:?}",
            checker.warnings(),
        );
    }

    #[test]
    fn test_underscore_prefixed_unused_variable_is_ignored() {
        const SOURCE: &str = "
entry main = f(): int64 => {
    let _value: int64 = 5
    return 1
}
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        assert!(
            result.is_ok(),
            "underscore-prefixed variable should not fail type checking: {result:?}",
        );
        let has_unused_warning = checker.warnings().iter().any(|warning| {
            matches!(
                *warning,
                crate::type_system::errors::Warning::UnusedVariable { .. }
            )
        });
        assert!(
            !has_unused_warning,
            "underscore-prefixed variables should suppress unused warning, got: {:?}",
            checker.warnings(),
        );
    }

    #[test]
    fn test_unreachable_code_after_return_emits_warning() {
        const SOURCE: &str = "
entry main = f(): int64 => {
    return 1
    let dead_value: int64 = 2
}
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        assert!(
            result.is_ok(),
            "unreachable code should not be a hard type error: {result:?}",
        );
        let has_unreachable_warning = checker.warnings().iter().any(|warning| {
            matches!(
                *warning,
                crate::type_system::errors::Warning::UnreachableCode { .. }
            )
        });
        assert!(
            has_unreachable_warning,
            "expected UnreachableCode warning, got: {:?}",
            checker.warnings(),
        );
    }

    #[test]
    fn test_if_expression_without_else_in_non_unit_return_reports_exhaustiveness_error() {
        const SOURCE: &str = "
entry main = f(flag: boolean): int64 =>
    return if flag { 1 }
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        let errors = result.expect_err("missing else in value-returning if must fail");
        let has_missing_else_diagnostic = errors.iter().any(|error| {
            matches!(
                *error,
                TypeError::MissingElseBranch {
                    ref expected_type,
                    ..
                } if expected_type == "int64"
            )
        });
        assert!(
            has_missing_else_diagnostic,
            "expected missing-else exhaustiveness diagnostic, got: {errors:?}",
        );
    }

    #[test]
    fn test_if_is_type_narrows_true_branch_binding() {
        const SOURCE: &str = "
public narrow = f<T>(input: T): int32 => {
    if input is int32 {
        return input
    }
    return 0
}

entry main = f(): int32 =>
    return narrow(1)
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        assert!(
            result.is_ok(),
            "if `is` condition should narrow type in true branch: {result:?}",
        );
    }

    #[test]
    fn test_constant_negative_shift_count_reports_invalid_shift_count() {
        const SOURCE: &str = "
entry main = f(value: int64): int64 =>
    return value bshl -1
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        let errors = result.expect_err("negative constant shift count must fail type checking");
        assert!(
            errors.iter().any(|error| matches!(
                *error,
                TypeError::InvalidShiftCount {
                    ref reason,
                    count_value: -1,
                    shift_count: -1,
                    bit_width: 64,
                    ..
                } if reason == "negative"
            )),
            "expected InvalidShiftCount(-1, 64), got: {errors:?}",
        );
    }

    #[test]
    fn test_constant_out_of_range_shift_count_reports_invalid_shift_count() {
        const SOURCE: &str = "
entry main = f(value: int64): int64 =>
    return value bshl 64
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);

        let errors = result.expect_err("out-of-range constant shift count must fail type checking");
        assert!(
            errors.iter().any(|error| matches!(
                *error,
                TypeError::InvalidShiftCount {
                    ref reason,
                    count_value: 64,
                    shift_count: 64,
                    bit_width: 64,
                    ..
                } if reason == "out of range"
            )),
            "expected InvalidShiftCount(64, 64), got: {errors:?}",
        );
    }

    #[test]
    fn test_constant_addition_metadata_records_folded_value() {
        let mut checker = TypeChecker::new();
        let expr = crate::ast::Expr::Binary {
            left: Box::new(crate::ast::Expr::Literal {
                value: crate::ast::LiteralValue::Integer(2),
                span: crate::token::Span::single(crate::token::Position::start()),
                id: crate::ast::NodeId(8_000_001),
            }),
            operator: crate::ast::BinaryOp::Add,
            right: Box::new(crate::ast::Expr::Literal {
                value: crate::ast::LiteralValue::Integer(3),
                span: crate::token::Span::single(crate::token::Position::start()),
                id: crate::ast::NodeId(8_000_002),
            }),
            span: crate::token::Span::single(crate::token::Position::start()),
            id: crate::ast::NodeId(8_000_000),
        };

        let result = checker.type_check_expr(&expr);
        assert!(
            result.is_ok(),
            "constant addition expression should type check: {result:?}",
        );
        assert_eq!(
            checker.constant_integer_for_expr(8_000_000),
            Some(5),
            "2 + 3 should be folded and recorded as expression metadata",
        );
    }

    #[test]
    fn test_masked_shift_intrinsics_type_check_successfully() {
        let checker = TypeChecker::new();
        let left = checker
            .environment()
            .lookup_builtin("int64.masked_bshl")
            .cloned();
        let right = checker
            .environment()
            .lookup_builtin("int64.masked_bshr")
            .cloned();
        let unsigned_right = checker
            .environment()
            .lookup_builtin("int64.masked_bushr")
            .cloned();
        let int64_type = crate::type_system::types::CoreType::Int64;

        let left_ok = left.is_some_and(|core_type| match core_type {
            crate::type_system::types::CoreType::Function {
                parameters,
                return_types,
                ..
            } => {
                parameters.len() == 1
                    && return_types.len() == 1
                    && parameters[0] == int64_type
                    && return_types[0] == int64_type
            }
            _ => false,
        });
        let right_ok = right.is_some_and(|core_type| match core_type {
            crate::type_system::types::CoreType::Function {
                parameters,
                return_types,
                ..
            } => {
                parameters.len() == 1
                    && return_types.len() == 1
                    && parameters[0] == int64_type
                    && return_types[0] == int64_type
            }
            _ => false,
        });
        let unsigned_right_ok = unsigned_right.is_some_and(|core_type| match core_type {
            crate::type_system::types::CoreType::Function {
                parameters,
                return_types,
                ..
            } => {
                parameters.len() == 1
                    && return_types.len() == 1
                    && parameters[0] == int64_type
                    && return_types[0] == int64_type
            }
            _ => false,
        });

        assert!(
            left_ok && right_ok && unsigned_right_ok,
            "masked shift intrinsics should be registered as int64 -> int64 functions",
        );
    }

    #[test]
    fn test_bshl_masked_bshr_masked_intrinsics_type_check_successfully() {
        let checker = TypeChecker::new();
        let left = checker
            .environment()
            .lookup_builtin("int64.bshl_masked")
            .cloned();
        let right = checker
            .environment()
            .lookup_builtin("int64.bshr_masked")
            .cloned();
        let int64_type = crate::type_system::types::CoreType::Int64;

        let left_ok = left.is_some_and(|core_type| match core_type {
            crate::type_system::types::CoreType::Function {
                parameters,
                return_types,
                ..
            } => {
                parameters.len() == 1
                    && return_types.len() == 1
                    && parameters[0] == int64_type
                    && return_types[0] == int64_type
            }
            _ => false,
        });
        let right_ok = right.is_some_and(|core_type| match core_type {
            crate::type_system::types::CoreType::Function {
                parameters,
                return_types,
                ..
            } => {
                parameters.len() == 1
                    && return_types.len() == 1
                    && parameters[0] == int64_type
                    && return_types[0] == int64_type
            }
            _ => false,
        });

        assert!(
            left_ok && right_ok,
            "bshl_masked/bshr_masked intrinsics should be registered as int64 -> int64 functions",
        );
    }

    #[test]
    fn test_match_basic_works() {
        const SOURCE: &str = "
entry main = f(args: string[]): int64 =>
    let n: int64 = 1
    return match n { 0 => 10, 1 => 20, _ => 30 }
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(
            result.is_ok(),
            "basic match expression over int64 should type check: {result:?}",
        );
    }

    #[test]
    fn test_match_wildcard_is_exhaustive() {
        const SOURCE: &str = "
type Message:
    Text
    Join

## Description: Entry function validates wildcard match exhaustiveness ##
entry main = f(args: string[]): int64 =>
    let msg = Message.Text
    return match msg { Message.Text => 1, _ => 0 }
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(
            result.is_ok(),
            "wildcard arm should make match exhaustive for ADT: {result:?}",
        );
    }

    #[test]
    fn test_match_nonexhaustive_produces_error() {
        const SOURCE: &str = "
type Message:
    Text
    Join

## Description: Entry function validates nonexhaustive match diagnostics ##
entry main = f(args: string[]): int64 =>
    let msg = Message.Text
    return match msg { Message.Text => 1 }
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        let errors = result.expect_err("non-exhaustive match should fail type checking");
        assert!(
            errors
                .iter()
                .any(|error| matches!(*error, TypeError::NonExhaustiveMatch { .. })),
            "expected NonExhaustiveMatch error, got: {errors:?}",
        );
    }

    #[test]
    fn test_match_guard_clause_type_checks() {
        const SOURCE: &str = "
entry main = f(args: string[]): int64 =>
    let n: int64 = 1
    return match n { x if 1 => x, _ => 0 }
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        let errors = result.expect_err("non-boolean match guard should fail type checking");
        assert!(
            errors
                .iter()
                .any(|error| matches!(*error, TypeError::InvalidOperation { .. })),
            "expected invalid operation for non-boolean guard, got: {errors:?}",
        );
    }

    #[test]
    fn test_match_arm_type_mismatch() {
        const SOURCE: &str = "
entry main = f(args: string[]): int64 =>
    let n: int64 = 1
    return match n { 1 => 1, _ => 'oops' }
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        let errors = result.expect_err("incompatible match arm result types should fail");
        assert!(
            errors
                .iter()
                .any(|error| matches!(*error, TypeError::MatchArmTypeMismatch { .. })),
            "expected MatchArmTypeMismatch, got: {errors:?}",
        );
    }

    #[test]
    fn test_match_binding_introduces_variable() {
        const SOURCE: &str = "
entry main = f(args: string[]): int64 =>
    let n: int64 = 4
    return match n { x => x + 1 }
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(
            result.is_ok(),
            "binding pattern should introduce arm-local variable: {result:?}",
        );
    }

    #[test]
    fn test_integration_pure_function_with_local_mutation() {
        const SOURCE: &str = "
pure compute = f(n: int64): int64 =>
    let mutable sum: int64 = 0
    sum = n + 1
    return sum

entry main = f(args: string[]): void =>
    return void
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(
            result.is_ok(),
            "pure function with local mutation should type check: {result:?}",
        );
    }

    #[test]
    fn test_integration_pure_function_calls_pure_function() {
        const SOURCE: &str = "
pure helper = f(x: int64): int64 =>
    return x + 1

pure caller = f(n: int64): int64 =>
    return helper(n)

entry main = f(args: string[]): void =>
    return void
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(
            result.is_ok(),
            "pure function calling pure function should type check: {result:?}",
        );
    }

    #[test]
    fn test_integration_pure_function_rejects_print() {
        const SOURCE: &str = "
pure worker = f(): void =>
    print('hello')
    return void

entry main = f(args: string[]): void =>
    return void
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(result.is_err(), "pure call to print must fail: {result:?}");

        let errors = result.expect_err("pure call to print must fail");
        assert!(
            errors.iter().any(|e| matches!(*e,
                TypeError::PurityViolation { ref callee_name, .. } if callee_name == "print"
            )),
            "expected PurityViolation for print, got: {errors:?}",
        );
    }

    #[test]
    fn test_integration_pure_function_rejects_non_pure_call() {
        const SOURCE: &str = "
let impure_fn = f(): void =>
    print('hi')
    return void

pure caller = f(): void =>
    impure_fn()
    return void

entry main = f(args: string[]): void =>
    return void
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(
            result.is_err(),
            "pure function calling impure function must fail: {result:?}",
        );

        let errors = result.expect_err("pure function calling impure function must fail");
        assert!(
            errors.iter().any(|e| matches!(*e,
                TypeError::PurityViolation { ref callee_name, .. } if callee_name == "impure_fn"
            )),
            "expected PurityViolation for impure_fn, got: {errors:?}",
        );
    }

    #[test]
    fn test_integration_pure_entry_rejected() {
        const SOURCE: &str = "
## Description: Entry function validates pure entry rejection semantics ##
pure entry main = f(args: string[]): void =>
    return void
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(
            result.is_err(),
            "pure entry must fail type checking: {result:?}"
        );

        let errors = result.expect_err("pure entry must fail type checking");
        assert!(
            errors
                .iter()
                .any(|e| matches!(*e, TypeError::PurityViolation { .. })),
            "expected PurityViolation for pure entry, got: {errors:?}",
        );
    }

    #[test]
    fn test_integration_pure_function_rejects_random() {
        const SOURCE: &str = "
pure worker = f(): int32 =>
    return random_int32()

entry main = f(args: string[]): void =>
    return void
";

        let program = parse_pipeline(SOURCE);
        let mut checker = TypeChecker::new();
        let result = checker.type_check_program(&program);
        assert!(
            result.is_err(),
            "pure call to random_int32 must fail: {result:?}",
        );

        let errors = result.expect_err("pure call to random_int32 must fail");
        assert!(
            errors.iter().any(|e| matches!(*e,
                TypeError::PurityViolation { ref callee_name, .. } if callee_name == "random_int32"
            )),
            "expected PurityViolation for random_int32, got: {errors:?}",
        );
    }
}
