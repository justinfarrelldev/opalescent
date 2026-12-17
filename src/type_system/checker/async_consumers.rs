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

impl TypeChecker {
    /// Return the lexical key and the intrinsic it denotes, if any.
    pub(super) fn consumer(&self, callee: &Expr) -> Option<(String, Consumer)> {
        let name = Consumer::lexical_key(callee)?;
        let kind = Consumer::from_type(&self.symbol_table.lookup(&name)?.core_type)?;
        Some((name, kind))
    }

    /// A direct call cannot be deferred or specialized through a type argument.
    fn consume_argument(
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

    /// Ordinary calls may discard or wrap cold work; cancellation instead
    /// belongs to the enclosing observation, never a standalone expression.
    pub(super) fn check_consumer(
        &mut self,
        callee: &Expr,
        generics: Option<&[Type]>,
        args: &[Expr],
        span: Span,
    ) -> Result<Option<CoreType>, TypeError> {
        let Some((name, kind)) = self.consumer(callee) else {
            return Ok(None);
        };
        if kind == Consumer::Batch {
            let [ref literal] = *args else {
                return Err(invalid(span, "expected one batch literal"));
            };
            let Expr::Array { ref elements, .. } = *literal else {
                return Err(invalid(span, "all_settled requires a batch literal"));
            };
            if generics.is_some() {
                return Err(invalid(span, "all_settled infers its member type"));
            }
            if let Some(binding) = self.symbol_table_mut().lookup_mut(&name) {
                binding.read_count = binding.read_count.saturating_add(1);
            }
            let members = elements
                .iter()
                .map(|item| self.type_check_expr(item))
                .collect::<Result<Vec<_>, _>>()?;
            let operation = async_types::batch(&members).ok_or_else(|| {
                invalid(
                    span,
                    "batch members must be cold promises with the same success type (one success value or void)",
                )
            })?;
            self.context
                .operations
                .batch_literals
                .insert(literal.node_id().0);
            return Ok(Some(operation));
        }
        if kind == Consumer::Timeout {
            let [ref operation, ref duration] = *args else {
                return Err(invalid(span, "expected timeout(operation, milliseconds)"));
            };
            let ty =
                self.consume_argument(&name, generics, core::slice::from_ref(operation), span)?;
            let wrapped = async_types::deadline(ty).ok_or_else(|| {
                invalid(
                    operation.span(),
                    "timeout requires a cold promise, not started work",
                )
            })?;
            self.snapshot_producer(callee, operation);
            let ms = self.type_check_expr(duration)?;
            if ms != CoreType::Int32
                && super::helpers::extract_integer_constant(duration)
                    .is_none_or(|value| i32::try_from(value).is_err())
            {
                return Err(invalid(
                    duration.span(),
                    "timeout duration must be int32 milliseconds",
                ));
            }
            return Ok(Some(wrapped));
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
        Ok(Some(CoreType::Unit))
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
        let (_, errors) = async_types::outcome(&ty)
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
            error_types: errors.to_vec(),
        }))
    }
}
