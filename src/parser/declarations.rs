#![allow(
    clippy::assigning_clones,
    clippy::pattern_type_mismatch,
    reason = "parser declaration helpers intentionally clone borrowed signature metadata while preserving parser ownership"
)]
//! Declaration parsing module for the Opalescent parser.
//!
//! This module contains all methods related to parsing top-level declarations,
//! including function declarations, type declarations, import declarations, and let declarations.
//! These methods are part of the Parser implementation but are organized here for modularity.
extern crate alloc;
use super::{ParseError, ParseResult, Parser};
use crate::ast::{
    AstNode, BorrowKind, Decl, DeclarationAnnotation, Documentation, Field, FunctionModifier,
    HotReloadMetadata, LetBinding, Parameter, Stmt, Type, TypeDeclarationForm, TypeDef,
    TypeParameter, Variant, Visibility,
};
use crate::token::{Span, TokenType};
use alloc::string::String;
use alloc::vec::Vec;

impl Parser {
    /// Parse a top-level declaration
    pub(super) fn parse_declaration(&mut self) -> ParseResult<Decl> {
        // Check for documentation comment
        let doc_comment = self.collect_documentation();
        self.skip_trivia_preserving_doc_comments();

        let annotations = self.parse_declaration_annotations()?;
        self.skip_trivia_preserving_doc_comments();

        // Check declaration modifiers (public/entry/pure/untested) in any order.
        let (visibility, is_entry, modifiers) = self.parse_modifiers()?;

        if self.is_namespace_declaration_start() {
            if !annotations.is_empty()
                || visibility != Visibility::Private
                || is_entry
                || !modifiers.is_empty()
            {
                let token = self.current_token();
                return Err(ParseError::UnexpectedToken {
                    expected: "namespace declaration without annotations or modifiers".to_owned(),
                    found: format!("{}", token.token_type),
                    span: ParseError::span_from_token(token),
                });
            }
            return self.parse_namespace_declaration();
        }

        if self.starts_type_declaration_form() {
            if is_entry || !modifiers.is_empty() {
                let token = self.current_token();
                return Err(ParseError::UnexpectedToken {
                    expected: "type declaration after visibility or metadata modifiers".to_owned(),
                    found: format!("{}", token.token_type),
                    span: ParseError::span_from_token(token),
                });
            }
            return self.parse_type_declaration(visibility, doc_comment, annotations);
        }

        if self.starts_error_set_declaration() {
            if is_entry || !modifiers.is_empty() || !annotations.is_empty() {
                let token = self.current_token();
                return Err(ParseError::UnexpectedToken {
                    expected: "error set declaration after optional visibility".to_owned(),
                    found: format!("{}", token.token_type),
                    span: ParseError::span_from_token(token),
                });
            }
            return self.parse_error_set_declaration(visibility, doc_comment);
        }

        if !annotations.is_empty() {
            let token = self.current_token();
            return Err(ParseError::UnexpectedToken {
                expected: "type declaration after proposal annotations".to_owned(),
                found: format!("{}", token.token_type),
                span: ParseError::span_from_token(token),
            });
        }

        // For entry and public functions, expect identifier next
        // For regular functions, expect 'f' keyword
        match self.current_token().token_type {
            TokenType::Function => {
                self.parse_function_declaration(visibility, is_entry, modifiers, doc_comment)
            }
            TokenType::Import => {
                if modifiers.is_empty() {
                    self.parse_import_declaration()
                } else {
                    let token = self.current_token();
                    Err(ParseError::UnexpectedToken {
                        expected: "function declaration after modifiers".to_owned(),
                        found: format!("{}", token.token_type),
                        span: ParseError::span_from_token(token),
                    })
                }
            }
            TokenType::Let => {
                if modifiers.is_empty() {
                    self.parse_let_declaration(visibility, doc_comment)
                } else {
                    let token = self.current_token();
                    Err(ParseError::UnexpectedToken {
                        expected: "function declaration after modifiers".to_owned(),
                        found: format!("{}", token.token_type),
                        span: ParseError::span_from_token(token),
                    })
                }
            }
            TokenType::Identifier(_)
                if is_entry || visibility == Visibility::Public || !modifiers.is_empty() =>
            {
                // This is a function declaration starting with identifier (entry main = f() or public foo = f())
                self.parse_function_declaration(visibility, is_entry, modifiers, doc_comment)
            }
            _ => {
                let token = self.current_token();
                Err(ParseError::UnexpectedToken {
                    expected: "declaration (function, type, import, namespace, or let)".to_owned(),
                    found: format!("{}", token.token_type),
                    span: ParseError::span_from_token(token),
                })
            }
        }
    }

    /// Collect consecutive documentation comment tokens, if present, and convert
    /// them into structured documentation metadata.
    pub(super) fn collect_documentation(&mut self) -> Option<Documentation> {
        let mut raw_parts = Vec::new();
        let mut span: Option<Span> = None;

        for (content, doc_span) in self.deferred_doc_comments.drain(..) {
            span = Some(span.map_or(doc_span, |existing| Span::new(existing.start, doc_span.end)));
            raw_parts.push(content);
        }

        while self.check(&TokenType::DocComment(String::new())) {
            let token = self.advance().clone();
            if let TokenType::DocComment(content) = token.token_type {
                span = Some(span.map_or(token.span, |existing| {
                    Span::new(existing.start, token.span.end)
                }));
                raw_parts.push(content);
            }

            while self.check(&TokenType::Newline) {
                self.advance();
            }
        }

        if raw_parts.is_empty() {
            return None;
        }

        let combined_raw = raw_parts.join("\n");
        span.map(|documentation_span| Documentation::from_raw(combined_raw, documentation_span))
    }

    /// Construct a `LetBinding` with consistent span calculation and node id assignment
    pub(super) fn create_let_binding(
        &mut self,
        name: String,
        returned_label: Option<String>,
        name_span: Span,
        type_annotation: Option<Type>,
        is_mutable: bool,
    ) -> LetBinding {
        let binding_end = type_annotation
            .as_ref()
            .map_or(name_span.end, |ty| ty.span().end);

        LetBinding {
            name,
            returned_label,
            type_annotation,
            is_mutable,
            span: Span::new(name_span.start, binding_end),
            id: self.next_node_id(),
        }
    }

    /// Parse a function declaration, supporting entry/public/visibility, parameter/return type parsing, and block/single-statement bodies.
    /// Integrates hot-reload metadata and ABI symbol info into the AST node.
    ///
    /// # Supported Syntaxes
    /// - `entry main = f(args: string[]): void => ...`
    /// - `public foo = f(x: int32, y: int32): int32 => ...`
    /// - `main = f(): void => ...`
    /// - `foo = f(x: int32): int32 => ...`
    ///
    /// # Errors
    /// Returns detailed parse errors for missing tokens, invalid syntax, and unsupported patterns.
    #[expect(
        clippy::too_many_lines,
        reason = "Function declaration parsing handles signature clauses and both brace/indent body forms"
    )]
    fn parse_function_declaration(
        &mut self,
        visibility: Visibility,
        is_entry: bool,
        modifiers: Vec<FunctionModifier>,
        mut doc_comment: Option<Documentation>,
    ) -> ParseResult<Decl> {
        let start_span = self.current_token().span;

        // Parse function name (identifier)
        let name = if self.check_identifier() {
            let token = self.advance();
            if let &TokenType::Identifier(ref name) = &token.token_type {
                name.clone()
            } else {
                return Err(ParseError::InvalidSyntax {
                    message: "Expected identifier for function name".to_owned(),
                    span: ParseError::span_from_token(token),
                });
            }
        } else {
            return Err(ParseError::UnexpectedToken {
                expected: "function name (identifier)".to_owned(),
                found: format!("{}", self.current_token().token_type),
                span: ParseError::span_from_token(self.current_token()),
            });
        };

        // Expect '='
        self.consume(&TokenType::Assign, "Expected '=' after function name")?;

        let is_async = self.check_contextual_keyword("async");
        if is_async {
            self.advance();
        }
        self.consume(&TokenType::Function, "Expected 'f' after '='")?;

        let (generic_params, generic_constraints) = if self.check(&TokenType::Less) {
            let declarations = self.parse_type_parameter_declarations()?;
            let names = declarations
                .iter()
                .map(|declaration| declaration.name.clone())
                .collect::<Vec<String>>();
            (Some(names), Some(declarations))
        } else {
            (None, None)
        };

        // Expect '('
        self.consume(&TokenType::LeftParen, "Expected '(' after 'f'")?;

        // Parse parameters (support zero or more)
        let parameters = self.parse_parameter_list()?;

        // Expect ')'
        self.consume(&TokenType::RightParen, "Expected ')' after parameters")?;

        let return_signature = self
            .check(&TokenType::Colon)
            .then(|| {
                self.advance();
                self.parse_return_signature()
            })
            .transpose()?;
        let return_types = return_signature
            .as_ref()
            .map(|(types, _labels)| types.clone());

        // Parse optional errors clause
        let error_types = self.parse_error_types_clause()?;

        if let Some(documentation) = doc_comment.as_mut() {
            let signature = Self::build_function_signature_section(
                &name,
                &parameters,
                return_types.as_deref(),
                return_signature
                    .as_ref()
                    .and_then(|(_types, labels)| labels.as_deref()),
                &error_types,
            );
            documentation
                .sections
                .insert(String::from("Signature"), signature);
        }

        // Expect '=>'
        self.skip_newlines();
        self.consume(&TokenType::Arrow, "Expected '=>' after function signature")?;

        // Parse function body (block or single statement)
        let body = if self.check(&TokenType::LeftBrace) {
            self.parse_block_statement()?
        } else {
            self.skip_newlines();
            if self.check(&TokenType::Indent) {
                self.parse_indent_block()?
            } else {
                let statements = self.parse_blockless_body_statements();
                let body_start = statements.first().map_or_else(
                    || self.previous_token().span.start,
                    |first_stmt| first_stmt.span().start,
                );
                let body_end = statements.last().map_or_else(
                    || self.previous_token().span.end,
                    |last_stmt| last_stmt.span().end,
                );
                let body_span = Span::new(body_start, body_end);
                Stmt::Block {
                    statements,
                    span: body_span,
                    id: self.next_node_id(),
                }
            }
        };

        let end_span = self.previous_token().span;
        let span = Span::new(start_span.start, end_span.end);

        let mut metadata = HotReloadMetadata::for_function();
        metadata.is_async = is_async;
        if let Some((_, Some(return_labels))) = return_signature.as_ref() {
            metadata.return_labels.clone_from(return_labels);
        }
        if is_entry {
            metadata.is_hot_reloadable = false;
        }

        let mut effective_modifiers = modifiers;
        if is_entry
            && !effective_modifiers
                .iter()
                .any(|modifier| *modifier == FunctionModifier::Untested)
        {
            effective_modifiers.push(FunctionModifier::Untested);
        }

        Ok(Decl::Function {
            name,
            generic_params,
            generic_constraints,
            parameters,
            return_types,
            error_types,
            body,
            visibility,
            is_entry,
            modifiers: effective_modifiers,
            doc_comment,
            span,
            id: self.next_node_id(),
            metadata,
        })
    }

    /// Parse a function parameter
    fn parse_parameter(&mut self) -> ParseResult<Parameter> {
        let start_span = self.current_token().span;

        let borrow_kind = if self.check(&TokenType::Mutable) {
            self.advance();
            if !self.check_contextual_keyword("ref") {
                return Err(ParseError::UnexpectedToken {
                    expected: "'ref' after 'mutable' in parameter".to_owned(),
                    found: format!("{}", self.current_token().token_type),
                    span: ParseError::span_from_token(self.current_token()),
                });
            }
            self.advance();
            BorrowKind::MutableRef
        } else if self.check_contextual_keyword("ref") {
            self.advance();
            BorrowKind::Ref
        } else {
            BorrowKind::Owned
        };

        let name = if self.check_identifier() {
            let token = self.advance();
            if let &TokenType::Identifier(ref name) = &token.token_type {
                name.clone()
            } else {
                return Err(ParseError::InvalidSyntax {
                    message: "Expected identifier for parameter name".to_owned(),
                    span: ParseError::span_from_token(token),
                });
            }
        } else {
            return Err(ParseError::UnexpectedToken {
                expected: "parameter name (identifier)".to_owned(),
                found: format!("{}", self.current_token().token_type),
                span: ParseError::span_from_token(self.current_token()),
            });
        };

        self.consume(&TokenType::Colon, "Expected ':' after parameter name")?;

        let param_type = self.parse_type()?;

        let end_span = self.previous_token().span;
        let span = Span::new(start_span.start, end_span.end);

        Ok(Parameter {
            name,
            param_type,
            borrow_kind,
            span,
        })
    }

    /// Parse a comma-separated list of parameters within parentheses
    /// Used by both function declarations and lambda expressions for consistency
    pub(super) fn parse_parameter_list(&mut self) -> ParseResult<Vec<Parameter>> {
        let mut parameters = Vec::new();

        self.skip_newlines();
        if !self.check(&TokenType::RightParen) {
            loop {
                let param = self.parse_parameter()?;
                parameters.push(param);
                self.skip_newlines();
                if self.check(&TokenType::Comma) {
                    self.advance();
                    self.skip_newlines();
                } else {
                    break;
                }
            }
        }

        Ok(parameters)
    }

    /// Parse a type declaration.
    #[expect(
        clippy::too_many_lines,
        reason = "Type declarations coordinate modifiers, generics, proposal forms, and bodies"
    )]
    fn parse_type_declaration(
        &mut self,
        visibility: Visibility,
        doc_comment: Option<Documentation>,
        annotations: Vec<DeclarationAnnotation>,
    ) -> ParseResult<Decl> {
        let (form, start_span) = self.parse_type_declaration_form()?;

        // Consume 'type' keyword
        self.consume(&TokenType::Type, "Expected 'type' keyword")?;

        // Parse type name (must be PascalCase identifier)
        let name = if self.check_identifier() {
            let token = self.advance();
            if let &TokenType::Identifier(ref name) = &token.token_type {
                name.clone()
            } else {
                return Err(ParseError::InvalidSyntax {
                    message: "Expected identifier for type name".to_owned(),
                    span: ParseError::span_from_token(token),
                });
            }
        } else {
            return Err(ParseError::UnexpectedToken {
                expected: "type name".to_owned(),
                found: format!("{}", self.current_token().token_type),
                span: ParseError::span_from_token(self.current_token()),
            });
        };

        let (generic_params, generic_constraints): (
            Option<Vec<String>>,
            Option<Vec<TypeParameter>>,
        ) = if self.check(&TokenType::Less) {
            let declarations = self.parse_type_parameter_declarations()?;
            let names = declarations
                .iter()
                .map(|declaration| declaration.name.clone())
                .collect::<Vec<String>>();
            (Some(names), Some(declarations))
        } else {
            (None, None)
        };

        let type_def = if matches!(
            form,
            TypeDeclarationForm::OpaqueImmutable
                | TypeDeclarationForm::CompilerRegisteredAffineResource
        ) {
            if self.check(&TokenType::Colon) {
                return Err(ParseError::InvalidSyntax {
                    message: "opaque and resource type declarations must not have a body"
                        .to_owned(),
                    span: ParseError::span_from_token(self.current_token()),
                });
            }
            TypeDef::Opaque {
                span: Span::new(start_span.start, self.previous_token().span.end),
            }
        } else {
            // Consume colon
            self.consume(&TokenType::Colon, "Expected ':' after type name")?;

            // Support both colon-block syntax and compact single-line type declarations.
            // Examples:
            // - type User:\n    name: string
            // - type User: name: string
            let has_indent_block = if self.check(&TokenType::Indent) {
                self.advance();
                true
            } else {
                self.skip_newlines_and_comments();
                if self.check(&TokenType::Indent) {
                    self.advance();
                    true
                } else {
                    false
                }
            };

            let parsed_type_def = if form == TypeDeclarationForm::Constrained {
                if has_indent_block {
                    return Err(ParseError::InvalidSyntax {
                        message: "constrained type declarations must use a compact alias body"
                            .to_owned(),
                        span: ParseError::span_from_token(self.current_token()),
                    });
                }
                let target_type = self.parse_type()?;
                let constraint = Some(self.parse_where_constraint()?);
                let end_span = constraint
                    .as_ref()
                    .map_or_else(|| self.previous_token().span, |predicate| predicate.span);
                TypeDef::Alias {
                    target_type,
                    constraint,
                    span: Span::new(start_span.start, end_span.end),
                }
            } else if !has_indent_block && self.is_type_start() {
                let target_type = self.parse_type()?;
                if self.check_contextual_keyword("where") {
                    return Err(ParseError::InvalidSyntax {
                        message: "where predicates require 'constrained type'".to_owned(),
                        span: ParseError::span_from_token(self.current_token()),
                    });
                }
                TypeDef::Alias {
                    target_type,
                    constraint: None,
                    span: Span::new(start_span.start, self.previous_token().span.end),
                }
            } else {
                // Parse type definition body
                let body = self.parse_type_definition_body(start_span)?;

                if has_indent_block {
                    self.skip_newlines();
                    while !self.check(&TokenType::Dedent) && !self.is_at_end() {
                        match self.current_token().token_type.clone() {
                            TokenType::DocComment(content)
                                if self.current_token().span.start.column == 1 =>
                            {
                                let doc_comment_span = self.current_token().span;
                                self.deferred_doc_comments.push((content, doc_comment_span));
                                self.advance();
                                self.skip_newlines();
                            }
                            TokenType::Comment(_)
                                if self.current_token().span.start.column == 1 =>
                            {
                                let comment_token = self.advance().clone();
                                let id = self.next_node_id();
                                self.deferred_comment_declarations.push(Decl::Comment {
                                    text: comment_token.lexeme,
                                    span: comment_token.span,
                                    id,
                                });
                                self.skip_newlines();
                            }
                            _ => break,
                        }
                    }
                    self.consume(
                        &TokenType::Dedent,
                        "Expected dedent after type definition body",
                    )?;
                }

                body
            };
            parsed_type_def
        };

        let end_span = self.previous_token().span;
        let span = Span::new(start_span.start, end_span.end);

        Ok(Decl::Type {
            name,
            generic_params,
            generic_constraints,
            type_def,
            annotations,
            form,
            visibility,
            doc_comment,
            span,
            id: self.next_node_id(),
            metadata: HotReloadMetadata::for_type_declaration(),
        })
    }

    /// Parse the body of a type definition (variants for sum types, fields for product types)
    #[expect(
        clippy::too_many_lines,
        reason = "Complex parsing logic requires detailed handling of different type definition patterns"
    )]
    fn parse_type_definition_body(&mut self, start_span: Span) -> ParseResult<TypeDef> {
        if self.is_at_end() {
            return Err(ParseError::UnexpectedEof {
                expected: "type definition body".to_owned(),
                span: ParseError::span_from_token(self.current_token()),
            });
        }

        let mut product_fields: Vec<Field> = Vec::new();
        let mut sum_variants: Vec<Variant> = Vec::new();
        let mut is_product_type = None;

        while !self.is_at_end() && !self.is_type_body_terminator() {
            // Skip newlines and ordinary comments while preserving top-level
            // documentation comments for the following declaration.
            self.skip_trivia_defer_top_level_comments();

            if self.is_at_end() || self.is_type_body_terminator() {
                break;
            }

            let field_or_variant_start = self.current_token().span;
            let name = if self.check_identifier() {
                let token = self.advance();
                if let &TokenType::Identifier(ref name) = &token.token_type {
                    name.clone()
                } else {
                    return Err(ParseError::InvalidSyntax {
                        message: "Expected identifier for variant or field name".to_owned(),
                        span: ParseError::span_from_token(token),
                    });
                }
            } else {
                return Err(ParseError::UnexpectedToken {
                    expected: "variant or field name".to_owned(),
                    found: format!("{}", self.current_token().token_type),
                    span: ParseError::span_from_token(self.current_token()),
                });
            };

            let explicit_id = if self.check(&TokenType::Assign) {
                self.advance();
                let TokenType::IntegerLiteral(value) = self.current_token().token_type else {
                    return Err(ParseError::UnexpectedToken {
                        expected: "integer literal after variant '='".to_owned(),
                        found: format!("{}", self.current_token().token_type),
                        span: ParseError::span_from_token(self.current_token()),
                    });
                };
                self.advance();
                if is_product_type == Some(true) {
                    return Err(ParseError::InvalidSyntax {
                        message: "Product type fields cannot have explicit variant IDs".to_owned(),
                        span: ParseError::span_from_token(self.previous_token()),
                    });
                }
                is_product_type = Some(false);
                Some(value)
            } else {
                None
            };

            if self.check(&TokenType::Colon) {
                self.advance();

                if explicit_id.is_none() && is_product_type.is_none() {
                    self.skip_newlines_and_comments();
                    let product_type_detected =
                        if self.is_type_keyword() || self.check(&TokenType::Function) {
                            true
                        } else if let &TokenType::Identifier(ref type_name) =
                            &self.current_token().token_type
                        {
                            type_name.chars().next().is_some_and(char::is_uppercase)
                        } else {
                            false
                        };
                    is_product_type = Some(product_type_detected);
                }

                if explicit_id.is_none() && is_product_type == Some(true) {
                    let field_type = self.parse_type()?;
                    let field_end_span = self.previous_token().span;
                    product_fields.push(Field {
                        name,
                        type_annotation: field_type,
                        span: Span::new(field_or_variant_start.start, field_end_span.end),
                    });
                } else {
                    self.skip_newlines_and_comments();
                    self.consume(&TokenType::Indent, "Expected indent for variant fields")?;
                    self.skip_trivia_defer_top_level_comments();
                    let mut fields = Vec::new();
                    while !self.is_at_end()
                        && !self.check(&TokenType::Dedent)
                        && self.check_identifier()
                    {
                        let field_start = self.current_token().span;
                        let field_name = if self.check_identifier() {
                            let token = self.advance();
                            if let &TokenType::Identifier(ref field_name) = &token.token_type {
                                field_name.clone()
                            } else {
                                return Err(ParseError::InvalidSyntax {
                                    message: "Expected field name".to_owned(),
                                    span: ParseError::span_from_token(token),
                                });
                            }
                        } else {
                            break;
                        };
                        self.consume(&TokenType::Colon, "Expected ':' after field name")?;
                        let field_type = self.parse_type()?;
                        let field_end = self.previous_token().span;
                        fields.push(Field {
                            name: field_name,
                            type_annotation: field_type,
                            span: Span::new(field_start.start, field_end.end),
                        });
                        self.skip_trivia_defer_top_level_comments();
                    }
                    self.consume(&TokenType::Dedent, "Expected dedent after variant fields")?;
                    let variant_end_span = self.previous_token().span;
                    sum_variants.push(Variant {
                        name,
                        explicit_id,
                        fields,
                        span: Span::new(field_or_variant_start.start, variant_end_span.end),
                    });
                }
            } else {
                if is_product_type.is_none() {
                    is_product_type = Some(false);
                } else if is_product_type == Some(true) {
                    return Err(ParseError::InvalidSyntax {
                        message: "Cannot mix fields and variants in type definition".to_owned(),
                        span: ParseError::span_from_token(self.current_token()),
                    });
                }
                let variant_end_span = self.previous_token().span;
                sum_variants.push(Variant {
                    name,
                    explicit_id,
                    fields: Vec::new(),
                    span: Span::new(field_or_variant_start.start, variant_end_span.end),
                });
            }
        }
        if product_fields.is_empty() && sum_variants.is_empty() {
            return Err(ParseError::InvalidSyntax {
                message: "Type definition cannot be empty".to_owned(),
                span: ParseError::span_from_token(self.current_token()),
            });
        }
        let end_span = self.previous_token().span;
        let def_span = Span::new(start_span.start, end_span.end);
        if is_product_type == Some(true) {
            Ok(TypeDef::Product {
                fields: product_fields,
                span: def_span,
            })
        } else {
            // Ordinary manifests and native registries both use the zero-based
            // declaration index for implicit tags, even after explicit ones.
            // Different payload layouts must never match the same runtime tag.
            let mut tags = alloc::collections::BTreeMap::new();
            for (index, variant) in (0_i64..).zip(&sum_variants) {
                let tag = variant.explicit_id.unwrap_or(index);
                if let Some(previous) = tags.insert(tag, &variant.name) {
                    return Err(ParseError::InvalidSyntax {
                        message: format!(
                            "Duplicate variant ID {tag} for '{}' and '{previous}'",
                            variant.name
                        ),
                        span: crate::error::LexError::span_from_span(variant.span),
                    });
                }
            }
            Ok(TypeDef::Sum {
                variants: sum_variants,
                span: def_span,
            })
        }
    }
    /// Check if current token is a type keyword
    pub(super) fn is_type_keyword(&self) -> bool {
        matches!(
            self.current_token().token_type,
            TokenType::Int8
                | TokenType::Int16
                | TokenType::Int32
                | TokenType::Int64
                | TokenType::UInt8
                | TokenType::UInt16
                | TokenType::UInt32
                | TokenType::UInt64
                | TokenType::Float32
                | TokenType::Float64
                | TokenType::String
                | TokenType::Boolean
                | TokenType::Void
        )
    }

    /// Parse an import declaration
    /// Supports multiple syntax forms:
    /// - `import item from source`
    /// - `import item as alias from source`
    /// - `import item1, item2 from source`
    /// - `import type Item from source`
    /// - `import type Item1, Item2 from source`
    ///
    /// Parse a let declaration (variable declarations that can include lambda expressions)
    fn parse_let_declaration(
        &mut self,
        visibility: Visibility,
        doc_comment: Option<Documentation>,
    ) -> ParseResult<Decl> {
        let start_span = self.current_token().span;
        self.advance(); // consume 'let'

        // Check for 'mutable' keyword
        let is_mutable = if self.check(&TokenType::Mutable) {
            self.advance();
            true
        } else {
            false
        };

        // Parse variable name
        let (name, name_span) = if self.check_identifier() {
            let token = self.advance();
            if let &TokenType::Identifier(ref name) = &token.token_type {
                (name.clone(), token.span)
            } else {
                return Err(ParseError::InvalidSyntax {
                    message: "Expected identifier for variable name".to_owned(),
                    span: ParseError::span_from_token(token),
                });
            }
        } else {
            return Err(ParseError::UnexpectedToken {
                expected: "variable name (identifier)".to_owned(),
                found: format!("{}", self.current_token().token_type),
                span: ParseError::span_from_token(self.current_token()),
            });
        };

        // Parse optional type annotation
        #[expect(
            clippy::if_then_some_else_none,
            reason = "Result type makes bool::then inappropriate"
        )]
        let type_annotation = if self.check(&TokenType::Colon) {
            self.advance(); // consume ':'
            Some(self.parse_type()?)
        } else {
            None
        };

        // Expect '='
        self.consume(
            &TokenType::Assign,
            "Expected '=' after variable name or type",
        )?;

        // Parse initializer expression
        self.skip_newlines_and_comments();
        let initializer = self.parse_expression()?;

        let end_span = self.previous_token().span;
        let let_span = Span::new(start_span.start, end_span.end);

        let binding = self.create_let_binding(name, None, name_span, type_annotation, is_mutable);

        let mut metadata = HotReloadMetadata::for_let_declaration();
        if binding.is_mutable {
            metadata.is_hot_reloadable = false;
        }

        Ok(Decl::Let {
            binding,
            initializer,
            visibility,
            doc_comment,
            span: let_span,
            id: self.next_node_id(),
            metadata,
        })
    }

    /// Parse an optional errors clause that appears after a function's return type.
    ///
    /// Syntax: `errors ErrorType1, ErrorType2, ...`
    ///
    /// Returns a `Vec<String>` containing the error type names. Returns an empty vector
    /// if no errors clause is present.
    ///
    /// # Errors
    ///
    /// Returns a `ParseError` if:
    /// - The errors keyword is present but no error types follow
    /// - A trailing comma is present with no following identifier
    /// - An unexpected token is found where an error type name is expected
    pub(super) fn parse_error_types_clause(&mut self) -> ParseResult<Vec<String>> {
        if !self.check(&TokenType::Errors) {
            return Ok(Vec::new());
        }

        self.advance(); // consume 'errors' keyword
        let mut types = Vec::new();
        self.skip_newlines();

        // Parse first error type (required after 'errors' keyword)
        if self.check_identifier() {
            let token = self.advance();
            if let &TokenType::Identifier(ref error_type_name) = &token.token_type {
                types.push(error_type_name.clone());
            } else {
                return Err(ParseError::InvalidSyntax {
                    message: "Expected error type name after 'errors' keyword".to_owned(),
                    span: ParseError::span_from_token(token),
                });
            }
        } else {
            return Err(ParseError::UnexpectedToken {
                expected: "error type name (identifier)".to_owned(),
                found: format!("{}", self.current_token().token_type),
                span: ParseError::span_from_token(self.current_token()),
            });
        }

        // Parse additional error types separated by commas. The formatter may
        // place each error on its own physical line while keeping the clause as
        // one logical signature, so newlines after commas are trivia here.
        while self.check(&TokenType::Comma) {
            self.advance(); // consume comma
            self.skip_newlines();
            if self.check_identifier() {
                let token = self.advance();
                if let &TokenType::Identifier(ref error_type_name) = &token.token_type {
                    types.push(error_type_name.clone());
                } else {
                    return Err(ParseError::InvalidSyntax {
                        message: "Expected error type name after comma".to_owned(),
                        span: ParseError::span_from_token(token),
                    });
                }
            } else {
                return Err(ParseError::UnexpectedToken {
                    expected: "error type name (identifier)".to_owned(),
                    found: format!("{}", self.current_token().token_type),
                    span: ParseError::span_from_token(self.current_token()),
                });
            }
        }
        Ok(types)
    }
}
