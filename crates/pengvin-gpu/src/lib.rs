#![recursion_limit = "256"]

pub mod console;
pub mod d3d12x;
pub mod footprint;
pub mod device;
pub mod external;
pub mod frame;
pub mod host_rt;
pub(crate) mod host_thread;
pub mod hud;
pub mod light;
pub(crate) mod menu_overlay;
pub mod object;
pub mod pacing;
pub mod topology;
pub mod upscaler;
pub mod vk;
pub mod replay;
pub use d3d12x::textures::{
    HeldState as TextureHeldState, held as texture_held, held_bytes as texture_held_bytes,
    held_state as texture_held_state, in_sync as texture_in_sync,
    landed_unchanged as texture_landed_unchanged, stamp as texture_stamp, page_landed as texture_page_landed,
    pages_mapped as texture_pages_mapped,
    pages_mapped_later as texture_pages_mapped_later, read as texture_read,
    rewritten as texture_rewritten, write as texture_write,
    notify_unmapped as texture_unmapped,
};
pub use um::rewritten_all_views;
pub use d3d12x::streamed;
pub(crate) mod query;
pub mod resource;
pub mod settings;
mod shot;
pub mod splash;
pub(crate) mod splash_font;
pub(crate) mod splash_layout;
pub mod root;
pub mod mapping_record;
pub(crate) mod signature;
pub(crate) mod title_memory;
mod cpu_only;
pub mod gpu_only;
pub mod um;
pub mod pager_vram;

mod clock;

pub fn program_names(game: &std::path::Path) -> Result<Vec<(u64, String)>, String> {
    d3d12x::shipped::program_names(game)
}

pub fn probe_boundaries(namer: &dyn Fn(usize) -> Option<String>) {
    macro_rules! tables {
        ($($label:literal => $table:path),* $(,)?) => {
            $(
                // SAFETY: a table of ours, patched before the title holds any object.
                unsafe {
                    pengvin_probe::wrap_table(pengvin_probe::Boundary::D3d12x, $label, $table.0.as_ptr(), $table.0.len(), namer)
                };
            )*
        };
    }
    if !pengvin_probe::attached() {
        return;
    }
    tables!(
        "d3d12x.device" => device::FUNCTIONS,
        "d3d12x.list" => d3d12x::list::FUNCTIONS,
        "d3d12x.list" => d3d12x::list::NEWER_FUNCTIONS,
        "d3d12x.allocator" => d3d12x::list::ALLOCATOR_FUNCTIONS,
        "d3d12x.queue" => d3d12x::queue::FUNCTIONS,
        "d3d12x.queue" => d3d12x::queue::NEWER_FUNCTIONS,
        "d3d12x.fence" => d3d12x::fence::FENCE_FUNCTIONS,
        "d3d12x.heap" => d3d12x::heap::HEAP_FUNCTIONS,
        "d3d12x.pipeline" => d3d12x::pipeline::PIPELINE_FUNCTIONS,
        "d3d12x.state_object" => d3d12x::pipeline::STATE_OBJECT_FUNCTIONS,
        "d3d12x.dxgi_device" => d3d12x::dxgi::DEVICE_FUNCTIONS,
        "d3d12x.dxgi_adapter" => d3d12x::dxgi::ADAPTER_FUNCTIONS,
        "d3d12x.dxgi_factory" => d3d12x::dxgi::FACTORY_FUNCTIONS,
        "d3d12x.dxgi_output" => d3d12x::dxgi::OUTPUT_FUNCTIONS,
        "d3d12x.query_heap" => query::FUNCTIONS,
        "d3d12x.memory_heap" => resource::HEAP_FUNCTIONS,
        "d3d12x.resource" => resource::RESOURCE_FUNCTIONS,
        "d3d12x.blob" => root::BLOB_FUNCTIONS,
        "d3d12x.deserializer" => root::DESERIALIZER_FUNCTIONS,
        "d3d12x.versioned_deserializer" => root::VERSIONED_DESERIALIZER_FUNCTIONS,
        "d3d12x.root_signature" => root::FUNCTIONS,
        "d3d12x.command_signature" => signature::FUNCTIONS,
    );
}

pub fn on_failure(report: fn(&str) -> !) {
    d3d12x::on_failure(report);
}

pub fn title_memory_off_limits() -> Option<String> {
    d3d12x::lost().map(|why| format!("our device was lost or the run was stopped ({:#010x})", why as u32))
}

pub fn set_table_drain(drain: fn(), issued: fn() -> u64) {
    d3d12x::slot_map::set_table_drain(drain, issued);
}

/// A table scan over a pool: its start and end, what marks a write and what ends the scan.
pub type PoolTableScan = fn(u64, u64, fn(u64), fn());

pub fn set_pool_table_scan(scan: PoolTableScan) {
    d3d12x::bindless_split::set_pool_table_scan(scan);
}

pub use d3d12x::AT_DEVICE_LOSS;

pub fn set_xmem_teller(tell: fn(&str)) {
    d3d12x::accounts::set_xmem_teller(tell);
}

pub fn start_memory_accounts() -> std::io::Result<impl Drop> {
    d3d12x::accounts::start()
}

pub fn start_marks() -> impl Drop {
    d3d12x::marks::start()
}

pub use d3d12x::accounts::{device_memory_percent, device_pci_pdev, device_vendor_id};

pub fn start_slot_map() {
    d3d12x::slot_map::start();
}

pub fn slot_sources_seen(frees: bool, tables: bool) {
    d3d12x::slot_map::set_sources_seen(frees, tables);
}

pub extern "win64" fn title_freed(slot: u64) {
    d3d12x::slot_map::title_freed(slot);
}

pub extern "win64" fn title_fence_polled(address: u64, target: u64) -> bool {
    d3d12x::fence::wait_polled(address, target)
}

/// It takes no lock of the queue order and spawns nothing.
pub extern "win64" fn title_stored(at: u64, value: u64, init: bool) {
    d3d12x::queue::title_stored(at, value, init);
}

pub fn begin_table_drain() -> u64 {
    d3d12x::slot_map::begin_table_drain()
}

pub fn table_copies_compact(
    copies: &[(u64, [u32; 8])],
    lost: u64,
    next: u64,
    behind: bool,
    prev_behind: bool,
    prev_epoch: u64,
    stragglers: &[u64],
) {
    d3d12x::slot_map::table_copied_compact(copies, lost, next, behind, prev_behind, prev_epoch, stragglers);
}

pub fn frames_begun() -> u64 {
    frame::current()
}

pub fn close_compile_window() {
    d3d12x::compiler::close_window();
}

pub fn presents() -> u64 {
    d3d12x::backend::presents_completed()
}

/// Only a served hook whose effect exists generates frames: `Wanted` is a request the swapchain may
/// refuse (`give_up`), and a served hook whose `make_effect` was refused generates nothing either.
fn frame_generation_serves(state: vk::framegen::FrameGen, effect: bool) -> bool {
    effect && matches!(state, vk::framegen::FrameGen::Served)
}

/// Whether the title's frame generation is served now, after the swapchain had its chance to give
/// it up. The boot estimate in the display report can be stale; this is the runtime truth.
pub fn frame_generation_running() -> bool {
    vk::dlssg::serving() || frame_generation_serves(vk::framegen::state().0, vk::framegen::effect_ready())
}

pub fn switch_frame_generation(on: bool) {
    vk::framegen::switch(on);
}

pub fn frame_generation_can_run() -> bool {
    vk::framegen::can_stand()
}

/// Whether the card offers AMD Anti-Lag 2 (`VK_AMD_anti_lag`): it is enabled then, and the menu switches to it live.
pub fn anti_lag_offered() -> bool {
    vk::anti_lag::offered()
}

pub fn title_read_guarded(at: u64, out: &mut [u8]) -> Option<bool> {
    (!d3d12x::guarded()).then(|| d3d12x::crumbs::peek(at, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_served_hook_with_a_made_effect_counts_as_running() {
        use vk::framegen::FrameGen;

        let cases = [
            ("off", FrameGen::Off, true, false),
            ("asked but the swapchain gave up", FrameGen::Wanted, true, false),
            ("serving", FrameGen::Served, true, true),
            ("served but the DLL refused the effect", FrameGen::Served, false, false),
        ];
        for (case, state, effect, want) in cases {
            assert_eq!(
                frame_generation_serves(state, effect),
                want,
                "case {case}"
            );
        }
    }
}
