//! Project codegen visits importers before providers. Only concrete signature
//! requests cross the module boundary: the definition is emitted with its own
//! imports, private helpers, capture metadata and ownership conventions.
extern crate alloc;
use super::{
    context::CodegenContext, error::CodegenError, expressions::CodegenEnv,
    native_generics::Specialization,
};
use crate::type_system::types::CoreType;
use alloc::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};
use core::cell::RefCell;
use inkwell::module::Linkage;

/// Stable for the lifetime of one project build. A slot denotes one unique
/// provider, source export and structurally concrete argument list, not a
/// string rendering of a type (which can collapse distinct callbacks).
#[derive(Clone, Default)]
pub struct Requests {
    /// Shared worklist populated in importer-before-provider order.
    pending: Rc<RefCell<Vec<(String, Specialization)>>>,
    /// Synchronous helpers reached from any scheduler root in this project.
    helpers: Rc<BTreeMap<String, BTreeSet<String>>>,
}

/// Import name to defining source and canonical export.
pub(super) type Origins = BTreeMap<String, (String, String)>;

/// Compiler-private, project-unique specialization symbol.
fn symbol(index: usize) -> String {
    format!("__opal.generic.cold.{index}")
}

/// Bind local aliases to defining paths without importing executable ASTs.
pub fn bind_imports(
    cg: &mut CodegenContext<'_>,
    env: &CodegenEnv<'_>,
    program: &crate::ast::Program,
) {
    use crate::ast::{Decl, ImportItem};
    for declaration in &program.declarations {
        let Decl::Import {
            ref source,
            ref items,
            ..
        } = *declaration
        else {
            continue;
        };
        for item in items {
            let ImportItem::Named {
                ref name,
                ref alias,
                ..
            } = *item
            else {
                continue;
            };
            let local = alias.as_ref().unwrap_or(name);
            let Some(signature) = env.imported_signatures.get(local) else {
                continue;
            };
            if !super::native_generics::is_template(signature) {
                continue;
            }
            let Ok(path) = crate::module_loader::resolve_import_path(
                std::path::Path::new(&env.current_source_path),
                source,
            ) else {
                continue;
            };
            let provider = path.display().to_string();
            if crate::type_system::async_types::is_async_callable(signature)
                || cg
                    .cold_requests
                    .helpers
                    .get(&provider)
                    .is_some_and(|names| names.contains(name))
            {
                cg.cold_origins
                    .insert(local.clone(), (provider, name.clone()));
            }
        }
    }
}

impl Requests {
    /// Freeze helper demand before the provider sets are consumed.
    pub(crate) fn new(helpers: BTreeMap<String, BTreeSet<String>>) -> Self {
        Self {
            helpers: Rc::new(helpers),
            ..Self::default()
        }
    }

    /// Declare the concrete helper or cold constructor, never a private resumer.
    pub(super) fn import(
        &self,
        cg: &CodegenContext<'_>,
        origin: &(String, String),
        mut request: Specialization,
        modes: &[crate::ast::BorrowKind],
    ) -> Result<String, CodegenError> {
        request.base.clone_from(&origin.1);
        let mut pending = self.pending.borrow_mut();
        let index = pending
            .iter()
            .position(|&(ref path, ref prior)| {
                path == &origin.0
                    && prior.base == request.base
                    && prior.arguments == request.arguments
            })
            .unwrap_or(pending.len());
        let name = symbol(index);
        if cg.module.get_function(&name).is_none() {
            let CoreType::Function {
                ref parameters,
                ref return_types,
                ref error_types,
                ..
            } = request.signature
            else {
                return Err(CodegenError::new("missing imported factory signature"));
            };
            let inputs = super::functions::source_parameter_types(cg, parameters, modes);
            let ty =
                super::functions_call::build_function_type(cg, &inputs, return_types, error_types)?;
            cg.module.add_function(&name, ty, Some(Linkage::External));
        }
        if index == pending.len() {
            pending.push((origin.0.clone(), request));
        }
        Ok(name)
    }

    /// Release the request borrow before emission: a provider may itself
    /// instantiate a generic dependency farther down the import DAG.
    pub(crate) fn emit<'ctx>(
        &self,
        cg: &CodegenContext<'ctx>,
        env: &CodegenEnv<'ctx>,
    ) -> Result<(), CodegenError> {
        let requests = self
            .pending
            .borrow()
            .iter()
            .enumerate()
            .filter(|&(_, &(ref path, _))| path == &env.current_source_path)
            .map(|(index, &(_, ref request))| (symbol(index), request.clone()))
            .collect::<Vec<_>>();
        for (name, request) in requests {
            let body = cg
                .cold_templates
                .get(&request.base)
                .ok_or_else(|| CodegenError::new("missing generic async definition"))?;
            let mut nested = super::native_callable::module_environment(env);
            nested.native_type_arguments = request.arguments.iter().cloned().collect();
            let factory = super::native_declarations::emit_application_lambda(
                cg,
                &mut nested,
                &name,
                &env.native_generic_parameters[&request.base],
                &request.signature,
                body,
                true,
            )?;
            factory.set_linkage(Linkage::External);
        }
        Ok(())
    }
}
