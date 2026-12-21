extern crate alloc;

use crate::ast::{
    BorrowKind, DeclarationAnnotation, TypeDeclarationForm, TypeDef, Visibility as AstVisibility,
};
use crate::token::{Position, Span};
use crate::type_system::errors::TypeError;
use crate::type_system::symbol_table::{SymbolInfo, SymbolType, Visibility};
use crate::type_system::types::CoreType;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::{format, string::String, vec::Vec};

use super::checker::output_effects::Graph;

/// Built-in module registration helpers shared by resolver initialization.
mod standard_modules;
/// Core I/O and bytes symbol declarations for the `standard` module.
mod standard_symbols_core_io_and_bytes;
/// Filesystem operation symbol declarations for the `standard` module.
mod standard_symbols_filesystem_operations;
/// Filesystem type and error symbol declarations for the `standard` module.
mod standard_symbols_filesystem_types_and_errors;
/// Process-module symbol declarations.
mod standard_symbols_process;
/// Terminal-session proposal ABI/history validation helpers.
mod terminal_proposal_abi;
/// Terminal-session proposal function borrow metadata.
mod terminal_proposal_borrows;
/// Implemented Task 16 error-inspector inventory.
mod terminal_proposal_error_inspectors;
/// Terminal-session proposal declaration interfaces.
mod terminal_proposal_modules;
/// Proposal symbols that already have real runtime/codegen lowering.
mod terminal_proposal_runtime_ready;
/// Terminal-session proposal function signature inventory.
mod terminal_proposal_symbols;

/// Return whether a module path belongs to the selected terminal proposal inventory.
#[must_use]
pub(super) fn is_terminal_proposal_module_path(module_path: &str) -> bool {
    terminal_proposal_symbols::contains_module(module_path)
}

/// Return whether a module/symbol pair belongs to the gated terminal proposal surface.
#[must_use]
pub(super) fn is_terminal_proposal_codegen_gated_import(
    module_path: &str,
    symbol_name: &str,
) -> bool {
    terminal_proposal_symbols::contains_function(module_path, symbol_name)
        && !terminal_proposal_runtime_ready::contains_import(module_path, symbol_name)
}

/// Return whether a module/symbol pair is an implemented Task 16 error inspector.
#[must_use]
pub(super) fn is_terminal_proposal_implemented_error_inspector_import(
    module_path: &str,
    symbol_name: &str,
) -> bool {
    terminal_proposal_error_inspectors::contains_implemented_error_inspector(
        module_path,
        symbol_name,
    )
}

/// Return whether a runtime symbol name belongs to any gated terminal proposal surface.
#[must_use]
pub(super) fn is_terminal_proposal_codegen_gated_runtime_name(symbol_name: &str) -> bool {
    terminal_proposal_symbols::contains_function_name(symbol_name)
        && !terminal_proposal_runtime_ready::contains_runtime_name(symbol_name)
}

/// Return whether a selected terminal proposal type name uses product-constructor syntax.
#[must_use]
pub(super) fn is_terminal_proposal_constructible_product_type(type_name: &str) -> bool {
    if !type_name.starts_with("Terminal") {
        return false;
    }

    terminal_proposal_type_declaration(type_name)
        .is_some_and(|declaration| matches!(declaration.type_def, TypeDef::Product { .. }))
}

/// Resolve the authoritative selected terminal proposal ABI tag for one variant.
#[must_use]
pub(super) fn terminal_proposal_variant_id(type_name: &str, variant_name: &str) -> Option<i64> {
    if !type_name.starts_with("Terminal") {
        return None;
    }

    let declaration = terminal_proposal_type_declaration(type_name)?;
    let TypeDef::Sum { ref variants, .. } = declaration.type_def else {
        return None;
    };
    variants
        .iter()
        .find(|variant| variant.name == variant_name)
        .and_then(|variant| variant.explicit_id)
}

/// Resolve a terminal proposal type declaration by name from the selected terminal modules.
fn terminal_proposal_type_declaration(type_name: &str) -> Option<ModuleTypeDeclaration> {
    let resolver = ModuleResolver::new();
    [
        terminal_proposal_modules::TERMINAL_TYPES_MODULE_PATH,
        terminal_proposal_modules::TERMINAL_CHORDS_MODULE_PATH,
        terminal_proposal_modules::TERMINAL_TESTING_MODULE_PATH,
    ]
    .iter()
    .find_map(|module_path| {
        resolver
            .module_interface(module_path)
            .and_then(|interface| interface.type_declaration(type_name).cloned())
    })
}

/// Import availability for a registered module interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleAvailability {
    /// Importable from ordinary production and test compilations.
    Always,
    /// Importable only when the checker is explicitly running in test mode.
    TestOnly,
    /// Parsed and retained for source-of-truth metadata, but not importable yet.
    FuturePublicApi,
}

impl ModuleAvailability {
    /// Return true when this availability is importable under the current checker mode.
    #[must_use]
    pub const fn is_import_allowed(
        self,
        allow_test_only: bool,
        allow_future_public_api: bool,
    ) -> bool {
        match self {
            Self::Always => true,
            Self::TestOnly => allow_test_only,
            Self::FuturePublicApi => allow_future_public_api,
        }
    }

    /// Human-readable reason used in diagnostics when an import is rejected.
    #[must_use]
    pub const fn rejection_reason(self) -> &'static str {
        match self {
            Self::Always => "module is available",
            Self::TestOnly => {
                "module is test-only and may only be imported by test-runner compilations"
            }
            Self::FuturePublicApi => {
                "terminal public API prerequisite validation has not completed"
            }
        }
    }

    /// Human-readable help used in diagnostics when an import is rejected.
    #[must_use]
    pub const fn rejection_help(self) -> &'static str {
        match self {
            Self::Always => "No availability action is required.",
            Self::TestOnly => {
                "Remove this production import or run the checker in test-only terminal mode."
            }
            Self::FuturePublicApi => {
                "Enable the selected terminal public API prerequisite set before importing this module."
            }
        }
    }
}

/// Module-qualified nominal ADT identity used by layout manifests.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AdtTypeId {
    /// Canonical module identifier that owns the type declaration.
    pub module_path: String,
    /// Public source-level type name within the owning module.
    pub type_name: String,
}

impl AdtTypeId {
    /// Build a canonical ADT identity from module path and type name.
    #[must_use]
    pub fn new(module_path: impl Into<String>, type_name: impl Into<String>) -> Self {
        Self {
            module_path: module_path.into(),
            type_name: type_name.into(),
        }
    }

    /// Return the canonical layout key used by codegen metadata maps.
    #[must_use]
    pub fn layout_key(&self) -> String {
        format!("{}::{}", self.module_path, self.type_name)
    }
}

/// Ordered field metadata exported for public ADT layouts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdtFieldManifest {
    /// Source field name.
    pub name: String,
    /// Resolved field core type.
    pub core_type: CoreType,
    /// Field visibility; v1 public layouts expose all declared fields.
    pub is_public: bool,
    /// Whether this field needs RC/drop-child handling when the owner is dropped.
    pub requires_drop: bool,
}

/// Ordered sum-variant metadata exported for public ADT layouts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdtVariantManifest {
    /// Source variant name.
    pub name: String,
    /// Stable discriminant value used in generated tag checks.
    pub discriminant: i64,
    /// Ordered payload fields.
    pub fields: Vec<AdtFieldManifest>,
    /// Whether this variant has the propertyless representation.
    pub propertyless: bool,
}

/// Public ADT layout shape stored in module interfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdtLayoutManifestKind {
    /// Product layout with ordered fields.
    Product {
        /// Ordered product fields.
        fields: Vec<AdtFieldManifest>,
    },
    /// Sum layout with ordered variants.
    Sum {
        /// Ordered sum variants.
        variants: Vec<AdtVariantManifest>,
    },
    /// Alias layout metadata.
    Alias {
        /// Alias target core type.
        target: CoreType,
    },
    /// Opaque layout metadata; consumers cannot inspect representation.
    Opaque {
        /// Whether the opaque representation is public to consumers.
        layout_public: bool,
    },
}

/// Structured public ADT layout contract exported by a module interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdtLayoutManifest {
    /// Canonical module-qualified ADT identity.
    pub type_id: AdtTypeId,
    /// Layout details for products, sums, aliases, and opaque types.
    pub kind: AdtLayoutManifestKind,
    /// Deterministic layout hash for ABI/hot-reload compatibility checks.
    pub layout_hash: u64,
}

/// Parsed named error-set metadata retained for module-interface consumers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleErrorSetDeclaration {
    /// Error-set name exported or declared by this interface.
    pub name: String,
    /// Exact repository-relative declaration source path.
    pub source_path: String,
    /// Source-level direct member names.
    pub members: Vec<String>,
    /// Canonical expanded leaf names.
    pub expanded_members: Vec<String>,
    /// Source declaration visibility.
    pub visibility: AstVisibility,
    /// Source span inside the authoritative declaration file.
    pub span: Span,
}

/// Parsed type-declaration metadata retained for module-interface consumers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleTypeDeclaration {
    /// Type name exported or declared by this interface.
    pub name: String,
    /// Exact repository-relative declaration source path.
    pub source_path: String,
    /// Parsed proposal annotations attached to this declaration.
    pub annotations: Vec<DeclarationAnnotation>,
    /// Parsed proposal-specific declaration form.
    pub form: TypeDeclarationForm,
    /// Parsed type definition, including constraints, variant IDs, and fields.
    pub type_def: TypeDef,
    /// Source declaration visibility.
    pub visibility: AstVisibility,
    /// Source span inside the authoritative declaration file.
    pub span: Span,
}

/// Opaque callable effects. Import views share the original graph and its
/// canonical provider rather than rebuilding it under a local spelling.
#[derive(Debug, Clone)]
pub struct ModuleEffects(pub(super) alloc::sync::Arc<Graph>);

/// Immutable dependency identity captured when resolving a callable. A new
/// check has a fresh revision even if public names and offsets did not move.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ImportedEffect {
    /// Canonical provider, not the local import spelling.
    pub provider: String,
    /// Original public name for dependency diagnostics.
    pub export: String,
    /// Binding within this particular provider revision.
    pub slot: usize,
    /// The check that supplied the binding.
    pub revision: super::checker::output_effects::Revision,
}

/// Copy the checked callable boundary once, not once per local import.
/// The module path is intentionally excluded: aliases preserve identity.
#[derive(Debug)]
struct CheckedExports {
    /// Canonical location, independent of the caller's relative import view.
    provider: String,
    /// A native declaration pass can reserve an identity, never a body proof.
    provisional: bool,
    /// Identity of the equations solved for these declarations.
    revision: super::checker::output_effects::Revision,
    /// Public types and binding offsets used to resolve imported calls.
    symbols: BTreeMap<String, SymbolInfo>,
    /// Source address modes are not represented by structural function types.
    modes: BTreeMap<String, Vec<BorrowKind>>,
    /// Distinguish accessor calls from source function declarations.
    accessors: BTreeSet<String>,
}

/// Export/import view for one module path.
#[derive(Debug, Clone)]
#[expect(
    clippy::partial_pub_fields,
    reason = "only a completed provider check can bind a public interface to its effect summary"
)]
pub struct ModuleInterface {
    /// Symbols visible to importers.
    pub exports: BTreeMap<String, SymbolInfo>,
    /// Symbols declared in-module but not exportable.
    pub private_symbols: BTreeMap<String, SymbolInfo>,
    /// Canonical module identifier.
    pub module_path: String,
    /// ADT field layouts keyed by nominal owner name.
    pub adt_fields: BTreeMap<String, BTreeMap<String, CoreType>>,
    /// Ordered function return-label metadata keyed by exported/local symbol name.
    pub function_return_labels: BTreeMap<String, Vec<String>>,
    /// Function-typed module values are loaded by accessor, not direct symbols.
    pub callable_values: alloc::collections::BTreeSet<String>,
    /// Symbolic effects shared across imports; invocation and construction
    /// stay distinct until the caller supplies actual arguments.
    pub effects: Option<ModuleEffects>,
    /// Matched independently of the detachable graph. Cloning a relative
    /// import view preserves the check, replacing only its summary does not.
    checked_exports: Option<alloc::sync::Arc<CheckedExports>>,
    /// Ordered function parameter borrow metadata keyed by exported/local symbol name.
    pub function_borrow_kinds: BTreeMap<String, Vec<BorrowKind>>,
    /// Availability gate applied before imports from this interface are resolved.
    pub availability: ModuleAvailability,
    /// Namespace declarations parsed from the authoritative module source.
    pub namespaces: Vec<Vec<String>>,
    /// Parsed type declaration metadata keyed by declared type name.
    pub type_declarations: BTreeMap<String, ModuleTypeDeclaration>,
    /// Parsed named error-set metadata keyed by declared set name.
    pub error_set_declarations: BTreeMap<String, ModuleErrorSetDeclaration>,
    /// Structured public ADT layout manifests keyed by canonical type identity.
    pub adt_layout_manifests: BTreeMap<AdtTypeId, AdtLayoutManifest>,
}

impl ModuleInterface {
    /// Reserve the defining revision while checking native module constants.
    /// No executable summary is available until the body pass commits it.
    pub(super) fn prepare_effects(&mut self, graph: &Graph) {
        self.snapshot_exports(graph, true);
    }

    /// Capture declaration identity at the checker boundary, never in a getter.
    fn snapshot_exports(&mut self, graph: &Graph, provisional: bool) {
        self.effects = None;
        self.checked_exports = Some(alloc::sync::Arc::new(CheckedExports {
            provider: self.module_path.clone(),
            provisional,
            revision: graph.revision.clone(),
            symbols: self.exports.clone(),
            modes: self.function_borrow_kinds.clone(),
            accessors: self.callable_values.clone(),
        }));
        if !provisional && !self.module_path.is_empty() {
            self.effects = Some(ModuleEffects(alloc::sync::Arc::new(graph.for_export())));
        }
    }

    /// Apply the same admission rule to direct imports and linked edges.
    fn checked_effects(&self) -> Option<&Graph> {
        let graph = self.effects.as_ref()?.0.as_ref();
        let snapshot = self.checked_exports.as_ref()?;
        (!snapshot.provisional && snapshot.revision == graph.revision).then_some(graph)
    }

    /// Build an empty interface for `module_path`.
    #[must_use]
    pub fn new(module_path: String) -> Self {
        Self::with_availability(module_path, ModuleAvailability::Always)
    }

    /// Build an empty interface with an explicit import availability gate.
    #[expect(
        clippy::missing_const_for_fn,
        reason = "BTreeMap::new is not const in current toolchain"
    )]
    #[must_use]
    pub fn with_availability(module_path: String, availability: ModuleAvailability) -> Self {
        Self {
            exports: BTreeMap::new(),
            private_symbols: BTreeMap::new(),
            module_path,
            adt_fields: BTreeMap::new(),
            function_return_labels: BTreeMap::new(),
            callable_values: alloc::collections::BTreeSet::new(),
            effects: None,
            checked_exports: None,
            function_borrow_kinds: BTreeMap::new(),
            availability,
            namespaces: Vec::new(),
            type_declarations: BTreeMap::new(),
            error_set_declarations: BTreeMap::new(),
            adt_layout_manifests: BTreeMap::new(),
        }
    }

    /// Insert a symbol into export or private buckets.
    ///
    /// # Errors
    /// Returns an error when a public export name is duplicated.
    pub fn register_symbol(&mut self, symbol: SymbolInfo) -> Result<(), TypeError> {
        match symbol.visibility {
            Visibility::Public | Visibility::Entry => {
                if self.exports.contains_key(&symbol.name) {
                    return Err(TypeError::ConstraintSolvingFailed {
                        reason: format!(
                            "duplicate public export '{}' in module '{}'",
                            symbol.name, self.module_path
                        ),
                        span: TypeError::span_from_span(symbol.source_location),
                    });
                }
                self.exports.insert(symbol.name.clone(), symbol);
            }
            Visibility::Private => {
                self.private_symbols.insert(symbol.name.clone(), symbol);
            }
        }
        Ok(())
    }

    /// Register ordered return-label metadata for one symbol name.
    pub fn register_function_return_labels(&mut self, symbol_name: String, labels: Vec<String>) {
        self.function_return_labels.insert(symbol_name, labels);
    }

    /// Read ordered return-label metadata for one symbol name.
    pub fn function_return_labels(&self, symbol_name: &str) -> Option<&[String]> {
        self.function_return_labels
            .get(symbol_name)
            .map(Vec::as_slice)
    }

    /// Register ordered parameter borrow metadata for one symbol name.
    pub fn register_function_borrow_kinds(
        &mut self,
        symbol_name: String,
        borrow_kinds: Vec<BorrowKind>,
    ) {
        self.function_borrow_kinds.insert(symbol_name, borrow_kinds);
    }

    /// Read ordered parameter borrow metadata for one symbol name.
    pub fn function_borrow_kinds(&self, symbol_name: &str) -> Option<&[BorrowKind]> {
        self.function_borrow_kinds
            .get(symbol_name)
            .map(Vec::as_slice)
    }

    /// Register one namespace declaration parsed from the authoritative source.
    pub fn register_namespace(&mut self, namespace: Vec<String>) {
        self.namespaces.push(namespace);
    }

    /// Register parsed type-declaration metadata for interface consumers.
    pub fn register_type_declaration(&mut self, declaration: ModuleTypeDeclaration) {
        self.type_declarations
            .insert(declaration.name.clone(), declaration);
    }

    /// Read parsed type-declaration metadata for one type name.
    pub fn type_declaration(&self, type_name: &str) -> Option<&ModuleTypeDeclaration> {
        self.type_declarations.get(type_name)
    }

    /// Register parsed named error-set metadata for interface consumers.
    pub fn register_error_set_declaration(&mut self, declaration: ModuleErrorSetDeclaration) {
        self.error_set_declarations
            .insert(declaration.name.clone(), declaration);
    }

    /// Read parsed named error-set metadata for one set name.
    pub fn error_set_declaration(
        &self,
        error_set_name: &str,
    ) -> Option<&ModuleErrorSetDeclaration> {
        self.error_set_declarations.get(error_set_name)
    }

    /// Register one structured ADT layout manifest.
    pub fn register_adt_layout_manifest(&mut self, manifest: AdtLayoutManifest) {
        self.adt_layout_manifests
            .insert(manifest.type_id.clone(), manifest);
    }

    /// Read structured ADT layout metadata for one public type in this interface.
    pub fn adt_layout_manifest(&self, type_name: &str) -> Option<&AdtLayoutManifest> {
        self.adt_layout_manifests
            .iter()
            .find_map(|(type_id, manifest)| (type_id.type_name == type_name).then_some(manifest))
    }
}

/// Preserve the exported name across aliases so call rules do not depend on spelling.
#[derive(Debug, Clone)]
struct ImportOrigin {
    /// Lexical binding identity; a local with the same name is not an import.
    binding: Span,
    /// Bare or relative module specifier.
    module: String,
    /// Identifier in the exporting module.
    export: String,
}

/// Resolver for imports and module dependency validation.
#[derive(Debug, Clone)]
pub struct ModuleResolver {
    /// Known interfaces keyed by module path.
    modules: BTreeMap<String, ModuleInterface>,
    /// Only interfaces installed by the compiler have intrinsic contracts.
    builtins: BTreeSet<String>,
    /// Directed import graph: module -> imported modules.
    dependency_graph: BTreeMap<String, Vec<String>>,
    /// Imported local bindings per module for conflict detection.
    import_name_bindings: BTreeMap<String, BTreeMap<String, ImportOrigin>>,
}

impl ModuleResolver {
    /// Construct resolver with preloaded standard interfaces.
    #[must_use]
    pub fn new() -> Self {
        let mut resolver = Self {
            modules: BTreeMap::new(),
            builtins: BTreeSet::new(),
            dependency_graph: BTreeMap::new(),
            import_name_bindings: BTreeMap::new(),
        };
        resolver.register_standard_modules();
        resolver.builtins.extend(resolver.modules.keys().cloned());
        resolver
    }

    /// Register built-in module interfaces used by import resolution.
    fn register_standard_modules(&mut self) {
        standard_modules::register_standard_modules(self);
    }

    /// Import aliases and outgoing edges belong to the importing revision.
    pub(super) fn clear_revision_imports(&mut self, module: &str) {
        self.import_name_bindings.remove(module);
        self.dependency_graph.remove(module);
    }

    /// Native checking installs prerequisite types separately. Keep those,
    /// but no earlier value (even from an aborted pass) belongs to this graph.
    pub(super) fn begin_body_check(&mut self, module: &str) {
        let Some(interface) = self.modules.get_mut(module) else {
            return;
        };
        interface.effects = None;
        interface.checked_exports = None;
        interface.callable_values.clear();
        interface.function_borrow_kinds.clear();
        interface.function_return_labels.clear();
        for declarations in [&mut interface.exports, &mut interface.private_symbols] {
            declarations.retain(|_, symbol| symbol.symbol_type == SymbolType::Type);
        }
    }

    /// Freeze the checked export surface alongside its completed equations.
    pub(super) fn finish_body_check(&mut self, module: &str, graph: &Graph) {
        if let Some(interface) = self.modules.get_mut(module) {
            interface.snapshot_exports(graph, false);
        }
    }

    /// Register a complete module interface.
    pub fn register_module_interface(&mut self, mut interface: ModuleInterface) {
        // Validate the import view once, before resolving any of its edges.
        // Preserve type information but never infer scheduler safety from it.
        if interface.checked_exports.as_ref().is_some_and(|checked| {
            checked.symbols != interface.exports
                || checked.modes != interface.function_borrow_kinds
                || checked.accessors != interface.callable_values
        }) {
            interface.effects = None;
            interface.checked_exports = None;
        }
        self.builtins.remove(&interface.module_path);
        self.modules
            .insert(interface.module_path.clone(), interface);
    }

    /// Register ADT field metadata for one owner in a specific module.
    pub fn register_adt_fields_for_module(
        &mut self,
        module_path: &str,
        owner: String,
        fields: BTreeMap<String, CoreType>,
    ) {
        let interface = self
            .modules
            .entry(module_path.to_owned())
            .or_insert_with(|| ModuleInterface::new(module_path.to_owned()));
        interface.adt_fields.insert(owner, fields);
    }

    /// Get a cloned interface for inspection and tests.
    pub fn module_interface(&self, module_path: &str) -> Option<ModuleInterface> {
        self.modules.get(module_path).cloned()
    }

    /// Return the test-only module that declares `type_name`, if any.
    pub fn test_only_type_source(&self, type_name: &str) -> Option<&str> {
        self.modules.values().find_map(|interface| {
            (interface.availability == ModuleAvailability::TestOnly
                && interface.type_declarations.contains_key(type_name))
            .then_some(interface.module_path.as_str())
        })
    }

    /// Return the first test-only type reached by a core type signature.
    pub fn core_type_test_only_reference(&self, core_type: &CoreType) -> Option<(String, String)> {
        match *core_type {
            CoreType::Array(ref element_type) => self.core_type_test_only_reference(element_type),
            CoreType::Function {
                ref generic_params,
                ref parameters,
                ref return_types,
                ref error_types,
            } => generic_params
                .iter()
                .flat_map(|parameter| parameter.constraints.iter())
                .chain(parameters.iter())
                .chain(return_types.iter())
                .chain(error_types.iter())
                .find_map(|inner_type| self.core_type_test_only_reference(inner_type)),
            CoreType::Generic {
                ref name,
                ref type_args,
            } => self.test_only_type_source(name).map_or_else(
                || {
                    type_args
                        .iter()
                        .find_map(|type_arg| self.core_type_test_only_reference(type_arg))
                },
                |module_path| Some((name.clone(), module_path.to_owned())),
            ),
            CoreType::Int8
            | CoreType::Int16
            | CoreType::Int32
            | CoreType::Int64
            | CoreType::UInt8
            | CoreType::UInt16
            | CoreType::UInt32
            | CoreType::UInt64
            | CoreType::Float32
            | CoreType::Float64
            | CoreType::String
            | CoreType::Boolean
            | CoreType::Unit
            | CoreType::Variable(_) => None,
        }
    }

    /// Register one symbol for a module.
    ///
    /// # Errors
    /// Returns duplicate-export errors from interface validation.
    pub fn register_symbol_for_module(
        &mut self,
        module_path: &str,
        symbol: SymbolInfo,
    ) -> Result<(), TypeError> {
        let interface = self
            .modules
            .entry(module_path.to_owned())
            .or_insert_with(|| ModuleInterface::new(module_path.to_owned()));
        interface.register_symbol(symbol)
    }

    /// Generate and register a module interface from provided symbols.
    ///
    /// # Errors
    /// Returns duplicate-export errors from interface validation.
    pub fn generate_module_interface(
        &mut self,
        module_path: &str,
        symbols: &[SymbolInfo],
    ) -> Result<(), TypeError> {
        let mut interface = ModuleInterface::new(module_path.to_owned());
        for symbol in symbols {
            interface.register_symbol(symbol.clone())?;
        }
        self.register_module_interface(interface);
        Ok(())
    }

    /// Register an import edge `module -> dependency`.
    pub fn register_dependency(&mut self, module: &str, dependency: &str) {
        let dependencies = self.dependency_graph.entry(module.to_owned()).or_default();
        if !dependencies.iter().any(|entry| entry == dependency) {
            dependencies.push(dependency.to_owned());
        }
    }

    /// Validate and record one imported local binding in a module.
    ///
    /// # Errors
    /// Returns `TypeError::ImportNameConflict` when the same local name was
    /// already introduced from a different module.
    pub fn validate_import_name_binding(
        &mut self,
        module_path: &str,
        local_name: &str,
        source_module: &str,
        span: Span,
    ) -> Result<(), TypeError> {
        self.validate_named_import(module_path, local_name, source_module, local_name, span)
    }

    /// Register a local name together with its original export.
    pub(super) fn validate_named_import(
        &mut self,
        module_path: &str,
        local_name: &str,
        source_module: &str,
        export: &str,
        span: Span,
    ) -> Result<(), TypeError> {
        let module_bindings = self
            .import_name_bindings
            .entry(module_path.to_owned())
            .or_default();

        if let Some(origin) = module_bindings.get(local_name) {
            if origin.module != source_module || origin.export != export {
                return Err(TypeError::ImportNameConflict {
                    name: local_name.to_owned(),
                    first_module: origin.module.clone(),
                    second_module: source_module.to_owned(),
                    span: TypeError::span_from_span(span),
                });
            }
            return Ok(());
        }

        module_bindings.insert(
            local_name.to_owned(),
            ImportOrigin {
                binding: span,
                module: source_module.to_owned(),
                export: export.to_owned(),
            },
        );
        Ok(())
    }

    /// Return the module that introduced an import-visible binding.
    pub(super) fn import_binding_source(&self, module: &str, local_name: &str) -> Option<&str> {
        self.import_name_bindings
            .get(module)?
            .get(local_name)
            .map(|origin| origin.module.as_str())
    }

    /// Match a value read to its actual import, not to a lexical shadow.
    pub(super) fn imported_initializer(
        &self,
        module: &str,
        local: &str,
        binding: Span,
    ) -> Option<Result<ImportedEffect, String>> {
        let origin = self.import_name_bindings.get(module)?.get(local)?;
        if origin.binding != binding {
            return None;
        }
        let interface = self.modules.get(&origin.module)?;
        match interface.exports.get(&origin.export)?.symbol_type {
            SymbolType::Function | SymbolType::Type => None,
            _ => self.imported_effect(module, local),
        }
    }

    /// Resolve an imported call to the defining module's sealed revision.
    pub(super) fn imported_effect(
        &self,
        module: &str,
        local: &str,
    ) -> Option<Result<ImportedEffect, String>> {
        let origin = self.import_name_bindings.get(module)?.get(local)?;
        if self.builtins.contains(&origin.module) {
            return None;
        }
        let summary = self.modules.get(&origin.module).and_then(|interface| {
            let snapshot = interface.checked_exports.as_ref()?;
            if !snapshot.provisional {
                interface.checked_effects()?;
            }
            let symbol = snapshot.symbols.get(&origin.export)?;
            Some(ImportedEffect {
                provider: snapshot.provider.clone(),
                export: origin.export.clone(),
                slot: symbol.source_location.start.offset,
                revision: snapshot.revision.clone(),
            })
        });
        Some(summary.ok_or_else(|| format!("{}::{}", origin.module, origin.export)))
    }

    /// Read the shared graph without cloning the interface or declaration ASTs.
    pub(super) fn effects(&self, module: &str) -> Option<&Graph> {
        self.modules.get(module)?.checked_effects()
    }

    /// The result type determines close authority for any installed adapter,
    /// independently of the modules containing blocking or intrinsic exports.
    pub(super) fn builtin_export(&self, module: &str, local: &str) -> Option<&str> {
        let origin = self.import_name_bindings.get(module)?.get(local)?;
        self.builtins
            .contains(&origin.module)
            .then_some(origin.export.as_str())
    }

    /// Resolve scheduler effects without granting non-root imports the calling
    /// conventions or intrinsic lowering of the root standard module.
    pub(super) fn scheduler_effect_export(&self, module: &str, local: &str) -> Option<&str> {
        let origin = self.import_name_bindings.get(module)?.get(local)?;
        matches!(
            origin.module.as_str(),
            "standard" | "standard.terminal" | "standard.system" | "standard.testing" | "process"
        )
        .then_some(origin.export.as_str())
    }

    /// Resolve explicitly imported standard functions, including local aliases.
    pub(super) fn standard_export(&self, module: &str, local: &str) -> Option<&str> {
        let origin = self.import_name_bindings.get(module)?.get(local)?;
        (origin.module == "standard").then_some(origin.export.as_str())
    }

    /// Resolve a named symbol import from a source module.
    ///
    /// # Errors
    /// Returns unresolved-import, private-access, or missing-symbol errors.
    pub fn resolve_symbol(
        &self,
        source: &str,
        symbol_name: &str,
        span: Span,
    ) -> Result<SymbolInfo, TypeError> {
        let interface = self
            .modules
            .get(source)
            .ok_or_else(|| TypeError::UnresolvedImport {
                path: source.to_owned(),
                span: TypeError::span_from_span(span),
            })?;

        if let Some(symbol) = interface.exports.get(symbol_name) {
            return Ok(symbol.clone());
        }

        if interface.private_symbols.contains_key(symbol_name) {
            return Err(TypeError::PrivateSymbolAccess {
                symbol: symbol_name.to_owned(),
                module: source.to_owned(),
                span: TypeError::span_from_span(span),
            });
        }

        Err(TypeError::SymbolNotFound {
            name: format!("{source}.{symbol_name}"),
            suggestion: None,
            span: TypeError::span_from_span(span),
        })
    }

    /// Resolve all exported symbols from `source`.
    ///
    /// # Errors
    /// Returns unresolved-import errors when source is unknown.
    pub fn resolve_all_exports(
        &self,
        source: &str,
        span: Span,
    ) -> Result<Vec<SymbolInfo>, TypeError> {
        let interface = self
            .modules
            .get(source)
            .ok_or_else(|| TypeError::UnresolvedImport {
                path: source.to_owned(),
                span: TypeError::span_from_span(span),
            })?;
        Ok(interface.exports.values().cloned().collect())
    }

    /// Detect dependency cycles reachable from `module`.
    ///
    /// # Errors
    /// Returns `TypeError::CircularDependency` with cycle path.
    pub fn validate_no_cycles_from(&self, module: &str, span: Span) -> Result<(), TypeError> {
        let mut visiting: Vec<String> = Vec::new();
        let mut visited: BTreeMap<String, bool> = BTreeMap::new();
        self.dfs_cycle(module, &mut visiting, &mut visited, span)
    }

    /// Depth-first traversal used by cycle detection.
    ///
    /// # Errors
    /// Returns cycle diagnostics with the detected path.
    fn dfs_cycle(
        &self,
        module: &str,
        visiting: &mut Vec<String>,
        visited: &mut BTreeMap<String, bool>,
        span: Span,
    ) -> Result<(), TypeError> {
        if let Some(index) = visiting.iter().position(|entry| entry == module) {
            let mut cycle = visiting[index..].to_vec();
            cycle.push(module.to_owned());
            return Err(TypeError::CircularDependency {
                cycle,
                span: TypeError::span_from_span(span),
            });
        }

        if visited.get(module).copied().unwrap_or(false) {
            return Ok(());
        }

        visiting.push(module.to_owned());
        if let Some(dependencies) = self.dependency_graph.get(module) {
            for dependency in dependencies {
                self.dfs_cycle(dependency, visiting, visited, span)?;
            }
        }
        visiting.pop();
        visited.insert(module.to_owned(), true);
        Ok(())
    }

    /// Build a symbol record anchored to synthetic built-in source span.
    #[expect(
        clippy::missing_const_for_fn,
        reason = "Constructing SymbolInfo is runtime-oriented and const is not required"
    )]
    fn module_symbol(
        name: String,
        symbol_type: SymbolType,
        core_type: CoreType,
        visibility: Visibility,
    ) -> SymbolInfo {
        SymbolInfo {
            name,
            symbol_type,
            core_type,
            visibility,
            source_location: Span::single(Position::start()),
            is_let_binding: false,
            is_mutable: false,
            read_count: 0,
            is_pure: false,
        }
    }
}

impl Default for ModuleResolver {
    /// Default resolver delegates to [`Self::new`].
    fn default() -> Self {
        Self::new()
    }
}
