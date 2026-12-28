//! Resolve executable dependency edges, distinguishing lazy reads from calls.
use super::{CoreType, ImportOrigin, ImportedEffect, ModuleResolver, SymbolType};

impl ImportOrigin {
    /// Only these providers expose synchronous runtime operations tracked
    /// by the scheduler's blocking-call table. Local aliases keep the export.
    pub(super) fn scheduler_export(&self) -> Option<&str> {
        if self.module == "standard.async"
            && matches!(self.export.as_str(), "yield_now" | "share_bytes")
        {
            return Some(&self.export);
        }
        matches!(
            self.module.as_str(),
            "standard"
                | "standard.terminal"
                | "standard.system"
                | "standard.testing"
                | "process"
                | "math"
        )
        .then_some(self.export.as_str())
    }

    /// `public let` can name either a passive function declaration or a
    /// computed callable whose factory runs when the value is first read.
    pub(super) fn is_accessor(&self, resolver: &ModuleResolver) -> bool {
        let Some(interface) = resolver.modules.get(&self.module) else {
            return false;
        };
        let Some(symbol) = interface.exports.get(&self.export) else {
            return false;
        };
        symbol.symbol_type != SymbolType::Type
            && (!matches!(symbol.core_type, CoreType::Function { .. })
                || interface.callable_values.contains(&self.export))
    }

    /// Resolve an imported call to the defining module's sealed revision.
    pub(super) fn effect(
        &self,
        resolver: &ModuleResolver,
    ) -> Option<Result<ImportedEffect, String>> {
        if resolver.builtins.contains(&self.module) {
            return None;
        }
        let summary = resolver.modules.get(&self.module).and_then(|interface| {
            let snapshot = interface.checked_exports.as_ref()?;
            if !snapshot.provisional {
                interface.checked_effects()?;
            }
            let symbol = snapshot.symbols.get(&self.export)?;
            Some(ImportedEffect {
                provider: snapshot.provider.clone(),
                export: self.export.clone(),
                slot: symbol.source_location.start.offset,
                revision: snapshot.revision.clone(),
            })
        });
        Some(summary.ok_or_else(|| format!("{}::{}", self.module, self.export)))
    }
}
