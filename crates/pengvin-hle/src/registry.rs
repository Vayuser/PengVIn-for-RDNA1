use std::sync::LazyLock;

use crate::modules;

#[derive(Debug, Clone, Copy)]
pub struct HleExport {
    pub name: &'static str,
    pub address: usize,
}

#[derive(Debug)]
pub struct HleModule {
    pub name: &'static str,
    pub dlls: &'static [&'static str],
    pub exports: Vec<HleExport>,
}

impl HleModule {
    pub fn serves(&self, dll: &str) -> bool {
        let dll = dll.to_ascii_lowercase();
        self.dlls
            .iter()
            .any(|pattern| match pattern.strip_suffix('*') {
                Some(prefix) => dll.starts_with(prefix),
                None => dll == *pattern,
            })
    }
}

#[macro_export]
macro_rules! hle_export {
    ($f:ident) => {
        $crate::HleExport {
            name: stringify!($f),
            address: $f as *const () as usize,
        }
    };
}

static REGISTRY: LazyLock<Vec<HleModule>> = LazyLock::new(modules::all);

pub fn registry() -> &'static [HleModule] {
    &REGISTRY
}

pub(crate) fn lookup(dll: &str, name: &str) -> Option<usize> {
    registry()
        .iter()
        .filter(|m| m.serves(dll))
        .flat_map(|m| m.exports.iter())
        .find(|e| e.name == name)
        .map(|e| e.address)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_names_are_unique_per_dll_pattern() {
        for module in registry() {
            let mut names: Vec<_> = module.exports.iter().map(|e| e.name).collect();
            names.sort_unstable();
            let before = names.len();
            names.dedup();
            assert_eq!(
                before,
                names.len(),
                "duplicate export in module {}",
                module.name
            );
        }
    }

    #[test]
    fn title_facing_exports_use_win64_abi() {
        // `extern "win64"` pointers verify the Microsoft x64 ABI on Linux, where `extern "system"` is SysV; the lookup must hand out exactly them.
        use crate::modules::xgameruntime::{self, Guid};
        use crate::modules::xmem;
        use std::ffi::c_void;
        let init_ex2: extern "win64" fn(u64, u64, u64, *const c_void) -> i32 =
            xgameruntime::InitializeApiImplEx2;
        let query: extern "win64" fn(*const Guid, *const Guid, *mut *mut c_void) -> i32 =
            xgameruntime::QueryApiImpl;
        let alloc: extern "win64" fn(usize, u64) -> *mut c_void = xmem::XMemAllocDefault;
        let free: extern "win64" fn(*mut c_void, u64) = xmem::XMemFreeDefault;
        for (dll, name, address) in [
            ("xgameruntime.dll", "InitializeApiImplEx2", init_ex2 as usize),
            ("xgameruntime.dll", "QueryApiImpl", query as usize),
            ("xmem.dll", "XMemAllocDefault", alloc as usize),
            ("xmem.dll", "XMemFreeDefault", free as usize),
        ] {
            assert_eq!(lookup(dll, name), Some(address), "{dll}!{name}");
        }

        assert_eq!(init_ex2(1, 2, 3, std::ptr::null()), 0);
        const NOT_SUPPORTED: i32 = 0x8007_0032u32 as i32;
        assert_eq!(
            query(std::ptr::null(), std::ptr::null(), std::ptr::null_mut()),
            NOT_SUPPORTED
        );
        let ptr = alloc(256, 0);
        assert!(!ptr.is_null());
        free(ptr, 0);
    }
}
