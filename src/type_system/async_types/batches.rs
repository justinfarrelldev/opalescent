//! Consuming literals are never materialized as ordinary arrays. A conditional
//! selects exactly one literal at construction, before any child is activated.
use super::{BatchMode, CoreType, batch, nominal, outcome, promise};
use crate::ast::{AstNode, Expr, LiteralValue, Stmt};
extern crate alloc;
use alloc::{collections::BTreeMap, sync::Arc};

/// Project a unary async callback into the cold group signature. The
/// mapper itself can only fail at admission; member failures stay inside.
pub fn mapped(callback: &CoreType, limit: &Expr) -> Option<CoreType> {
    let CoreType::Function { return_types, .. } = callback else {
        return None;
    };
    if !super::is_async_callable(callback) {
        return None;
    }
    let mut jobs = return_types.clone();
    super::construct(&mut jobs);
    let group = batch(&jobs, BatchMode::Settle)?;
    if super::limits::constant_limit(limit).is_some() {
        return Some(group);
    }
    let (fields, _) = outcome(&group)?;
    Some(promise(
        fields.first()?.clone(),
        vec![nominal("InvalidConcurrencyLimitError")],
        false,
    ))
}

/// Node identity and source offset within a single module.
type MemberTypes = BTreeMap<(usize, usize), CoreType>;

/// Module-local member signatures captured before lexical guards go out of
/// scope. The offset also distinguishes nested parser node-id sequences.
#[derive(Clone, Debug, Default)]
pub struct Layouts(Option<Arc<MemberTypes>>);

impl Layouts {
    /// Programs without batches do not need a layout table.
    pub const fn empty() -> Self {
        Self(None)
    }

    /// Freeze the actual producer before the next member can shadow it.
    pub fn record(&mut self, item: &Expr, ty: CoreType) {
        let members = Arc::make_mut(self.0.get_or_insert_default());
        members.insert((item.node_id().0, item.span().start.offset), ty);
    }

    /// Only a verified manager method records a promise on its callee.
    /// Ordinary calls with a same-spelled method retain their own ABI.
    pub fn group_request(&self, callee: &Expr) -> Option<&CoreType> {
        if !matches!(*callee.direct_callee(), Expr::Member {ref member,..} if matches!(member.as_str(),"submit" | "finish" | "shutdown_gracefully"))
        {
            return None;
        }
        if self.writer_method(callee) {
            return None;
        }
        self.member(callee).filter(|ty| outcome(ty).is_some())
    }

    /// Both managers and response writers have a finish operation. Only
    /// the latter has a private writer marker on the borrowed receiver.
    fn writer_method(&self, callee: &Expr) -> bool {
        let Expr::Member { ref object, .. } = *callee.direct_callee() else {
            return false;
        };
        self.member(object).and_then(super::transport_identity) == Some(super::HTTP_WRITER)
    }

    /// Disambiguate `write_bytes` on file and HTTP writers by checked identity.
    pub fn file_method(&self, callee: &Expr) -> bool {
        let Expr::Member { ref object, .. } = *callee.direct_callee() else {
            return false;
        };
        self.member(object)
            .and_then(super::files::identity)
            .is_some()
    }

    /// A peer method has a checked cold packet, not a callable field layout.
    pub fn peer_operation(&self, callee: &Expr) -> Option<&CoreType> {
        let Expr::Member { ref member, .. } = *callee.direct_callee() else {
            return None;
        };
        if !matches!(
            member.as_str(),
            "read_bytes"
                | "write_all"
                | "read_frame"
                | "write_frame"
                | "read_all"
                | "respond"
                | "begin_response"
        ) && !self.writer_method(callee)
            && !self.file_method(callee)
        {
            return None;
        }
        self.member(callee.direct_callee())
            .filter(|ty| outcome(ty).is_some())
    }

    /// Streaming handles use a lexical loan instead of a buffered RC share.
    pub fn download_method(&self, callee: &Expr) -> bool {
        matches!(self.member(callee.direct_callee()), Some(&CoreType::Generic {ref name, ..}) if name == super::DOWNLOAD)
    }

    /// Only a private response identity can use the HTTP inspection ABI.
    pub fn response_method(&self, callee: &Expr) -> Option<&'static CoreType> {
        let Expr::Member { ref member, .. } = *callee.direct_callee() else {
            return None;
        };
        if self.download_method(callee) {
            return (member == "ensure_success").then_some(&CoreType::Unit);
        }
        if !matches!(self.member(callee.direct_callee())?, &CoreType::Generic {ref name, ..} if name == super::HTTP_RESPONSE)
        {
            return None;
        }
        match member.as_str() {
            "text" => Some(&CoreType::String),
            "ensure_success" => Some(&CoreType::Unit),
            _ => None,
        }
    }

    /// A verified shutdown method either borrows the listener or seals it.
    /// Same-spelled ordinary methods retain their own calling convention.
    pub fn shutdown_method(&self, callee: &Expr) -> Option<&CoreType> {
        let Expr::Member { ref member, .. } = *callee.direct_callee() else {
            return None;
        };
        let result = self.member(callee)?;
        match (member.as_str(), result) {
            ("shutdown_control", &CoreType::Generic { ref name, .. })
                if name == super::TCP_CONTROL =>
            {
                Some(result)
            }
            ("stop_accepting", &CoreType::Unit) => Some(result),
            _ => None,
        }
    }

    /// Only a checker-certified listener method produces this result marker.
    pub fn bound_address(&self, callee: &Expr) -> bool {
        matches!(*callee.direct_callee(), Expr::Member { ref member, .. } if member == "bound_address")
            && self.member(callee) == Some(&CoreType::String)
    }

    /// Used by both observation inference and the typed member visitor.
    pub fn member(&self, item: &Expr) -> Option<&CoreType> {
        self.0
            .as_ref()?
            .get(&(item.node_id().0, item.span().start.offset))
    }
}

/// A literal and the node whose children must move into the batch owner.
#[derive(Clone, Copy)]
pub struct Literal<'ast> {
    /// Source identity for affine flow.
    pub source: &'ast Expr,
    /// Operands evaluated in order only if selected.
    pub members: &'ast [Expr],
}

/// A plain batch or a runtime choice between two consuming literals.
#[derive(Clone, Copy)]
pub struct Input<'ast> {
    /// Plain input or true branch.
    pub first: Literal<'ast>,
    /// Selector and false branch, when present.
    pub alternative: Option<(&'ast Expr, Literal<'ast>)>,
}

/// Grouping cannot obscure a literal batch or a known boolean selector.
fn ungroup(mut expr: &Expr) -> &Expr {
    while let Expr::Parenthesized { expr: inner, .. } = expr {
        expr = inner;
    }
    expr
}

/// Prove only pure literal selectors. Never execute a call during inference
/// or erase the runtime evaluation of a selector with unknown effects.
fn selected_arm(mut condition: &Expr) -> Option<bool> {
    let mut inverted = false;
    loop {
        match *ungroup(condition) {
            Expr::Literal {
                value: LiteralValue::Boolean(value),
                ..
            } => return Some(value != inverted),
            Expr::Unary {
                operator: crate::ast::UnaryOp::Not,
                ref operand,
                ..
            } => {
                inverted = !inverted;
                condition = operand;
            }
            _ => return None,
        }
    }
}

/// Reject aliases and ordinary array-producing calls.
fn literal(expr: &Expr) -> Option<Literal<'_>> {
    let source = ungroup(expr);
    let Expr::Array { elements, .. } = source else {
        return None;
    };
    Some(Literal {
        source,
        members: elements,
    })
}

/// Do not silently discard side effects in either branch.
fn branch(stmt: &Stmt) -> Option<Literal<'_>> {
    let Stmt::Block { statements, .. } = stmt else {
        return None;
    };
    let mut body = statements
        .iter()
        .filter(|item| !matches!(item, Stmt::Comment { .. }));
    let Stmt::Expression { expr, .. } = body.next()? else {
        return None;
    };
    if body.next().is_some() {
        return None;
    }
    literal(expr)
}

impl<'ast> Input<'ast> {
    /// The checker and both lowering paths must agree on every member.
    pub fn parse(expr: &'ast Expr) -> Option<Self> {
        if let Expr::If {
            condition,
            then_branch,
            else_branch: Some(other),
            ..
        } = ungroup(expr)
        {
            Some(Self {
                first: branch(then_branch)?,
                alternative: Some((condition, branch(other)?)),
            })
        } else {
            Some(Self {
                first: literal(expr)?,
                alternative: None,
            })
        }
    }

    /// Include both arms when deriving the common packet layout. This is
    /// not the evaluation order: only one arm executes.
    pub fn members(self) -> impl Iterator<Item = &'ast Expr> {
        self.first.members.iter().chain(
            self.alternative
                .into_iter()
                .flat_map(|(_, other)| other.members),
        )
    }

    /// Static selectors still typecheck both arms, but only the selected
    /// cardinality determines whether the runtime needs an empty error lane.
    fn emptiness(self) -> (bool, bool) {
        let first = self.first.members.is_empty();
        let Some((condition, other)) = self.alternative else {
            return (first, first);
        };
        let second = other.members.is_empty();
        if let Some(selected) = selected_arm(condition) {
            let empty = if selected { first } else { second };
            return (empty, empty);
        }
        (first && second, first || second)
    }

    /// A choice with no possible winner is rejected at its construction site.
    pub(crate) fn known_empty(self, mode: BatchMode) -> bool {
        matches!(mode, BatchMode::Race | BatchMode::FirstSuccess) && self.emptiness().0
    }

    /// Use one physical packet for all arms, including infallible winners.
    pub(crate) fn signature(self, members: &[CoreType], mode: BatchMode) -> Option<CoreType> {
        let ty = batch(members, mode)?;
        if matches!(mode, BatchMode::Race | BatchMode::FirstSuccess) && self.emptiness().1 {
            let (values, errors) = outcome(&ty)?;
            let mut leaves = errors.to_vec();
            leaves.push(nominal("EmptyBatchError"));
            return Some(promise(values.first()?.clone(), leaves, false));
        }
        Some(ty)
    }
}
