//! Operation consumers have dependent signatures. In particular cancellation
//! is a suspension, not a new movable promise. Select them by the resolved
//! built-in type marker, never by the spelling of a possibly shadowed alias.
use super::{FallibleCallShape, TypeChecker, TypeError, async_effects::invalid};
use crate::ast::{AstNode, Expr, Type};
use crate::token::Span;
use crate::type_system::{
    async_types::{self, Consumer},
    types::CoreType,
};

extern crate alloc;
use alloc::collections::BTreeSet;

/// A borrowed peer operation must finish before the iteration advances.
#[derive(Clone, Default)]
pub(super) struct SocketBorrows {
    /// Declarations local to this callable, not a captured outer peer.
    pub(super) owners: BTreeSet<usize>,
    /// Only direct immutable local initializers may acquire shutdown control.
    control_site: Option<(usize, usize)>,
    /// Callee IDs directly under await, optionally inside a checked timeout.
    awaited: BTreeSet<usize>,
    /// Ordinary helpers and dispatchers that acquired an immediate scoped loan.
    borrowed_calls: BTreeSet<usize>,
    /// Directly started stream visitors have a lexical join obligation.
    pub(super) dispatch: BTreeSet<usize>,
    /// Verified projection site to lexical listener identity.
    pub(super) streams: alloc::collections::BTreeMap<usize, usize>,
    /// A started dispatch consumes future accepts on its listener. Ordinary
    /// sequential loops can still resume accepting after an early break.
    pub(super) exclusive: alloc::collections::BTreeMap<usize, usize>,
}

impl TypeChecker {
    /// Grant the control borrow only to the outer call of an inferred,
    /// immutable binding. Even nested initializers must restore that site.
    pub(super) fn check_local_initializer(
        &mut self,
        binding: &crate::ast::LetBinding,
        expr: &Expr,
    ) -> Result<CoreType, TypeError> {
        let site = match *expr.direct_callee() {
            Expr::Call { ref callee, .. }
                if !binding.is_mutable && binding.type_annotation.is_none() =>
            {
                let call = callee.direct_callee();
                Some((call.node_id().0, call.span().start.offset))
            }
            _ => None,
        };
        let outer = core::mem::replace(&mut self.context.operations.sockets.control_site, site);
        let result = self.type_check_expr(expr);
        self.context.operations.sockets.control_site = outer;
        let ty = result?;
        if matches!(ty, CoreType::Generic { ref name, .. } if name == async_types::TCP_CONTROL) {
            self.context
                .operations
                .sockets
                .owners
                .insert(binding.span.start.offset);
        }
        Ok(ty)
    }

    /// Shutdown consumes no ownership and does not borrow the stream. Do
    /// not make the control a first-class callable or transferable value.
    pub(super) fn direct_stop(&mut self, expr: &Expr) -> Result<Option<CoreType>, TypeError> {
        let Expr::Member {
            ref object,
            ref member,
            ..
        } = *expr
        else {
            return Ok(None);
        };
        let Expr::Identifier { ref name, .. } = *object.direct_callee() else {
            return Ok(None);
        };
        let Some(symbol) = self.symbol_table_mut().lookup_mut(name) else {
            return Ok(None);
        };
        if member != "stop_accepting"
            || !matches!(symbol.core_type, CoreType::Generic {name: ref id, ..} if matches!(id.as_str(), async_types::TCP_CONTROL | async_types::TCP_LISTENER | async_types::HTTP_SERVER))
        {
            return Ok(None);
        }
        let owner = symbol.source_location.start.offset;
        symbol.read_count = symbol.read_count.saturating_add(1);
        let sockets = &self.context.operations.sockets;
        if !sockets.owners.contains(&owner) || sockets.exclusive.contains_key(&owner) {
            return Err(invalid(
                expr.span(),
                "use a local shutdown_control() obtained before dispatch",
            ));
        }
        self.context.batch_layouts.record(expr, CoreType::Unit);
        Ok(Some(async_types::stop_accepting()))
    }

    /// Only a resolved deadline forwards its operand's activation. Eager
    /// argument evaluation (including other awaits) is a distinct site.
    fn activated_callee<'expr>(&self, operand: &'expr Expr) -> Option<&'expr Expr> {
        let mut expr = operand.direct_callee();
        while let Expr::Call {
            ref callee,
            ref args,
            ..
        } = *expr
        {
            if matches!(self.consumer(callee), Some((_, Consumer::Timeout))) {
                expr = args.first()?.direct_callee();
            } else {
                return Some(callee.direct_callee());
            }
        }
        None
    }

    /// Record only the operand, not arbitrary calls nested in its arguments.
    pub(super) fn record_socket_await(&mut self, operand: &Expr) {
        if let Some(callee) = self.activated_callee(operand) {
            self.context
                .operations
                .sockets
                .awaited
                .insert(callee.node_id().0);
        }
    }

    /// A deferred deadline cannot turn a scoped capability into owned data.
    pub(super) fn deferred_loan(&self, call: &Expr) -> bool {
        self.activated_callee(call).is_some_and(|callee| {
            self.context.batch_layouts.peer_operation(callee).is_some()
                || self
                    .context
                    .operations
                    .sockets
                    .borrowed_calls
                    .contains(&callee.node_id().0)
        })
    }

    /// Only a concrete async declaration may receive a peer. The operation
    /// is joined immediately, so its frame borrows the iteration's live slot.
    pub(super) fn lend_peer(
        &mut self,
        callee: &Expr,
        index: usize,
        argument: &Expr,
        ty: &CoreType,
    ) -> Result<CoreType, TypeError> {
        use crate::type_system::symbol_table::SymbolType;
        let denied = || {
            invalid(
                argument.span(),
                "lend a scoped TCP peer only to a directly awaited async helper",
            )
        };
        let Expr::Identifier {
            name: ref helper, ..
        } = *callee.direct_callee()
        else {
            return Err(denied());
        };
        let Expr::Identifier { ref name, .. } = *argument.direct_callee() else {
            return Err(denied());
        };
        let Some(function) = self.symbol_table.lookup(helper) else {
            return Err(denied());
        };
        let CoreType::Function { ref parameters, .. } = function.core_type else {
            return Err(denied());
        };
        if !async_types::is_async_callable(&function.core_type)
            || !matches!(
                function.symbol_type,
                SymbolType::Function | SymbolType::Constant
            )
            || parameters.get(index) != Some(ty)
            || parameters.iter().filter(|p| *p == ty).count() != 1
            || !self
                .context
                .operations
                .sockets
                .awaited
                .contains(&callee.node_id().0)
        {
            return Err(denied());
        }
        let peer = self.symbol_table.lookup(name).ok_or_else(denied)?;
        if peer.core_type != *ty
            || !self
                .context
                .operations
                .sockets
                .owners
                .contains(&peer.source_location.start.offset)
        {
            return Err(denied());
        }
        if let Some(binding) = self.symbol_table_mut().lookup_mut(name) {
            binding.read_count = binding.read_count.saturating_add(1);
        }
        self.context
            .operations
            .sockets
            .borrowed_calls
            .insert(callee.direct_callee().node_id().0);
        Ok(ty.clone())
    }

    /// Return the lexical key and the intrinsic it denotes, if any.
    pub(super) fn consumer(&self, callee: &Expr) -> Option<(String, Consumer)> {
        let name = Consumer::lexical_key(callee)?;
        let kind = Consumer::from_type(&self.symbol_table.lookup(&name)?.core_type)?;
        Some((name, kind))
    }

    /// Direct GET and channel factories accept an optional byte budget.
    /// Stored callables and lexical shadows retain their declared arity.
    pub(super) fn apply_byte_budget(&self, callee: &Expr, count: usize, ty: &mut CoreType) {
        let Expr::Identifier { ref name, .. } = *callee else {
            return;
        };
        let Some(symbol) = self.symbol_table.lookup(name) else {
            return;
        };
        if count == 2
            && matches!(
                self.module_resolver.visible_builtin_export(
                    &self.current_module_path,
                    name,
                    symbol.source_location,
                ),
                Some("get" | "channel")
            )
        {
            if let CoreType::Function {
                ref mut parameters, ..
            } = *ty
            {
                parameters.push(CoreType::Int32);
            }
        }
    }

    /// A direct call cannot be deferred or specialized through a type argument.
    pub(super) fn consume_argument(
        &mut self,
        name: &str,
        generics: Option<&[Type]>,
        args: &[Expr],
        span: Span,
    ) -> Result<CoreType, TypeError> {
        let [ref arg] = *args else {
            return Err(invalid(span, "expected exactly one operation"));
        };
        if generics.is_some() {
            return Err(invalid(span, "operation consumers infer their input type"));
        }
        if let Some(binding) = self.symbol_table_mut().lookup_mut(name) {
            binding.read_count = binding.read_count.saturating_add(1);
        }
        self.type_check_expr(arg)
    }

    /// The lowering environment shares immutable layouts across nested bodies.
    pub(crate) fn batch_layouts(&self) -> async_types::batches::Layouts {
        self.context.batch_layouts.clone()
    }

    /// Mark each literal separately so affine checking merges their exit
    /// states instead of consuming the unselected members too.
    fn check_batch_literal(
        &mut self,
        input: async_types::batches::Literal<'_>,
    ) -> Result<Vec<CoreType>, TypeError> {
        self.context
            .operations
            .batch_literals
            .insert(input.source.node_id().0);
        input
            .members
            .iter()
            .map(|item| {
                let member = self.type_check_expr(item)?;
                self.context.batch_layouts.record(item, member.clone());
                self.freeze_operand(item);
                Ok(member)
            })
            .collect()
    }

    /// Resolve methods against the registered socket type, not a source spelling.
    pub(super) fn borrow_exchange(&mut self, object: &Expr) -> Result<bool, TypeError> {
        self.borrow_http_owner(object, async_types::HTTP_EXCHANGE)
    }

    /// A stream owns its transport; only the status check and the iteration
    /// source may borrow it, never general expression evaluation.
    pub(super) fn borrow_download(&mut self, object: &Expr) -> Result<bool, TypeError> {
        self.borrow_http_owner(object, async_types::DOWNLOAD)
    }

    /// Resolve lexical transport loans without moving their cleanup authority.
    fn borrow_http_owner(&mut self, object: &Expr, identity: &str) -> Result<bool, TypeError> {
        let Expr::Identifier { ref name, .. } = *object.direct_callee() else {
            return Ok(false);
        };
        let Some(binding) = self.symbol_table.lookup(name) else {
            return Ok(false);
        };
        if !matches!(binding.core_type, CoreType::Generic { name: ref key, .. } if key == identity)
        {
            return Ok(false);
        }
        if !self
            .context
            .operations
            .sockets
            .owners
            .contains(&binding.source_location.start.offset)
        {
            return Err(invalid(
                object.span(),
                "expected an HTTP exchange local to this handler",
            ));
        }
        self.record_transport_borrow(name);
        Ok(true)
    }

    /// Count a verified receiver loan without permitting a general value read.
    pub(super) fn record_transport_borrow(&mut self, name: &str) {
        if let Some(local) = self.symbol_table_mut().lookup_mut(name) {
            local.read_count = local.read_count.saturating_add(1);
        }
    }

    /// Projections are snapshots, not assignable fields of a source record.
    pub(super) fn check_exchange_assignment(&mut self, target: &Expr) -> Result<(), TypeError> {
        let mut root = target.direct_callee();
        while let Expr::Member { ref object, .. } | Expr::Index { ref object, .. } = *root {
            root = object.direct_callee();
        }
        if self.borrow_exchange(root)? {
            return Err(invalid(
                target.span(),
                "HTTP exchange metadata is read-only",
            ));
        }
        Ok(())
    }

    /// Admit data projections, not an independent body reader.
    pub(super) fn exchange_field(
        &mut self,
        object: &Expr,
        member: &str,
        span: Span,
    ) -> Result<Option<CoreType>, TypeError> {
        if !self.borrow_exchange(object)? {
            return Ok(None);
        }
        match member {
            "method" | "uri" => Ok(Some(CoreType::String)),
            "headers" => Ok(Some(Self::nominal_type(async_types::HTTP_HEADERS))),
            _ => Err(invalid(
                span,
                "expected method, uri, headers, or a directly awaited HTTP operation",
            )),
        }
    }

    /// Only a direct awaited operation can hold the descriptor's cursor.
    fn file_call(
        &mut self,
        callee: &Expr,
        generics: Option<&[Type]>,
        args: &[Expr],
        span: Span,
    ) -> Result<Option<CoreType>, TypeError> {
        let Expr::Member {
            ref object,
            ref member,
            ..
        } = *callee.direct_callee()
        else {
            return Ok(None);
        };
        let Expr::Identifier { ref name, .. } = *object.direct_callee() else {
            return Ok(None);
        };
        let Some(binding) = self.symbol_table.lookup(name) else {
            return Ok(None);
        };
        let Some(owner) = async_types::files::identity(&binding.core_type) else {
            return Ok(None);
        };
        if generics.is_some()
            || !self
                .context
                .operations
                .sockets
                .awaited
                .contains(&callee.node_id().0)
            || !self
                .context
                .operations
                .sockets
                .owners
                .contains(&binding.source_location.start.offset)
        {
            return Err(invalid(
                span,
                "await file operations directly inside the owning using scope",
            ));
        }
        let (expected, ty) = async_types::files::method(owner, member).ok_or_else(|| {
            invalid(
                span,
                "expected reader.read_text(), writer.write_text(text) or writer.write_bytes(bytes)",
            )
        })?;
        let receiver = binding.core_type.clone();
        if let Some(local) = self.symbol_table_mut().lookup_mut(name) {
            local.read_count = local.read_count.saturating_add(1);
        }
        match (expected, args) {
            (None, &[]) => {}
            (Some(input), &[ref arg])
                if {
                    let actual = self.type_check_expr(arg)?;
                    self.types_compatible(&input, &actual)
                } => {}
            _ => return Err(invalid(span, "invalid arguments for scoped file operation")),
        }
        self.context.batch_layouts.record(object, receiver);
        self.context
            .batch_layouts
            .record(callee.direct_callee(), ty.clone());
        Ok(Some(ty))
    }

    /// Borrow a request only until the enclosing await resumes.
    fn exchange_call(
        &mut self,
        callee: &Expr,
        generics: Option<&[Type]>,
        args: &[Expr],
        span: Span,
    ) -> Result<Option<CoreType>, TypeError> {
        let Expr::Member {
            ref object,
            ref member,
            ..
        } = *callee.direct_callee()
        else {
            return Ok(None);
        };
        let (receiver, read) = match (member.as_str(), object.direct_callee()) {
            (
                "read_all",
                &Expr::Member {
                    ref object,
                    ref member,
                    ..
                },
            ) if member == "body" => (object, true),
            ("respond" | "begin_response" | "write_bytes" | "finish", _) => (object, false),
            _ => return Ok(None),
        };
        let writer = matches!(member.as_str(), "write_bytes" | "finish");
        let identity = if writer {
            async_types::HTTP_WRITER
        } else {
            async_types::HTTP_EXCHANGE
        };
        if !self.borrow_http_owner(receiver, identity)? {
            return Ok(None);
        }
        if generics.is_some()
            || !self
                .context
                .operations
                .sockets
                .awaited
                .contains(&callee.node_id().0)
        {
            return Err(invalid(
                span,
                "await the HTTP operation directly inside its handler",
            ));
        }
        if writer {
            match (member.as_str(), args) {
                ("finish", &[]) => {}
                ("write_bytes", &[ref bytes])
                    if self.type_check_expr(bytes)? == Self::nominal_type("Bytes") => {}
                _ => {
                    return Err(invalid(
                        span,
                        "expected writer.write_bytes(bytes) or writer.finish()",
                    ));
                }
            }
            let ty = async_types::response_operation(CoreType::Unit);
            self.context
                .batch_layouts
                .record(receiver, Self::nominal_type(identity));
            self.context
                .batch_layouts
                .record(callee.direct_callee(), ty.clone());
            return Ok(Some(ty));
        }
        self.check_exchange_args(member, args, span)?;
        let ty = if member == "begin_response" {
            let result =
                async_types::response_operation(Self::nominal_type(async_types::HTTP_WRITER));
            self.check_acquisition_site(callee, core::slice::from_ref(&result), span)?;
            result
        } else {
            async_types::exchange_operation(read)
        };
        self.context
            .batch_layouts
            .record(callee.direct_callee(), ty.clone());
        Ok(Some(ty))
    }

    /// Validate the status before evaluating media and payload expressions.
    fn check_exchange_args(
        &mut self,
        member: &str,
        args: &[Expr],
        span: Span,
    ) -> Result<(), TypeError> {
        let number = match (member, args) {
            ("read_all", &[ref maximum]) => maximum,
            ("respond", &[ref status, _, _] | &[ref status, _, _, _, _])
            | ("begin_response", &[ref status, _]) => status,
            _ => {
                return Err(invalid(
                    span,
                    "expected body.read_all(maximum), respond(status, media, bytes) or begin_response(status, media)",
                ));
            }
        };
        if self.type_check_expr(number)? != CoreType::Int32
            && super::helpers::extract_integer_constant(number)
                .is_none_or(|n| i32::try_from(n).is_err())
        {
            return Err(invalid(
                number.span(),
                "expected an int32 status or maximum",
            ));
        }
        if let [_, ref media, ref bytes, ..] = *args {
            if self.type_check_expr(media)? != CoreType::String
                || self.type_check_expr(bytes)? != Self::nominal_type("Bytes")
            {
                return Err(invalid(
                    span,
                    "respond requires a string media type and Bytes payload",
                ));
            }
        }
        if let [_, _, _, ref close, ref allow] = *args {
            if self.type_check_expr(close)? != CoreType::Boolean
                || self.type_check_expr(allow)? != CoreType::String
            {
                return Err(invalid(
                    span,
                    "respond options require a boolean connection close flag and an allowed method string",
                ));
            }
        }
        if let [_, ref media] = *args {
            if self.type_check_expr(media)? != CoreType::String {
                return Err(invalid(span, "begin_response requires a string media type"));
            }
        }
        Ok(())
    }

    /// Resolve transport operations against a lexical socket owner.
    fn check_tcp_call(
        &mut self,
        callee: &Expr,
        generics: Option<&[Type]>,
        args: &[Expr],
        span: Span,
    ) -> Result<Option<CoreType>, TypeError> {
        let Expr::Member {
            ref object,
            ref member,
            ..
        } = *callee.direct_callee()
        else {
            return Ok(None);
        };
        let Expr::Identifier { ref name, .. } = *object.direct_callee() else {
            return Ok(None);
        };
        let Some(symbol) = self.symbol_table.lookup(name) else {
            return Ok(None);
        };
        if matches!(symbol.core_type, CoreType::Generic {name: ref identity, ..} if identity == async_types::TCP_CONNECTION)
        {
            let loans = &self.context.operations.sockets;
            if !loans.owners.contains(&symbol.source_location.start.offset)
                || !loans.awaited.contains(&callee.node_id().0)
            {
                return Err(invalid(
                    span,
                    "await a TCP peer operation directly inside its iteration",
                ));
            }
            let (read, framed, payload, maximum) = match (member.as_str(), args) {
                ("read_bytes", &[ref size]) => (true, false, None, Some(size)),
                ("read_frame", &[ref size]) => (true, true, None, Some(size)),
                ("write_all", &[ref data]) => (false, false, Some(data), None),
                ("write_frame", &[ref data, ref size]) => (false, true, Some(data), Some(size)),
                _ => {
                    return Err(invalid(
                        span,
                        "expected read_bytes(maximum), read_frame(maximum), write_all(bytes) or write_frame(bytes, maximum)",
                    ));
                }
            };
            if generics.is_some() {
                return Err(invalid(span, "TCP operations do not accept type arguments"));
            }
            if let Some(binding) = self.symbol_table_mut().lookup_mut(name) {
                binding.read_count = binding.read_count.saturating_add(1);
            }
            if let Some(arg) = payload {
                if self.type_check_expr(arg)? != Self::nominal_type("Bytes") {
                    return Err(invalid(arg.span(), "TCP write requires Bytes"));
                }
            }
            if let Some(arg) = maximum {
                if self.type_check_expr(arg)? != CoreType::Int32
                    && super::helpers::extract_integer_constant(arg)
                        .is_none_or(|n| i32::try_from(n).is_err())
                {
                    return Err(invalid(
                        arg.span(),
                        "TCP operation requires an int32 maximum",
                    ));
                }
            }
            let ty = async_types::tcp_operation(read, framed);
            self.context.batch_layouts.record(callee, ty.clone());
            return Ok(Some(ty));
        }
        if !matches!(symbol.core_type, CoreType::Generic {name: ref identity, ..} if matches!(identity.as_str(), async_types::TCP_LISTENER | async_types::HTTP_SERVER))
        {
            return Ok(None);
        }
        if member == "stop_accepting" {
            return Ok(None); // ordinary checked call via direct_stop
        }
        let owner = symbol.source_location.start.offset;
        self.record_transport_borrow(name);
        let sockets = &self.context.operations.sockets;
        if generics.is_some() || !args.is_empty() || !sockets.owners.contains(&owner) {
            return Err(invalid(span, "expected a local listener and no arguments"));
        }
        let ty = match member.as_str() {
            "bound_address" => CoreType::String,
            "shutdown_control"
                if sockets.control_site
                    == Some((callee.node_id().0, callee.span().start.offset))
                    && !sockets.streams.values().any(|&reader| reader == owner) =>
            {
                CoreType::Generic {
                    name: async_types::TCP_CONTROL.to_owned(),
                    type_args: Vec::new(),
                }
            }
            _ => {
                return Err(invalid(
                    span,
                    "bind `let control = listener.shutdown_control()` before iteration",
                ));
            }
        };
        self.context.batch_layouts.record(callee, ty.clone());
        Ok(Some(ty))
    }

    /// Ordinary calls may discard or wrap cold work; cancellation instead
    /// belongs to the enclosing observation, never a standalone expression.
    pub(super) fn check_consumer(
        &mut self,
        callee: &Expr,
        generics: Option<&[Type]>,
        args: &[Expr],
        span: Span,
    ) -> Result<Option<CoreType>, TypeError> {
        use Consumer::{Each, Map, MapThreaded};
        let Some((name, kind)) = self.consumer(callee) else {
            if self.check_admission_seal(callee, generics, args)? {
                return Ok(Some(CoreType::Unit));
            }
            if let Some(ty) = self.file_call(callee, generics, args, span)? {
                return Ok(Some(ty));
            }
            if let Some(ty) = self.exchange_call(callee, generics, args, span)? {
                return Ok(Some(ty));
            }
            if let Some(ty) = self.check_tcp_call(callee, generics, args, span)? {
                return Ok(Some(ty));
            }
            return self.check_group_call(callee, generics, args, span);
        };
        if matches!(kind, Consumer::Close(_)) {
            return Err(invalid(
                span,
                "a registered close requires immediate `defer` after acquisition; prefer `using`",
            ));
        }
        if kind == Consumer::Group {
            let ty = self.consume_argument(&name, generics, args, span)?;
            let [ref limit] = *args else {
                return Err(invalid(span, "expected task_group(limit)"));
            };
            Self::check_limit(&name, limit, &ty)?;
            let group = async_types::group(limit);
            self.check_acquisition_site(callee, core::slice::from_ref(&group), span)?;
            return Ok(Some(group));
        }
        if matches!(kind, Map | MapThreaded | Each) {
            return self
                .check_mapper(&name, kind, generics, args, callee, span)
                .map(Some);
        }
        if let Consumer::Batch(mode) = kind {
            let [ref literal] = *args else {
                return Err(invalid(span, "expected one batch literal"));
            };
            let Some(input) = async_types::batches::Input::parse(literal) else {
                return Err(invalid(span, &format!("{name} requires a batch literal")));
            };
            if generics.is_some() {
                return Err(invalid(span, &format!("{name} infers its member type")));
            }
            if input.known_empty(mode) {
                return Err(invalid(
                    span,
                    "race and first_success require a nonempty batch",
                ));
            }
            if let Some(binding) = self.symbol_table_mut().lookup_mut(&name) {
                binding.read_count = binding.read_count.saturating_add(1);
            }
            let members = if let Some((condition, other)) = input.alternative {
                let ty = self.type_check_expr(condition)?;
                super::helpers::ensure_boolean_type(&ty, condition.span(), "batch condition")?;
                let before = self.binding_state();
                let mut first =
                    self.within_new_scope(|checker| checker.check_batch_literal(input.first))?;
                let selected = self.swap_bindings(before);
                first.extend(self.within_new_scope(|checker| checker.check_batch_literal(other))?);
                self.join_bindings(selected);
                first
            } else {
                self.check_batch_literal(input.first)?
            };
            let operation = input.signature(&members, mode).ok_or_else(|| {
                invalid(
                    span,
                    "batch members must be cold promises with the same success type (one success value or void)",
                )
            })?;
            return Ok(Some(operation));
        }
        if kind == Consumer::Timeout {
            return self
                .check_timeout(callee, &name, generics, args, span)
                .map(Some);
        }
        if kind == Consumer::Cancel {
            return Err(invalid(
                span,
                "cancel_operation must be directly awaited; use `await cancel_operation(operation)`",
            ));
        }
        let ty = self.consume_argument(&name, generics, args, span)?;
        if async_types::is_started(&ty) || async_types::outcome(&ty).is_none() {
            return Err(invalid(
                span,
                "discard_promise requires a cold promise; use `await cancel_operation(operation)` for a started handle",
            ));
        }
        if let [ref operation] = *args {
            self.record_discard(operation, span);
        }
        Ok(Some(CoreType::Unit))
    }

    /// Freeze the cold producer before the duration can mutate its inputs.
    fn check_timeout(
        &mut self,
        callee: &Expr,
        name: &str,
        generics: Option<&[Type]>,
        args: &[Expr],
        span: Span,
    ) -> Result<CoreType, TypeError> {
        let [ref operation, ref duration] = *args else {
            return Err(invalid(span, "expected timeout(operation, milliseconds)"));
        };
        let ty = self.consume_argument(name, generics, core::slice::from_ref(operation), span)?;
        let wrapped = async_types::deadline(ty).ok_or_else(|| {
            invalid(
                operation.span(),
                "timeout requires a cold promise, not started work",
            )
        })?;
        self.constrain_deadline(operation, span);
        self.snapshot_producer(callee, operation);
        self.freeze_operand(operation);
        self.check_milliseconds(duration, "timeout duration must be int32 milliseconds")?;
        Ok(wrapped)
    }

    /// Do not erase explicit casts: only a checked integer constant can
    /// cross from the default literal width to the scheduler's clock ABI.
    pub(super) fn check_milliseconds(
        &mut self,
        duration: &Expr,
        diagnostic: &str,
    ) -> Result<(), TypeError> {
        let ty = self.type_check_expr(duration)?;
        if ty == CoreType::Int32
            || (ty == CoreType::Int64
                && async_types::limits::constant_limit(duration)
                    .is_some_and(|value| i32::try_from(value).is_ok()))
        {
            return Ok(());
        }
        Err(invalid(duration.span(), diagnostic))
    }

    /// Dynamic int32 values are validated at activation, not at construction.
    fn check_limit(name: &str, limit: &Expr, ty: &CoreType) -> Result<(), TypeError> {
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

    /// Capture inputs now; validate dynamic limits only on activation.
    fn check_mapper(
        &mut self,
        name: &str,
        kind: Consumer,
        generics: Option<&[Type]>,
        args: &[Expr],
        callee: &Expr,
        span: Span,
    ) -> Result<CoreType, TypeError> {
        if kind == Consumer::MapThreaded {
            let job = self.check_parallel_map(name, generics, args, span)?;
            self.context.batch_layouts.record(callee, job.clone());
            return Ok(job);
        }
        let [ref source, ref limit, ref mapper] = *args else {
            return Err(invalid(
                span,
                &format!("expected {name}(inputs, limit, async_function)"),
            ));
        };
        let input = if kind == Consumer::Each && generics.is_none() {
            if let Some(binding) = self.symbol_table_mut().lookup_mut(name) {
                binding.read_count = binding.read_count.saturating_add(1);
            }
            self.check_iteration_source(source, crate::ast::Iteration::Propagate)?
        } else {
            self.consume_argument(name, generics, core::slice::from_ref(source), span)?
        };
        if input == async_types::connections() || input == async_types::requests() {
            let sockets = &mut self.context.operations.sockets;
            let site = callee.node_id().0;
            let projection = source.node_id().0;
            let Some(&owner) = sockets.streams.get(&projection) else {
                return Err(invalid(span, "expected a direct listener projection"));
            };
            sockets.borrowed_calls.insert(site);
            if sockets.dispatch.contains(&site) {
                sockets.exclusive.insert(owner, projection);
            } else if !sockets.awaited.contains(&site) {
                return Err(invalid(
                    span,
                    "await or start scoped connection dispatch directly inside the listener scope",
                ));
            }
        }
        self.check_async_capture_shape(&input, source.span())?;
        self.record_mapper_capture(source);
        let element = if kind == Consumer::Each {
            self.context.batch_layouts.record(source, input.clone());
            async_types::channels::received(&input).ok_or_else(|| {
                invalid(
                    source.span(),
                    "for_each_concurrent requires an asynchronous stream",
                )
            })?
        } else if let CoreType::Array(ref item) = input {
            item.as_ref()
        } else {
            return Err(invalid(
                source.span(),
                "map_concurrent requires an input array",
            ));
        };
        let mut inputs = super::output_effects::CallInputs::default();
        self.snapshot_input(&mut inputs, 0, source);
        let limit_type = self.type_check_expr(limit)?;
        Self::check_limit(name, limit, &limit_type)?;
        let callback = self.type_check_expr(mapper)?;
        self.validate_callback_value(mapper, &callback)?;
        if !matches!(callback, CoreType::Function { ref parameters, .. } if parameters.as_slice() == core::slice::from_ref(element))
            || !async_types::is_async_callable(&callback)
        {
            return Err(invalid(
                mapper.span(),
                &format!("{name} requires a unary async function matching the input elements"),
            ));
        }
        if super::using_cleanup::produces_resource(&async_types::root_signature(callback.clone())) {
            return Err(invalid(
                mapper.span(),
                "resource acquisition requires a scoped close, not a batch",
            ));
        }
        // Evaluating the input or limit can introduce the callback itself.
        self.context.batch_layouts.record(mapper, callback.clone());
        self.record_output_call(mapper, &[])?;
        self.finish_output_call(mapper, &[], inputs);
        if kind == Consumer::Each {
            return async_types::channels::each(&input, &callback, limit).ok_or_else(|| {
                invalid(mapper.span(), "for_each_concurrent requires a void handler")
            });
        }
        async_types::batches::mapped(&callback, limit).ok_or_else(|| {
            invalid(
                mapper.span(),
                "map_concurrent requires one success value or void",
            )
        })
    }

    /// A cooperative stop has no payload. Only still-independent failures
    /// appear here; supervision always delivers through the admitting owner.
    pub(super) fn cancellation_shape(
        &mut self,
        operand: &Expr,
    ) -> Result<Option<FallibleCallShape>, TypeError> {
        let Expr::Call {
            ref callee,
            ref generic_args,
            ref args,
            ..
        } = *operand
        else {
            return Ok(None);
        };
        let Some((name, Consumer::Cancel)) = self.consumer(callee) else {
            return Ok(None);
        };
        let ty = self.consume_argument(&name, generic_args.as_deref(), args, operand.span())?;
        let (success, errors) = async_types::outcome(&ty)
            .filter(|_| async_types::is_started(&ty))
            .ok_or_else(|| {
                invalid(
                    operand.span(),
                    "cancel_operation requires a started handle; use discard_promise for cold work",
                )
            })?;
        Ok(Some(FallibleCallShape {
            success_types: vec![CoreType::Unit],
            return_labels: Vec::new(),
            error_types: async_types::cancellation_errors(success, errors),
        }))
    }
}
