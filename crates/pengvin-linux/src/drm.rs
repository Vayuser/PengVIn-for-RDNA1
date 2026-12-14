use std::fs::File;
use std::mem::size_of;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

/// `_IOW('d', 0x45, struct drm_amdgpu_info)` from `<drm/amdgpu_drm.h>`.
const DRM_IOCTL_AMDGPU_INFO: libc::c_ulong = 0x4020_6445;
const AMDGPU_INFO_DEV_INFO: u32 = 0x16;
const DRM_AMDGPU_INFO_DEVICE_SIZE: usize = 448;

#[repr(C)]
struct DrmAmdgpuInfo {
    return_pointer: u64,
    return_size: u32,
    query: u32,
    _query_args: [u64; 2],
}

const _: () = assert!(size_of::<DrmAmdgpuInfo>() == 32);

/// Hardware identity fields from the prefix of Linux `struct drm_amdgpu_info_device`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AmdgpuDeviceInfo {
    pub device_id: u32,
    pub chip_rev: u32,
    pub external_rev: u32,
    pub pci_rev: u32,
    pub family: u32,
}

const _: () = assert!(size_of::<AmdgpuDeviceInfo>() == 20);

/// Queries `AMDGPU_INFO_DEV_INFO` from the DRM render node matching `pci_slot` (`DDDD:BB:DD.F`).
pub fn amdgpu_device_info_at_pci(pci_slot: &str) -> Option<AmdgpuDeviceInfo> {
    let node = render_node_for_pci(Path::new("/sys/class/drm"), pci_slot)?;
    let dev_path = Path::new("/dev/dri").join(node);
    let file = File::open(dev_path).ok()?;
    query_amdgpu_dev_info(&file)
}

fn render_node_for_pci(sysfs_drm: &Path, pci_slot: &str) -> Option<String> {
    let entries = std::fs::read_dir(sysfs_drm).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with("renderD") {
            continue;
        }
        let uevent_path: PathBuf = entry.path().join("device/uevent");
        let Ok(uevent) = std::fs::read_to_string(uevent_path) else {
            continue;
        };
        let mut is_amdgpu = false;
        let mut slot_matches = false;
        for line in uevent.lines() {
            if line == "DRIVER=amdgpu" {
                is_amdgpu = true;
            } else if let Some(slot) = line.strip_prefix("PCI_SLOT_NAME=")
                && slot.eq_ignore_ascii_case(pci_slot)
            {
                slot_matches = true;
            }
        }
        if is_amdgpu && slot_matches {
            return Some(name.to_owned());
        }
    }
    None
}

fn query_amdgpu_dev_info(file: &File) -> Option<AmdgpuDeviceInfo> {
    let mut raw = [0u8; DRM_AMDGPU_INFO_DEVICE_SIZE];
    let info = DrmAmdgpuInfo {
        return_pointer: raw.as_mut_ptr() as u64,
        return_size: raw.len() as u32,
        query: AMDGPU_INFO_DEV_INFO,
        _query_args: [0; 2],
    };
    // SAFETY: `file` is an open DRM render node, `info` is a valid `drm_amdgpu_info`,
    // and the kernel writes at most `raw.len()` bytes into `raw`.
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), DRM_IOCTL_AMDGPU_INFO as _, &raw const info) };
    if rc < 0 {
        return None;
    }
    // SAFETY: `raw` is 448 bytes (>= `size_of::<AmdgpuDeviceInfo>()`) and `AmdgpuDeviceInfo` is plain `u32` fields.
    Some(unsafe { raw.as_ptr().cast::<AmdgpuDeviceInfo>().read_unaligned() })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn matches_amdgpu_render_node_by_pci_slot() {
        let dir = TempDir(std::env::temp_dir().join(format!(
            "pengvin-linux-drm-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        )));
        let _ = std::fs::remove_dir_all(&dir.0);
        let card0 = dir.0.join("card0/device");
        let render128 = dir.0.join("renderD128/device");
        let render129 = dir.0.join("renderD129/device");
        std::fs::create_dir_all(&card0).unwrap();
        std::fs::create_dir_all(&render128).unwrap();
        std::fs::create_dir_all(&render129).unwrap();

        std::fs::write(card0.join("uevent"), "DRIVER=amdgpu\nPCI_SLOT_NAME=0000:03:00.0\n").unwrap();
        std::fs::write(render128.join("uevent"), "DRIVER=i915\nPCI_SLOT_NAME=0000:00:02.0\n").unwrap();
        std::fs::write(render129.join("uevent"), "DRIVER=amdgpu\nPCI_SLOT_NAME=0000:03:00.0\n").unwrap();

        assert_eq!(render_node_for_pci(&dir.0, "0000:03:00.0").as_deref(), Some("renderD129"));
        assert_eq!(render_node_for_pci(&dir.0, "0000:00:02.0"), None);
        assert_eq!(render_node_for_pci(&dir.0, "0000:99:00.0"), None);
    }
}
