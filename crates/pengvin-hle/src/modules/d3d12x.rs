use std::ffi::c_void;
use std::sync::Arc;

use pengvin_gpu::device::{self, EventResolver};
use pengvin_gpu::object::{HRESULT, Iid, Object};

use crate::{HleExport, HleModule};

extern "system" fn alloc_for_gpu(size: usize, attributes: u64) -> *mut c_void {
    super::xmem::XMemAlloc(size, attributes)
}

extern "system" fn free_for_gpu(address: *mut c_void, attributes: u64) {
    super::xmem::XMemFree(address, attributes)
}

struct Win32EventResolver;

impl EventResolver for Win32EventResolver {
    fn resolve_event(&self, handle: *mut c_void) -> Option<Arc<pengvin_linux::wait::Event>> {
        pengvin_win32::sync::resolve_event(handle)
    }
}

/// # Safety
///
/// The pointers are as [`device::create_with_event_resolver`] asks.
unsafe extern "win64" fn create_device(
    adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut *const Object,
) -> HRESULT {
    pengvin_gpu::resource::use_allocator(alloc_for_gpu, free_for_gpu);
    pengvin_gpu::resource::use_page_planner(super::xmem::plan_aliases);
    pengvin_gpu::object::use_title_callers(pengvin_loader::title_callers);
    pengvin_gpu::on_failure(host_gpu_failed);
    let resolver = Arc::new(Win32EventResolver);
    // SAFETY: the title's pointers, passed on unchanged.
    unsafe { device::create_with_event_resolver(resolver, adapter, parameters, iid, out) }
}

fn host_gpu_failed(what: &str) -> ! {
    pengvin_loader::log_crash(&format!("PengVIn: host GPU failure: {what}"));
    pengvin_linux::sys::exit_now(1);
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "d3d12x",
        dlls: &["d3d12_xs.dll"],
        exports: vec![
            HleExport {
                name: "D3D12ConfigureVirtualMemoryX",
                address: device::configure_virtual_memory as *const () as usize,
            },
            HleExport {
                name: "D3D12XboxCreateDevice",
                address: create_device as *const () as usize,
            },
            HleExport {
                name: "D3D12SerializeRootSignature",
                address: pengvin_gpu::root::serialize as *const () as usize,
            },
            HleExport {
                name: "D3D12SerializeVersionedRootSignature",
                address: pengvin_gpu::root::serialize_versioned as *const () as usize,
            },
            HleExport {
                name: "D3D12CreateRootSignatureDeserializer",
                address: pengvin_gpu::root::create_deserializer as *const () as usize,
            },
            // A data import: the title reads the id at this address.
            HleExport {
                name: "IID_ID3D12Device",
                address: (&raw const device::IID) as usize,
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HleResolver, HostPolicy};
    use pengvin_loader::ImportResolver;
    use pengvin_loader::Resolution;
    use pengvin_pe::ImportSymbol;

    #[test]
    fn the_interface_id_import_is_bound_to_data() {
        let symbol = ImportSymbol::Name {
            hint: 0,
            name: "IID_ID3D12Device".into(),
        };
        let r = HleResolver::new(HostPolicy::none());
        let Resolution::Found { address, .. } = r.resolve("d3d12_xs.dll", &symbol) else {
            panic!("not bound");
        };
        // SAFETY: the address is our static id.
        assert_eq!(unsafe { *(address as *const [u8; 16]) }, device::IID);
    }

}
