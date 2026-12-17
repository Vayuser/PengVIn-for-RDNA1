pub mod after;
mod console_insn;
mod console_insn_decode;
pub mod counter_polls;
pub mod fence_polls;
pub mod detour;
pub mod first_person;
pub mod replace;
pub mod frame_rate;
pub mod haptics;
mod near;
mod title_tls;
pub mod title_read;
pub use rico::keyboard_events;
pub use rico::turn;
pub use rico::enabled as rico_enabled;

pub fn rico_image(base: usize, info: &pengvin_pe::ImageInfo) -> rico::image::Image {
    const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
    let sections = info
        .sections
        .iter()
        .map(|s| rico::image::Section {
            rva: s.rva..s.rva.saturating_add(s.virtual_size),
            code: s.characteristics & SCN_MEM_EXECUTE != 0,
        })
        .collect();
    rico::image::Image::new(base, info.size_of_image, sections)
}
pub mod model_lists;
pub mod pad_effects;
mod pad_speaker;
mod sony_pad;
mod vehicle_notch;
pub mod prepare;
#[allow(dead_code)]
pub mod recording_threads;
pub mod relocate;
pub mod render_phases;
pub mod replay;
pub mod resolution;
pub mod ultrawide;
pub mod resolve;
pub mod script_heap;
pub mod route;
pub mod script_hook;
pub mod settings;
pub mod gate_store;
pub mod crash;
pub mod flight_check;
mod geometry_probe;
mod mod_menu;
mod mod_menu_wallet;
pub use route::tour::{TourPad, tour_pad, tour_stick};
pub mod pool_sizes;
pub mod table_copies;
pub mod title_frees;
pub mod vehicle_pool;
pub mod watchdog;
pub mod weather;
mod x86_decode;

mod native_loader;
mod teb_peb;
mod seh;
pub use seh::dispatch::title_callers;
mod iat_resolver;

pub use prepare::{PrepareError, PreparedImage, prepare};
pub use relocate::{MoveError, Moved, Site, function_ends, search};
pub use resolve::{ImportResolver, Provenance, Resolution};
pub use native_loader::{
    LateDll, MappedDlls, NativeLoadedImage, NativeTitle, NativeTitleDlls, load_late, map_native_title, module_at,
    proc_address, system_module, system_module_name,
};
pub use teb_peb::{
    DLL_PROCESS_ATTACH, DLL_THREAD_ATTACH, TebPeb, module_attached, notify_thread, quiet_thread_calls,
    run_module_tls_callbacks, set_up_process, tls_summary,
};
pub use seh::fault::install_signal_handlers;

pub use seh::dispatch::set_unhandled_exception_filter;
pub use seh::report::report_unhandled;
pub use crash::{locate, log_crash, log_crashes_to, memory_at, note_title_output, report_crashes, save_on_crash};
pub use seh::table::{FunctionCallback, add_function_table, delete_function_table, install_function_table_callback};
pub use seh::RuntimeFunction;
pub use seh::offline::Frames as TitleFrames;
pub use seh::vectored::{HostHandler, add_host_exception_handler};
pub use iat_resolver::{NativeBindReport, resolve_imports};
pub use title_tls::remember as remember_title_tls;
pub use title_tls::index as title_tls_index;
pub use title_tls::title_block as title_tls_block;
