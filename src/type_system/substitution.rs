//! Type substitution for unification and type inference

extern crate alloc;

use super::types::CoreType;
use alloc::collections::BTreeMap;

/// Represents a substitution from type variables to types
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Substitution {
    /// Map from type variable IDs to their substituted types
    pub(super) mappings: BTreeMap<usize, CoreType>,
}

impl Substitution {
    /// Create an empty substitution
    #[expect(clippy::missing_const_for_fn, reason = "BTreeMap::new() is not const")]
    pub fn empty() -> Self {
        Self {
            mappings: BTreeMap::new(),
        }
    }

    /// Create a substitution with a single mapping
    pub fn single(var_id: usize, type_value: CoreType) -> Self {
        let mut mappings = BTreeMap::new();
        mappings.insert(var_id, type_value);
        Self { mappings }
    }

    /// Instantiate a product field from a separately checked provider.
    pub(super) fn rename_fields(
        formals: &[CoreType],
        actuals: &[CoreType],
        template: &CoreType,
    ) -> CoreType {
        if formals.len() != actuals.len() {
            return template.clone();
        }
        let mut substitution = Self::empty();
        for (formal, actual) in formals.iter().zip(actuals) {
            let CoreType::Variable(ref variable) = *formal else {
                return template.clone();
            };
            // IDs in actuals belong to the consumer, not the provider.
            substitution.mappings.insert(variable.id, actual.clone());
        }
        substitution.rename(template)
    }

    /// Apply this substitution to a type
    pub fn apply(&self, core_type: &CoreType) -> CoreType {
        self.transform(core_type, true)
    }

    /// Rename variables simultaneously across checker namespaces. A target
    /// ID can also be a source ID, so never apply the map to a replacement.
    pub(super) fn rename(&self, core_type: &CoreType) -> CoreType {
        self.transform(core_type, false)
    }

    /// Walk the original type tree, shielding nested quantifiers in both modes.
    fn transform(&self, core_type: &CoreType, recursive: bool) -> CoreType {
        match *core_type {
            CoreType::Variable(ref var) => self.mappings.get(&var.id).map_or_else(
                || core_type.clone(),
                |replacement| {
                    if recursive {
                        self.apply(replacement)
                    } else {
                        replacement.clone()
                    }
                },
            ),
            CoreType::Array(ref element_type) => {
                CoreType::Array(Box::new(self.transform(element_type, recursive)))
            }
            CoreType::Function {
                ref generic_params,
                ref parameters,
                ref return_types,
                ref error_types,
            } => {
                // These are bound variables, not inference variables belonging
                // to the caller. Explicit call instantiation is handled by the
                // checker; ordinary solving must preserve the callable scheme.
                let mut free = self.clone();
                for parameter in generic_params {
                    free.mappings.remove(&parameter.type_var.id);
                }
                let mut quantified = generic_params.clone();
                for parameter in &mut quantified {
                    parameter.constraints = parameter
                        .constraints
                        .iter()
                        .map(|constraint| free.transform(constraint, recursive))
                        .collect();
                }
                CoreType::Function {
                    generic_params: quantified,
                    parameters: parameters
                        .iter()
                        .map(|parameter| free.transform(parameter, recursive))
                        .collect(),
                    return_types: return_types
                        .iter()
                        .map(|result| free.transform(result, recursive))
                        .collect(),
                    error_types: error_types
                        .iter()
                        .map(|error| free.transform(error, recursive))
                        .collect(),
                }
            }
            CoreType::Generic {
                ref name,
                ref type_args,
            } => CoreType::Generic {
                name: name.clone(),
                type_args: type_args
                    .iter()
                    .map(|arg| self.transform(arg, recursive))
                    .collect(),
            },
            // Primitive types don't contain type variables
            _ => core_type.clone(),
        }
    }

    /// Compose this substitution with another (self after other)
    pub fn compose(self, other: &Self) -> Self {
        let mut result_mappings = BTreeMap::new();

        // Apply self to all mappings in other
        for (var_id, type_value) in &other.mappings {
            result_mappings.insert(*var_id, self.apply(type_value));
        }

        // Add mappings from self that are not in other
        for (var_id, type_value) in self.mappings {
            result_mappings.entry(var_id).or_insert(type_value);
        }

        Self {
            mappings: result_mappings,
        }
    }

    /// Check if this substitution is empty
    pub fn is_empty(&self) -> bool {
        self.mappings.is_empty()
    }

    /// Get the mappings for testing
    pub const fn mappings(&self) -> &BTreeMap<usize, CoreType> {
        &self.mappings
    }
}
