//! Collection provenance is a set of possible elements. Reading or storing a
//! callback is not a call; only an eventual invocation should report its sink.
use super::{Arguments, Edge, Output, TypeChecker};
use crate::ast::{AstNode, Expr};

impl TypeChecker {
    /// A real module member has its own summary, even if its name matches
    /// an array intrinsic or a built-in Pair field.
    pub(super) fn intrinsic_member<'ast>(
        &self,
        callee: &'ast Expr,
    ) -> Option<(&'ast Expr, &'ast str)> {
        let Expr::Member { object, member, .. } = callee else {
            return None;
        };
        if Self::output_name(callee)
            .is_some_and(|key| self.symbol_table.lookup(key.as_ref()).is_some())
        {
            return None;
        }
        Some((object, member))
    }

    /// Delay selection until the receiver's formal and factory substitutions
    /// are known. Nested zips can select more than one field in succession.
    pub(super) fn pair_field(&self, expr: &Expr) -> Option<Edge> {
        let (receiver, member) = self.intrinsic_member(expr)?;
        let index = match member {
            "first" => 0,
            "second" => 1,
            _ => return None,
        };
        Some(Edge::ResultOf(
            Box::new(self.output_argument(receiver)?),
            expr.node_id().0,
            Output::Field(index),
        ))
    }

    /// Constructor fields and zipped elements have the same projection
    /// order, independent of the source evaluation order of named fields.
    pub(super) fn pair_argument(&self, first: &Expr, second: &Expr) -> Edge {
        let fields = [first, second].map(|expr| {
            self.output_argument(expr)
                .unwrap_or_else(|| Edge::alternatives([]))
        });
        Edge::Pair(Box::new(fields))
    }

    /// Rebuild the lvalue path from the written leaf back to its binding.
    /// A field overwrite is definite, but the sibling still comes from the
    /// preceding receiver. Indexed writes must retain other elements too.
    pub(super) fn assigned_root<'ast>(
        &self,
        mut target: &'ast Expr,
        mut replacement: Edge,
    ) -> Option<(&'ast str, Edge)> {
        loop {
            match target {
                Expr::Identifier { name, .. } => return Some((name, replacement)),
                Expr::Index { object, .. } => {
                    replacement = Edge::alternatives(
                        self.output_argument(object)
                            .into_iter()
                            .chain([replacement]),
                    );
                    target = object;
                }
                Expr::Member { object, member, .. } => {
                    let sibling = match member.as_str() {
                        "first" => 1,
                        "second" => 0,
                        _ => return None,
                    };
                    let retained = match self.output_argument(object) {
                        Some(Edge::Pair(fields)) => fields[sibling].clone(),
                        Some(previous) => Edge::ResultOf(
                            Box::new(previous),
                            target.node_id().0,
                            Output::Field(sibling),
                        ),
                        None => Edge::alternatives([]),
                    };
                    let fields = if sibling == 1 {
                        [replacement, retained]
                    } else {
                        [retained, replacement]
                    };
                    replacement = Edge::Pair(Box::new(fields));
                    target = object;
                }
                Expr::Parenthesized { expr, .. } => target = expr,
                _ => return None,
            }
        }
    }

    /// Persistent edits return a new collection. Do not mutate the source
    /// binding, which can still be used independently after the edit.
    pub(super) fn array_elements(&self, callee: &Expr, args: &[Expr]) -> Option<Edge> {
        use crate::type_system::async_types::Consumer;
        if let Some((_, "submit", _)) = self.group_receiver(callee) {
            let work = self.output_argument(args.first()?)?;
            return Some(Edge::Admission(
                self.effect_owner()?.start.offset,
                Box::new(work),
            ));
        }
        match self.consumer(callee) {
            Some((_, Consumer::Batch(_) | Consumer::Timeout)) => {
                return self.output_argument(args.first()?);
            }
            Some((_, Consumer::Map | Consumer::Each)) => {
                let mapper = args.get(2)?;
                return Some(Edge::ResultOf(
                    Box::new(self.output_argument(mapper)?),
                    mapper.node_id().0,
                    Output::Result(0),
                ));
            }
            _ => {}
        }
        let (existing, added) = if let Some((object, method)) = self.intrinsic_member(callee) {
            match method {
                "at" | "pop" | "filter" | "remove_at" => (Some(object), None),
                "insert" => (Some(object), args.get(1)),
                "zip" => return Some(self.pair_argument(object, args.first()?)),
                "map" | "reduce" => {
                    let callback = self.output_argument(args.last()?)?;
                    let initial = if method == "reduce" {
                        self.output_argument(args.first()?)
                    } else {
                        None
                    };
                    return Some(transform_result(callee, callback, initial));
                }
                _ => return None,
            }
        } else {
            let key = Self::output_name(callee)?;
            let symbol = self.symbol_table.lookup(key.as_ref())?;
            if self
                .context
                .output
                .aliases
                .contains_key(&symbol.source_location.start.offset)
            {
                return None;
            }
            // An upgrade preserves the original referent's field paths, but
            // a lexical shadow is an ordinary factory with its own result.
            if self.module_resolver.visible_builtin_export(
                &self.current_module_path,
                &key,
                symbol.source_location,
            ) == Some("weak_ref")
            {
                return self.output_argument(args.first()?);
            }
            match self.output_export(&key, symbol.source_location)? {
                "append" => (args.first(), args.get(1)),
                "array_filled" => (None, args.get(1)),
                "reserve" => (args.first(), None),
                _ => return None,
            }
        };
        Some(Edge::alternatives(
            existing
                .into_iter()
                .chain(added)
                .filter_map(|expr| self.output_argument(expr)),
        ))
    }

    /// The reducer takes an accumulator before the element; the callback
    /// occupies the position after the initial accumulator argument.
    pub(in crate::type_system::checker) fn array_callback_slot<'ast>(
        &self,
        callee: &'ast Expr,
    ) -> Option<(&'ast Expr, usize)> {
        let (receiver, method) = self.intrinsic_member(callee)?;
        match method {
            "map" | "filter" => Some((receiver, 0)),
            "reduce" => Some((receiver, 1)),
            _ => None,
        }
    }

    /// Substitute the callback's actual inputs, not those of the array
    /// method. At each reduction step the accumulator may be the seed or
    /// the preceding result. The call-site identity closes that recurrence.
    pub(super) fn intrinsic_callback(
        &self,
        callee: &Expr,
        actuals: &mut Arguments,
    ) -> Option<Edge> {
        let (receiver, index) = self.array_callback_slot(callee)?;
        let callback = actuals.remove(&index)?;
        if index == 1 {
            let initial = actuals.remove(&0);
            actuals.insert(0, transform_result(callee, callback.clone(), initial));
        }
        if let Some(element) = self.output_argument(receiver) {
            actuals.insert(index, element);
        }
        Some(callback)
    }

    /// A push is an in-place update. Retain earlier alternatives as well as
    /// the new value, including symbolic formals in mutable-ref helpers.
    pub(super) fn record_push(&mut self, callee: &Expr, actuals: &Arguments) {
        let Some((Expr::Identifier { name, .. }, "push")) = self.intrinsic_member(callee) else {
            return;
        };
        let Some(added) = actuals.get(&0) else {
            return;
        };
        let Some(symbol) = self.symbol_table.lookup(name) else {
            return;
        };
        if !Self::carries_callable(&symbol.core_type) {
            return;
        }
        let aliases = &mut self.context.output.aliases;
        let slot = symbol.source_location.start.offset;
        let previous = aliases.remove(&slot);
        aliases.insert(
            slot,
            Edge::alternatives(previous.into_iter().chain([added.clone()])),
        );
    }
}

/// Maps return only callback results. Empty reductions return the seed.
fn transform_result(callee: &Expr, callback: Edge, initial: Option<Edge>) -> Edge {
    let result = Edge::ResultOf(Box::new(callback), callee.node_id().0, Output::Result(0));
    if let Some(seed) = initial {
        Edge::alternatives([seed, result])
    } else {
        result
    }
}
