//! Helper implementations for AST types
//!
//! This module contains convenience methods and helper implementations
//! for various AST node types.

extern crate alloc;
use crate::ast::{
    BorrowKind, Expr, Field, HotReloadMetadata, ImportItem, LetBinding, Parameter, Pattern,
    UnaryOp, Variant,
};
use crate::token::Span;
use alloc::string::String;

/// Only non-unit declaration results need an owned return operand.
pub fn declares_result(types: Option<&[super::Type]>) -> bool {
    types.is_some_and(|results| !results.is_empty() && !matches!(results, &[super::Type::Basic { ref name, .. }] if matches!(name.as_str(), "void" | "unit")))
}

/// A declaration's sole expression is its result when a value is declared.
/// Reuse the block and statement identities for the return and its payload;
/// preserve the expression identity used for effects, types and RC analysis.
pub fn declaration_body(
    source: &super::Stmt,
    returns_value: bool,
) -> alloc::borrow::Cow<'_, super::Stmt> {
    use super::Stmt;
    use alloc::borrow::Cow;
    let Stmt::Block {
        ref statements, id, ..
    } = *source
    else {
        return Cow::Borrowed(source);
    };
    if !returns_value {
        return Cow::Borrowed(source);
    }
    let mut body = statements
        .iter()
        .filter(|s| !matches!(**s, Stmt::Comment { .. }));
    let (
        Some(&Stmt::Expression {
            ref expr,
            span,
            id: payload,
        }),
        None,
    ) = (body.next(), body.next())
    else {
        return Cow::Borrowed(source);
    };
    Cow::Owned(Stmt::Return {
        values: vec![super::LabeledValue {
            label: String::new(),
            value: expr.clone(),
            span,
            id: payload,
        }],
        span,
        id,
    })
}

/// Only the outer call is delayed. Its `propagate` and `await` policies
/// apply when cleanup runs; its operands are evaluated at registration.
#[must_use]
pub fn deferred_call(mut action: &Expr) -> Option<&Expr> {
    if let Expr::Propagate { ref call, .. } = *action {
        action = call;
    }
    if let Expr::Unary {
        operator: UnaryOp::Await,
        ref operand,
        ..
    } = *action
    {
        action = operand;
    }
    matches!(*action, Expr::Call { .. }).then_some(action)
}

impl Parameter {
    /// Retrieve the source span associated with this parameter in const contexts.
    #[must_use]
    pub const fn span_const(&self) -> Span {
        self.span
    }

    /// Runtime helper for retrieving the parameter span.
    #[must_use]
    pub const fn span(&self) -> Span {
        self.span_const()
    }

    /// Render the parameter as `name: Type` for signature and documentation generation.
    #[must_use]
    pub fn to_signature_string(&self) -> String {
        let mut result = String::new();
        match self.borrow_kind {
            BorrowKind::Owned => {}
            BorrowKind::Ref => result.push_str("ref "),
            BorrowKind::MutableRef => result.push_str("mutable ref "),
        }
        result.push_str(&self.name);
        result.push_str(": ");
        result.push_str(&self.param_type.to_signature_string());
        result
    }
}

impl HotReloadMetadata {
    /// Shared synchronous baseline; declarations opt into eligibility explicitly.
    const fn baseline(is_hot_reloadable: bool) -> Self {
        Self {
            abi_symbol: None,
            dependencies: alloc::vec::Vec::new(),
            return_labels: alloc::vec::Vec::new(),
            is_async: false,
            is_hot_reloadable,
        }
    }

    /// Metadata with defaults for functions (not hot-reloadable until validated)
    pub const fn for_function() -> Self {
        Self::baseline(false)
    }

    /// Metadata with defaults for top-level `let` declarations
    pub const fn for_let_declaration() -> Self {
        Self::baseline(true)
    }

    /// Metadata with defaults for expressions (e.g., lambdas)
    pub const fn for_expression() -> Self {
        Self::baseline(false)
    }

    /// Metadata defaults for type declarations (not hot-reloadable by default)
    pub const fn for_type_declaration() -> Self {
        Self::baseline(false)
    }

    /// Metadata defaults for imports (never hot-reloadable)
    pub const fn for_import() -> Self {
        Self::baseline(false)
    }
}

impl Variant {
    /// Retrieve the source span associated with this variant in const contexts.
    #[must_use]
    pub const fn span_const(&self) -> Span {
        self.span
    }

    /// Runtime helper for retrieving the variant span.
    #[must_use]
    pub const fn span(&self) -> Span {
        self.span_const()
    }
}

impl Field {
    /// Retrieve the source span associated with this field definition.
    #[must_use]
    pub const fn span_const(&self) -> Span {
        self.span
    }

    /// Runtime helper returning the field span.
    #[must_use]
    pub const fn span(&self) -> Span {
        self.span_const()
    }
}

impl LetBinding {
    /// Retrieve the source span associated with this binding.
    #[must_use]
    pub const fn span_const(&self) -> Span {
        self.span
    }

    /// Runtime helper for retrieving the span outside of const contexts.
    #[must_use]
    pub const fn span(&self) -> Span {
        self.span_const()
    }
}

impl ImportItem {
    /// Retrieve the source span associated with this import item.
    #[must_use]
    pub const fn span_const(&self) -> Span {
        match *self {
            Self::Named { span, .. } | Self::Glob { span, .. } | Self::Type { span, .. } => span,
        }
    }

    /// Runtime helper for retrieving the import span.
    #[must_use]
    pub const fn span(&self) -> Span {
        self.span_const()
    }
}

impl Pattern {
    /// Retrieve the source span associated with this pattern.
    #[must_use]
    pub const fn span(&self) -> Span {
        match *self {
            Self::Wildcard { span }
            | Self::Literal { span, .. }
            | Self::Binding { span, .. }
            | Self::Variant { span, .. }
            | Self::Tuple { span, .. } => span,
        }
    }
}
