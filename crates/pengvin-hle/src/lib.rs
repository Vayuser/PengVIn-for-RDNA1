mod host;
mod fly;
pub use pengvin_gpu::frames_begun;

pub mod modules;
mod registry;
pub mod runtime;
pub mod settings;
mod title_thread;

pub use host::HostPolicy;
pub use registry::{HleExport, HleModule, registry};
pub use pengvin_gpu::console;

pub use pengvin_gpu::um::require as require_unified_memory;

use pengvin_loader::{ImportResolver, Provenance, Resolution};
use pengvin_pe::ImportSymbol;

#[derive(Debug, Default)]
pub struct HleResolver {
    pub host: HostPolicy,
}

impl HleResolver {
    pub fn new(host: HostPolicy) -> Self {
        HleResolver { host }
    }

    pub fn classify(&self, dll: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        match self.resolve(dll, symbol) {
            Resolution::Found { provenance, .. } => Some(provenance),
            Resolution::Missing => None,
        }
    }

    pub fn classify_by_policy(&self, dll: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        if registry::lookup(dll, &symbol.to_string()).is_some() {
            return Some(Provenance::Hle);
        }
        self.host.allows(dll).then_some(Provenance::Host)
    }
}

impl ImportResolver for HleResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        if let Some(address) = registry::lookup(dll, &symbol.to_string()) {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        Resolution::Missing
    }
}
