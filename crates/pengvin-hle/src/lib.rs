mod host;
mod fly;
pub use pengvin_gpu::frames_begun;

pub mod modules;
mod registry;
pub mod runtime;
pub mod settings;
pub mod slot2;
mod title_thread;

pub use host::HostPolicy;
pub use modules::dstorage::destinations::register_pager_allocations;
pub use modules::dstorage::pager_allocations::{
    PagerAllocation, PagerAllocationHold, PagerAllocations,
};
pub use modules::gameinput::{benchmark_landing_attached, benchmark_landing_detached, dismiss_benchmark_pause};
pub use modules::gameinput::{
    SettingsAcceptInput, SettingsAcceptPress, SettingsAcceptTarget, capture_settings_accept,
    pop_settings_accept_press,
};
pub use registry::{HleExport, HleModule, registry};
pub use pengvin_gpu::console;

pub use pengvin_gpu::um::require as require_unified_memory;

/// Whether an accepted title-memory address request may still write any of `[at, at + len)`.
/// This advisory query excludes managed pager allocations. For legacy address ranges,
/// use [`dstorage_recycle_destination`] around actual decommit.
/// Read-buffer holds and page-list destinations are not represented by this address interval set.
pub fn dstorage_destination_in_flight(at: usize, len: usize) -> bool {
    modules::dstorage::destinations::destination_in_flight(at, len)
}

/// How many DirectStorage address destinations inside the registered pager arena were held, and
/// how many were refused (in no live hand-out whole: the request fails), since the start.
pub fn dstorage_pager_leases() -> [u64; 2] {
    modules::dstorage::destinations::pager_leases()
}

/// How many landings and how many hand-out returns in the NV05 pager arena (window A) were told at
/// its twin (window B) too, since the start: zeros when the pager is not replaced or has no twin.
pub fn dstorage_pager_twin_notices() -> [u64; 2] {
    modules::dstorage::destinations::pager_twin_notices()
}

/// How many DirectStorage destinations given in the NV05 pager's window B were written at their
/// window-A twin.
pub fn dstorage_pager_cpu_views() -> u64 {
    modules::dstorage::destinations::pager_cpu_views()
}

/// Runs `recycle` only when no title-memory address request writes the range, excluding new
/// address writers until `recycle` returns. Returns `None` when arithmetic overflows or an active
/// writer overlaps; otherwise returns `Some(result)`. Managed pager allocations use
/// [`PagerAllocations::retire`]. This does not cover read buffers or page lists.
pub fn dstorage_recycle_destination<R>(
    at: usize,
    len: usize,
    recycle: impl FnOnce() -> R,
) -> Option<R> {
    modules::dstorage::destinations::recycle_destination(at, len, recycle)
}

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
