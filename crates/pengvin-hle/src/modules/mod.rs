pub mod apu;
pub mod audio;
pub mod bink;
pub mod bvh_builder;
pub mod d3d12x;
pub(crate) mod display;
pub(crate) mod dsp;
pub mod dstorage;
pub mod fidelityfx;
#[path = "files_linux.rs"]
pub mod files;
pub(crate) mod gameinput;
pub use gameinput::{rumble_strength, set_rumble_strength};
pub(crate) mod gdi32;
pub(crate) mod kernel;
pub(crate) mod rpcrt4;
pub(crate) mod speech;
pub(crate) mod storage;
pub mod title_set;
pub(crate) mod ucrt_shims;
pub(crate) mod xasync;
pub(crate) mod xg;
pub(crate) mod xgame;
pub(crate) mod xgameruntime;
pub(crate) mod xgamesave;
pub use xgamesave::benchmark::{benchmark_autosave, install_experiment_profile};
pub use xgamesave::import::{ImportedSaves, import_saves};
pub(crate) mod xgameui;
pub(crate) mod xmem;
pub(crate) mod xnetworking;
pub(crate) mod xpackage;
pub(crate) mod xstore;
pub(crate) mod xsystem;
pub(crate) mod xuser;

use crate::HleModule;

pub fn title_memory(at: usize, from: usize, len: usize) -> Vec<String> {
    xmem::history::explain(at, (from, len))
}

/// Building it settles how the title's ray tracing is answered: a process that did not ask the host first
/// (`bvh_builder::enable_if_supported`) is on the console's builder from here on.
pub(crate) fn all() -> Vec<HleModule> {
    all_for(pengvin_gpu::host_rt::settled_for_the_registry())
}

fn all_for(host_structures: bool) -> Vec<HleModule> {
    let mut all = vec![
        kernel::module(),
        xgameruntime::module(),
        gameinput::module(),
        d3d12x::module(),
        audio::module(),
        dsp::module(),
        xg::module(),
    ];
    all.push(apu::module());
    all.push(dstorage::module());
    all.push(files::module());
    all.push(ucrt_shims::module());
    all.push(rpcrt4::module());
    all.push(xmem::module());
    all.push(xsystem::module());
    if fidelityfx::serving() {
        all.push(if fidelityfx::xess::requested() && !fidelityfx::switching() { fidelityfx::xess::module() } else { fidelityfx::module() });
        all.push(gdi32::module());
    }
    // Answers XboxBvhBuilder.dll whole, so the title's own is never loaded.
    if host_structures {
        all.push(bvh_builder::module());
    }
    all
}
