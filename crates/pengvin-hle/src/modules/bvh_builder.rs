use std::ffi::c_void;

use pengvin_gpu::host_rt::{
    self, OwnedBuild, XboxBatchedBuildDesc2, XboxBuildDesc, XboxBuildInputs, XboxPostbuildDesc,
    XboxPrebuildInfo,
};

use crate::{HleExport, HleModule};

const CTOR: &str = "??0XboxBvhBuilder@@QEAA@PEAUID3D12Device11@@_N@Z";
const DTOR: &str = "??1XboxBvhBuilder@@QEAA@XZ";
const SET_64BIT_MORTON: &str = "?Set64BitMortonCodes@XboxBvhBuilder@@QEAAX_N@Z";
const PREBUILD: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@QEAAXPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS@@PEBUD3D12XBOX_XDXR_STREAM_DESC@@PEAUD3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO@@@Z";
const SINGLE: &str = "?BuildRaytracingAccelerationStructure@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList4@@PEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@IPEBUD3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC@@@Z";
const BATCHED: &str = "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList6@@IPEBUD3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2@@@Z";
const COPY: &str = "?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList4@@_K1W4D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE@@@Z";
const REHYDRATE: &str = "?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAJPEAUID3D12GraphicsCommandList8@@IPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@PEB_K@Z";
const REHYDRATE_BATCHED: &str = "?RehydrateRaytracingAccelerationStructureBatchedX@XboxBvhBuilder@@QEAAJPEAUID3D12GraphicsCommandList8@@IPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@@Z";
const REHYDRATE_CPU: &str = "?RehydrateRaytracingAccelerationStructureX@XboxBvhBuilder@@QEAAJPEAUID3D12Device11@@PEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@@Z";
const VALIDATE_REHYDRATE: &str = "?ValidateRehydrateAccelerationStructureBuildDesc@XboxBvhBuilder@@QEAAJPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@@Z";
const CPU_VALIDATE: &str = "?CpuValidateResultX@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList4@@PEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@@Z";

const BATCHED_DESC2: usize = 0x50;
const MOST: u32 = 1 << 12;
const S_OK: i32 = 0;
const E_FAIL: i32 = 0x8000_4005u32 as i32;
const E_INVALIDARG: i32 = 0x8007_0057u32 as i32;


/// Call before the import registry is first built: where it answers true, [`module`] is registered and the title's DLL is never loaded.
pub fn enable_if_supported() -> bool {
    host_rt::probe()
}

pub fn serving() -> bool {
    host_rt::active()
}


fn read_host_batched2(descs: *const u8, count: u32) -> Vec<OwnedBuild> {
    if descs.is_null() || count > MOST {
        return Vec::new();
    }
    (0..count as usize)
        .filter_map(|k| {
            host_rt::read_batched_desc2(
                descs
                    .wrapping_add(k * BATCHED_DESC2)
                    .cast::<XboxBatchedBuildDesc2>(),
            )
        })
        .collect()
}

fn read_host_rehydrate(descs: *const u8, count: u32) -> Vec<OwnedBuild> {
    if descs.is_null() || count > MOST {
        return Vec::new();
    }
    (0..count as usize)
        .filter_map(|k| {
            host_rt::read_build_desc(
                descs
                    .wrapping_add(k * size_of::<XboxBuildDesc>())
                    .cast::<XboxBuildDesc>(),
                0,
                std::ptr::null(),
                true,
            )
        })
        .collect()
}

/// `XboxBvhBuilder::XboxBvhBuilder(ID3D12Device11*, bool)`.
/// Object size in `XboxBvhBuilder.dll` is 24 bytes (`[usize; 3]`); MSVC x64 ctors return `this`.

/// Boot-trace gate (RT-init investigation): `PENGVIN_RT_TRACE` set and not
/// "0" enables one info line per traced call. Default off: no behavior change.
fn rt_trace() -> bool {
    match std::env::var("PENGVIN_RT_TRACE") {
        Ok(v) => {
            let v = v.trim();
            !v.is_empty() && v != "0"
        }
        Err(_) => false,
    }
}

extern "win64" fn hle_ctor(
    this: *mut [usize; 3],
    _device: *mut c_void,
    rehydrate_only: bool,
) -> *mut [usize; 3] {
    if !this.is_null() {
        // SAFETY: title allocates the 24-byte XboxBvhBuilder object.
        unsafe { *this = [0, 0, 0] };
    }
    tracing::info!(rehydrate_only, "host_rt: HLE XboxBvhBuilder constructed");
    this
}

/// `XboxBvhBuilder::~XboxBvhBuilder()`.
extern "win64" fn hle_dtor(this: *mut [usize; 3]) {
    if !this.is_null() {
        // SAFETY: title's 24-byte XboxBvhBuilder object.
        unsafe { *this = [0, 0, 0] };
    }
}

/// `XboxBvhBuilder::Set64BitMortonCodes(bool)`.
extern "win64" fn hle_set_64bit_morton(_this: *mut c_void, _enable: bool) {}

/// `XboxBvhBuilder::GetRaytracingAccelerationStructurePrebuildInfo(...)`.
/// Never synthesizes a fake non-zero size on failure: zeroes `*out`.
extern "win64" fn hle_prebuild_info(
    _this: *mut c_void,
    inputs: *const XboxBuildInputs,
    _stream_desc: *const u8,
    out: *mut XboxPrebuildInfo,
) {
    if out.is_null() {
        return;
    }
    let info = host_rt::prebuild_info_runtime(inputs).unwrap_or_default();
    // SAFETY: checked non-null; title provides a `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO`.
    unsafe { out.write_unaligned(info) };
    if rt_trace() {
        tracing::info!(
            result_data_max_size = info.result_data_max_size,
            scratch_data_size = info.scratch_data_size,
            update_scratch_data_size = info.update_scratch_data_size,
            "RT_TRACE XboxBvhBuilder GetPrebuildInfo"
        );
    }
}

/// `XboxBvhBuilder::BuildRaytracingAccelerationStructure(...)`.
extern "win64" fn hle_build_single(
    _this: *mut c_void,
    list: *mut c_void,
    desc: *const XboxBuildDesc,
    num_postbuild: u32,
    postbuild: *const XboxPostbuildDesc,
) {
    if rt_trace() {
        tracing::info!(num_postbuild, "RT_TRACE XboxBvhBuilder Build(single) entry");
    }
    if let Some(build) = host_rt::read_build_desc(desc, num_postbuild, postbuild, false) {
        host_rt::record_builds_runtime(list, &[build]);
    }
}

/// `XboxBvhBuilder::BuildRaytracingAccelerationStructureBatched2X(...)`.
extern "win64" fn hle_build_batched2(
    _this: *mut c_void,
    list: *mut c_void,
    count: u32,
    descs: *const u8,
) {
    if count == 0 {
        return;
    }
    if descs.is_null() || count > MOST {
        return;
    }
    let builds = read_host_batched2(descs, count);
    if !builds.is_empty() {
        host_rt::record_builds_runtime(list, &builds);
    }
}

/// `XboxBvhBuilder::CopyRaytracingAccelerationStructure(...)`.
extern "win64" fn hle_copy(_this: *mut c_void, list: *mut c_void, dest: u64, src: u64, mode: u32) {
    if rt_trace() {
        tracing::info!(dest, src, mode, "RT_TRACE XboxBvhBuilder Copy");
    }
    host_rt::record_copy_runtime(list, dest, src, mode);
}

/// `XboxBvhBuilder::RehydrateRaytracingAccelerationStructureBatched2X(...)`.
extern "win64" fn hle_rehydrate_batched2(
    _this: *mut c_void,
    list: *mut c_void,
    count: u32,
    descs: *const u8,
    _sizes: *const u64,
) -> i32 {
    if count == 0 {
        return S_OK;
    }
    if descs.is_null() || count > MOST {
        return E_INVALIDARG;
    }
    let builds = read_host_rehydrate(descs, count);
    if builds.len() != count as usize {
        return E_FAIL;
    }
    if host_rt::record_builds_runtime(list, &builds) {
        S_OK
    } else {
        E_FAIL
    }
}

/// `XboxBvhBuilder::RehydrateRaytracingAccelerationStructureBatchedX(...)`.
extern "win64" fn hle_rehydrate_batched(
    _this: *mut c_void,
    list: *mut c_void,
    count: u32,
    descs: *const u8,
) -> i32 {
    if count == 0 {
        return S_OK;
    }
    if descs.is_null() || count > MOST {
        return E_INVALIDARG;
    }
    let builds = read_host_rehydrate(descs, count);
    if builds.len() != count as usize {
        return E_FAIL;
    }
    if host_rt::record_builds_runtime(list, &builds) {
        S_OK
    } else {
        E_FAIL
    }
}

/// `XboxBvhBuilder::RehydrateRaytracingAccelerationStructureX(...)`.
extern "win64" fn hle_rehydrate_cpu(
    _this: *mut c_void,
    _device: *mut c_void,
    desc: *const XboxBuildDesc,
) -> i32 {
    let Some(build) = host_rt::read_build_desc(desc, 0, std::ptr::null(), true) else {
        return E_INVALIDARG;
    };
    if host_rt::record_rehydrate_cpu_runtime(&build) {
        S_OK
    } else {
        E_FAIL
    }
}

/// `XboxBvhBuilder::ValidateRehydrateAccelerationStructureBuildDesc(...)`.
extern "win64" fn hle_validate_rehydrate(_this: *mut c_void, _desc: *const XboxBuildDesc) -> i32 {
    S_OK
}

/// `XboxBvhBuilder::CpuValidateResultX(...)`.
extern "win64" fn hle_cpu_validate(
    _this: *mut c_void,
    _list: *mut c_void,
    _desc: *const XboxBuildDesc,
) {
}

pub fn module() -> HleModule {
    HleModule {
        name: "xboxbvhbuilder",
        dlls: &["xboxbvhbuilder.dll"],
        exports: vec![
            HleExport {
                name: CTOR,
                address: hle_ctor as *const () as usize,
            },
            HleExport {
                name: DTOR,
                address: hle_dtor as *const () as usize,
            },
            HleExport {
                name: SET_64BIT_MORTON,
                address: hle_set_64bit_morton as *const () as usize,
            },
            HleExport {
                name: PREBUILD,
                address: hle_prebuild_info as *const () as usize,
            },
            HleExport {
                name: SINGLE,
                address: hle_build_single as *const () as usize,
            },
            HleExport {
                name: BATCHED,
                address: hle_build_batched2 as *const () as usize,
            },
            HleExport {
                name: COPY,
                address: hle_copy as *const () as usize,
            },
            HleExport {
                name: REHYDRATE,
                address: hle_rehydrate_batched2 as *const () as usize,
            },
            HleExport {
                name: REHYDRATE_BATCHED,
                address: hle_rehydrate_batched as *const () as usize,
            },
            HleExport {
                name: REHYDRATE_CPU,
                address: hle_rehydrate_cpu as *const () as usize,
            },
            HleExport {
                name: VALIDATE_REHYDRATE,
                address: hle_validate_rehydrate as *const () as usize,
            },
            HleExport {
                name: CPU_VALIDATE,
                address: hle_cpu_validate as *const () as usize,
            },
        ],
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_never_answer_as_success() {
        let mut out = XboxPrebuildInfo {
            result_data_max_size: 999,
            scratch_data_size: 999,
            update_scratch_data_size: 999,
        };
        hle_prebuild_info(
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            &raw mut out,
        );
        assert_eq!(out, XboxPrebuildInfo::default());

        assert_eq!(
            hle_rehydrate_batched2(
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                MOST + 1,
                std::ptr::null(),
                std::ptr::null(),
            ),
            E_INVALIDARG
        );
        assert_eq!(
            hle_rehydrate_batched(
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                1,
                std::ptr::null(),
            ),
            E_INVALIDARG
        );
        assert_eq!(
            hle_rehydrate_cpu(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()),
            E_INVALIDARG
        );
        assert_eq!(
            hle_rehydrate_batched2(
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
                std::ptr::null(),
            ),
            S_OK
        );
    }
}
