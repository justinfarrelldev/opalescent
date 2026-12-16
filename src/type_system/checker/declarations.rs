#![allow(
    clippy::missing_docs_in_private_items,
    reason = "declaration checker helpers expose internal metadata hooks that remain file-local during blocker cleanup"
)]
//! Declaration type checking for the Opalescent type system

extern crate alloc;

/// Predefined language-visible type names that user declarations may not reuse.
const RESERVED_BUILTIN_TYPE_NAMES: &[&str] = &["Pair"];

use crate::ast::{
    AstNode, Decl, Expr, FunctionModifier, LetBinding, Parameter, Program, Stmt, Type,
    TypeDeclarationForm, TypeDef, TypeParameter, Visibility as AstVisibility,
};
use crate::type_system::checker::TypeChecker;
use crate::type_system::errors::TypeError;
use crate::type_system::symbol_table::{SymbolInfo, SymbolType, Visibility};
use crate::type_system::type_mapping::ast_type_to_core_type;
use crate::type_system::types::{CoreType, GenericTypeParameter};
use alloc::{collections::BTreeMap, format, vec::Vec};

/// Minimum required trimmed character length for function documentation comments.
const MIN_FUNCTION_DOC_COMMENT_LENGTH: usize = 30;

/// Parameters for type checking a function declaration
struct FunctionCheckParams<'params> {
    /// Function name, used in diagnostics.
    name: &'params str,
    /// Generic type parameter constraints
    generic_constraints: Option<&'params [TypeParameter]>,
    /// Function parameters
    parameters: &'params [Parameter],
    /// Return types
    return_types: Option<&'params [Type]>,
    /// Ordered declared signature return labels, when present.
    return_labels: Option<&'params [String]>,
    /// Error types
    error_types: &'params [String],
    /// Function modifiers (pure, untested)
    modifiers: &'params [FunctionModifier],
    /// Whether this is an entry function
    is_entry: bool,
    /// Function body
    body: &'params Stmt,
    /// Source location
    span: crate::token::Span,
}

impl TypeChecker {
    /// Validate documentation requirements for public and entry function declarations.
    #[expect(
        clippy::pattern_type_mismatch,
        reason = "Matching a borrowed declaration requires explicit ref-patterns"
    )]
    pub(super) fn validate_function_doc_comment(decl: &Decl) -> Option<TypeError> {
        let &Decl::Function {
            name: ref function_name,
            doc_comment: ref function_doc_comment,
            visibility: ref function_visibility,
            is_entry,
            span,
            ..
        } = decl
        else {
            return None;
        };

        let requires_doc_comment =
            matches!(function_visibility, &AstVisibility::Public) || is_entry;
        if !requires_doc_comment {
            return None;
        }

        let Some(documentation) = function_doc_comment else {
            return Some(TypeError::MissingDocComment {
                name: function_name.clone(),
                span: TypeError::span_from_span(span),
            });
        };

        let trimmed_length = documentation.raw.trim().len();
        if trimmed_length < MIN_FUNCTION_DOC_COMMENT_LENGTH {
            return Some(TypeError::DocCommentTooShort {
                name: function_name.clone(),
                found_length: trimmed_length,
                min_length: MIN_FUNCTION_DOC_COMMENT_LENGTH,
                span: TypeError::span_from_span(span),
            });
        }

        None
    }

    /// Validate that the program contains exactly one `entry` function.
    pub fn validate_entry_points(program: &Program) -> Result<(), TypeError> {
        let mut entries = program.declarations.iter().filter_map(|decl| match *decl {
            Decl::Function {
                is_entry: true,
                span,
                ..
            } => Some(span),
            _ => None,
        });
        let first = entries.next().ok_or_else(|| TypeError::MissingEntryPoint {
            span: TypeError::unknown_span(),
        })?;
        match entries.count() {
            0 => Ok(()),
            extra => Err(TypeError::DuplicateEntryPoint {
                count: extra.saturating_add(1),
                span: TypeError::span_from_span(first),
            }),
        }
    }

    /// Convert an AST type into a core type while resolving generic identifiers
    /// against the provided function-level generic bindings.
    pub(super) fn ast_type_to_core_type_with_generics(
        &self,
        ast_type: &Type,
        generic_bindings: &[(alloc::string::String, CoreType)],
    ) -> Result<CoreType, TypeError> {
        match *ast_type {
            Type::Basic { ref name, .. } => {
                if let Some(core_type) = generic_bindings
                    .iter()
                    .find_map(|binding| (&binding.0 == name).then_some(&binding.1))
                {
                    return Ok(core_type.clone());
                }
                if let Some(handle_type) = self.native_source_type(name) {
                    return Ok(handle_type);
                }
                match ast_type_to_core_type(ast_type).map_err(TypeError::from) {
                    Ok(core_type) => Ok(core_type),
                    Err(TypeError::TypeNotFound { type_name, .. }) => Ok(CoreType::Generic {
                        name: type_name,
                        type_args: Vec::new(),
                    }),
                    Err(other) => Err(other),
                }
            }
            Type::Promise {
                started,
                ref success,
                ref errors,
                ..
            } => self.operation_annotation(success, errors, started, generic_bindings),
            Type::Array {
                ref element_type, ..
            } => Ok(CoreType::Array(alloc::boxed::Box::new(
                self.ast_type_to_core_type_with_generics(element_type, generic_bindings)?,
            ))),
            Type::Generic {
                ref name,
                ref type_args,
                ..
            } => {
                let mut resolved_args = Vec::new();
                for type_arg in type_args {
                    resolved_args.push(
                        self.ast_type_to_core_type_with_generics(type_arg, generic_bindings)?,
                    );
                }
                Ok(CoreType::Generic {
                    name: self.native_constructor_owner(name),
                    type_args: resolved_args,
                })
            }
            Type::Function {
                is_async,
                ref parameters,
                ref return_types,
                ref errors,
                ..
            } => {
                let mut resolved_params = Vec::new();
                for parameter in parameters {
                    resolved_params.push(
                        self.ast_type_to_core_type_with_generics(parameter, generic_bindings)?,
                    );
                }
                let mut resolved_returns = Vec::new();
                for return_type in return_types {
                    resolved_returns.push(
                        self.ast_type_to_core_type_with_generics(return_type, generic_bindings)?,
                    );
                }
                let mut resolved_errors = Vec::new();
                if let Some(ref error_types) = *errors {
                    for error_type in error_types {
                        resolved_errors.extend(self.resolve_error_annotation_type_with_generics(
                            error_type,
                            generic_bindings,
                        )?);
                    }
                }
                Ok(crate::type_system::async_types::callable(
                    CoreType::Function {
                        generic_params: Vec::new(),
                        parameters: resolved_params,
                        return_types: resolved_returns,
                        error_types: crate::type_system::async_types::canonical_errors(
                            resolved_errors,
                        ),
                    },
                    is_async,
                ))
            }
        }
    }

    /// Convert AST-level visibility into the internal representation, accounting for entry points.
    const fn convert_visibility(visibility: &AstVisibility, is_entry: bool) -> Visibility {
        if is_entry {
            Visibility::Entry
        } else {
            match *visibility {
                AstVisibility::Public => Visibility::Public,
                AstVisibility::Private => Visibility::Private,
            }
        }
    }

    /// Register a declaration's symbol signature prior to body checking so forward references succeed.
    #[expect(
        clippy::too_many_lines,
        reason = "Signature registration handles generics, return types, errors, and visibility in one pass"
    )]
    #[expect(
        clippy::pattern_type_mismatch,
        reason = "Matching on &Decl requires referencing the variant while avoiding clones"
    )]
    pub(super) fn register_declaration_signature(&mut self, decl: &Decl) -> Result<(), TypeError> {
        if let Decl::Import {
            items,
            source,
            span,
            ..
        } = decl
        {
            return self.register_import_declaration(items, source, *span);
        }

        match decl {
            &Decl::Function {
                name: ref function_name,
                ref generic_constraints,
                ref parameters,
                ref return_types,
                ref error_types,
                ref modifiers,
                visibility: ref decl_visibility,
                is_entry,
                ref metadata,
                span,
                ..
            } => {
                let mut generic_bindings: Vec<(alloc::string::String, CoreType)> = Vec::new();
                let mut parameter_types = Vec::with_capacity(parameters.len());
                let mut generic_core_params = Vec::new();
                self.validate_production_type_parameter_constraints(
                    "generic constraint",
                    function_name,
                    generic_constraints.as_deref(),
                )?;
                if let Some(declarations) = generic_constraints.as_ref() {
                    for declaration in declarations {
                        let variable_core =
                            self.fresh_type_var(declaration.name.clone(), declaration.span)?;
                        let CoreType::Variable(type_var) = variable_core else {
                            return Err(TypeError::ConstraintSolvingFailed {
                                reason: "failed to allocate generic type variable".to_owned(),
                                span: TypeError::span_from_span(declaration.span),
                            });
                        };

                        let mut constraint_types = Vec::new();
                        for constraint in &declaration.constraints {
                            let resolved_constraint = match self.native_annotation_type(constraint)
                            {
                                Ok(core_type) => core_type,
                                Err(TypeError::TypeNotFound { type_name, .. }) => {
                                    CoreType::Generic {
                                        name: type_name,
                                        type_args: Vec::new(),
                                    }
                                }
                                Err(other) => return Err(other),
                            };
                            constraint_types.push(resolved_constraint);
                        }

                        generic_core_params.push(GenericTypeParameter {
                            name: declaration.name.clone(),
                            type_var: type_var.clone(),
                            constraints: constraint_types,
                        });
                        generic_bindings
                            .push((declaration.name.clone(), CoreType::Variable(type_var)));
                    }
                }

                for param in parameters {
                    parameter_types.push(self.ast_type_to_core_type_with_generics(
                        &param.param_type,
                        generic_bindings.as_slice(),
                    )?);
                }

                let return_core_types = return_types
                    .as_deref()
                    .map(|ast_return_types| {
                        ast_return_types
                            .iter()
                            .map(|ast_return_type| {
                                self.ast_type_to_core_type_with_generics(
                                    ast_return_type,
                                    generic_bindings.as_slice(),
                                )
                            })
                            .collect::<Result<Vec<_>, _>>()
                    })
                    .transpose()?
                    .unwrap_or_else(|| vec![CoreType::Unit]);

                Self::validate_multi_return_signature_labels(
                    return_core_types.len(),
                    metadata.return_labels.as_slice(),
                    span,
                )?;

                for error_type in error_types {
                    self.validate_production_core_type_surface(
                        "error surface",
                        function_name,
                        &CoreType::Generic {
                            name: error_type.clone(),
                            type_args: Vec::new(),
                        },
                        span,
                    )?;
                }
                let core_errors = self.resolve_error_types(error_types, span)?;

                let function_type = crate::type_system::async_types::callable(
                    CoreType::Function {
                        generic_params: generic_core_params,
                        parameters: parameter_types,
                        return_types: return_core_types,
                        error_types: core_errors,
                    },
                    metadata.is_async,
                );
                self.validate_production_core_type_surface(
                    "function signature",
                    function_name,
                    &function_type,
                    span,
                )?;
                self.register_function_borrow_kinds_for_symbol(
                    function_name.clone(),
                    parameters.as_slice(),
                );

                if let CoreType::Function {
                    parameters: declared_parameters,
                    return_types: declared_returns,
                    ..
                } = &function_type
                {
                    self.record_function_hot_reload_metadata(
                        function_name,
                        declared_parameters,
                        declared_returns,
                    );
                }

                let resolved_visibility = Self::convert_visibility(decl_visibility, is_entry);
                self.symbol_table.register(SymbolInfo {
                    name: function_name.clone(),
                    symbol_type: SymbolType::Function,
                    core_type: function_type,
                    visibility: resolved_visibility,
                    source_location: span,
                    is_let_binding: false,
                    is_mutable: false,
                    read_count: 0,
                    is_pure: modifiers
                        .iter()
                        .any(|modifier| matches!(modifier, FunctionModifier::Pure)),
                });
                if !metadata.return_labels.is_empty() {
                    self.register_function_return_labels_for_symbol(
                        function_name.clone(),
                        metadata.return_labels.clone(),
                    );
                }
                if let Some(registered_symbol) = self.symbol_table.lookup(function_name).cloned() {
                    self.register_current_module_symbol(registered_symbol, decl_visibility)?;
                }
                Ok(())
            }
            Decl::Let {
                binding,
                initializer,
                visibility,
                ..
            } => {
                let inferred_type = if let Some(annotation) = binding.type_annotation.as_ref() {
                    Some(self.native_annotation_type(annotation)?)
                } else {
                    self.lambda_signature_type(initializer)?
                };

                if let Expr::Lambda {
                    params,
                    return_types,
                    metadata,
                    ..
                } = initializer
                {
                    Self::validate_multi_return_signature_labels(
                        return_types.len(),
                        metadata.return_labels.as_slice(),
                        binding.span,
                    )?;
                    self.register_function_borrow_kinds_for_symbol(
                        binding.name.clone(),
                        params.as_slice(),
                    );
                    if !metadata.return_labels.is_empty() {
                        self.register_function_return_labels_for_symbol(
                            binding.name.clone(),
                            metadata.return_labels.clone(),
                        );
                    }
                }

                if let Some(core_type) = inferred_type {
                    self.validate_production_core_type_surface(
                        "let binding",
                        &binding.name,
                        &core_type,
                        binding.span,
                    )?;
                    let symbol_type = if binding.is_mutable {
                        SymbolType::Variable
                    } else {
                        SymbolType::Constant
                    };
                    let resolved_visibility = Self::convert_visibility(visibility, false);
                    self.symbol_table.register(SymbolInfo {
                        name: binding.name.clone(),
                        symbol_type,
                        core_type,
                        visibility: resolved_visibility,
                        source_location: binding.span,
                        is_let_binding: true,
                        is_mutable: binding.is_mutable,
                        read_count: 0,
                        is_pure: false,
                    });
                }
                Ok(())
            }
            Decl::Type {
                name,
                type_def,
                generic_constraints,
                visibility,
                annotations,
                form,
                ..
            } => {
                if RESERVED_BUILTIN_TYPE_NAMES.contains(&name.as_str()) {
                    return Err(TypeError::ReservedTypeName {
                        type_name: name.clone(),
                        span: TypeError::span_from_span(decl.span()),
                    });
                }
                self.validate_production_declaration_availability(name, annotations, decl.span())?;
                self.validate_production_type_def_surface(name, type_def)?;
                let mut generic_bindings: Vec<(alloc::string::String, CoreType)> = Vec::new();
                self.validate_production_type_parameter_constraints(
                    "generic constraint",
                    name,
                    generic_constraints.as_deref(),
                )?;
                if let Some(declarations) = generic_constraints.as_ref() {
                    for declaration in declarations {
                        let variable_core =
                            self.fresh_type_var(declaration.name.clone(), declaration.span)?;
                        generic_bindings.push((declaration.name.clone(), variable_core));
                    }
                }

                let mut generic_core_params = Vec::new();
                if let Some(declarations) = generic_constraints.as_ref() {
                    for declaration in declarations {
                        let Some(variable_core) = generic_bindings.iter().find_map(|binding| {
                            (binding.0 == declaration.name).then_some(binding.1.clone())
                        }) else {
                            return Err(TypeError::ConstraintSolvingFailed {
                                reason: format!(
                                    "failed to allocate type variable for generic parameter '{}'",
                                    declaration.name
                                ),
                                span: TypeError::span_from_span(declaration.span),
                            });
                        };
                        let CoreType::Variable(type_var) = variable_core else {
                            return Err(TypeError::ConstraintSolvingFailed {
                                reason: "failed to allocate generic type variable".to_owned(),
                                span: TypeError::span_from_span(declaration.span),
                            });
                        };

                        let mut constraint_types = Vec::new();
                        for constraint in &declaration.constraints {
                            let resolved_constraint = self.ast_type_to_core_type_with_generics(
                                constraint,
                                &generic_bindings,
                            )?;
                            constraint_types.push(resolved_constraint);
                        }

                        generic_core_params.push(GenericTypeParameter {
                            name: declaration.name.clone(),
                            type_var,
                            constraints: constraint_types,
                        });
                    }
                }

                let generic_type_args = generic_bindings
                    .iter()
                    .map(|binding| binding.1.clone())
                    .collect::<Vec<CoreType>>();
                let nominal_type = CoreType::Generic {
                    name: self.native_nominal_type_name(name),
                    type_args: generic_type_args,
                };
                self.environment_mut()
                    .register_type(name.clone(), nominal_type.clone());
                self.register_constructor_visibility(name.clone(), annotations);
                if *form == TypeDeclarationForm::CompilerRegisteredAffineResource {
                    self.register_affine_resource_type(name.clone());
                }
                self.register_adt_generic_params(name.clone(), generic_core_params);
                self.symbol_table.register(SymbolInfo {
                    name: name.clone(),
                    symbol_type: SymbolType::Type,
                    core_type: nominal_type,
                    visibility: Self::convert_visibility(visibility, false),
                    source_location: decl.span(),
                    is_let_binding: false,
                    is_mutable: false,
                    read_count: 0,
                    is_pure: false,
                });
                if let Some(registered_symbol) = self.symbol_table.lookup(name).cloned() {
                    self.register_current_module_symbol(registered_symbol, visibility)?;
                }
                self.register_current_module_type_declaration(
                    name.clone(),
                    annotations.clone(),
                    *form,
                    type_def,
                    visibility,
                    decl.span(),
                );

                if let TypeDef::Sum { variants, .. } = type_def {
                    let mut qualified_variants = Vec::new();
                    for variant in variants {
                        let qualified_name = format!("{name}.{}", variant.name);
                        qualified_variants.push(qualified_name.clone());
                        let mut variant_fields: BTreeMap<String, CoreType> = BTreeMap::new();
                        for field in &variant.fields {
                            let core_field_type = self.ast_type_to_core_type_with_generics(
                                &field.type_annotation,
                                generic_bindings.as_slice(),
                            )?;
                            variant_fields.insert(field.name.clone(), core_field_type.clone());
                            self.symbol_table.register(SymbolInfo {
                                name: format!("{qualified_name}.{}", field.name),
                                symbol_type: SymbolType::Variable,
                                core_type: core_field_type,
                                visibility: Visibility::Public,
                                source_location: field.span,
                                is_let_binding: false,
                                is_mutable: false,
                                read_count: 0,
                                is_pure: false,
                            });
                        }
                        self.register_adt_fields(qualified_name.clone(), variant_fields);
                        self.symbol_table.register(SymbolInfo {
                            name: qualified_name,
                            symbol_type: SymbolType::Constant,
                            core_type: CoreType::Generic {
                                name: self.native_nominal_type_name(name),
                                type_args: generic_bindings
                                    .iter()
                                    .map(|binding| binding.1.clone())
                                    .collect::<Vec<CoreType>>(),
                            },
                            visibility: Visibility::Public,
                            source_location: variant.span,
                            is_let_binding: false,
                            is_mutable: false,
                            read_count: 0,
                            is_pure: false,
                        });
                    }
                    self.adt_variants.insert(name.clone(), qualified_variants);
                } else if let TypeDef::Product { fields, .. } = type_def {
                    let mut product_fields: BTreeMap<String, CoreType> = BTreeMap::new();
                    for field in fields {
                        let core_field_type = self.ast_type_to_core_type_with_generics(
                            &field.type_annotation,
                            generic_bindings.as_slice(),
                        )?;
                        product_fields.insert(field.name.clone(), core_field_type.clone());
                        self.symbol_table.register(SymbolInfo {
                            name: format!("{name}.{}", field.name),
                            symbol_type: SymbolType::Variable,
                            core_type: core_field_type,
                            visibility: Visibility::Public,
                            source_location: field.span,
                            is_let_binding: false,
                            is_mutable: false,
                            read_count: 0,
                            is_pure: false,
                        });
                    }
                    self.register_adt_fields(name.clone(), product_fields);
                }
                Ok(())
            }
            Decl::ErrorSet {
                name,
                members,
                visibility,
                span,
                ..
            } => {
                let expanded_members = self
                    .resolve_error_types(&[name.clone()], *span)?
                    .into_iter()
                    .map(|error_type| error_type.to_string())
                    .collect::<Vec<_>>();
                let core_type = CoreType::Generic {
                    name: name.clone(),
                    type_args: Vec::new(),
                };
                self.environment_mut()
                    .register_type(name.clone(), core_type.clone());
                self.symbol_table.register(SymbolInfo {
                    name: name.clone(),
                    symbol_type: SymbolType::Type,
                    core_type,
                    visibility: Self::convert_visibility(visibility, false),
                    source_location: *span,
                    is_let_binding: false,
                    is_mutable: false,
                    read_count: 0,
                    is_pure: false,
                });
                if let Some(registered_symbol) = self.symbol_table.lookup(name).cloned() {
                    self.register_current_module_symbol(registered_symbol, visibility)?;
                }
                self.register_current_module_error_set_declaration(
                    name.clone(),
                    members.as_slice(),
                    expanded_members,
                    visibility,
                    *span,
                );
                Ok(())
            }
            Decl::Import { .. } | &Decl::Namespace { .. } | &Decl::Comment { .. } => Ok(()),
        }
    }

    /// Type check a top-level declaration and update symbol/type environments accordingly.
    #[expect(
        clippy::ref_patterns,
        reason = "Pattern matching with ref to borrow fields from &Decl without cloning large AST nodes"
    )]
    pub(super) fn type_check_declaration(&mut self, decl: &Decl) -> Result<(), TypeError> {
        match *decl {
            Decl::Function {
                ref name,
                ref generic_constraints,
                ref parameters,
                ref return_types,
                ref error_types,
                ref modifiers,
                is_entry,
                ref body,
                ref metadata,
                span,
                ..
            } => self.in_callable(
                metadata.is_async,
                parameters,
                super::operation_flow::Body::Statement(body),
                |checker| {
                    checker.type_check_function_declaration(&FunctionCheckParams {
                        name,
                        generic_constraints: generic_constraints.as_deref(),
                        parameters: parameters.as_slice(),
                        return_types: return_types.as_deref(),
                        return_labels: Self::metadata_return_labels(metadata),
                        error_types,
                        modifiers: modifiers.as_slice(),
                        is_entry,
                        body,
                        span,
                    })
                },
            ),
            Decl::Let {
                ref binding,
                ref initializer,
                ref visibility,
                ..
            } => self.type_check_let_declaration(binding, initializer, visibility),
            Decl::Type { .. }
            | Decl::ErrorSet { .. }
            | Decl::Import { .. }
            | Decl::Namespace { .. }
            | Decl::Comment { .. } => Ok(()),
        }
    }

    /// Type check a function body within a dedicated parameter scope, enforcing return compatibility.
    fn type_check_function_declaration(
        &mut self,
        params: &FunctionCheckParams,
    ) -> Result<(), TypeError> {
        let mut generic_bindings: Vec<(alloc::string::String, CoreType)> = Vec::new();
        if let Some(declarations) = params.generic_constraints {
            for declaration in declarations {
                let variable_core =
                    self.fresh_type_var(declaration.name.clone(), declaration.span)?;
                generic_bindings.push((declaration.name.clone(), variable_core));
            }
        }

        // Reject `pure entry` combination — entry functions are implicitly impure
        if params.is_entry
            && params
                .modifiers
                .iter()
                .any(|m| matches!(m, &FunctionModifier::Pure))
        {
            return Err(TypeError::PurityViolation {
                callee_name: String::from("entry"),
                reason: String::from(
                    "entry functions are implicitly impure and cannot be marked 'pure'",
                ),
                span: TypeError::span_from_span(params.span),
            });
        }

        let mut parameter_types = Vec::with_capacity(params.parameters.len());
        for param in params.parameters {
            parameter_types.push(self.ast_type_to_core_type_with_generics(
                &param.param_type,
                generic_bindings.as_slice(),
            )?);
        }

        let return_core_types = params
            .return_types
            .map(|ast_return_types| {
                ast_return_types
                    .iter()
                    .map(|ast_return_type| {
                        self.ast_type_to_core_type_with_generics(
                            ast_return_type,
                            generic_bindings.as_slice(),
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?
            .unwrap_or_else(|| vec![CoreType::Unit]);

        let core_errors = self.resolve_error_types(params.error_types, params.span)?;

        let mut effective_modifiers = params.modifiers.to_vec();
        if params.is_entry
            && !effective_modifiers
                .iter()
                .any(|modifier| *modifier == FunctionModifier::Untested)
        {
            effective_modifiers.push(FunctionModifier::Untested);
        }

        self.symbol_table.enter_function(
            Some(params.name.to_owned()),
            params.error_types.to_vec(),
            core_errors.clone(),
            params.span,
        );
        self.enter_function_modifier_context(effective_modifiers);
        self.begin_return_context(params.return_labels);
        self.begin_escaping_error_collection();

        let result = self.within_new_scope(|checker| -> Result<(), TypeError> {
            for (param, core_type) in params.parameters.iter().zip(parameter_types.iter()) {
                checker.symbol_table.register(SymbolInfo {
                    name: param.name.clone(),
                    symbol_type: SymbolType::Variable,
                    core_type: core_type.clone(),
                    visibility: Visibility::Private,
                    source_location: param.span(),
                    is_let_binding: false,
                    is_mutable: param.borrow_kind == crate::ast::BorrowKind::MutableRef,
                    read_count: 0,
                    is_pure: false,
                });
                checker.register_parameter_ownership(param, core_type)?;
            }

            checker.type_check_stmt_with_return(params.body, Some(return_core_types.as_slice()))
        });

        let escaping_errors = self.end_escaping_error_collection();
        self.end_return_context();
        self.exit_function_modifier_context();
        self.symbol_table.exit_function();

        if result.is_ok() {
            self.warn_for_error_clause(
                params.error_types,
                core_errors.as_slice(),
                Some(&escaping_errors),
                params.span,
            );
        }

        result
    }

    /// Type check a module-level let declaration and ensure the registered symbol honors visibility.
    fn type_check_let_declaration(
        &mut self,
        binding: &LetBinding,
        initializer: &Expr,
        visibility: &AstVisibility,
    ) -> Result<(), TypeError> {
        self.type_check_let_statement(binding, Some(initializer))?;

        let inferred_type = self
            .symbol_table()
            .lookup(&binding.name)
            .map(|info| info.core_type.clone())
            .ok_or_else(|| TypeError::ConstraintSolvingFailed {
                reason: format!(
                    "Binding '{}' failed to register during top-level let processing",
                    binding.name
                ),
                span: TypeError::span_from_span(binding.span),
            })?;

        self.validate_production_core_type_surface(
            "let binding",
            &binding.name,
            &inferred_type,
            binding.span,
        )?;

        let symbol_type = if binding.is_mutable {
            SymbolType::Variable
        } else {
            SymbolType::Constant
        };
        let symbol_visibility = Self::convert_visibility(visibility, false);
        self.symbol_table.register(SymbolInfo {
            name: binding.name.clone(),
            symbol_type,
            core_type: inferred_type,
            visibility: symbol_visibility,
            source_location: binding.span,
            is_let_binding: true,
            is_mutable: binding.is_mutable,
            read_count: 0,
            is_pure: false,
        });
        if let Some(registered_symbol) = self.symbol_table.lookup(&binding.name).cloned() {
            let accessor = matches!(registered_symbol.core_type, CoreType::Function { .. })
                && !matches!(*initializer, Expr::Lambda { .. });
            self.register_current_module_symbol(registered_symbol, visibility)?;
            if accessor {
                self.register_callable_value(binding);
            }
        }

        Ok(())
    }

    /// Type check an entire program, collecting all discovered errors.
    pub fn type_check_program(&mut self, program: &Program) -> Result<(), Vec<TypeError>> {
        self.clear_constraints();
        self.clear_warnings();
        self.clear_expression_metadata();
        self.context.output = super::output_effects::Graph::new(program);

        let mut errors: Vec<TypeError> = Vec::new();
        let mut skipped_decls: Vec<usize> = Vec::new();

        for decl in &program.declarations {
            if let &Decl::ErrorSet {
                ref name,
                ref members,
                ref visibility,
                span,
                ..
            } = decl
            {
                if let Some(error) = self.register_error_set_declaration_raw(
                    name.clone(),
                    members.clone(),
                    visibility.clone(),
                    span,
                ) {
                    skipped_decls.push(decl.node_id().0);
                    errors.push(error);
                }
            }
        }

        for decl in &program.declarations {
            if let Some(error) = Self::validate_function_doc_comment(decl) {
                skipped_decls.push(decl.node_id().0);
                errors.push(error);
                continue;
            }

            if let Err(error) = self.register_declaration_signature(decl) {
                skipped_decls.push(decl.node_id().0);
                errors.push(error);
            }
        }

        for decl in &program.declarations {
            if skipped_decls.contains(&decl.node_id().0) {
                continue;
            }

            if let Err(error) = self.type_check_declaration(decl) {
                errors.push(error);
            }
        }

        errors.extend(self.context.output.diagnostics(&self.module_resolver));
        if errors.is_empty() {
            if let Err(error) = self.solve_constraints() {
                errors.push(error);
            }
        } else {
            self.clear_constraints();
        }

        self.sync_current_module_adt_fields();

        if errors.is_empty() {
            if let Err(entry_error) = Self::validate_entry_points(program) {
                Err(vec![entry_error])
            } else {
                let unused_bindings: Vec<(alloc::string::String, crate::token::Span)> = self
                    .symbol_table()
                    .unused_let_bindings()
                    .iter()
                    .map(|binding| (binding.name.clone(), binding.source_location))
                    .collect();
                for (name, source_location) in unused_bindings {
                    self.push_warning(crate::type_system::errors::Warning::UnusedVariable {
                        name,
                        span: TypeError::span_from_span(source_location),
                        suppression_annotation: None,
                    });
                }
                Ok(())
            }
        } else {
            Err(errors)
        }
    }
}
