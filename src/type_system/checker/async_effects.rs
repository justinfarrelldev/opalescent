//! Check the execution context separately from promise construction. A nested
//! synchronous function must never inherit its creator's suspension permission.
use super::{FallibleCallShape, TypeChecker, TypeError, output_effects::branches::LabelRead};
use crate::ast::{AstNode, BorrowKind, Expr, Parameter};
use crate::token::Span;
use crate::type_system::{async_types, types::CoreType};

/// Only an isolated child owns a scheduler for its entry point.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Submission {
    /// Cooperative CPU pool.
    Threaded,
    /// Native blocking pool.
    Blocking,
    /// Supervised process.
    Isolated,
}

/// Capturing the producer does not imply its result will be inspected.
#[derive(Clone)]
pub(super) struct Producer {
    /// Label order at construction, before evaluating later operands.
    labels: Vec<String>,
    /// Symbolic dependency needed only if this result is observed.
    read: Option<LabelRead>,
}

/// Keep diagnostics at the rejected operation or parameter, not its owner.
pub(super) fn invalid(span: Span, reason: &str) -> TypeError {
    TypeError::ConstraintSolvingFailed {
        reason: reason.to_owned(),
        span: TypeError::span_from_span(span),
    }
}

/// Parentheses do not change whether a guard observes an operation.
pub(super) fn observes(mut expr: &Expr) -> bool {
    while let Expr::Parenthesized {
        expr: ref inner, ..
    } = *expr
    {
        expr = inner;
    }
    matches!(
        *expr,
        Expr::Unary {
            operator: crate::ast::UnaryOp::Await,
            ..
        }
    )
}

impl TypeChecker {
    /// Both cold and started annotations carry the expanded error leaves.
    pub(super) fn operation_annotation(
        &self,
        success: &crate::ast::Type,
        errors: &[crate::ast::Type],
        started: bool,
        bindings: &[(String, CoreType)],
    ) -> Result<CoreType, TypeError> {
        let result = self.ast_type_to_core_type_with_generics(success, bindings)?;
        let mut leaves = Vec::new();
        for error in errors {
            leaves.extend(self.resolve_error_annotation_type_with_generics(error, bindings)?);
        }
        Ok(async_types::promise(result, leaves, started))
    }

    /// Cold calls retain all parameters directly. A generic helper may
    /// forward only a subset of its parameters into a captured aggregate.
    pub(super) fn validate_capture_argument(
        &mut self,
        callee: &Expr,
        index: usize,
        span: Span,
        parameter: &CoreType,
        cold: bool,
    ) -> Result<(), TypeError> {
        if cold {
            self.check_async_capture_shape(parameter, span)?;
        }
        // Direct callbacks have their own provider token. If the helper
        // embeds one into a mapper input array, that token is not carried.
        let raw_callback = matches!(*parameter, CoreType::Function { .. })
            && !async_types::is_async_callable(parameter);
        if raw_callback || (!cold && self.check_async_capture_shape(parameter, span).is_err()) {
            self.record_capture_constraint(callee, index, span, parameter);
        }
        Ok(())
    }

    /// Diagnostic shared with the linked generic capture check.
    pub(super) const RAW_CALLBACK_CAPTURE: &'static str = "aggregate cannot own a synchronous callback provider across suspension; pass the callback directly";

    /// A direct function has a provider token in a frame or closure. Raw
    /// callback fields in a collection or nominal payload have no such owner.
    /// Do not let one escape by retaining only the outer RC allocation.
    pub(super) fn check_async_capture_shape(
        &self,
        ty: &CoreType,
        span: Span,
    ) -> Result<(), TypeError> {
        if matches!(*ty, CoreType::Function { .. }) || async_types::outcome(ty).is_some() {
            return Ok(());
        }
        let mut pending = vec![ty];
        let mut visited = super::BTreeSet::new();
        while let Some(child) = pending.pop() {
            match *child {
                CoreType::Function { .. } if !async_types::is_async_callable(child) => {
                    return Err(invalid(span, Self::RAW_CALLBACK_CAPTURE));
                }
                CoreType::Array(ref item) => pending.push(item),
                CoreType::Generic {
                    ref name,
                    ref type_args,
                } => {
                    pending.extend(type_args);
                    if visited.insert(name) {
                        if let Some(fields) = self.adt_fields_for_owner(name) {
                            pending.extend(fields.values());
                        }
                        for variant in self.adt_variants.get(name).into_iter().flatten() {
                            if let Some(fields) = self.adt_fields_for_owner(variant) {
                                pending.extend(fields.values());
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Install a lexical execution effect and restore it even on a typing error.
    pub(super) fn in_callable<T>(
        &mut self,
        is_async: bool,
        owner: Span,
        parameters: &[Parameter],
        body: super::operation_flow::Body<'_>,
        check: impl FnOnce(&mut Self) -> Result<T, TypeError>,
    ) -> Result<T, TypeError> {
        if is_async {
            if let Some(parameter) = parameters
                .iter()
                .find(|p| p.borrow_kind != BorrowKind::Owned)
            {
                return Err(invalid(
                    parameter.span,
                    "async parameters must be owned; finish the borrow in a synchronous helper",
                ));
            }
        }
        let previous = core::mem::replace(&mut self.context.is_async, is_async);
        let enclosing = core::mem::take(&mut self.context.operations);
        self.context.operations.labels.clone_from(&enclosing.labels);
        let result = check(self);
        let mut facts = core::mem::replace(&mut self.context.operations, enclosing);
        self.context.is_async = previous;
        let signature = result?;
        if is_async && matches!(body, super::operation_flow::Body::Lambda(..)) {
            facts.lift_clones(owner, &mut self.context.operations);
        }
        let graph = &mut self.context.output;
        let released = facts.verify(body, graph, owner.start.offset)?;
        graph.worker_body(owner.start.offset, parameters, body);
        if !is_async && !released.is_empty() {
            graph.released_inputs.insert(owner.start.offset, released);
        }
        // The callable owns its affine obligations, but captured producers
        // still depend on reaching definitions in any enclosing loop.
        if !self.context.output.loop_sites.is_empty() {
            self.context
                .operations
                .label_reads
                .extend(facts.label_reads);
        }
        Ok(signature)
    }

    /// Isolate break targets but propagate suspension and return evidence
    /// out through enclosing loops. Restore the previous target on errors too.
    pub(super) fn check_loop_progress(
        &mut self,
        body: &crate::ast::Stmt,
        expected: Option<&[CoreType]>,
        unbounded: Option<Span>,
        condition: Option<&Expr>,
    ) -> Result<(), TypeError> {
        let before = self.context.operations.progress_points;
        let outer = core::mem::take(&mut self.context.operations.break_seen);
        let site = body.span().start.offset;
        let labels = self.context.operations.labels.clone();
        let first_read = self.context.operations.label_reads.len();
        self.context.output.begin_loop(site);
        let first_jump = self.first_jump();
        // An abrupt last statement contributes no fallthrough backedge.
        // Keep the header seed, then join only explicit continue states.
        let header = Self::branch_exits(body).then(|| self.binding_state());
        self.context.output.loop_sites.push(site);
        // Both successors of a while test see its writes. The false edge
        // exits directly; only the body can feed the next pre-test header.
        let mut tested = None;
        let result = (|| {
            if let Some(test) = condition {
                let ty = self.type_check_expr(test)?;
                super::helpers::ensure_boolean_type(&ty, test.span(), "while condition")?;
                if unbounded.is_none() {
                    tested = Some(self.binding_state());
                }
                // Guard bindings in the condition belong to the surrounding
                // scope, unlike declarations inside the repeated body.
                return self.within_new_scope(|checker| {
                    checker.type_check_stmt_with_return(body, expected)
                });
            }
            self.type_check_stmt_with_return(body, expected)
        })();
        self.context.output.loop_sites.pop();
        if let Some(seed) = header {
            self.swap_bindings(seed);
        }
        let mut breaks = self.close_jumps(first_jump);
        breaks.extend(tested);
        self.context.output.end_loop(site);
        self.context.operations.join_labels(&labels);
        let ambiguous = self.close_header_labels(site, &mut breaks, first_read);
        let exited = core::mem::replace(&mut self.context.operations.break_seen, outer);
        result?;
        if let Some(span) = ambiguous {
            return Err(invalid(
                span,
                "ambiguous awaited result labels across a loop backedge",
            ));
        }
        self.merge_loop_exits(breaks, unbounded.is_some() || condition.is_some());
        if let Some(span) = unbounded.filter(|_| !exited) {
            self.check_async_progress(before, span);
        }
        Ok(())
    }

    /// Snapshot the producer before arguments can reassign it. The original
    /// symbolic read, not the wrapper name, participates in loop checks.
    pub(super) fn snapshot_producer(&mut self, callee: &Expr, source: &Expr) {
        let producer = self.producer(source);
        self.context
            .operations
            .call_labels
            .insert(callee.direct_callee().node_id().0, producer);
    }

    /// Retrieve only the snapshot for this invocation, never an earlier alias.
    fn producer_snapshot(&self, callee: &Expr) -> Option<&Producer> {
        self.context
            .operations
            .call_labels
            .get(&callee.direct_callee().node_id().0)
    }

    /// Unlabeled results have no ordering dependency to carry around a loop.
    fn producer(&self, expr: &Expr) -> Producer {
        let labels = self.eventual_labels(expr);
        let read = if labels.is_empty() {
            None
        } else {
            self.producer_read(expr)
        };
        Producer { labels, read }
    }

    /// Follow moves and starts back to the snapshot, never the producer's
    /// current value. A discard needs no particular success label order.
    fn producer_read(&self, expr: &Expr) -> Option<LabelRead> {
        match *expr {
            Expr::Parenthesized { ref expr, .. }
            | Expr::Unary {
                operator: crate::ast::UnaryOp::Start(_),
                operand: ref expr,
                ..
            } => self.producer_read(expr),
            Expr::Call { ref callee, .. } => self.producer_snapshot(callee).map_or_else(
                || self.producer_read(callee),
                |snapshot| snapshot.read.clone(),
            ),
            Expr::Identifier { ref name, .. } => {
                let slot = self.symbol_table.lookup(name)?.source_location.start.offset;
                Some(
                    self.context
                        .operations
                        .bound_reads
                        .get(&slot)
                        .cloned()
                        .unwrap_or_else(|| self.context.output.label_read(slot, expr.span())),
                )
            }
            _ => None,
        }
    }

    /// Attach eventual labels to the new lexical owner.
    pub(super) fn bind_labels(&mut self, span: Span, expr: &Expr, operation: bool) {
        // A callback copy is not a call. Its symbolic edge is available at
        // the actual invocation, unless an intervening assignment kills it.
        let labels = self.eventual_labels(expr);
        if operation && !labels.is_empty() {
            if let Some(read) = self.producer_read(expr) {
                self.context
                    .operations
                    .bound_reads
                    .insert(span.start.offset, read);
            }
        }
        self.context
            .operations
            .labels
            .insert(span.start.offset, labels);
    }

    /// Only a direct lexical assignment replaces a callable's known shape.
    pub(super) fn assign_labels(&mut self, target: &Expr, value: &Expr) {
        if let Expr::Identifier { ref name, .. } = *target {
            if let Some(symbol) = self.symbol_table.lookup(name) {
                let position = symbol.source_location.start.offset;
                let labels = self.eventual_labels(value);
                self.context.operations.labels.insert(position, labels);
            }
        }
    }

    /// The warning deliberately targets only syntactically unbounded loops.
    /// No synchronous helper (including diagnostic output) is a scheduler turn.
    pub(super) fn check_async_progress(&mut self, before: usize, span: Span) {
        if self.context.is_async && self.context.operations.progress_points == before {
            self.push_warning(crate::type_system::errors::Warning::AsyncStall {
                span: TypeError::span_from_span(span),
                suppression_annotation: None,
            });
        }
    }

    /// Record a possible exit from a loop in the current callable.
    pub(super) const fn note_progress(&mut self) {
        let count = &mut self.context.operations.progress_points;
        *count = count.saturating_add(1);
    }

    /// Follow a direct producer, local function alias or promise move. Imported
    /// declarations use the same label table as synchronous multi-returns.
    pub(super) fn eventual_labels(&self, expr: &Expr) -> Vec<String> {
        match *expr {
            Expr::Identifier { ref name, .. } => {
                if let Some(symbol) = self.symbol_table.lookup(name) {
                    if let Some(labels) = self
                        .context
                        .operations
                        .labels
                        .get(&symbol.source_location.start.offset)
                    {
                        return labels.clone();
                    }
                }
                self.function_return_labels(name)
                    .unwrap_or_default()
                    .to_vec()
            }
            Expr::Parenthesized { ref expr, .. }
            | Expr::Unary {
                operator: crate::ast::UnaryOp::Start(_),
                operand: ref expr,
                ..
            } => self.eventual_labels(expr),
            Expr::Call {
                ref callee,
                ref args,
                ..
            } => {
                if let Some(snapshot) = self.producer_snapshot(callee) {
                    return snapshot.labels.clone();
                }
                if matches!(
                    self.consumer(callee),
                    Some((_, async_types::Consumer::Timeout))
                ) {
                    return args
                        .first()
                        .map_or_else(Vec::new, |job| self.eventual_labels(job));
                }
                self.eventual_labels(callee)
            }
            Expr::Lambda { ref metadata, .. } => metadata.return_labels.clone(),
            Expr::Member {
                ref object,
                ref member,
                ..
            } => {
                if let Expr::Identifier { ref name, .. } = **object {
                    return self
                        .function_return_labels(&format!("{name}.{member}"))
                        .unwrap_or_default()
                        .to_vec();
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Resolve arguments in the caller. Only the target's declared failures
    /// travel with the cold result, not errors evaluating its arguments.
    pub(super) fn check_threaded(
        &mut self,
        operand: &Expr,
        span: Span,
    ) -> Result<CoreType, TypeError> {
        let Expr::Call {
            ref callee,
            ref generic_args,
            ref args,
            ..
        } = *operand
        else {
            return Err(invalid(span, "threaded requires a synchronous call"));
        };
        let operation = self.check_worker_call(
            callee,
            generic_args.as_deref(),
            args,
            operand.span(),
            span,
            Submission::Threaded,
        )?;
        self.context
            .batch_layouts
            .record(operand, operation.clone());
        Ok(operation)
    }

    /// Process arguments execute here; only the certified target executes
    /// elsewhere. Its ability to stop is not required by a parent deadline.
    pub(super) fn check_isolated(
        &mut self,
        operand: &Expr,
        span: Span,
    ) -> Result<CoreType, TypeError> {
        let Expr::Call {
            ref callee,
            generic_args: None,
            ref args,
            ..
        } = *operand
        else {
            return Err(invalid(
                span,
                "isolated requires a named process entry call",
            ));
        };
        let target = callee.direct_callee();
        self.context.output.isolated_submission(target, operand);
        let job = self.check_worker_call(
            target,
            None,
            args,
            operand.span(),
            span,
            Submission::Isolated,
        )?;
        let Some((&[ref result], declared)) = async_types::outcome(&job) else {
            return Err(invalid(span, "isolated requires one serializable result"));
        };
        let Some(&CoreType::Function { ref parameters, .. }) =
            self.context.batch_layouts.member(target)
        else {
            return Err(invalid(span, "missing isolated entry signature"));
        };
        let binary = crate::standard_helpers::Kind::Bytes.core();
        if parameters.contains(&binary) || *result == binary || declared.len() > 1 {
            return Err(invalid(
                span,
                "isolated requires a supported wire layout and unambiguous error identity",
            ));
        }
        let mut errors = declared.to_vec();
        for name in [
            "ProcessLaunchError",
            "ProcessTransferError",
            "ProcessCommunicationError",
            "ProcessUnexpectedExitError",
        ] {
            errors.push(CoreType::Generic {
                name: name.to_owned(),
                type_args: Vec::new(),
            });
        }
        let operation = async_types::promise(result.clone(), errors, false);
        self.context
            .batch_layouts
            .record(operand, operation.clone());
        Ok(operation)
    }

    /// Dynamic int32 values are validated at activation, not at construction.
    pub(super) fn check_limit(name: &str, limit: &Expr, ty: &CoreType) -> Result<(), TypeError> {
        let valid =
            async_types::limits::constant_limit(limit).map_or(*ty == CoreType::Int32, |n| {
                n > 0
                    && i32::try_from(n).is_ok()
                    && matches!(*ty, CoreType::Int32 | CoreType::Int64)
            });
        if valid {
            Ok(())
        } else {
            Err(invalid(
                limit.span(),
                &format!("{name} requires a positive int32 limit"),
            ))
        }
    }

    /// The first operand names code, not a function object crossing the pool.
    pub(super) fn check_blocking(
        &mut self,
        name: &str,
        consumer: &Expr,
        generics: Option<&[crate::ast::Type]>,
        args: &[Expr],
        span: Span,
    ) -> Result<CoreType, TypeError> {
        let Some((target, inputs)) = args.split_first().filter(|_| generics.is_none()) else {
            return Err(invalid(span, "expected run_blocking(function, inputs...)"));
        };
        if let Some(binding) = self.symbol_table_mut().lookup_mut(name) {
            binding.read_count = binding.read_count.saturating_add(1);
        }
        self.context.output.blocking_submission(target, consumer);
        let operation = self.check_worker_call(
            target.direct_callee(),
            None,
            inputs,
            span,
            span,
            Submission::Blocking,
        )?;
        self.context
            .batch_layouts
            .record(consumer, operation.clone());
        Ok(operation)
    }

    /// Check the synchronous signature without executing its body on the caller.
    fn check_worker_call(
        &mut self,
        callee: &Expr,
        generics: Option<&[crate::ast::Type]>,
        args: &[Expr],
        call_span: Span,
        span: Span,
        submission: Submission,
    ) -> Result<CoreType, TypeError> {
        self.validate_call_preconditions(callee)?;
        let signature = self.check_direct_callee(callee)?;
        if submission != Submission::Threaded
            && matches!(signature, CoreType::Function { ref generic_params, .. } if !generic_params.is_empty())
        {
            return Err(invalid(
                callee.span(),
                if submission == Submission::Isolated {
                    "isolated requires a concrete process entry; wrap the generic target in a non-generic function"
                } else {
                    "run_blocking requires a concrete synchronous function; wrap the generic target in a non-generic function"
                },
            ));
        }
        let asynchronous = async_types::is_async_callable(&signature);
        if asynchronous && submission != Submission::Isolated {
            return Err(invalid(
                span,
                "threaded requires a synchronous call; start or await async work directly",
            ));
        }
        self.require_worker_target(callee, span)?;
        self.context.batch_layouts.record(callee, signature.clone());
        let CoreType::Function {
            parameters,
            error_types,
            return_types,
            ..
        } = async_types::root_signature(signature)
        else {
            return Err(invalid(span, "threaded requires a synchronous call"));
        };
        let resolved = self.resolve_call_with_handling(callee, generics, args, call_span, true)?;
        self.worker_operation(
            callee,
            &parameters,
            if asynchronous {
                &return_types
            } else {
                &resolved.return_types
            },
            error_types,
            span,
        )
    }

    /// Preserve the callback identity separately from the ordered result ABI.
    pub(super) fn check_parallel_map(
        &mut self,
        name: &str,
        generics: Option<&[crate::ast::Type]>,
        args: &[Expr],
        span: Span,
    ) -> Result<CoreType, TypeError> {
        let [ref input, ref mapper] = *args else {
            return Err(invalid(span, "expected map_threaded(inputs, function)"));
        };
        let source = self.consume_argument(name, generics, core::slice::from_ref(input), span)?;
        let CoreType::Array(ref element) = source else {
            return Err(invalid(
                input.span(),
                "map_threaded requires an input array",
            ));
        };
        self.check_async_capture_shape(&source, input.span())?;
        self.record_mapper_capture(input);
        let signature = self.type_check_expr(mapper)?;
        self.require_worker_target(mapper, span)?;
        self.validate_callback_value(mapper, &signature)?;
        let CoreType::Function {
            ref parameters,
            ref return_types,
            ref error_types,
            ref generic_params,
        } = signature
        else {
            return Err(invalid(mapper.span(), "expected a synchronous mapper"));
        };
        if !generic_params.is_empty() {
            return Err(invalid(
                mapper.span(),
                "map_threaded cannot dispatch a generic mapper; pass a concrete synchronous wrapper",
            ));
        }
        if async_types::is_async_callable(&signature)
            || parameters.as_slice() != core::slice::from_ref(element.as_ref())
        {
            return Err(invalid(
                mapper.span(),
                "map_threaded requires a unary synchronous function matching the input elements",
            ));
        }
        let mut inputs = super::output_effects::CallInputs::default();
        self.snapshot_input(&mut inputs, 0, input);
        // Effects use the declaration reference; the layout below belongs
        // to the original argument, including any grouping parentheses.
        let direct = mapper.direct_callee();
        self.record_output_call(direct, &[])?;
        self.finish_output_call(direct, &[], inputs);
        let member =
            self.worker_operation(mapper, parameters, return_types, error_types.clone(), span)?;
        let mode = if error_types.is_empty() {
            async_types::BatchMode::All
        } else {
            async_types::BatchMode::Settle
        };
        self.context.batch_layouts.record(mapper, signature);
        async_types::batch(&[member], mode)
            .ok_or_else(|| invalid(span, "unsupported worker result"))
    }

    /// Never load a lazy function slot on another execution domain.
    fn require_worker_target(&self, callee: &Expr, span: Span) -> Result<(), TypeError> {
        let direct = callee.direct_callee();
        let isolated = if let Expr::Identifier { ref name, .. } = *direct {
            self.symbol_table
                .lookup(name)
                .is_some_and(|symbol| self.context.output.worker_target(symbol))
        } else {
            false
        };
        if !isolated {
            return Err(invalid(
                span,
                "cannot verify worker isolation through a callable slot; name the synchronous module function directly",
            ));
        }
        Ok(())
    }

    /// Share transfer checks and linked provider certification across submissions.
    fn worker_operation(
        &mut self,
        callee: &Expr,
        parameters: &[CoreType],
        results: &[CoreType],
        error_types: Vec<CoreType>,
        span: Span,
    ) -> Result<CoreType, TypeError> {
        let owner = self
            .symbol_table
            .current_function_span()
            .ok_or_else(|| invalid(span, "cannot verify worker isolation outside a callable"))?;
        self.context.output.worker_call(
            owner.start.offset,
            callee.direct_callee().node_id().0,
            span,
        );
        for (index, ty) in parameters.iter().chain(results).enumerate() {
            if !super::helpers::is_numeric_type(ty)
                && *ty != crate::standard_helpers::Kind::Bytes.core()
                && !matches!(*ty, CoreType::String | CoreType::Boolean | CoreType::Unit)
            {
                if let Some(field) = self.worker_builder_field(ty) {
                    let location = if index < parameters.len() {
                        format!("argument {}", index.saturating_add(1))
                    } else {
                        "result".to_owned()
                    };
                    let name = match *callee.direct_callee() {
                        Expr::Identifier { ref name, .. } => name.as_str(),
                        _ => "worker target",
                    };
                    return Err(invalid(
                        span,
                        &format!(
                            "{name} -> {location}{field}: cannot transfer StringBuilder; finish the builder in its owner and pass immutable text instead"
                        ),
                    ));
                }
                return Err(invalid(
                    span,
                    &format!(
                        "threaded cannot transfer {ty}; pass a closed immutable value instead"
                    ),
                ));
            }
        }
        let [ref value] = *results else {
            return Err(invalid(
                span,
                "threaded requires a single transferable result",
            ));
        };
        Ok(async_types::promise(value.clone(), error_types, false))
    }

    /// Descend product layouts only to explain a rejected transfer, never to allow it.
    fn worker_builder_field(&self, root: &CoreType) -> Option<String> {
        let mut pending = vec![(
            root.clone(),
            String::new(),
            super::BTreeMap::<String, Vec<CoreType>>::new(),
        )];
        while let Some((item, path, mut ancestors)) = pending.pop() {
            let CoreType::Generic {
                ref name,
                ref type_args,
            } = item
            else {
                continue;
            };
            if name == "StringBuilder" {
                return Some(path);
            }
            // A repeated nominal must descend into a finite supplied argument,
            // not expand a recursive field into ever-growing instantiations.
            if ancestors
                .get(name)
                .is_some_and(|previous| !Self::worker_nested_argument(&item, previous))
            {
                continue;
            }
            ancestors.insert(name.clone(), type_args.clone());
            for (field, template) in self.adt_fields_for_owner(name).into_iter().flatten().rev() {
                let concrete = self.worker_product_field(name, type_args, template);
                pending.push((concrete, format!("{path}.{field}"), ancestors.clone()));
            }
        }
        None
    }

    /// Imported layouts have the formal variables in the type symbol, even
    /// when the local constructor metadata was not registered for that type.
    fn worker_product_field(
        &self,
        name: &str,
        actuals: &[CoreType],
        template: &CoreType,
    ) -> CoreType {
        use crate::type_system::{substitution::Substitution, symbol_table::SymbolType};
        if self.adt_generic_params_for(name).is_some() {
            return self.resolve_generic_adt_field_type(name, actuals, template);
        }
        let Some(symbol) = self
            .symbol_table
            .lookup(name)
            .filter(|symbol| symbol.symbol_type == SymbolType::Type)
        else {
            return template.clone();
        };
        let CoreType::Generic {
            type_args: ref formals,
            ..
        } = symbol.core_type
        else {
            return template.clone();
        };
        if formals.len() != actuals.len() {
            return template.clone();
        }
        let mut substitution = Substitution::empty();
        for (formal, actual) in formals.iter().zip(actuals) {
            let CoreType::Variable(ref variable) = *formal else {
                return template.clone();
            };
            substitution = Substitution::single(variable.id, actual.clone()).compose(&substitution);
        }
        substitution.apply(template)
    }

    /// Strict subterms cannot recur forever, even with recursive product layouts.
    fn worker_nested_argument(item: &CoreType, arguments: &[CoreType]) -> bool {
        let mut pending: Vec<_> = arguments.iter().collect();
        while let Some(ty) = pending.pop() {
            if ty == item {
                return true;
            }
            match *ty {
                CoreType::Generic { ref type_args, .. } => pending.extend(type_args),
                CoreType::Array(ref inner) => pending.push(inner),
                _ => {}
            }
        }
        false
    }

    /// Admission consumes the cold handle without an implicit yield. Only
    /// supervision transfers the observation error set to the owner here.
    pub(super) fn check_start(
        &mut self,
        operand: &Expr,
        policy: crate::ast::StartPolicy,
        span: Span,
    ) -> Result<CoreType, TypeError> {
        use crate::ast::StartPolicy;
        if !self.context.is_async {
            return Err(invalid(span, "start requires an async function"));
        }
        if let Expr::Call { ref callee, .. } = *operand.direct_callee() {
            self.context
                .operations
                .sockets
                .dispatch
                .insert(callee.node_id().0);
        }
        let ty = self.type_check_expr(operand)?;
        if super::using_cleanup::acquisition_operation(&ty) {
            return Err(invalid(
                span,
                "cannot start a resource acquisition; use `using source = propagate await open(...)` directly",
            ));
        }
        let (_, errors) = async_types::outcome(&ty)
            .filter(|_| !async_types::is_started(&ty))
            .ok_or_else(|| {
                invalid(
                    span,
                    "start requires a cold promise, not an already started handle",
                )
            })?;
        if !errors.is_empty() {
            match policy {
                StartPolicy::Plain => {
                    let leaves = errors
                        .iter()
                        .map(CoreType::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(invalid(
                        span,
                        &format!(
                            "fallible operation ({leaves}) requires a policy: use `start propagate` to fail the owner or `start independent` to handle failure at await"
                        ),
                    ));
                }
                StartPolicy::Propagate => {
                    self.ensure_escaping_errors_allowed(span, errors, span)?;
                }
                StartPolicy::Independent => {}
            }
        }
        self.activate_operation(operand);
        async_types::started(ty, policy)
            .ok_or_else(|| invalid(span, "invalid cold promise signature"))
    }

    /// Type-check the operand once. A cold call's arguments still use ordinary
    /// call checks; only the deferred body errors belong to this observation.
    pub(super) fn await_shape(
        &mut self,
        operand: &Expr,
        span: Span,
    ) -> Result<FallibleCallShape, TypeError> {
        if !self.context.is_async {
            return Err(invalid(span, "await requires an async function"));
        }
        self.note_progress();
        if let Some(shape) = self.cancellation_shape(operand)? {
            return Ok(shape);
        }
        self.record_socket_await(operand);
        let ty = self.type_check_expr(operand)?;
        let (results, errors) = async_types::outcome(&ty)
            .ok_or_else(|| invalid(operand.span(), "await requires a promise"))?;
        if !async_types::is_started(&ty) {
            self.activate_operation(operand);
        }
        Ok(FallibleCallShape {
            success_types: results.to_vec(),
            return_labels: {
                let Producer { labels, read } = self.producer(operand);
                self.context.operations.label_reads.extend(read);
                if results.len() > 1 && labels.len() != results.len() {
                    return Err(invalid(
                        operand.span(),
                        "ambiguous awaited result labels: callback signature does not establish the producer's label order",
                    ));
                }
                if labels
                    .first()
                    .is_some_and(|label| label == super::operation_flow::AMBIGUOUS)
                {
                    return Err(invalid(
                        operand.span(),
                        "ambiguous awaited result labels across control-flow paths; use a single labeled callable",
                    ));
                }
                labels
            },
            error_types: errors.to_vec(),
        })
    }

    /// Share the unhandled-error check across scalar and aggregate observations.
    pub(super) fn bare_await(
        &mut self,
        operand: &Expr,
        span: Span,
    ) -> Result<super::call_resolution::ResolvedCallType, TypeError> {
        let shape = self.await_shape(operand, span)?;
        if !shape.error_types.is_empty() {
            return Err(TypeError::UnhandledCallError {
                name: "await".to_owned(),
                error_types: shape
                    .error_types
                    .iter()
                    .map(CoreType::to_string)
                    .collect::<Vec<_>>()
                    .join(", "),
                span: TypeError::span_from_span(span),
            });
        }
        Ok(super::call_resolution::ResolvedCallType {
            return_types: shape.success_types,
            return_labels: shape.return_labels,
        })
    }

    /// A scalar observation must not silently discard additional results.
    pub(super) fn scalar_await(
        &mut self,
        operand: &Expr,
        span: Span,
    ) -> Result<CoreType, TypeError> {
        let shape = self.bare_await(operand, span)?;
        let [ref result] = *shape.return_types.as_slice() else {
            return Err(Self::scalar_context_multi_return_error(
                span,
                shape.return_types.len(),
            ));
        };
        Ok(result.clone())
    }
}
