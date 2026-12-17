//! Driver 615.78.08 / SR 310.9.16: the per-feature extension queries return `FAIL_NotImplemented` (`0xbad00012`), so `RequiredExtensions` supplies them.
//! Portions adapted from `UMCEKO/vesuvite` (`upscale.rs`, rev `e898c77`, GPL-3.0-or-later), built on `gamingwithhomie/larp` (GPL-3.0-or-later); see `THIRD-PARTY.md`.

#![warn(dead_code)]

use std::ffi::{CStr, c_char, c_void};
use std::marker::PhantomData;

use super::ffi::{
    VkBuffer, VkExtensionProperties, VkFormat, VkImage,
    VkImageSubresourceRange, VkImageView,
};

const NGX_SUCCESS: u32 = 1;
const NGX_FAIL_BASE: u32 = 0xBAD0_0000;
const NGX_FAIL_INVALID_PARAMETER: u32 = NGX_FAIL_BASE | 5;

// Itanium C++ ABI vtable slot indices for `NVSDK_NGX_Parameter` (no virtual destructor).
const SLOT_SET_F32: usize = 1;
const SLOT_SET_U32: usize = 3;
const SLOT_SET_I32: usize = 4;
const SLOT_SET_PTR: usize = 7;
const SLOT_GET_F32: usize = 9;
const SLOT_GET_U32: usize = 11;
const SLOT_GET_I32: usize = 12;
const SLOT_GET_PTR: usize = 15;

#[inline]
fn ngx_succeeded(result: u32) -> bool {
    result & 0xFFF0_0000 != NGX_FAIL_BASE
}

type FnNgxLogCallback = unsafe extern "C" fn(*const c_char, u32, i32);

#[repr(C)]
#[derive(Clone, Copy)]
struct NgxPathListInfo {
    path: *const *const u32,
    length: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NgxLoggingInfo {
    logging_callback: Option<FnNgxLogCallback>,
    minimum_logging_level: u32,
    disable_other_logging_sinks: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NgxFeatureCommonInfo {
    path_list_info: NgxPathListInfo,
    internal_data: *mut c_void,
    logging_info: NgxLoggingInfo,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NgxProjectIdDescription {
    project_id: *const c_char,
    engine_type: i32,
    engine_version: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
union NgxApplicationIdUnion {
    project_desc: NgxProjectIdDescription,
    application_id: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NgxApplicationIdentifier {
    identifier_type: i32,
    v: NgxApplicationIdUnion,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NgxFeatureDiscoveryInfo {
    sdk_version: u32,
    feature_id: i32,
    identifier: NgxApplicationIdentifier,
    application_data_path: *const u32,
    feature_info: *const NgxFeatureCommonInfo,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NgxFeatureRequirement {
    feature_supported: u32,
    min_hw_architecture: u32,
    min_os_version: [c_char; 255],
}

impl Default for NgxFeatureRequirement {
    fn default() -> Self {
        Self {
            feature_supported: 0,
            min_hw_architecture: 0,
            min_os_version: [0; 255],
        }
    }
}

#[repr(C)]
pub(super) struct NgxParams {
    vtable: *const usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NgxImageViewInfoVk {
    image_view: VkImageView,
    image: VkImage,
    subresource_range: VkImageSubresourceRange,
    format: VkFormat,
    width: u32,
    height: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NgxBufferInfoVk {
    buffer: VkBuffer,
    size_in_bytes: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
union NgxResourceVkUnion {
    image_view_info: NgxImageViewInfoVk,
    buffer_info: NgxBufferInfoVk,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NgxResourceVk {
    resource: NgxResourceVkUnion,
    res_type: u32,
    read_write: bool,
}

pub(super) struct ParamMap<'a> {
    params: *mut NgxParams,
    _owner: PhantomData<&'a NgxParams>,
}

impl<'a> ParamMap<'a> {
    /// # Safety
    /// `params` must point to a valid, non-null `NVSDK_NGX_Parameter` object alive for `'a`
    /// whose vtable follows the Itanium C++ ABI declaration order of `nvsdk_ngx_params.h`.
    pub(super) unsafe fn from_raw(params: *mut NgxParams) -> Self {
        debug_assert!(!params.is_null());
        Self {
            params,
            _owner: PhantomData,
        }
    }

    #[inline]
    fn slot(&self, index: usize) -> usize {
        unsafe { (*self.params).vtable.add(index).read() }
    }

    pub(super) fn set_f32(&self, name: &CStr, value: f32) {
        let f: unsafe extern "C" fn(*mut NgxParams, *const c_char, f32) =
            unsafe { std::mem::transmute(self.slot(SLOT_SET_F32)) };
        unsafe { f(self.params, name.as_ptr(), value) };
    }

    pub(super) fn set_u32(&self, name: &CStr, value: u32) {
        let f: unsafe extern "C" fn(*mut NgxParams, *const c_char, u32) =
            unsafe { std::mem::transmute(self.slot(SLOT_SET_U32)) };
        unsafe { f(self.params, name.as_ptr(), value) };
    }

    pub(super) fn set_i32(&self, name: &CStr, value: i32) {
        let f: unsafe extern "C" fn(*mut NgxParams, *const c_char, i32) =
            unsafe { std::mem::transmute(self.slot(SLOT_SET_I32)) };
        unsafe { f(self.params, name.as_ptr(), value) };
    }

    /// # Safety
    /// If NGX dereferences `value` for the given key (for example a pointer to `NgxResourceVk`),
    /// `value` must remain valid and properly aligned until NGX finishes reading it.
    pub(super) unsafe fn set_ptr(&self, name: &CStr, value: *const c_void) {
        let f: unsafe extern "C" fn(*mut NgxParams, *const c_char, *const c_void) =
            unsafe { std::mem::transmute(self.slot(SLOT_SET_PTR)) };
        unsafe { f(self.params, name.as_ptr(), value) };
    }

    pub(super) fn get_f32(&self, name: &CStr) -> Option<f32> {
        let mut out = 0f32;
        let f: unsafe extern "C" fn(*const NgxParams, *const c_char, *mut f32) -> u32 =
            unsafe { std::mem::transmute(self.slot(SLOT_GET_F32)) };
        let res = unsafe { f(self.params, name.as_ptr(), &mut out) };
        ngx_succeeded(res).then_some(out)
    }

    pub(super) fn get_u32(&self, name: &CStr) -> Option<u32> {
        let mut out = 0u32;
        let f: unsafe extern "C" fn(*const NgxParams, *const c_char, *mut u32) -> u32 =
            unsafe { std::mem::transmute(self.slot(SLOT_GET_U32)) };
        let res = unsafe { f(self.params, name.as_ptr(), &mut out) };
        ngx_succeeded(res).then_some(out)
    }

    pub(super) fn get_i32(&self, name: &CStr) -> Option<i32> {
        let mut out = 0i32;
        let f: unsafe extern "C" fn(*const NgxParams, *const c_char, *mut i32) -> u32 =
            unsafe { std::mem::transmute(self.slot(SLOT_GET_I32)) };
        let res = unsafe { f(self.params, name.as_ptr(), &mut out) };
        ngx_succeeded(res).then_some(out)
    }

    pub(super) fn get_ptr(&self, name: &CStr) -> Option<*mut c_void> {
        let mut out: *mut c_void = std::ptr::null_mut();
        let f: unsafe extern "C" fn(*const NgxParams, *const c_char, *mut *mut c_void) -> u32 =
            unsafe { std::mem::transmute(self.slot(SLOT_GET_PTR)) };
        let res = unsafe { f(self.params, name.as_ptr(), &mut out) };
        ngx_succeeded(res).then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::mem::{align_of, offset_of, size_of};

    use super::*;

    #[test]
    fn struct_layouts_match_ngx_v310_headers_lp64() {
        assert_eq!(size_of::<NgxPathListInfo>(), 16);
        assert_eq!(align_of::<NgxPathListInfo>(), 8);
        assert_eq!(offset_of!(NgxPathListInfo, path), 0);
        assert_eq!(offset_of!(NgxPathListInfo, length), 8);

        assert_eq!(size_of::<NgxLoggingInfo>(), 16);
        assert_eq!(align_of::<NgxLoggingInfo>(), 8);
        assert_eq!(offset_of!(NgxLoggingInfo, logging_callback), 0);
        assert_eq!(offset_of!(NgxLoggingInfo, minimum_logging_level), 8);
        assert_eq!(offset_of!(NgxLoggingInfo, disable_other_logging_sinks), 12);

        assert_eq!(size_of::<NgxFeatureCommonInfo>(), 40);
        assert_eq!(align_of::<NgxFeatureCommonInfo>(), 8);
        assert_eq!(offset_of!(NgxFeatureCommonInfo, path_list_info), 0);
        assert_eq!(offset_of!(NgxFeatureCommonInfo, internal_data), 16);
        assert_eq!(offset_of!(NgxFeatureCommonInfo, logging_info), 24);

        assert_eq!(size_of::<NgxProjectIdDescription>(), 24);
        assert_eq!(align_of::<NgxProjectIdDescription>(), 8);
        assert_eq!(offset_of!(NgxProjectIdDescription, project_id), 0);
        assert_eq!(offset_of!(NgxProjectIdDescription, engine_type), 8);
        assert_eq!(offset_of!(NgxProjectIdDescription, engine_version), 16);

        assert_eq!(size_of::<NgxApplicationIdentifier>(), 32);
        assert_eq!(align_of::<NgxApplicationIdentifier>(), 8);
        assert_eq!(offset_of!(NgxApplicationIdentifier, identifier_type), 0);
        assert_eq!(offset_of!(NgxApplicationIdentifier, v), 8);

        assert_eq!(size_of::<NgxFeatureDiscoveryInfo>(), 56);
        assert_eq!(align_of::<NgxFeatureDiscoveryInfo>(), 8);
        assert_eq!(offset_of!(NgxFeatureDiscoveryInfo, sdk_version), 0);
        assert_eq!(offset_of!(NgxFeatureDiscoveryInfo, feature_id), 4);
        assert_eq!(offset_of!(NgxFeatureDiscoveryInfo, identifier), 8);
        assert_eq!(
            offset_of!(NgxFeatureDiscoveryInfo, application_data_path),
            40
        );
        assert_eq!(offset_of!(NgxFeatureDiscoveryInfo, feature_info), 48);

        assert_eq!(size_of::<NgxFeatureRequirement>(), 264);
        assert_eq!(align_of::<NgxFeatureRequirement>(), 4);
        assert_eq!(offset_of!(NgxFeatureRequirement, feature_supported), 0);
        assert_eq!(offset_of!(NgxFeatureRequirement, min_hw_architecture), 4);
        assert_eq!(offset_of!(NgxFeatureRequirement, min_os_version), 8);

        assert_eq!(size_of::<NgxImageViewInfoVk>(), 48);
        assert_eq!(align_of::<NgxImageViewInfoVk>(), 8);
        assert_eq!(offset_of!(NgxImageViewInfoVk, image_view), 0);
        assert_eq!(offset_of!(NgxImageViewInfoVk, image), 8);
        assert_eq!(offset_of!(NgxImageViewInfoVk, subresource_range), 16);
        assert_eq!(offset_of!(NgxImageViewInfoVk, format), 36);
        assert_eq!(offset_of!(NgxImageViewInfoVk, width), 40);
        assert_eq!(offset_of!(NgxImageViewInfoVk, height), 44);

        assert_eq!(size_of::<NgxBufferInfoVk>(), 16);
        assert_eq!(align_of::<NgxBufferInfoVk>(), 8);
        assert_eq!(offset_of!(NgxBufferInfoVk, buffer), 0);
        assert_eq!(offset_of!(NgxBufferInfoVk, size_in_bytes), 8);

        assert_eq!(size_of::<NgxResourceVk>(), 56);
        assert_eq!(align_of::<NgxResourceVk>(), 8);
        assert_eq!(offset_of!(NgxResourceVk, resource), 0);
        assert_eq!(offset_of!(NgxResourceVk, res_type), 48);
        assert_eq!(offset_of!(NgxResourceVk, read_write), 52);

        assert_eq!(size_of::<VkExtensionProperties>(), 260);
        assert_eq!(offset_of!(VkExtensionProperties, extensionName), 0);
        assert_eq!(offset_of!(VkExtensionProperties, specVersion), 256);
    }

    #[test]
    fn param_map_vtable_layout_0_round_trips_all_types() {
        #[repr(C)]
        struct FakeParams {
            vtable: *const usize,
            f32s: HashMap<String, f32>,
            u32s: HashMap<String, u32>,
            i32s: HashMap<String, i32>,
            ptrs: HashMap<String, *mut c_void>,
        }

        unsafe extern "C" fn set_f32(this: *mut NgxParams, name: *const c_char, val: f32) {
            let p = unsafe { &mut *this.cast::<FakeParams>() };
            let k = unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned();
            p.f32s.insert(k, val);
        }
        unsafe extern "C" fn set_u32(this: *mut NgxParams, name: *const c_char, val: u32) {
            let p = unsafe { &mut *this.cast::<FakeParams>() };
            let k = unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned();
            p.u32s.insert(k, val);
        }
        unsafe extern "C" fn set_i32(this: *mut NgxParams, name: *const c_char, val: i32) {
            let p = unsafe { &mut *this.cast::<FakeParams>() };
            let k = unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned();
            p.i32s.insert(k, val);
        }
        unsafe extern "C" fn set_ptr(
            this: *mut NgxParams,
            name: *const c_char,
            val: *const c_void,
        ) {
            let p = unsafe { &mut *this.cast::<FakeParams>() };
            let k = unsafe { CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned();
            p.ptrs.insert(k, val.cast_mut());
        }
        unsafe extern "C" fn get_f32(
            this: *const NgxParams,
            name: *const c_char,
            out: *mut f32,
        ) -> u32 {
            let p = unsafe { &*this.cast::<FakeParams>() };
            let k = unsafe { CStr::from_ptr(name) }.to_string_lossy();
            match p.f32s.get(k.as_ref()) {
                Some(&v) => {
                    unsafe { *out = v };
                    NGX_SUCCESS
                }
                None => NGX_FAIL_INVALID_PARAMETER,
            }
        }
        unsafe extern "C" fn get_u32(
            this: *const NgxParams,
            name: *const c_char,
            out: *mut u32,
        ) -> u32 {
            let p = unsafe { &*this.cast::<FakeParams>() };
            let k = unsafe { CStr::from_ptr(name) }.to_string_lossy();
            match p.u32s.get(k.as_ref()) {
                Some(&v) => {
                    unsafe { *out = v };
                    NGX_SUCCESS
                }
                None => NGX_FAIL_INVALID_PARAMETER,
            }
        }
        unsafe extern "C" fn get_i32(
            this: *const NgxParams,
            name: *const c_char,
            out: *mut i32,
        ) -> u32 {
            let p = unsafe { &*this.cast::<FakeParams>() };
            let k = unsafe { CStr::from_ptr(name) }.to_string_lossy();
            match p.i32s.get(k.as_ref()) {
                Some(&v) => {
                    unsafe { *out = v };
                    NGX_SUCCESS
                }
                None => NGX_FAIL_INVALID_PARAMETER,
            }
        }
        unsafe extern "C" fn get_ptr(
            this: *const NgxParams,
            name: *const c_char,
            out: *mut *mut c_void,
        ) -> u32 {
            let p = unsafe { &*this.cast::<FakeParams>() };
            let k = unsafe { CStr::from_ptr(name) }.to_string_lossy();
            match p.ptrs.get(k.as_ref()) {
                Some(&v) => {
                    unsafe { *out = v };
                    NGX_SUCCESS
                }
                None => NGX_FAIL_INVALID_PARAMETER,
            }
        }
        unsafe extern "C" fn unused_slot() {
            panic!("unexpected vtable slot invoked");
        }

        let vtable: [usize; 17] = [
            unused_slot as *const () as usize,
            set_f32 as *const () as usize,
            unused_slot as *const () as usize,
            set_u32 as *const () as usize,
            set_i32 as *const () as usize,
            unused_slot as *const () as usize,
            unused_slot as *const () as usize,
            set_ptr as *const () as usize,
            unused_slot as *const () as usize,
            get_f32 as *const () as usize,
            unused_slot as *const () as usize,
            get_u32 as *const () as usize,
            get_i32 as *const () as usize,
            unused_slot as *const () as usize,
            unused_slot as *const () as usize,
            get_ptr as *const () as usize,
            unused_slot as *const () as usize,
        ];
        let mut fake = FakeParams {
            vtable: vtable.as_ptr(),
            f32s: HashMap::new(),
            u32s: HashMap::new(),
            i32s: HashMap::new(),
            ptrs: HashMap::new(),
        };
        let sentinel_target = 0xCAFE_BABE_u64;
        let sentinel_ptr = (&raw const sentinel_target).cast::<c_void>();

        let map = unsafe { ParamMap::from_raw((&raw mut fake).cast()) };
        map.set_f32(c"k.f32", 2.75);
        map.set_u32(c"k.u32", 0x1234_5678);
        map.set_i32(c"k.i32", -42);
        unsafe { map.set_ptr(c"k.ptr", sentinel_ptr) };

        assert_eq!(
            map.get_f32(c"k.f32").map(f32::to_bits),
            Some(2.75f32.to_bits())
        );
        assert_eq!(map.get_u32(c"k.u32"), Some(0x1234_5678));
        assert_eq!(map.get_i32(c"k.i32"), Some(-42));
        assert_eq!(map.get_ptr(c"k.ptr"), Some(sentinel_ptr.cast_mut()));
        assert_eq!(map.get_u32(c"k.missing"), None);
    }
}
