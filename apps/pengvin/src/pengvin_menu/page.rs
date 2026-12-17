#![allow(unsafe_code, non_snake_case)]

use super::config::{self, draft, draft::ids::*};
use super::gpu_caps::{self, UpscalerBackend};
use super::hook::{hook_inline_n, hook_vtable_slot, read32, read64, rva_if_image};
use super::shared;
use super::sys;
use pengvin_hle::{SettingsAcceptPress, SettingsAcceptTarget};
use pengvin_loader::script_hook::{BenchmarkAvailability, benchmark_availability};
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;
use pengvin_probe::Mutex;

use crate::revision::{BRANCH as GIT_BRANCH, COUNT as GIT_COUNT, DATE as COMMIT_DATE, SHORT as GIT_HASH};

const VT_SETTINGS_APP_RVA: usize = 0x61b31e0;
const SLOT_SETTINGS_ON_EXIT: usize = 12; // +0x60
const FN_SETTINGS_ON_EXIT_RVA: usize = 0x2350ec0;
const SLOT_SETTINGS_UPDATE: usize = 19; // +0x98
const FN_SETTINGS_UPDATE_RVA: usize = 0x2350ff0;
const SETTINGS_APP_STATE: usize = 0x22;
const SETTINGS_APP_ACTIVE: u8 = 2;
const SETTINGS_VM: usize = 0x80;
const SETTINGS_VM_FOCUSED_ROW: usize = 0x1b70;

const FN_CTEXT_GET_RVA: usize = 0x375d280;
const FN_UIFLOW_TRIGGER_EVENT_RVA: usize = 0x4043390;
const FN_POPULATE_TABS_RVA: usize = 0x23a5590;
const FN_POPULATE_FOR_TAB_RVA: usize = 0x239d470;
const FN_SELECT_TAB_RVA: usize = 0x239d1b0;
const FN_RESTORE_FOCUSED_RVA: usize = 0x23a70b0;
const FN_RESTORE_ALL_UI_RVA: usize = 0x23ad1c0;
const FN_RESTORE_TAB_UI_RVA: usize = 0x23accd0;
const FN_RESTORE_ALL_CONFIRM_RVA: usize = 0x23a6f10;
const FN_RESTORE_ALL_RVA: usize = 0x2399be0;
const FN_RESTORE_SINGLE_RVA: usize = 0x239ab60;

const FN_CLEAR_TABS_RVA: usize = 0x5999fc0;
const FN_GET_DB_MGR_RVA: usize = 0x0787a40;
const FN_RESET_TAB_IDX_RVA: usize = 0x038ab60;
const FN_ADD_TAB_RVA: usize = 0x23a5790;

const FN_GET_OR_CREATE_SEC_RVA: usize = 0x239e120;
const FN_GROW_PTR_ARRAY_RVA: usize = 0x22be480;
const FN_FINALIZE_SECTIONS_RVA: usize = 0x239e0a0;
const FN_SET_TOTAL_ROWS_RVA: usize = 0x230f020;
const FN_NOTIFY_COUNT_RVA: usize = 0x5a0eca0;

const FN_PUSH_BOOL_RVA: usize = 0x239eee0;
const FN_PUSH_INT_RVA: usize = 0x23a38e0;
const FN_PUSH_FLOAT_RVA: usize = 0x23a3fa0;

const VT_FWUI_TEXT_RVA: usize = 0x61a2c90;
const FN_GET_LAYOUT_SIZE_RVA: usize = 0x593e30;

const FN_BASE_QI_RVA: usize = 0x239ef20;
const FN_REG_QI_RVA: usize = 0x23a34a0;
const FN_REG_IS_TYPE_RVA: usize = 0x23a34d0;
const FN_REG_GET_TYPE_RVA: usize = 0x23a3510;
const FN_REG_S05_RVA: usize = 0x23a3530;
const FN_REG_S06_RVA: usize = 0x22fbba0;

const FN_BASE_IS_TYPE_RVA: usize = 0x239ee10;
const FN_BASE_GET_TYPE_RVA: usize = 0x239ee40;
const FN_BASE_S05_RVA: usize = 0x018ab70;
const FN_BASE_S06_RVA: usize = 0x224d620;
const FN_RET_VOID_RVA: usize = 0x0004380;

const FN_PAR_BOOL_RVA: usize = 0x2381810;
const FN_PAR_FLOAT_RVA: usize = 0x23818e0;
const FN_PAR_INT32_RVA: usize = 0x2381c20;
const FN_PAR_ACTION_RVA: usize = 0x239f9b0;

const FN_VT08_S1_RVA: usize = 0x239eca0;
const FN_VT08_S2_RVA: usize = 0x0426320;
const FN_VT08_S3_RVA: usize = 0x001cef0;
const FN_VT08_S4_RVA: usize = 0x239ecb0;

const FN_VT10_S1_RVA: usize = 0x239eb80;
const FN_VT10_S2_RVA: usize = 0x2221120;
const FN_VT10_S3_RVA: usize = 0x239eb90;
const FN_VT10_S4_RVA: usize = 0x2221120;
const FN_VT10_S5_RVA: usize = 0x0004810;
const FN_VT10_S6_RVA: usize = 0x0004380;
const FN_VT10_S7_RVA: usize = 0x0004810;

const TAB_LAYOUT_LIST: u32 = 0xe4df46d5;
const TAB_RESET_PROP_HASH: u32 = 0xb565da65;
const SETTINGS_PAGE_HEADER_HASH: u32 = 0x7021d371;

const TPL_BOOL: u32 = 0x21fd55a2;
const TPL_FLOAT: u32 = 0x80f3187a;
const TPL_INT: u32 = 0xe87016bd;
const TPL_ACTION: u32 = 0x19dc391b;

const FMT_BOOL_ON_OFF: u32 = 0x471b54f1;
const FMT_FLOAT_STD: u32 = 0x0d2a5170;

const PROP_ENABLED_VIS: u32 = 0x769b5cd3;
const PROP_ENABLED: u32 = 0x654f7df1;
const PROP_VALUE: u32 = 0xf4e53011;
const PROP_VAL_MINUS_MIN: u32 = 0x3dbcf2f4;
const PROP_MAX_MINUS_MIN: u32 = 0x3790f4f2;

const TAB_DISPLAY_ID: u32 = 0x5056_1001;
const TAB_GRAPHICS_ID: u32 = 0x5056_1003;
const TAB_ADVANCED_ID: u32 = 0x5056_1005;

const H_TAB_DISPLAY: u32 = 0x5056_0001;
const H_TAB_GRAPHICS: u32 = 0x5056_0003;
const H_TAB_ADVANCED: u32 = 0x5056_0005;

const H_SEC_DISPLAY: u32 = 0x5056_0101;
const H_SEC_CAMERA_HUD: u32 = 0x5056_0102;
const H_SEC_UPSCALER: u32 = 0x5056_0103;
const H_SEC_FRAMEGEN: u32 = 0x5056_0105;
const H_SEC_POSTFX: u32 = 0x5056_0106;
const H_SEC_CONTROLS: u32 = 0x5056_0107;
const H_SEC_STYLE: u32 = 0x5056_0108;
const H_SEC_ABOUT: u32 = 0x5056_010a;
const H_SEC_RUNTIME: u32 = 0x5056_010b;
const H_SEC_BENCHMARK: u32 = 0x5056_010c;
const H_SEC_PERF_HUD: u32 = 0x5056_010e;
const H_SEC_CONTROLLER: u32 = 0x5056_010d;

const H_OPT_WIN_MODE: u32 = 0x5056_0201;
const H_DESC_WIN_MODE: u32 = 0x5056_0202;
const H_OPT_ASPECT: u32 = 0x5056_020f;
const H_DESC_ASPECT: u32 = 0x5056_0210;
const H_OPT_OUT_RES: u32 = 0x5056_0203;
const H_DESC_OUT_RES: u32 = 0x5056_0204;
const H_OPT_FPS_CAP: u32 = 0x5056_0205;
const H_DESC_FPS_CAP: u32 = 0x5056_0206;
const H_OPT_VSYNC: u32 = 0x5056_0207;
const H_DESC_VSYNC: u32 = 0x5056_0208;
const H_OPT_GAMMA: u32 = 0x5056_0209;
const H_DESC_GAMMA: u32 = 0x5056_020a;
const H_OPT_FOV: u32 = 0x5056_020b;
const H_DESC_FOV: u32 = 0x5056_020c;
const H_OPT_HUD: u32 = 0x5056_020d;
const H_DESC_HUD: u32 = 0x5056_020e;
const H_OPT_PERF_HUD: u32 = 0x5056_0211;
const H_DESC_PERF_HUD: u32 = 0x5056_0212;
const H_OPT_PERF_CORNER: u32 = 0x5056_0213;
const H_DESC_PERF_CORNER: u32 = 0x5056_0214;
const H_OPT_PERF_SCALE: u32 = 0x5056_0215;
const H_DESC_PERF_SCALE: u32 = 0x5056_0216;
const H_OPT_PERF_ALPHA: u32 = 0x5056_0217;
const H_DESC_PERF_ALPHA: u32 = 0x5056_0218;
const H_OPT_PERF_BACKGROUND: u32 = 0x5056_0219;
const H_DESC_PERF_BACKGROUND: u32 = 0x5056_021a;
const H_OPT_MINIMAP_ZOOM: u32 = 0x5056_021b;
const H_DESC_MINIMAP_ZOOM: u32 = 0x5056_021c;

const H_OPT_UPS_ACTIVE: u32 = 0x5056_0301;
const H_DESC_UPS_ACTIVE: u32 = 0x5056_0302;
const H_OPT_UPS_QUAL: u32 = 0x5056_0303;
const H_DESC_UPS_QUAL: u32 = 0x5056_0304;
const H_OPT_DLSS_PRESET: u32 = 0x5056_0305;
const H_DESC_DLSS_PRESET: u32 = 0x5056_0306;
const H_OPT_SHARPNESS: u32 = 0x5056_0307;
const H_DESC_SHARPNESS: u32 = 0x5056_0308;

const H_OPT_FG_MODE: u32 = 0x5056_0321;
const H_DESC_FG_MODE: u32 = 0x5056_0322;
const H_OPT_FG_BACKEND: u32 = 0x5056_0323;
const H_DESC_FG_BACKEND: u32 = 0x5056_0324;
const H_OPT_FRAME_GEN: u32 = 0x5056_0325;
const H_DESC_FRAME_GEN: u32 = 0x5056_0326;
const H_OPT_REFLEX: u32 = 0x5056_0327;
const H_DESC_REFLEX: u32 = 0x5056_0328;
const H_OPT_FRAME_START: u32 = 0x5056_0329;
const H_DESC_FRAME_START: u32 = 0x5056_032a;

const H_OPT_TAA: u32 = 0x5056_0401;
const H_DESC_TAA: u32 = 0x5056_0402;
const H_OPT_MBLUR: u32 = 0x5056_0403;
const H_DESC_MBLUR: u32 = 0x5056_0404;
const H_OPT_MBLUR_SCALE: u32 = 0x5056_0405;
const H_DESC_MBLUR_SCALE: u32 = 0x5056_0406;
const H_OPT_VIGNETTE: u32 = 0x5056_0415;
const H_DESC_VIGNETTE: u32 = 0x5056_0416;
const H_OPT_DOF: u32 = 0x5056_0417;
const H_DESC_DOF: u32 = 0x5056_0418;
const H_OPT_TEX_DETAIL: u32 = 0x5056_0407;
const H_DESC_TEX_DETAIL: u32 = 0x5056_0408;
const H_OPT_HDR_MODE: u32 = 0x5056_0409;
const H_DESC_HDR_MODE: u32 = 0x5056_040a;
const H_OPT_HDR_TM: u32 = 0x5056_040b;
const H_DESC_HDR_TM: u32 = 0x5056_040c;
const H_OPT_HDR_PEAK: u32 = 0x5056_040d;
const H_DESC_HDR_PEAK: u32 = 0x5056_040e;
const H_OPT_INPUT: u32 = 0x5056_040f;
const H_DESC_INPUT: u32 = 0x5056_0410;
const H_OPT_PROMPTS: u32 = 0x5056_0411;
const H_DESC_PROMPTS: u32 = 0x5056_0412;
const H_OPT_INV_Y: u32 = 0x5056_0413;
const H_DESC_INV_Y: u32 = 0x5056_0414;
const H_OPT_VIEW_DIST: u32 = 0x5056_0419;
const H_DESC_VIEW_DIST: u32 = 0x5056_041A;
const H_OPT_HEAT_HAZE: u32 = 0x5056_041B;
const H_DESC_HEAT_HAZE: u32 = 0x5056_041C;
const H_OPT_ADAPTIVE_TRIGGERS: u32 = 0x5056_0461;
const H_DESC_ADAPTIVE_TRIGGERS: u32 = 0x5056_0462;

const H_OPT_RED_BG: u32 = 0x5056_0501;
const H_DESC_RED_BG: u32 = 0x5056_0502;
const H_OPT_SOLID_ICON: u32 = 0x5056_0503;
const H_DESC_SOLID_ICON: u32 = 0x5056_0504;
const H_OPT_STROKE_W: u32 = 0x5056_0505;
const H_DESC_STROKE_W: u32 = 0x5056_0506;
const H_OPT_ICON_COLOR: u32 = 0x5056_0507;
const H_DESC_ICON_COLOR: u32 = 0x5056_0508;
const H_OPT_ICON_SIZE: u32 = 0x5056_0509;
const H_DESC_ICON_SIZE: u32 = 0x5056_050a;
const H_OPT_OPACITY: u32 = 0x5056_050b;
const H_DESC_OPACITY: u32 = 0x5056_050c;
const H_OPT_VERBOSE: u32 = 0x5056_050d;
const H_DESC_VERBOSE: u32 = 0x5056_050e;
const H_OPT_SAVE_NOW: u32 = 0x5056_0511;
const H_DESC_SAVE_NOW: u32 = 0x5056_0512;
const H_OPT_RESET: u32 = 0x5056_0513;
const H_DESC_RESET: u32 = 0x5056_0514;

const H_OPT_ABOUT_VER: u32 = 0x5056_0601;
const H_DESC_ABOUT_VER: u32 = 0x5056_0602;
const H_OPT_ABOUT_BUILD: u32 = 0x5056_0603;
const H_DESC_ABOUT_BUILD: u32 = 0x5056_0604;
const H_OPT_ABOUT_GPU: u32 = 0x5056_0605;
const H_DESC_ABOUT_GPU: u32 = 0x5056_0606;
const H_OPT_ABOUT_TITLE: u32 = 0x5056_0607;
const H_DESC_ABOUT_TITLE: u32 = 0x5056_0608;
const H_OPT_CAPTURE: u32 = 0x5056_060d;
const H_END_CAPTURE: u32 = 0x5056_060e;
const H_DESC_CAPTURE: u32 = 0x5056_060f;
const H_OPT_DIAG: u32 = 0x5056_0609;
const H_DESC_DIAG: u32 = 0x5056_060a;
const H_OPT_RUN_BENCHMARK: u32 = 0x5056_060b;
const H_DESC_RUN_BENCHMARK: u32 = 0x5056_060c;
const H_DIS_BENCHMARK: u32 = 0x5056_070e;
const H_DIS_FRAME_GEN: u32 = 0x5056_070f;

const H_DIS_NEED_DLSS_ACTIVE: u32 = 0x5056_0704;
const H_DIS_XESS_NO_SHARP: u32 = 0x5056_0705;
const H_DIS_NEED_NVIDIA: u32 = 0x5056_0707;
const H_DIS_NEED_MBLUR: u32 = 0x5056_0708;
const H_DIS_BUILTIN_FIXED: u32 = 0x5056_0709;
const H_DIS_FG_OFF: u32 = 0x5056_070a;
const H_DIS_FSR3_2X_ONLY: u32 = 0x5056_070b;
const H_DIS_UPS_OFF: u32 = 0x5056_070c;
const H_DIS_UPS_ACTIVE_AA: u32 = 0x5056_070d;
const H_DIS_PERF_HUD_OFF: u32 = 0x5056_0712;
const H_DIS_PERF_HUD_NO_PANEL: u32 = 0x5056_0713;

pub const ACT_SAVE_NOW: u32 = 0x5056_a001;
pub const ACT_RESET_DEFAULTS: u32 = 0x5056_a002;
pub const ACT_LOG_DIAG: u32 = 0x5056_a003;
const ACT_CAPTURE: u32 = 0x5056_a006;
const ACT_RUN_BENCHMARK: u32 = 0x5056_a005;

const ABOUT: [(u32, u32); 4] = [
    (H_OPT_ABOUT_VER, H_DESC_ABOUT_VER),
    (H_OPT_ABOUT_BUILD, H_DESC_ABOUT_BUILD),
    (H_OPT_ABOUT_TITLE, H_DESC_ABOUT_TITLE),
    (H_OPT_ABOUT_GPU, H_DESC_ABOUT_GPU),
];
const H_BENCHMARK_REASON_BASE: u32 = 0x5057_0000;

static PENGVIN_HEADER_CSTR: &[u8] = b"PENGVIN\0";

static PENGVIN_STRINGS: &[(u32, &[u8])] = &[
    (H_TAB_DISPLAY, b"DISPLAY\0"),
    (H_TAB_GRAPHICS, b"GRAPHICS\0"),
    (H_TAB_ADVANCED, b"DIAGNOSTICS\0"),

    (0x5056_0801, b"EXIT GAME\0"),
    (0x5056_0802, b"Are you sure you want to exit the game?\0"),
    (0x5056_0803, b"CONFIRM\0"),
    (0x5056_0804, b"CANCEL\0"),

    (H_SEC_DISPLAY, b"DISPLAY & WINDOW\0"),
    (H_SEC_CAMERA_HUD, b"CAMERA & HUD\0"),
    (H_SEC_UPSCALER, b"SUPER RESOLUTION\0"),
    (H_SEC_FRAMEGEN, b"FRAME GENERATION & LATENCY\0"),
    (H_SEC_POSTFX, b"EFFECTS\0"),
    (H_SEC_CONTROLS, b"INPUT & PROMPTS\0"),
    (H_SEC_STYLE, b"APPEARANCE\0"),
    (H_SEC_ABOUT, b"PENGVIN\0"),
    (H_SEC_RUNTIME, b"DIAGNOSTICS\0"),
    (H_SEC_BENCHMARK, b"BENCHMARK\0"),
    (H_SEC_PERF_HUD, b"PERFORMANCE OVERLAY\0"),
    (H_OPT_PERF_HUD, b"Performance Overlay\0"),
    (H_DESC_PERF_HUD, b"F3 also steps through the levels. Both are saved.\0"),
    (H_OPT_PERF_CORNER, b"Overlay Corner\0"),
    (H_DESC_PERF_CORNER, b"\0"),
    (H_OPT_PERF_SCALE, b"Overlay Size\0"),
    (H_DESC_PERF_SCALE, b"Not applied with frame generation.\0"),
    (H_OPT_PERF_ALPHA, b"Overlay Opacity\0"),
    (H_DESC_PERF_ALPHA, b"Not applied with frame generation.\0"),
    (H_OPT_PERF_BACKGROUND, b"Overlay Background Opacity\0"),
    (H_DESC_PERF_BACKGROUND, b"The panel behind the figures. Not applied with frame generation.\0"),
    (H_DIS_PERF_HUD_OFF, b"Requires the performance overlay.\0"),
    (H_DIS_PERF_HUD_NO_PANEL, b"Mini has no background.\0"),
    (H_SEC_CONTROLLER, b"CONTROLLER\0"),
    (H_OPT_RUN_BENCHMARK, b"Run benchmark\0"),
    (H_DESC_RUN_BENCHMARK, b"\0"),
    (H_DIS_BENCHMARK, b"Benchmark unavailable.\0"),

    (H_OPT_WIN_MODE, b"Window Mode\0"),
    (H_DESC_WIN_MODE, b"\0"),
    (H_OPT_ASPECT, b"Aspect Ratio\0"),
    (H_DESC_ASPECT, b"Auto matches the monitor.\0"),
    (H_OPT_OUT_RES, b"Output Resolution\0"),
    (H_DESC_OUT_RES, b"\0"),
    (H_OPT_FPS_CAP, b"Frame Rate Limit\0"),
    (H_DESC_FPS_CAP, b"30 to 240 FPS. Move past 240 to turn the limit off.\0"),
    (H_OPT_VSYNC, b"VSync\0"),
    (H_DESC_VSYNC, b"Reduces screen tearing.\0"),
    (H_OPT_GAMMA, b"Gamma\0"),
    (H_DESC_GAMMA, b"Adjusts midtone brightness.\0"),
    (H_OPT_FOV, b"Field of View Scale\0"),
    (H_DESC_FOV, b"Higher values show more of the scene.\0"),
    (H_OPT_HUD, b"HUD and Minimap Size\0"),
    (H_DESC_HUD, b"Resizes the HUD and minimap.\0"),
    (H_OPT_MINIMAP_ZOOM, b"Minimap Zoom\0"),
    (H_DESC_MINIMAP_ZOOM, b"Lower levels show more of the area. Level 5 keeps the original zoom.\0"),

    (H_OPT_UPS_ACTIVE, b"Upscaling Method\0"),
    (H_DESC_UPS_ACTIVE, b"\0"),
    (H_OPT_UPS_QUAL, b"Upscaler Quality\0"),
    (H_DESC_UPS_QUAL, b"Lower settings improve performance at the cost of image quality.\0"),
    (H_OPT_DLSS_PRESET, b"DLSS Model Preset\0"),
    (H_DESC_DLSS_PRESET, b"\0"),
    (H_OPT_SHARPNESS, b"Upscaler Sharpness\0"),
    (H_DESC_SHARPNESS, b"Sharpens the upscaled image.\0"),

    (H_OPT_FG_MODE, b"Multiplier\0"),
    (H_DESC_FG_MODE, b"\0"),
    (H_OPT_FG_BACKEND, b"Frame Generation\0"),
    (H_DESC_FG_BACKEND, b"\0"),
    (H_OPT_REFLEX, b"NVIDIA Reflex Low Latency\0"),
    (H_DESC_REFLEX, b"Reduces input latency.\0"),
    (H_OPT_FRAME_GEN, b"Frame Generation\0"),
    (H_DESC_FRAME_GEN, b"Adds a generated frame between rendered frames. Disabled during benchmarks.\0"),
    (H_OPT_FRAME_START, b"Low Latency\0"),
    (H_DESC_FRAME_START, b"Reduces input latency.\0"),

    (H_OPT_TAA, b"Anti-Aliasing\0"),
    (H_DESC_TAA, b"Reduces shimmering along edges.\0"),
    (H_OPT_MBLUR, b"Motion Blur\0"),
    (H_DESC_MBLUR, b"Adds blur to moving objects and camera movement.\0"),
    (H_OPT_VIEW_DIST, b"View Distance\0"),
    (H_DESC_VIEW_DIST, b"How far buildings and objects keep their detailed models. Lower values apply when you close this menu. Higher values apply on the next launch.\0"),
    (H_OPT_MBLUR_SCALE, b"Motion Blur Intensity\0"),
    (H_DESC_MBLUR_SCALE, b"\0"),
    (H_OPT_VIGNETTE, b"Vignette\0"),
    (H_DESC_VIGNETTE, b"Also controls the screen colour gradient.\0"),
    (H_OPT_DOF, b"Depth of Field\0"),
    (H_DESC_DOF, b"Blurs objects outside the camera's focus.\0"),
    (H_OPT_HEAT_HAZE, b"Heat Haze\0"),
    (H_DESC_HEAT_HAZE, b"Controls the atmospheric distortion caused by hot air.\0"),
    (H_OPT_TEX_DETAIL, b"Texture Detail\0"),
    (H_DESC_TEX_DETAIL, b"Lower settings use less video memory.\0"),
    (H_OPT_HDR_MODE, b"HDR Output\0"),
    (H_DESC_HDR_MODE, b"Restart required.\0"),
    (H_OPT_HDR_TM, b"HDR Tonemapper\0"),
    (H_DESC_HDR_TM, b"\0"),
    (H_OPT_HDR_PEAK, b"HDR Peak Brightness (Nits)\0"),
    (H_DESC_HDR_PEAK, b"\0"),
    (H_OPT_INPUT, b"Input Method\0"),
    (H_DESC_INPUT, b"\0"),
    (H_OPT_PROMPTS, b"Button Prompt Icons\0"),
    (H_DESC_PROMPTS, b"\0"),
    (H_OPT_INV_Y, b"Mouse Invert Y\0"),
    (H_DESC_INV_Y, b"\0"),
    (H_OPT_ADAPTIVE_TRIGGERS, b"Adaptive Triggers\0"),
    (H_DESC_ADAPTIVE_TRIGGERS, b"DualSense trigger resistance and vibration.\0"),

    (H_OPT_RED_BG, b"Red Background Filter\0"),
    (H_DESC_RED_BG, b"Applies only to PengVIn settings.\0"),
    (H_OPT_SOLID_ICON, b"Solid Unfocused Icon\0"),
    (H_DESC_SOLID_ICON, b"\0"),
    (H_OPT_STROKE_W, b"Icon Stroke Width\0"),
    (H_DESC_STROKE_W, b"\0"),
    (H_OPT_ICON_COLOR, b"Icon Color Tint\0"),
    (H_DESC_ICON_COLOR, b"\0"),
    (H_OPT_ICON_SIZE, b"Icon Size Preset\0"),
    (H_DESC_ICON_SIZE, b"\0"),
    (H_OPT_OPACITY, b"Icon Opacity\0"),
    (H_DESC_OPACITY, b"\0"),
    (H_OPT_VERBOSE, b"Verbose Event Logging\0"),
    (H_DESC_VERBOSE, b"Records menu events in pengvin-menu.log.\0"),
    (H_OPT_SAVE_NOW, b"Save Settings\0"),
    (H_DESC_SAVE_NOW, b"Settings are saved when you close this menu.\0"),
    (H_OPT_RESET, b"Reset PengVIn Settings\0"),
    (H_DESC_RESET, b"Keeps the title's settings.\0"),

    (H_OPT_ABOUT_VER, b"PengVIn Version\0"),
    (H_OPT_ABOUT_BUILD, b"Build\0"),
    (H_OPT_ABOUT_TITLE, b"Console\0"),
    (H_OPT_ABOUT_GPU, b"Graphics Device\0"),
    (H_OPT_CAPTURE, b"Capture Performance\0"),
    (H_END_CAPTURE, b"Finish Capture\0"),
    (H_DESC_CAPTURE, b"Records up to 30 seconds. Shift+F3 starts or stops a capture during play.\0"),
    (H_OPT_DIAG, b"Save Diagnostics\0"),
    (H_DESC_DIAG, b"Writes system and settings details to pengvin-menu.log.\0"),

    (H_DIS_NEED_DLSS_ACTIVE, b"Requires NVIDIA DLSS.\0"),
    (H_DIS_XESS_NO_SHARP, b"Unavailable with Intel XeSS.\0"),
    (H_DIS_NEED_NVIDIA, b"Requires an NVIDIA GPU.\0"),
    (H_DIS_NEED_MBLUR, b"Requires Motion Blur.\0"),
    (H_DIS_BUILTIN_FIXED, b"Requires upscaling.\0"),
    (H_DIS_FG_OFF, b"Requires Frame Generation.\0"),
    (H_DIS_FSR3_2X_ONLY, b"This provider adds one frame per rendered frame.\0"),
    (H_DIS_UPS_OFF, b"Requires upscaling.\0"),
    (H_DIS_FRAME_GEN, b"Choose FSR, DLSS or XeSS upscaling.\0"),
    (H_DIS_UPS_ACTIVE_AA, b"Controlled by the upscaler.\0"),
];

struct AboutStrings {
    ver_desc: &'static [u8],
    build_desc: &'static [u8],
    title_desc: &'static [u8],
    gpu_desc: &'static [u8],
}

static ABOUT_STRINGS: OnceLock<AboutStrings> = OnceLock::new();

fn leak_cstr(s: String) -> &'static [u8] {
    let mut b = s.into_bytes();
    b.push(0);
    Box::leak(b.into_boxed_slice())
}

fn about_strings() -> &'static AboutStrings {
    ABOUT_STRINGS.get_or_init(|| {
        let ver_desc = leak_cstr(format!("PengVIn {}", env!("CARGO_PKG_VERSION")));
        let build_desc = leak_cstr(format!(
            "{GIT_HASH} ({COMMIT_DATE})\n{} {}",
            std::env::consts::OS,
            std::env::consts::ARCH,
        ));
        let title_desc = leak_cstr(pengvin_gpu::console::current().name().to_owned());
        let gpu_desc = leak_cstr(gpu_caps::get().adapter_name.clone());

        AboutStrings {
            ver_desc,
            build_desc,
            title_desc,
            gpu_desc,
        }
    })
}

static LBL_WIN_MODE: [&[u8]; 2] = [
    b"Fullscreen   1\0",
    b"Windowed   2\0",
];
static LBL_ASPECT_RATIO: [&[u8]; config::ASPECTS.len()] = [
    b"Auto   1\0",
    b"16:9   2\0",
    b"16:10   3\0",
    b"21:9   4\0",
    b"32:9   5\0",
    b"4:3   6\0",
    b"3:2   7\0",
];
fn quality_labels() -> &'static [&'static [u8]] {
    use pengvin_loader::resolution::{Fsr4Preset, Upscaler};

    static LABELS: OnceLock<[Vec<&'static [u8]>; 2]> = OnceLock::new();
    let labels = LABELS.get_or_init(|| {
        [Upscaler::Fsr4, Upscaler::Title].map(|upscaler| {
            Fsr4Preset::available(upscaler).iter().enumerate()
                .map(|(i, preset)| leak_cstr(format!("{}   {}", preset.label(upscaler), i + 1)))
                .collect()
        })
    });
    &labels[usize::from(draft::upscaler_backend() == UpscalerBackend::BuiltIn as i32)]
}

static LBL_DLSS_PRESET: [&[u8]; 11] = [
    b"Auto   1\0",
    b"Preset A   2\0",
    b"Preset B   3\0",
    b"Preset C   4\0",
    b"Preset D   5\0",
    b"Preset E   6\0",
    b"Preset F   7\0",
    b"Preset J   8\0",
    b"Preset K   9\0",
    b"Preset L   10\0",
    b"Preset M   11\0",
];
static LBL_FG_MODE: [&[u8]; 5] = [
    b"2x   1\0",
    b"3x   2\0",
    b"4x   3\0",
    b"5x   4\0",
    b"6x   5\0",
];
static LBL_REFLEX: [&[u8]; 3] = [
    b"Off   1\0",
    b"On   2\0",
    b"On + Boost   3\0",
];
static LBL_FRAME_START: [&[u8]; 3] = [
    b"Off   1\0",
    b"Present-Timed   2\0",
    b"AMD Anti-Lag 2   3\0",
];
static LBL_TAA: [&[u8]; 3] = [
    b"Off   1\0",
    b"TAA   2\0",
    b"TAA 2   3\0",
];
static LBL_TEX_DETAIL: [&[u8]; 3] = [
    b"Full   1\0",
    b"-1 Level   2\0",
    b"-2 Levels   3\0",
];
static LBL_HDR_MODE: [&[u8]; 3] = [
    b"Auto   1\0",
    b"Off   2\0",
    b"On   3\0",
];
static LBL_HDR_TM: [&[u8]; 2] = [
    b"Title   1\0",
    b"PsychoV   2\0",
];
static LBL_INPUT: [&[u8]; 3] = [
    b"Auto   1\0",
    b"Controller   2\0",
    b"Mouse & KB   3\0",
];
static LBL_PROMPTS: [&[u8]; 4] = [
    b"Auto   1\0",
    b"Xbox   2\0",
    b"PlayStation   3\0",
    b"Keyboard   4\0",
];
static LBL_ICON_COLOR: [&[u8]; 4] = [
    b"White   1\0",
    b"Vice Pink   2\0",
    b"Cyan   3\0",
    b"Gold   4\0",
];
static LBL_PERF_HUD: [&[u8]; 6] = [
    b"Off   1\0",
    b"Mini   2\0",
    b"FPS   3\0",
    b"Frame Timing   4\0",
    b"Full   5\0",
    b"Ultra   6\0",
];
static LBL_PERF_CORNER: [&[u8]; 4] = [
    b"Top Left   1\0",
    b"Top Right   2\0",
    b"Bottom Left   3\0",
    b"Bottom Right   4\0",
];
static LBL_ICON_SIZE: [&[u8]; 3] = [
    b"Compact   1\0",
    b"Standard   2\0",
    b"Large   3\0",
];

struct CompactChoices {
    upscalers: Vec<UpscalerBackend>,
    upscaler_labels: Vec<&'static [u8]>,
    fg_backends: Vec<i32>,
    fg_labels: Vec<&'static [u8]>,
}

static COMPACT_CHOICES: OnceLock<CompactChoices> = OnceLock::new();

fn compact_choices() -> &'static CompactChoices {
    COMPACT_CHOICES.get_or_init(|| {
        let upscalers = gpu_caps::supported_upscalers();
        let upscaler_labels = upscalers
            .iter()
            .enumerate()
            .map(|(i, &b)| leak_cstr(format!("{}   {}", b.name(), i + 1)))
            .collect();

        let fg_backends = gpu_caps::supported_fg_backends();
        let fg_labels = fg_backends
            .iter()
            .enumerate()
            .map(|(i, &id)| {
                let short = config::frame_gen_backend_name(id);
                leak_cstr(format!("{short}   {}", i + 1))
            })
            .collect();

        CompactChoices {
            upscalers,
            upscaler_labels,
            fg_backends,
            fg_labels,
        }
    })
}

fn upscaler_compact_idx(backend_id: i32) -> i32 {
    let want = UpscalerBackend::from_i32(backend_id);
    compact_choices()
        .upscalers
        .iter()
        .position(|&b| b == want)
        .unwrap_or(0) as i32
}

fn fg_backend_compact_idx(fg_id: i32) -> i32 {
    compact_choices()
        .fg_backends
        .iter()
        .position(|&id| id == fg_id)
        .unwrap_or(0) as i32
}

static GAME_BASE: AtomicUsize = AtomicUsize::new(0);
static PENGVIN_PAGE_ACTIVE: AtomicBool = AtomicBool::new(false);
static SETTINGS_ACCEPT_APP: AtomicUsize = AtomicUsize::new(0);
static NATIVE_ACTION: Mutex<Option<SettingsAcceptTarget>> = Mutex::new(None);
static ACTIVE_TAB_ID: AtomicU32 = AtomicU32::new(0);
static PENDING_UI_REFRESH: AtomicBool = AtomicBool::new(false);
static REPOLL_PENDING: AtomicBool = AtomicBool::new(false);
static REPOLL_AFTER_TITLES: AtomicU32 = AtomicU32::new(0);
static REPOLL_SECOND_PASS: AtomicU32 = AtomicU32::new(0);
static PAGE_OPEN_COUNT: AtomicU64 = AtomicU64::new(0);
static BENCHMARK_ACCEPT_ROW_TRACED: AtomicBool = AtomicBool::new(false);

static ORIG_ON_EXIT: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_CTEXT_GET: AtomicUsize = AtomicUsize::new(0);
static ORIG_UIFLOW_TRIGGER: AtomicUsize = AtomicUsize::new(0);
static ORIG_POPULATE_TABS: AtomicUsize = AtomicUsize::new(0);
static ORIG_POPULATE_FOR_TAB: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESTORE_FOCUSED: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESTORE_ALL_UI: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESTORE_TAB_UI: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESTORE_ALL_CONFIRM: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESTORE_ALL: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESTORE_SINGLE: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ItemKind {
    Bool,
    Float,
    Int,
    Action,
}

/// Indexed by `vm + 0x1b70`, the focused 0-based row index.
static ACTIVE_TAB_ITEMS: Mutex<Vec<(u32, usize, ItemKind)>> = Mutex::new(Vec::new());

/// `row_container_node -> sid`; the node is the single-row container (`w >= 1200 && 80 <= h <= 220`), never the shared `SettingsList`.
static ROW_SID_MAP: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());

/// `(title_fwuiText_node, sid)` pairs: Scaleform calls `ApplyText` on row titles before layout sizes the containers, so `ROW_SID_MAP` resolves from these later.
static ROW_TITLE_NODES: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());

static mut VT_BASE_08: [usize; 5] = [0; 5];
static mut VT_BASE_10: [usize; 8] = [0; 8];
static mut VT_BOOL_MAIN: [usize; 10] = [0; 10];
static mut VT_BOOL_OBS: [usize; 2] = [0; 2];
static mut VT_FLOAT_MAIN: [usize; 10] = [0; 10];
static mut VT_FLOAT_OBS: [usize; 2] = [0; 2];
static mut VT_INT_MAIN: [usize; 10] = [0; 10];
static mut VT_INT_OBS: [usize; 2] = [0; 2];
static mut VT_ACTION_MAIN: [usize; 10] = [0; 10];

#[repr(C)]
struct SectionKey {
    hash: u32,
    sort_order: u32,
}

#[repr(C)]
struct SectionVec {
    cap: u32,
    count: u32,
    items: *mut *mut u8,
    title_hash: u32,
    sort_order: u32,
    has_visible: u8,
    _pad: [u8; 7],
}

#[repr(C)]
struct PengItemHeader {
    vt0: *const usize,      // +0x00
    vt08: *const usize,     // +0x08
    vt10: *const usize,     // +0x10
    priority: u32,          // +0x18
    title_hash: u32,        // +0x1c
    desc_hash: u32,         // +0x20
    preview_hash: u32,      // +0x24
    disabled_hash: u32,     // +0x28
    action_hash: u32,       // +0x2c
    extra_hash: u32,        // +0x30
    template_hash: u32,     // +0x34
    state: u8,              // +0x38 (0=normal, 1=disabled/greyed out, 2=hidden)
    cached_vis: u8,         // +0x39
    cached_enabled: u8,     // +0x3a
    _pad3b: [u8; 5],        // +0x3b..0x40
    /// +0x40..0x58: the native setting row's binding pointers, copied in by its constructor.
    /// visitor at `game+0x239b8d0`, taken when SettingsVM+0x370 is set, as it was from the pause
    /// menu): they must stay zero here. A setting ID at +0x40 crashed opening the page (read at `1 + 8`).
    _native40: [u64; 3],
    format_hash: u32,       // +0x58
    _pad5c: u32,            // +0x5c
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FwuiPath {
    ptr: *const u32,
    len: usize,
    data: [u32; 48],
    count: i32,
    _pad: u32,
}

impl Default for FwuiPath {
    fn default() -> Self {
        Self { ptr: std::ptr::null(), len: 0, data: [0; 48], count: 0, _pad: 0 }
    }
}

unsafe fn copy_fwui_path(src_addr: usize, dst: &mut FwuiPath) -> bool {
    if src_addr < 0x10000 {
        return false;
    }
    if src_addr == (dst as *const FwuiPath) as usize {
        dst.ptr = dst.data.as_ptr();
        return true;
    }
    let src = unsafe { &*(src_addr as *const FwuiPath) };
    let n = src.len.min(48);
    dst.data = [0; 48];
    if n > 0 && !src.ptr.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(src.ptr, dst.data.as_mut_ptr(), n); }
    }
    dst.len = n;
    dst.count = n as i32;
    dst.ptr = dst.data.as_ptr();
    true
}

#[repr(C)]
struct PengBoolItem {
    hdr: PengItemHeader,
    vt60: *const usize,
    value: u8,
    min: u8,
    max: u8,
    step: u8,
    val_minus_min: u8,
    max_minus_min: u8,
    _pad6e: [u8; 2],
    has_path: u8,
    _pad71: [u8; 7],
    saved_path: FwuiPath,
    /// PengVIn's own; kept past the native layout so the title never reads it.
    setting_id: u32,
}

#[repr(C)]
struct PengFloatItem {
    hdr: PengItemHeader,
    vt60: *const usize,
    value: f32,
    min: f32,
    max: f32,
    step: f32,
    val_minus_min: f32,
    max_minus_min: f32,
    has_path: u8,
    _pad81: [u8; 7],
    saved_path: FwuiPath,
    /// PengVIn's own; kept past the native layout so the title never reads it.
    setting_id: u32,
}

#[repr(C)]
struct PengIntItem {
    hdr: PengItemHeader,
    vt60: *const usize,
    value: i32,
    min: i32,
    max: i32,
    step: i32,
    val_minus_min: i32,
    max_minus_min: i32,
    has_path: u8,
    _pad81: [u8; 7],
    saved_path: FwuiPath,
    /// PengVIn's own; kept past the native layout so the title never reads it.
    setting_id: u32,
}

#[repr(C)]
struct PengActionItem {
    hdr: PengItemHeader,
}

const _: () = {
    assert!(std::mem::size_of::<PengItemHeader>() == 0x60);
    assert!(std::mem::offset_of!(PengItemHeader, _native40) == 0x40);
    assert!(std::mem::offset_of!(PengBoolItem, vt60) == 0x60);
    assert!(std::mem::offset_of!(PengBoolItem, value) == 0x68);
    assert!(std::mem::offset_of!(PengFloatItem, vt60) == 0x60);
    assert!(std::mem::offset_of!(PengFloatItem, value) == 0x68);
    assert!(std::mem::offset_of!(PengIntItem, vt60) == 0x60);
    assert!(std::mem::offset_of!(PengIntItem, value) == 0x68);
};

pub fn is_active() -> bool {
    PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire)
}

pub fn enter_pengvin_page() {
    SETTINGS_ACCEPT_APP.store(0, Ordering::Release);
    let opens = PAGE_OPEN_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    config::reload_if_changed_on_disk();
    draft::begin();
    PENGVIN_PAGE_ACTIVE.store(true, Ordering::SeqCst);
    pengvin_hle::capture_settings_accept(Some(capture_focused_action));
    REPOLL_PENDING.store(true, Ordering::Release);
    REPOLL_AFTER_TITLES.store(0, Ordering::Release);
    super::theme::sync_background_tint(true);
    super::log(&format!(
        "[PengVIn] Entering PengVIn page (open #{opens}; {})",
        config::summary()
    ));
}

/// The setting of a row by its title: the stepper rows, whose values get labels, and the Frame Rate Limit slider,
/// whose top end does.
fn title_to_stepper_sid(s: &str) -> Option<u32> {
    match s {
        "Window Mode" => Some(SID_WIN_MODE),
        "Aspect Ratio" => Some(SID_ASPECT_RATIO),
        "Output Resolution" => Some(SID_OUT_RES),
        "Frame Rate Limit" => Some(SID_FPS_CAP),
        "Upscaling Method" => Some(SID_UPS_ACTIVE),
        "Upscaler Quality" => Some(SID_UPS_QUAL),
        "DLSS Model Preset" => Some(SID_DLSS_PRESET),
        "Multiplier" => Some(SID_FG_MODE),
        "Frame Generation" => Some(SID_FG_BACKEND),
        "NVIDIA Reflex Low Latency" => Some(SID_REFLEX),
        "Low Latency" => Some(SID_FRAME_START),
        "Anti-Aliasing" | "Anti-Aliasing (TAA)" => Some(SID_TAA),
        "Texture Detail" => Some(SID_TEX_DETAIL),
        "HDR Output" => Some(SID_HDR_MODE),
        "HDR Tonemapper" => Some(SID_HDR_TM),
        "Input Method" => Some(SID_INPUT),
        "Button Prompt Icons" => Some(SID_PROMPTS),
        "Icon Color Tint" => Some(SID_ICON_COLOR),
        "Icon Size Preset" => Some(SID_ICON_SIZE),
        "Performance Overlay" => Some(SID_PERF_HUD),
        "Overlay Corner" => Some(SID_PERF_CORNER),
        _ => None,
    }
}

fn lookup_stepper_label(sid: u32, num_1based: usize) -> Option<&'static [u8]> {
    let idx = num_1based.checked_sub(1)?;
    if sid == SID_UPS_ACTIVE {
        return compact_choices().upscaler_labels.get(idx).copied();
    }
    if sid == SID_FG_BACKEND {
        return compact_choices().fg_labels.get(idx).copied();
    }
    if sid == SID_OUT_RES {
        return config::output_res_label(idx as i32);
    }
    let slice: &[&[u8]] = match sid {
        SID_WIN_MODE => &LBL_WIN_MODE,
        SID_ASPECT_RATIO => &LBL_ASPECT_RATIO,
        SID_UPS_QUAL => quality_labels(),
        SID_DLSS_PRESET => &LBL_DLSS_PRESET,
        SID_FG_MODE => &LBL_FG_MODE,
        SID_REFLEX => &LBL_REFLEX,
        SID_FRAME_START => &LBL_FRAME_START,
        SID_TAA => &LBL_TAA,
        SID_TEX_DETAIL => &LBL_TEX_DETAIL,
        SID_HDR_MODE => &LBL_HDR_MODE,
        SID_HDR_TM => &LBL_HDR_TM,
        SID_INPUT => &LBL_INPUT,
        SID_PROMPTS => &LBL_PROMPTS,
        SID_ICON_COLOR => &LBL_ICON_COLOR,
        SID_ICON_SIZE => &LBL_ICON_SIZE,
        SID_PERF_HUD => &LBL_PERF_HUD,
        SID_PERF_CORNER => &LBL_PERF_CORNER,
        _ => return None,
    };
    slice.get(idx).copied()
}

fn is_stepper_numerator(node: usize) -> bool {
    let Some(parent) = read64(node + 0x70) else { return false };
    if parent < 0x10000 {
        return false;
    }
    let nch = read32(parent + 0x16c).unwrap_or(0);
    let ch = read64(parent + 0x170).unwrap_or(0);
    if nch < 3 || ch < 0x10000 {
        return false;
    }
    if read64(ch).unwrap_or(0) != node {
        return false;
    }
    let c1 = read64(ch + 8).unwrap_or(0);
    let c2 = read64(ch + 16).unwrap_or(0);
    let vt1 = read64(c1).and_then(rva_if_image).unwrap_or(0);
    let vt2 = read64(c2).and_then(rva_if_image).unwrap_or(0);
    vt1 == VT_FWUI_TEXT_RVA && vt2 == VT_FWUI_TEXT_RVA
}

/// Stops before the shared `SettingsList` (`h > 220`) so two rows never share a key in `ROW_SID_MAP`.
fn find_exact_row_node(node: usize) -> Option<usize> {
    let base = GAME_BASE.load(Ordering::Relaxed);
    if base == 0 || node < 0x10000 {
        return None;
    }
    let get_sz: extern "win64" fn(usize) -> *const [f32; 2] =
        unsafe { std::mem::transmute(base + FN_GET_LAYOUT_SIZE_RVA) };
    let mut cur = node;
    for _ in 0..12 {
        let p = read64(cur + 0x70)?;
        if p < 0x10000 || p == cur {
            break;
        }
        let sz_ptr = get_sz(p);
        if !sz_ptr.is_null() {
            let sz = unsafe { *sz_ptr };
            if sz[0] >= 1200.0 && (80.0..=220.0).contains(&sz[1]) {
                return Some(p);
            }
            if sz[1] > 260.0 {
                break;
            }
        }
        cur = p;
    }
    None
}

fn row_ancestors_of(node: usize) -> ([usize; 8], usize) {
    let base = GAME_BASE.load(Ordering::Relaxed);
    let get_sz: Option<extern "win64" fn(usize) -> *const [f32; 2]> = if base != 0 {
        Some(unsafe { std::mem::transmute::<usize, extern "win64" fn(usize) -> *const [f32; 2]>(base + FN_GET_LAYOUT_SIZE_RVA) })
    } else {
        None
    };
    let mut out = [0usize; 8];
    let mut len = 0usize;
    let mut cur = node;
    for _ in 0..8 {
        let Some(p) = read64(cur + 0x70) else { break };
        if p < 0x10000 || p == cur {
            break;
        }
        if let Some(f) = get_sz {
            let sz_ptr = f(p);
            if !sz_ptr.is_null() {
                let sz = unsafe { *sz_ptr };
                if sz[1] > 260.0 {
                    break;
                }
            }
        }
        out[len] = p;
        len += 1;
        cur = p;
    }
    (out, len)
}

fn resolve_pending_title_rows() {
    let titles: Vec<(usize, u32)> = ROW_TITLE_NODES
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default();
    if titles.is_empty() {
        return;
    }
    for (tnode, sid) in titles {
        if let Some(row) = find_exact_row_node(tnode)
            && let Ok(mut map) = ROW_SID_MAP.lock() {
                if let Some(e) = map.iter_mut().find(|e| e.0 == row) {
                    e.1 = sid;
                } else {
                    if map.len() >= 128 {
                        map.drain(0..32);
                    }
                    map.push((row, sid));
                }
            }
    }
}

/// Needs at least 2 distinct row titles registered, so a shared multi-row container is ambiguous rather than a wrong label.
fn find_row_sid_by_lca(num_node: usize) -> Option<u32> {
    let titles: Vec<(usize, u32)> = ROW_TITLE_NODES
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default();
    if titles.len() < 2 {
        return None;
    }
    let first_sid = titles[0].1;
    if !titles.iter().any(|t| t.1 != first_sid) {
        return None;
    }
    let (num_anc, num_len) = row_ancestors_of(num_node);
    for &cand in &num_anc[..num_len.min(5)] {
        let mut matched_sid: Option<u32> = None;
        let mut ambiguous = false;
        for &(tnode, sid) in &titles {
            let (t_anc, t_len) = row_ancestors_of(tnode);
            if t_anc[..t_len.min(5)].contains(&cand) {
                if let Some(prev) = matched_sid {
                    if prev != sid {
                        ambiguous = true;
                        break;
                    }
                } else {
                    matched_sid = Some(sid);
                }
            }
        }
        if ambiguous {
            return None;
        }
        if let Some(sid) = matched_sid {
            return Some(sid);
        }
    }
    None
}

pub fn override_choice_text(node: usize, text_addr: usize) -> Option<&'static [u8]> {
    if !PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) || node < 0x10000 || text_addr < 0x10000 {
        return None;
    }
    let b = sys::peek(text_addr, 48)?;
    let len = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    let s = std::str::from_utf8(&b[..len]).ok()?.trim();
    if s.is_empty() {
        return None;
    }

    if s == "Run benchmark"
        && tracing::enabled!(target: "pengvin_menu", tracing::Level::DEBUG)
        && !BENCHMARK_ACCEPT_ROW_TRACED.load(Ordering::Relaxed)
        && let Some(row) = find_exact_row_node(node)
        && !BENCHMARK_ACCEPT_ROW_TRACED.swap(true, Ordering::Relaxed)
    {
        super::menu::trace_row_accept_behavior(row);
    }

    if let Some(sid) = title_to_stepper_sid(s) {
        if let Ok(mut titles) = ROW_TITLE_NODES.lock() {
            if let Some(e) = titles.iter_mut().find(|e| e.0 == node) {
                e.1 = sid;
            } else {
                if titles.len() >= 128 {
                    titles.drain(0..32);
                }
                titles.push((node, sid));
            }
        }
        if let Some(row) = find_exact_row_node(node)
            && let Ok(mut map) = ROW_SID_MAP.lock() {
                if let Some(e) = map.iter_mut().find(|e| e.0 == row) {
                    e.1 = sid;
                } else {
                    if map.len() >= 128 {
                        map.drain(0..32);
                    }
                    map.push((row, sid));
                }
            }
        if REPOLL_PENDING.load(Ordering::Acquire) {
            REPOLL_AFTER_TITLES.store(1, Ordering::Release);
        }
        return None;
    }

    // The Frame Rate Limit slider's step past 240 FPS is no cap of ours: it shows as Off, not as 245. The value column
    // is about 3 digits wide, so the word is short.
    if let Ok(fps) = s.parse::<f32>()
        && (shared::FPS_UNCAPPED - 0.5..shared::FPS_UNCAPPED + 0.5).contains(&fps)
        && row_sid(node) == Some(SID_FPS_CAP)
    {
        return Some(b"Off\0");
    }

    let num: usize = s.parse().ok()?;
    if !(1..=16).contains(&num) || !is_stepper_numerator(node) {
        return None;
    }
    lookup_stepper_label(row_sid(node)?, num)
}

/// The setting of the row `node` is in, from the row titles seen so far.
fn row_sid(node: usize) -> Option<u32> {
    resolve_pending_title_rows();
    if let Some(row) = find_exact_row_node(node)
        && let Ok(map) = ROW_SID_MAP.lock()
        && let Some(&(_, sid)) = map.iter().find(|e| e.0 == row)
    {
        return Some(sid);
    }
    find_row_sid_by_lca(node)
}

fn benchmark_state() -> BenchmarkAvailability {
    let reason = if let Some(why) = crate::benchmark::cli::blocker(crate::settings::get()) {
        why
    } else if !crate::title::depth_of_field_active() || !crate::settings::get().display.depth_of_field {
        "Enable Depth of Field and restart before benchmarking."
    } else if draft::picked_view_distance() {
        "Restart after changing View Distance before benchmarking."
    } else if draft::upscaling_changed() {
        "Restore the original upscaler and quality before benchmarking."
    } else if draft::display_changed() {
        "Restore window mode, VSync, frame rate and low latency before benchmarking."
    } else {
        return benchmark_availability();
    };
    BenchmarkAvailability::Unavailable(reason.to_owned())
}

fn handle_action_hash(h: u32) -> bool {
    match h {
        ACT_RUN_BENCHMARK => {
            let active = is_active();
            let pause_open = super::menu::pause_is_open();
            if active && pause_open && matches!(benchmark_state(), BenchmarkAvailability::Available) {
                tracing::info!(target: "pengvin_menu", active, pause_open, "Pause menu: Run benchmark selected");
                pengvin_hle::dismiss_benchmark_pause(|| {
                    is_active() || super::menu::pause_is_open()
                });
            } else {
                tracing::warn!(target: "pengvin_menu", active, pause_open, "Pause menu: Run benchmark reached the handler but was ignored");
            }
            true
        }
        ACT_SAVE_NOW => {
            config::mark_dirty();
            true
        }
        ACT_RESET_DEFAULTS => {
            draft::reset_defaults();
            PENDING_UI_REFRESH.store(true, Ordering::SeqCst);
            super::log("[PengVIn] Reset PengVIn defaults on close");
            true
        }
        ACT_CAPTURE => {
            pengvin_gpu::light::toggle();
            true
        }
        ACT_LOG_DIAG => {
            let base = GAME_BASE.load(Ordering::Relaxed);
            let opens = PAGE_OPEN_COUNT.load(Ordering::Relaxed);
            let (unfoc, foc) = super::icon::icon_nodes();
            let caps = gpu_caps::get();
            let (bw, bh) = super::engine::boot_output_size();
            super::log(&format!(
                "[PengVIn] Diagnostics: v{} ({}@{} r{}) base={base:#x} opens={opens} boot_res={bw}x{bh} gpu={:?} (pci={:04x}:{:04x} tensor_cores={} rdna={:?} dlss_ver={}) icons=({unfoc:#x},{foc:#x}) ini={} | {}",
                env!("CARGO_PKG_VERSION"),
                GIT_BRANCH,
                GIT_HASH,
                GIT_COUNT,
                caps.adapter_name,
                caps.card.vendor,
                caps.card.device,
                caps.tensor_cores,
                caps.amd_rdna,
                gpu_caps::dlss_version_str(),
                config::ini_path().display(),
                config::summary()
            ));
            true
        }
        _ => false,
    }
}

#[inline]
unsafe fn push_bool(cached: *mut u8, val: u8, path: usize, prop_hash: u32) {
    let base = GAME_BASE.load(Ordering::Relaxed);
    let f: extern "win64" fn(*mut u8, u8, usize, u32) =
        unsafe { std::mem::transmute(base + FN_PUSH_BOOL_RVA) };
    f(cached, val, path, prop_hash);
}

#[inline]
unsafe fn push_int(cached: *mut i32, val: i32, path: usize, prop_hash: u32) {
    let base = GAME_BASE.load(Ordering::Relaxed);
    let f: extern "win64" fn(*mut i32, i32, usize, u32) =
        unsafe { std::mem::transmute(base + FN_PUSH_INT_RVA) };
    f(cached, val, path, prop_hash);
}

#[inline]
unsafe fn push_float(cached: *mut f32, val: f32, path: usize, prop_hash: u32) {
    let base = GAME_BASE.load(Ordering::Relaxed);
    let f: extern "win64" fn(*mut f32, f32, usize, u32) =
        unsafe { std::mem::transmute(base + FN_PUSH_FLOAT_RVA) };
    f(cached, val, path, prop_hash);
}

unsafe extern "win64" fn noop_dtor(this: usize, _flags: u32) -> usize { this }
unsafe extern "win64" fn noop_sync(_this: usize) {}

unsafe extern "win64" fn eval_visibility(this: *mut PengItemHeader) -> u8 {
    let st = unsafe { (*this).state };
    u8::from(st != 2)
}

unsafe extern "win64" fn dtor_bool(this: *mut PengBoolItem, flags: u32) -> *mut PengBoolItem {
    if (flags & 1) != 0 && !this.is_null() { unsafe { drop(Box::from_raw(this)) }; }
    this
}
unsafe extern "win64" fn dtor_float(this: *mut PengFloatItem, flags: u32) -> *mut PengFloatItem {
    if (flags & 1) != 0 && !this.is_null() { unsafe { drop(Box::from_raw(this)) }; }
    this
}
unsafe extern "win64" fn dtor_int(this: *mut PengIntItem, flags: u32) -> *mut PengIntItem {
    if (flags & 1) != 0 && !this.is_null() { unsafe { drop(Box::from_raw(this)) }; }
    this
}
unsafe extern "win64" fn dtor_action(this: *mut PengActionItem, flags: u32) -> *mut PengActionItem {
    if (flags & 1) != 0 && !this.is_null() { unsafe { drop(Box::from_raw(this)) }; }
    this
}

unsafe extern "win64" fn push_binding_bool(this: *mut PengBoolItem, path: usize) {
    unsafe {
        let item = &mut *this;
        if copy_fwui_path(path, &mut item.saved_path) {
            item.has_path = 1;
        }
        let val = match item.setting_id {
            SID_VSYNC => u8::from(draft::vsync_enabled()),
            SID_MBLUR => u8::from(draft::motion_blur()),
            SID_VIGNETTE => u8::from(draft::vignette()),
            SID_DOF => u8::from(draft::depth_of_field()),
            SID_HEAT_HAZE => u8::from(draft::heat_haze()),
            SID_INV_Y => u8::from(draft::mouse_invert_y()),
            SID_ADAPTIVE_TRIGGERS => u8::from(draft::adaptive_triggers()),
            SID_RED_BG => u8::from(draft::red_background_tint()),
            SID_SOLID_ICON => u8::from(draft::solid_unfocused_icon()),
            SID_VERBOSE => u8::from(draft::verbose_logging()),
            _ => item.value,
        };
        let en = u8::from(item.hdr.state != 1);
        push_bool(&mut item.hdr.cached_enabled, en, path, PROP_ENABLED);
        push_bool(&mut item.hdr.cached_vis, en, path, PROP_ENABLED_VIS);
        push_bool(&mut item.value, val, path, PROP_VALUE);
        let vmin = u8::from(item.value != item.min);
        push_bool(&mut item.val_minus_min, vmin, path, PROP_VAL_MINUS_MIN);
        let mmax = u8::from(item.max.max(item.value) != item.min);
        push_bool(&mut item.max_minus_min, mmax, path, PROP_MAX_MINUS_MIN);
    }
}

unsafe extern "win64" fn push_binding_float(this: *mut PengFloatItem, path: usize) {
    unsafe {
        let item = &mut *this;
        if copy_fwui_path(path, &mut item.saved_path) {
            item.has_path = 1;
        }
        let val = match item.setting_id {
            SID_GAMMA => draft::gamma(),
            SID_FOV => draft::fov_scale(),
            SID_HUD => draft::hud_scale(),
            SID_SHARPNESS => draft::upscaler_sharpness(),
            SID_MBLUR_SCALE => draft::motion_blur_scale(),
            SID_VIEW_DIST => draft::view_distance(),
            SID_HDR_PEAK => draft::hdr_peak_nits(),
            SID_FPS_CAP => draft::frame_rate_fps(),
            SID_STROKE_W => draft::icon_stroke_width(),
            SID_OPACITY => draft::icon_opacity(),
            SID_PERF_SCALE => draft::perf_hud_scale(),
            SID_PERF_ALPHA => draft::opacity(),
            SID_PERF_BACKGROUND => draft::perf_hud_background(),
            _ => item.value,
        };
        let en = u8::from(item.hdr.state != 1);
        push_bool(&mut item.hdr.cached_enabled, en, path, PROP_ENABLED);
        push_bool(&mut item.hdr.cached_vis, en, path, PROP_ENABLED_VIS);
        push_float(&mut item.value, val, path, PROP_VALUE);
        let vmin = item.value - item.min;
        push_float(&mut item.val_minus_min, vmin, path, PROP_VAL_MINUS_MIN);
        let mmax = item.max.max(item.value) - item.min;
        push_float(&mut item.max_minus_min, mmax, path, PROP_MAX_MINUS_MIN);
    }
}

unsafe extern "win64" fn push_binding_int(this: *mut PengIntItem, path: usize) {
    unsafe {
        let item = &mut *this;
        if copy_fwui_path(path, &mut item.saved_path) {
            item.has_path = 1;
        }
        let val = match item.setting_id {
            SID_WIN_MODE => draft::window_mode(),
            SID_ASPECT_RATIO => draft::aspect_ratio(),
            SID_MINIMAP_ZOOM => draft::minimap_zoom(),
            SID_OUT_RES => draft::output_res_preset(),
            SID_UPS_ACTIVE => upscaler_compact_idx(draft::upscaler_backend()),
            SID_UPS_QUAL => draft::quality(),
            SID_DLSS_PRESET => draft::dlss_preset(),
            SID_FG_MODE => draft::multiplier(),
            SID_FG_BACKEND => fg_backend_compact_idx(draft::generation()),
            SID_REFLEX => draft::reflex_mode(),
            SID_FRAME_START => draft::frame_start(),
            SID_TAA => draft::taa_mode(),
            SID_TEX_DETAIL => draft::texture_detail(),
            SID_HDR_MODE => draft::hdr_mode(),
            SID_HDR_TM => draft::hdr_tonemapper(),
            SID_INPUT => draft::input_method(),
            SID_PROMPTS => draft::prompt_style(),
            SID_ICON_COLOR => draft::icon_color(),
            SID_ICON_SIZE => draft::icon_size_preset(),
            SID_PERF_HUD => draft::perf_hud(),
            SID_PERF_CORNER => draft::perf_hud_corner(),
            _ => item.value,
        };
        let val = val.clamp(item.min, item.max);
        let en = u8::from(item.hdr.state != 1);
        push_bool(&mut item.hdr.cached_enabled, en, path, PROP_ENABLED);
        push_bool(&mut item.hdr.cached_vis, en, path, PROP_ENABLED_VIS);
        push_int(&mut item.value, val, path, PROP_VALUE);
        let vmin = item.value - item.min;
        push_int(&mut item.val_minus_min, vmin, path, PROP_VAL_MINUS_MIN);
        let mmax = item.max.max(item.value) - item.min;
        push_int(&mut item.max_minus_min, mmax, path, PROP_MAX_MINUS_MIN);
    }
}

unsafe extern "win64" fn push_binding_action(this: *mut PengActionItem, path: usize) {
    unsafe {
        let item = &mut *this;
        let en = u8::from(item.hdr.state != 1);
        push_bool(&mut item.hdr.cached_vis, en, path, PROP_ENABLED_VIS);
        push_bool(&mut item.hdr.cached_enabled, en, path, PROP_ENABLED);
    }
}

unsafe extern "win64" fn on_changed_bool(obs_at_60: usize) {
    let item = unsafe { &mut *(obs_at_60.wrapping_sub(0x60) as *mut PengBoolItem) };
    if !is_active() || item.hdr.state == 1 {
        return;
    }
    let v = item.value != 0;
    if item.has_path != 0 {
        item.saved_path.ptr = item.saved_path.data.as_ptr();
        let path_ptr = (&item.saved_path as *const FwuiPath) as usize;
        let vmin = u8::from(item.value != item.min);
        unsafe { push_bool(&mut item.val_minus_min, vmin, path_ptr, PROP_VAL_MINUS_MIN) };
    }
    let name = match item.setting_id {
        SID_VSYNC => { draft::set_vsync_enabled(v); "VSync" }
        SID_MBLUR => {
            draft::set_motion_blur(v);
            sync_dependent_rows_in_place();
            "Motion Blur"
        }
        SID_VIGNETTE => { draft::set_vignette(v); "Vignette" }
        SID_DOF => { draft::set_depth_of_field(v); "Depth of Field" }
        SID_HEAT_HAZE => { draft::set_heat_haze(v); "Heat Haze" }
        SID_INV_Y => { draft::set_mouse_invert_y(v); "Mouse Invert Y" }
        SID_ADAPTIVE_TRIGGERS => { draft::set_adaptive_triggers(v); "Adaptive Triggers" }
        SID_RED_BG => { draft::set_red_background_tint(v); "Red Background Filter" }
        SID_SOLID_ICON => { draft::set_solid_unfocused_icon(v); "Solid Unfocused Icon" }
        SID_VERBOSE => { draft::set_verbose_logging(v); "Verbose Event Logging" }
        _ => "Toggle",
    };
    super::log(&format!("[PengVIn] Setting changed: {name} = {}", if v { "ON" } else { "OFF" }));
}

unsafe extern "win64" fn on_changed_float(obs_at_60: usize) {
    let item = unsafe { &mut *(obs_at_60.wrapping_sub(0x60) as *mut PengFloatItem) };
    if !is_active() || item.hdr.state == 1 {
        return;
    }
    let v = item.value;
    if item.has_path != 0 {
        item.saved_path.ptr = item.saved_path.data.as_ptr();
        let path_ptr = (&item.saved_path as *const FwuiPath) as usize;
        let vmin = v - item.min;
        unsafe { push_float(&mut item.val_minus_min, vmin, path_ptr, PROP_VAL_MINUS_MIN) };
    }
    let name = match item.setting_id {
        SID_GAMMA => { draft::set_gamma(v); "Gamma" }
        SID_FOV => { draft::set_fov_scale(v); "Player FOV Scale" }
        SID_HUD => { draft::set_hud_scale(v); "HUD and Minimap Size" }
        SID_SHARPNESS => { draft::set_upscaler_sharpness(v); "Upscaler Sharpness" }
        SID_MBLUR_SCALE => { draft::set_motion_blur_scale(v); "Motion Blur Intensity" }
        SID_VIEW_DIST => { draft::set_view_distance(v); "View Distance" }
        SID_HDR_PEAK => { draft::set_hdr_peak_nits(v); "HDR Peak Brightness" }
        SID_FPS_CAP => {
            draft::set_frame_rate_fps(v);
            super::log(&format!("[PengVIn] Setting changed: Frame Rate Limit = {}", shared::rate_name(draft::frame_rate_interval())));
            return;
        }
        SID_STROKE_W => { draft::set_icon_stroke_width(v); "Icon Stroke Width" }
        SID_OPACITY => { draft::set_icon_opacity(v); "Icon Opacity" }
        SID_PERF_SCALE => { draft::set_perf_hud_scale(v); "Overlay Size" }
        SID_PERF_ALPHA => { draft::set_perf_hud_alpha(v); "Overlay Opacity" }
        SID_PERF_BACKGROUND => { draft::set_perf_hud_background(v); "Overlay Background Opacity" }
        _ => "Slider",
    };
    super::log(&format!("[PengVIn] Setting changed: {name} = {v:.2}"));
}

unsafe extern "win64" fn on_changed_int(obs_at_60: usize) {
    let item = unsafe { &mut *(obs_at_60.wrapping_sub(0x60) as *mut PengIntItem) };
    if !is_active() || item.hdr.state == 1 {
        return;
    }
    let v = item.value.clamp(item.min, item.max);

    if item.has_path != 0 {
        item.saved_path.ptr = item.saved_path.data.as_ptr();
        let path_ptr = (&item.saved_path as *const FwuiPath) as usize;
        let vmin = v - item.min;
        unsafe {
            push_int(&mut item.val_minus_min, vmin, path_ptr, PROP_VAL_MINUS_MIN);
        }
    }

    match item.setting_id {
        SID_WIN_MODE => {
            draft::set_window_mode(v);
            super::log(&format!("[PengVIn] Setting changed: Window Mode = {}", super::display::mode_name(v)));
        }
        SID_ASPECT_RATIO => {
            draft::set_aspect_ratio(v);
            super::log(&format!("[PengVIn] Setting changed: Aspect Ratio = {}", config::aspect_ratio_name(v)));
        }
        SID_MINIMAP_ZOOM => {
            draft::set_minimap_zoom(v);
            super::log(&format!("[PengVIn] Setting changed: Minimap Zoom = {v}"));
        }
        SID_OUT_RES => {
            if config::output_res_value(v).is_some() {
                draft::set_output_res_preset(v);
            } else {
                draft::reset_single(SID_OUT_RES);
            }
            super::log(&format!("[PengVIn] Setting changed: Output Resolution = {}", config::output_res_name(v)));
        }
        SID_UPS_ACTIVE => {
            let cc = compact_choices();
            let backend = cc.upscalers.get(v as usize).copied().unwrap_or(UpscalerBackend::Native);
            draft::set_upscaler_backend(backend as i32);
            sync_dependent_rows_in_place();
            super::log(&format!("[PengVIn] Setting changed: Upscaling Method = {}", backend.name()));
        }
        SID_UPS_QUAL => {
            draft::set_upscaler_quality(v);
            super::log(&format!("[PengVIn] Setting changed: Upscaler Quality = {}", config::quality_name(draft::upscaler_backend(), v)));
        }
        SID_DLSS_PRESET => {
            draft::set_dlss_preset(v);
            super::log(&format!("[PengVIn] Setting changed: DLSS Model Preset = {}", config::dlss_preset_name(v)));
        }
        SID_FG_MODE => {
            draft::set_frame_gen_mode(v);
            super::log(&format!("[PengVIn] Setting changed: Multiplier = {}", config::frame_gen_mode_name(v)));
        }
        SID_FG_BACKEND => {
            let cc = compact_choices();
            let fg_id = cc.fg_backends.get(v as usize).copied().unwrap_or(0);
            draft::set_frame_gen_backend(fg_id);
            sync_dependent_rows_in_place();
            super::log(&format!("[PengVIn] Setting changed: Frame Generation = {}", config::frame_gen_backend_name(fg_id)));
        }
        SID_REFLEX => {
            draft::set_reflex_mode(v);
            super::log(&format!("[PengVIn] Setting changed: NVIDIA Reflex = {}", config::reflex_mode_name(v)));
        }
        SID_FRAME_START => {
            draft::set_frame_start(v);
            super::log(&format!("[PengVIn] Setting changed: Low Latency = {}", config::frame_start_name(v)));
        }
        SID_TAA => {
            draft::set_taa_mode(v);
            super::log(&format!("[PengVIn] Setting changed: Anti-Aliasing = {}", config::taa_mode_name(v)));
        }
        SID_TEX_DETAIL => {
            draft::set_texture_detail(v);
            super::log(&format!("[PengVIn] Setting changed: Texture Detail = {v}"));
        }
        SID_HDR_MODE => {
            draft::set_hdr_mode(v);
            super::log(&format!("[PengVIn] Setting changed: HDR Mode = {v}"));
        }
        SID_HDR_TM => {
            draft::set_hdr_tonemapper(v);
            super::log(&format!("[PengVIn] Setting changed: HDR Tonemapper = {v}"));
        }
        SID_INPUT => {
            draft::set_input_method(v);
            super::log(&format!("[PengVIn] Setting changed: Input Method = {v}"));
        }
        SID_PROMPTS => {
            draft::set_prompt_style(v);
            super::log(&format!("[PengVIn] Setting changed: Button Prompts = {v}"));
        }
        SID_ICON_COLOR => {
            draft::set_icon_color(v);
            super::log(&format!("[PengVIn] Setting changed: Icon Color Tint = {}", config::icon_color_name(v)));
        }
        SID_ICON_SIZE => {
            draft::set_icon_size_preset(v);
            super::log(&format!("[PengVIn] Setting changed: Icon Size Preset = {}", config::icon_size_name(v)));
        }
        SID_PERF_HUD => {
            draft::set_perf_hud(v);
            sync_dependent_rows_in_place();
            super::log(&format!("[PengVIn] Setting changed: Performance Overlay = {}", config::perf_hud_name(v)));
        }
        SID_PERF_CORNER => {
            draft::set_perf_hud_corner(v);
            super::log(&format!("[PengVIn] Setting changed: Overlay Corner = {}", config::perf_hud_corner_name(v)));
        }
        _ => {}
    }
}

// `cached_*`, `value`, `val_minus_min` and `max_minus_min` start as sentinels so the first `push_binding_*` always diffs.

#[allow(clippy::too_many_arguments)]
fn make_header(
    vt0: *const usize,
    priority: u32,
    title_hash: u32,
    desc_hash: u32,
    preview_hash: u32,
    disabled_hash: u32,
    template_hash: u32,
    format_hash: u32,
    disabled: bool,
) -> PengItemHeader {
    PengItemHeader {
        vt0,
        vt08: (&raw const VT_BASE_08) as *const usize,
        vt10: (&raw const VT_BASE_10) as *const usize,
        priority,
        title_hash,
        desc_hash,
        preview_hash,
        disabled_hash: if disabled { disabled_hash } else { 0 },
        action_hash: 0,
        extra_hash: 0,
        template_hash,
        state: u8::from(disabled),
        cached_vis: u8::from(!disabled),
        cached_enabled: u8::from(!disabled),
        _pad3b: [0; 5],
        _native40: [0; 3],
        format_hash,
        _pad5c: 0,
    }
}

fn new_bool_item(
    priority: u32,
    title: u32,
    desc: u32,
    sid: u32,
    init: bool,
    disabled: bool,
    disabled_reason: u32,
) -> *mut u8 {
    let v = u8::from(init);
    let b = Box::new(PengBoolItem {
        hdr: make_header(
            (&raw const VT_BOOL_MAIN) as *const usize,
            priority, title, desc, 0, disabled_reason, TPL_BOOL, FMT_BOOL_ON_OFF, disabled,
        ),
        vt60: (&raw const VT_BOOL_OBS) as *const usize,
        value: v, min: 0, max: 1, step: 1, val_minus_min: v, max_minus_min: 1,
        _pad6e: [0; 2], has_path: 0, _pad71: [0; 7], saved_path: FwuiPath::default(),
        setting_id: sid,
    });
    Box::into_raw(b) as *mut u8
}

#[allow(clippy::too_many_arguments)]
fn new_float_item(
    priority: u32,
    title: u32,
    desc: u32,
    sid: u32,
    val: f32,
    min: f32,
    max: f32,
    step: f32,
    disabled: bool,
    disabled_reason: u32,
) -> *mut u8 {
    let b = Box::new(PengFloatItem {
        hdr: make_header(
            (&raw const VT_FLOAT_MAIN) as *const usize,
            priority, title, desc, 0, disabled_reason, TPL_FLOAT, FMT_FLOAT_STD, disabled,
        ),
        vt60: (&raw const VT_FLOAT_OBS) as *const usize,
        value: val, min, max, step,
        val_minus_min: val - min, max_minus_min: max - min,
        has_path: 0, _pad81: [0; 7], saved_path: FwuiPath::default(),
        setting_id: sid,
    });
    Box::into_raw(b) as *mut u8
}

#[allow(clippy::too_many_arguments)]
fn new_int_item(
    priority: u32,
    title: u32,
    desc: u32,
    sid: u32,
    val: i32,
    min: i32,
    max: i32,
    step: i32,
    disabled: bool,
    disabled_reason: u32,
) -> *mut u8 {
    let b = Box::new(PengIntItem {
        hdr: make_header(
            (&raw const VT_INT_MAIN) as *const usize,
            priority, title, desc, 0, disabled_reason, TPL_INT, 0, disabled,
        ),
        vt60: (&raw const VT_INT_OBS) as *const usize,
        value: val, min, max, step,
        val_minus_min: val - min, max_minus_min: max - min,
        has_path: 0, _pad81: [0; 7], saved_path: FwuiPath::default(),
        setting_id: sid,
    });
    Box::into_raw(b) as *mut u8
}

fn new_action_item(
    priority: u32,
    title: u32,
    desc: u32,
    action_hash: u32,
    disabled_reason: Option<u32>,
) -> *mut u8 {
    let preview_hash = if action_hash == ACT_RUN_BENCHMARK {
        0
    } else {
        action_hash
    };
    let mut hdr = make_header(
        (&raw const VT_ACTION_MAIN) as *const usize,
        priority,
        title,
        desc,
        preview_hash,
        disabled_reason.unwrap_or_default(),
        TPL_ACTION,
        0,
        disabled_reason.is_some(),
    );
    if disabled_reason.is_none() {
        hdr.action_hash = action_hash;
    }
    Box::into_raw(Box::new(PengActionItem { hdr })) as *mut u8
}

static BENCHMARK_REASONS: Mutex<Vec<CString>> = Mutex::new(Vec::new());

fn benchmark_reason_hash(why: String) -> u32 {
    let Ok(reason) = CString::new(why) else {
        return H_DIS_BENCHMARK;
    };
    // Keep strings allocated because the native view can retain the CText pointer.
    let mut reasons = BENCHMARK_REASONS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(index) = reasons.iter().position(|existing| existing == &reason) {
        return H_BENCHMARK_REASON_BASE + index as u32;
    }
    let Ok(index) = u16::try_from(reasons.len()) else {
        return H_DIS_BENCHMARK;
    };
    reasons.push(reason);
    H_BENCHMARK_REASON_BASE + u32::from(index)
}

fn benchmark_reason_text(hash: u32) -> Option<*const u8> {
    let index = hash.checked_sub(H_BENCHMARK_REASON_BASE)?;
    let reasons = BENCHMARK_REASONS.lock().unwrap_or_else(|e| e.into_inner());
    reasons.get(index as usize).map(|reason| reason.as_ptr().cast())
}

fn new_benchmark_item(availability: BenchmarkAvailability) -> *mut u8 {
    let (disabled_reason, reason) = match availability {
        BenchmarkAvailability::Available => (None, None),
        BenchmarkAvailability::Unavailable(why) => (Some(benchmark_reason_hash(why.clone())), Some(why)),
    };
    let item = new_action_item(
        1000,
        H_OPT_RUN_BENCHMARK,
        disabled_reason.unwrap_or(H_DESC_RUN_BENCHMARK),
        ACT_RUN_BENCHMARK,
        disabled_reason,
    );
    let hdr = unsafe { &(*item.cast::<PengActionItem>()).hdr };
    tracing::info!(
        target: "pengvin_menu",
        available = disabled_reason.is_none(),
        reason = reason.as_deref().unwrap_or(""),
        preview = format_args!("{:#x}", hdr.preview_hash),
        action = format_args!("{:#x}", hdr.action_hash),
        disabled = format_args!("{:#x}", hdr.disabled_hash),
        state = hdr.state,
        "Pause menu: Run benchmark row built"
    );
    item
}

unsafe fn push_item_to_section(base: usize, sec: *mut SectionVec, item: *mut u8) {
    unsafe {
        if !item.is_null() {
            let hdr = &*(item as *const PengItemHeader);
            let (kind, sid) = if hdr.template_hash == TPL_BOOL {
                (ItemKind::Bool, (*(item as *const PengBoolItem)).setting_id)
            } else if hdr.template_hash == TPL_FLOAT {
                (ItemKind::Float, (*(item as *const PengFloatItem)).setting_id)
            } else if hdr.template_hash == TPL_INT {
                (ItemKind::Int, (*(item as *const PengIntItem)).setting_id)
            } else {
                (ItemKind::Action, 0)
            };
            if let Ok(mut list) = ACTIVE_TAB_ITEMS.lock() {
                list.push((sid, item as usize, kind));
            }
        }
        let s = &mut *sec;
        if s.count >= s.cap {
            let add = if s.count >= 2 { s.count >> 1 } else { 1 };
            let new_cap = s.count + add;
            let grow: extern "win64" fn(*mut SectionVec, u32) =
                std::mem::transmute(base + FN_GROW_PTR_ARRAY_RVA);
            grow(sec, new_cap);
        }
        let idx = s.count as usize;
        s.count += 1;
        if !s.items.is_null() {
            *s.items.add(idx) = item;
        }
    }
}

unsafe extern "win64" fn hk_settings_on_exit(app: usize) {
    let was_pengvin = PENGVIN_PAGE_ACTIVE.swap(false, Ordering::SeqCst);
    if was_pengvin {
        SETTINGS_ACCEPT_APP.store(0, Ordering::Release);
        pengvin_hle::capture_settings_accept(None);
        if let Ok(mut pending) = NATIVE_ACTION.lock() {
            pending.take();
        }
        ACTIVE_TAB_ID.store(0, Ordering::Release);
        PENDING_UI_REFRESH.store(false, Ordering::Release);
        REPOLL_PENDING.store(false, Ordering::Release);
        REPOLL_AFTER_TITLES.store(0, Ordering::Release);
        REPOLL_SECOND_PASS.store(0, Ordering::Release);
        if let Ok(mut map) = ROW_SID_MAP.lock() {
            map.clear();
            map.shrink_to_fit();
        }
        if let Ok(mut titles) = ROW_TITLE_NODES.lock() {
            titles.clear();
            titles.shrink_to_fit();
        }
        if let Ok(mut items) = ACTIVE_TAB_ITEMS.lock() {
            items.clear();
            items.shrink_to_fit();
        }
        // Reset theme tracking before `orig(app)` frees the Settings page nodes, so freed `fwuiNode` pointers are never touched.
        super::theme::on_settings_exit();
    }

    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_ON_EXIT.load(Ordering::Acquire)) };
    orig(app);

    if was_pengvin {
        draft::finish();
        let saved = config::save_if_dirty();
        super::log(&format!(
            "[PengVIn] Exited PengVIn page (saved_on_exit={saved}) -> stock Settings & purple background restored"
        ));
    }
}

fn sync_dependent_rows_in_place() {
    let snapshot: Vec<(u32, usize, ItemKind)> = ACTIVE_TAB_ITEMS
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default();
    let ups = draft::upscaler_backend();
    let fg_model = draft::generation();
    let mblur = draft::motion_blur();

    for (sid, ptr, kind) in snapshot {
        if ptr < 0x10000 {
            continue;
        }
        unsafe {
            match (sid, kind) {
                (SID_UPS_QUAL, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    let disabled = ups == UpscalerBackend::Native as i32;
                    item.max = draft::quality_last();
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { H_DIS_UPS_OFF } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                (SID_TAA, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    let disabled = ups != UpscalerBackend::Native as i32;
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { H_DIS_UPS_ACTIVE_AA } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                (SID_DLSS_PRESET, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    let disabled = ups != UpscalerBackend::Dlss as i32;
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { H_DIS_NEED_DLSS_ACTIVE } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                (SID_SHARPNESS, ItemKind::Float) => {
                    let item = &mut *(ptr as *mut PengFloatItem);
                    let disabled = ups == UpscalerBackend::XeSS as i32;
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { H_DIS_XESS_NO_SHARP } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                (SID_FG_BACKEND, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    let disabled = matches!(UpscalerBackend::from_i32(ups), UpscalerBackend::Native | UpscalerBackend::BuiltIn);
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { H_DIS_FRAME_GEN } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                (SID_FG_MODE, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    let (disabled, reason, new_max) = match fg_model {
                        0 => (true, H_DIS_FG_OFF, 2),
                        1 | 4 => (true, H_DIS_FSR3_2X_ONLY, 0),
                        _ => (false, 0, 4),
                    };
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = reason;
                    item.max = new_max;
                    let target_val = draft::multiplier().min(new_max);
                    // Force a diff on value & max_minus_min so the stepper denominator and label update in place.
                    item.value = target_val.wrapping_add(1);
                    item.val_minus_min = target_val.wrapping_add(1);
                    item.max_minus_min = new_max.wrapping_add(1);
                    push_item_in_place(ptr, kind);
                }
                (SID_MBLUR_SCALE, ItemKind::Float) => {
                    let item = &mut *(ptr as *mut PengFloatItem);
                    let disabled = !mblur;
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { H_DIS_NEED_MBLUR } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                (SID_PERF_CORNER, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    let disabled = !draft::perf_hud_shown();
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { H_DIS_PERF_HUD_OFF } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                (SID_PERF_SCALE | SID_PERF_ALPHA | SID_PERF_BACKGROUND, ItemKind::Float) => {
                    let item = &mut *(ptr as *mut PengFloatItem);
                    let (disabled, why) = perf_hud_row_disabled(sid);
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = if disabled { why } else { 0 };
                    push_item_in_place(ptr, kind);
                }
                _ => {}
            }
        }
    }
}

fn active_tab_steppers_ready() -> bool {
    resolve_pending_title_rows();
    let snapshot: Vec<(u32, usize, ItemKind)> = ACTIVE_TAB_ITEMS
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default();
    let mut expected = 0usize;
    for (_sid, ptr, kind) in snapshot {
        if kind != ItemKind::Int || ptr < 0x10000 {
            continue;
        }
        expected += 1;
        let bound = unsafe { (*(ptr as *const PengIntItem)).has_path != 0 };
        if !bound {
            return false;
        }
    }
    if expected == 0 {
        return true;
    }
    // The Frame Rate Limit row is mapped too, but it is a slider, not one of the steppers this waits for.
    let steppers = |rows: &Vec<(usize, u32)>| rows.iter().filter(|e| e.1 != SID_FPS_CAP).count();
    let mapped = ROW_SID_MAP.lock().map(|m| steppers(&m)).unwrap_or(0);
    let titles = ROW_TITLE_NODES.lock().map(|t| steppers(&t)).unwrap_or(0);
    mapped >= expected || titles >= expected
}

unsafe fn repoll_active_tab_steppers() {
    resolve_pending_title_rows();
    let snapshot: Vec<(u32, usize, ItemKind)> = ACTIVE_TAB_ITEMS
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default();
    let mut repolled = 0usize;
    for (_sid, ptr, kind) in snapshot {
        if kind != ItemKind::Int || ptr < 0x10000 {
            continue;
        }
        unsafe {
            let item = &mut *(ptr as *mut PengIntItem);
            if item.has_path != 0 {
                item.saved_path.ptr = item.saved_path.data.as_ptr();
                let path_ptr = (&item.saved_path as *const FwuiPath) as usize;
                // Force a real value diff so the title's binding re-runs `fwuiText::ApplyText`.
                item.value = item.value.wrapping_add(1);
                item.val_minus_min = item.val_minus_min.wrapping_add(1);
                push_binding_int(ptr as *mut PengIntItem, path_ptr);
                repolled += 1;
            }
        }
    }
    let mapped = ROW_SID_MAP.lock().map(|m| m.len()).unwrap_or(0);
    let titles = ROW_TITLE_NODES.lock().map(|t| t.len()).unwrap_or(0);
    super::log(&format!(
        "[PengVIn] repolled {repolled} stepper(s) on tab={:#x} (titles={titles}, rows={mapped})",
        ACTIVE_TAB_ID.load(Ordering::Relaxed)
    ));
}

/// Focus has no callback we hook, so this samples it four times a second while the page is open and logs only moves.
fn probe_focused_row(app: usize) {
    static LAST: Mutex<(u32, i32, Option<std::time::Instant>)> = Mutex::new((0, -1, None));
    let now = std::time::Instant::now();
    let Ok(mut last) = LAST.lock() else { return };
    if last.2.is_some_and(|at| now.duration_since(at) < std::time::Duration::from_millis(250)) {
        return;
    }
    let tab = ACTIVE_TAB_ID.load(Ordering::Relaxed);
    let Some(focus) = read32(app + SETTINGS_VM + SETTINGS_VM_FOCUSED_ROW).map(|v| v as i32) else { return };
    if last.0 == tab && last.1 == focus {
        return;
    }
    *last = (tab, focus, Some(now));
    drop(last);
    let entry = ACTIVE_TAB_ITEMS
        .lock()
        .ok()
        .and_then(|items| usize::try_from(focus).ok().and_then(|i| items.get(i).copied()));
    let (title, action) = entry.map_or((0, 0), |(_, ptr, _)| {
        (read32(ptr + 0x1c).unwrap_or(0), read32(ptr + 0x2c).unwrap_or(0))
    });
    tracing::debug!(
        target: "pengvin_menu",
        tab = format_args!("{tab:#x}"),
        focus,
        title = format_args!("{title:#x}"),
        action = format_args!("{action:#x}"),
        "Pause menu: focused row"
    );
}

static LIVE_STATE: AtomicU32 = AtomicU32::new(0);

fn live_state() -> u32 {
    1 | ((draft::window_mode() as u32) << 1)
        | (u32::from(pengvin_gpu::light::capturing()) << 5)
        | (u32::from(pengvin_gpu::frame_generation_can_run()) << 2)
        | (u32::from(config::frame_generation()) << 3)
        | (u32::from(draft::display_changed() || draft::picked_view_distance()) << 4)
}

unsafe extern "win64" fn hk_settings_update(app: usize) {
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_UPDATE.load(Ordering::Acquire)) };
    orig(app);
    if SETTINGS_ACCEPT_APP.load(Ordering::Acquire) == app {
        let native = NATIVE_ACTION.lock().ok().and_then(|mut pending| pending.take());
        let native = native.and_then(|target| {
            native_action(app, target.action).filter(|(current, _)| *current == target)
        });
        dispatch_focused_action(
            native,
            pengvin_hle::pop_settings_accept_press,
            || focused_action(app),
            handle_action_hash,
        );
    }
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        if tracing::enabled!(target: "pengvin_menu", tracing::Level::DEBUG) {
            probe_focused_row(app);
        }
        let live = live_state();
        let previous = LIVE_STATE.swap(live, Ordering::Relaxed);
        if previous != 0 && previous != live {
            PENDING_UI_REFRESH.store(true, Ordering::SeqCst);
        }
        if PENDING_UI_REFRESH.swap(false, Ordering::SeqCst) {
            let base = GAME_BASE.load(Ordering::Relaxed);
            let select_tab: extern "win64" fn(usize) =
                unsafe { std::mem::transmute(base + FN_SELECT_TAB_RVA) };
            select_tab(app + 0x80);
            REPOLL_PENDING.store(true, Ordering::Release);
            REPOLL_AFTER_TITLES.store(0, Ordering::Release);
            super::log("[PengVIn] Refreshed active PengVIn tab");
        } else if REPOLL_PENDING.load(Ordering::Acquire) {
            let left = REPOLL_AFTER_TITLES.load(Ordering::Acquire);
            if left > 0
                && active_tab_steppers_ready() {
                    let next = left - 1;
                    REPOLL_AFTER_TITLES.store(next, Ordering::Release);
                    if next == 0 {
                        REPOLL_PENDING.store(false, Ordering::Release);
                        unsafe { repoll_active_tab_steppers() };
                        let mapped = ROW_SID_MAP.lock().map(|m| m.len()).unwrap_or(0);
                        let titles = ROW_TITLE_NODES.lock().map(|t| t.len()).unwrap_or(0);
                        if mapped < titles {
                            REPOLL_SECOND_PASS.store(4, Ordering::Release);
                        }
                    }
                }
        } else {
            let sec = REPOLL_SECOND_PASS.load(Ordering::Acquire);
            if sec > 0 {
                let next = sec - 1;
                REPOLL_SECOND_PASS.store(next, Ordering::Release);
                if next == 0 {
                    unsafe { repoll_active_tab_steppers() };
                }
            }
        }
    }
}

fn capture_focused_action() -> Result<SettingsAcceptTarget, &'static str> {
    focused_action(SETTINGS_ACCEPT_APP.load(Ordering::Acquire)).map(|(target, _)| target)
}

fn check_action_page(app: usize) -> Result<(), &'static str> {
    if app == 0 || !is_active() || !super::menu::pause_is_open()
        || SETTINGS_ACCEPT_APP.load(Ordering::Acquire) != app
    {
        return Err("page_detached");
    }
    if sys::peek(app + SETTINGS_APP_STATE, 1).as_deref() != Some(&[SETTINGS_APP_ACTIVE])
        || !pengvin_win32::window::focused()
        || pengvin_core::menu::captures(0x0d)
    {
        return Err("page_inactive");
    }
    Ok(())
}

pub(super) fn queue_native_action(hash: u32) -> bool {
    if !matches!(hash, ACT_RUN_BENCHMARK | ACT_SAVE_NOW | ACT_RESET_DEFAULTS | ACT_LOG_DIAG | ACT_CAPTURE)
    {
        return false;
    }
    let app = SETTINGS_ACCEPT_APP.load(Ordering::Acquire);
    let Some((target, _)) = native_action(app, hash) else {
        return false;
    };
    let Ok(mut pending) = NATIVE_ACTION.lock() else {
        return false;
    };
    pending.get_or_insert(target);
    true
}

fn native_action(app: usize, hash: u32) -> Option<(SettingsAcceptTarget, u32)> {
    check_action_page(app).ok()?;
    let items = ACTIVE_TAB_ITEMS.lock().ok()?;
    let tab = ACTIVE_TAB_ID.load(Ordering::Acquire);
    if tab == 0 {
        return None;
    }
    let page = PAGE_OPEN_COUNT.load(Ordering::Relaxed);
    bound_action(&items, page, tab, hash)
}

fn bound_action(
    items: &[(u32, usize, ItemKind)],
    page: u64,
    tab: u32,
    hash: u32,
) -> Option<(SettingsAcceptTarget, u32)> {
    items.iter().copied().enumerate().find_map(|(row, item)| {
        let (action, title) = read_action_row(Some(item)).ok()?;
        (action == hash).then_some((SettingsAcceptTarget { page, tab, row: row as u32, action }, title))
    })
}

fn focused_action(app: usize) -> Result<(SettingsAcceptTarget, u32), &'static str> {
    check_action_page(app)?;
    let items = ACTIVE_TAB_ITEMS.lock().map_err(|_poisoned| "rows_unreadable")?;
    let tab = ACTIVE_TAB_ID.load(Ordering::Acquire);
    if tab == 0 {
        return Err("tab_unavailable");
    }
    let row = read32(app + SETTINGS_VM + SETTINGS_VM_FOCUSED_ROW).ok_or("focus_unreadable")?;
    let (action, title) = read_action_row(items.get(row as usize).copied())?;
    let page = PAGE_OPEN_COUNT.load(Ordering::Relaxed);
    Ok((SettingsAcceptTarget { page, tab, row, action }, title))
}

fn read_action_row(item: Option<(u32, usize, ItemKind)>) -> Result<(u32, u32), &'static str> {
    let Some((_, item, ItemKind::Action)) = item else { return Err("no_action_focused") };
    let state = read32(item + std::mem::offset_of!(PengItemHeader, state)).ok_or("row_unreadable")?;
    let action = read32(item + std::mem::offset_of!(PengItemHeader, action_hash)).ok_or("row_unreadable")?;
    if state as u8 != 0 || action == 0 {
        return Err("action_unavailable");
    }
    let title = read32(item + std::mem::offset_of!(PengItemHeader, title_hash)).unwrap_or(0);
    Ok((action, title))
}

fn dispatch_focused_action(
    native: Option<(SettingsAcceptTarget, u32)>,
    mut next_press: impl FnMut() -> Option<SettingsAcceptPress>,
    mut focused_action: impl FnMut() -> Result<(SettingsAcceptTarget, u32), &'static str>,
    dispatch: impl FnOnce(u32) -> bool,
) {
    if let Some((target, title)) = native {
        let handled = dispatch(target.action);
        tracing::debug!(target: "pengvin_menu", ?target, title, handled, "Native settings action dispatched");
        return;
    }
    while let Some(SettingsAcceptPress { input, target }) = next_press() {
        let reason = match focused_action() {
            Ok((current, _)) if current.page != target.page => "page_changed",
            Ok((current, _)) if current != target => "focused_row_changed",
            Err(reason) => reason,
            Ok((_, title)) => {
                let action = target.action;
                let handled = dispatch(action);
                tracing::info!(
                    target: "pengvin_menu",
                    ?input,
                    title = format_args!("{title:#x}"),
                    action = format_args!("{action:#x}"),
                    handled,
                    "PengVIn settings action dispatched"
                );
                return;
            }
        };
        tracing::info!(target: "pengvin_menu", ?input, ?target, reason, "PengVIn settings accept dropped");
    }
}

unsafe fn push_item_in_place(ptr: usize, kind: ItemKind) {
    if ptr < 0x10000 {
        return;
    }
    unsafe {
        match kind {
            ItemKind::Bool => {
                let item = &mut *(ptr as *mut PengBoolItem);
                if item.has_path != 0 {
                    item.saved_path.ptr = item.saved_path.data.as_ptr();
                    let path_ptr = (&item.saved_path as *const FwuiPath) as usize;
                    push_binding_bool(ptr as *mut PengBoolItem, path_ptr);
                }
            }
            ItemKind::Float => {
                let item = &mut *(ptr as *mut PengFloatItem);
                if item.has_path != 0 {
                    item.saved_path.ptr = item.saved_path.data.as_ptr();
                    let path_ptr = (&item.saved_path as *const FwuiPath) as usize;
                    push_binding_float(ptr as *mut PengFloatItem, path_ptr);
                }
            }
            ItemKind::Int => {
                let item = &mut *(ptr as *mut PengIntItem);
                if item.has_path != 0 {
                    item.saved_path.ptr = item.saved_path.data.as_ptr();
                    let path_ptr = (&item.saved_path as *const FwuiPath) as usize;
                    push_binding_int(ptr as *mut PengIntItem, path_ptr);
                }
            }
            ItemKind::Action => {}
        }
    }
}

/// Whether a performance overlay look row is greyed out, and the reason it shows: every look row needs the
/// overlay on, the background row a level with a panel.
fn perf_hud_row_disabled(sid: u32) -> (bool, u32) {
    if !draft::perf_hud_shown() {
        (true, H_DIS_PERF_HUD_OFF)
    } else if sid == SID_PERF_BACKGROUND && !draft::perf_hud_has_background() {
        (true, H_DIS_PERF_HUD_NO_PANEL)
    } else {
        (false, 0)
    }
}

fn restore_focused_item(vm: usize, tag: &str) {
    let focused_idx = read32(vm + 0x1b70).unwrap_or(0) as usize;
    let entry = ACTIVE_TAB_ITEMS
        .lock()
        .ok()
        .and_then(|v| v.get(focused_idx).copied());
    if let Some((sid, ptr, kind)) = entry
        && sid != 0 {
            draft::reset_single(sid);
            unsafe { push_item_in_place(ptr, kind) };
            sync_dependent_rows_in_place();
            super::log(&format!(
                "[PengVIn] {tag} -> reset focused row[{focused_idx}] sid={sid} in-place"
            ));
            return;
        }
    super::log(&format!(
        "[PengVIn] {tag} -> row[{focused_idx}] is not a resettable PengVIn setting"
    ));
}

fn restore_current_tab_items(tag: &str) {
    let snapshot: Vec<(u32, usize, ItemKind)> = ACTIVE_TAB_ITEMS
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default();
    let mut reset_cnt = 0usize;
    for (sid, ptr, kind) in snapshot {
        if sid != 0 {
            draft::reset_single(sid);
            unsafe { push_item_in_place(ptr, kind) };
            reset_cnt += 1;
        }
    }
    sync_dependent_rows_in_place();
    super::log(&format!(
        "[PengVIn] {tag} -> reset {reset_cnt} setting(s) on active PengVIn tab in-place (other tabs & official GTA VI settings untouched)"
    ));
}

unsafe extern "win64" fn hk_restore_focused(vm: usize) {
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        restore_focused_item(vm, "RESTORE DEFAULT (X/F)");
        return;
    }
    if super::menu::pause_is_open() {
        tracing::debug!(target: "pengvin_menu", "Stock settings: restore focused callback");
    }
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_RESTORE_FOCUSED.load(Ordering::Acquire)) };
    orig(vm);
}

unsafe extern "win64" fn hk_restore_all_ui(vm: usize) {
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        restore_current_tab_items("RESTORE TAB (Space/Y)");
        return;
    }
    if super::menu::pause_is_open() {
        tracing::debug!(target: "pengvin_menu", "Stock settings: restore all UI callback");
    }
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_RESTORE_ALL_UI.load(Ordering::Acquire)) };
    orig(vm);
}

/// Restore Tab action (`0x23accd0`) -> resets ONLY settings on the current PengVIn tab!
unsafe extern "win64" fn hk_restore_tab_ui(vm: usize) {
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        restore_current_tab_items("RESTORE TAB");
        return;
    }
    if super::menu::pause_is_open() {
        tracing::debug!(target: "pengvin_menu", "Stock settings: restore tab UI callback");
    }
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_RESTORE_TAB_UI.load(Ordering::Acquire)) };
    orig(vm);
}

unsafe extern "win64" fn hk_restore_all_confirm(vm: usize) {
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        restore_current_tab_items("RESTORE ALL CONFIRM (Space)");
        return;
    }
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_RESTORE_ALL_CONFIRM.load(Ordering::Acquire)) };
    orig(vm);
}

unsafe extern "win64" fn hk_restore_all(vm: usize) {
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        restore_current_tab_items("RESTORE ALL (Tab)");
        return;
    }
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_RESTORE_ALL.load(Ordering::Acquire)) };
    orig(vm);
}

unsafe extern "win64" fn hk_restore_single(vm: usize) {
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        restore_focused_item(vm, "RESTORE DEFAULT");
        return;
    }
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_RESTORE_SINGLE.load(Ordering::Acquire)) };
    orig(vm);
}

static DYN_DESC: Mutex<std::collections::BTreeMap<u32, Vec<u8>>> = Mutex::new(std::collections::BTreeMap::new());

/// The size the title started at, as a note names it.
fn boot_size(st: &super::BootAppliedState) -> String {
    if st.sized { format!("{}x{}", st.rx, st.ry) } else { "Default".to_owned() }
}

/// The note a row's description gets when the value chosen now waits for the next launch.
fn boot_note(hash: u32) -> Option<String> {
    let st = super::boot_state()?;
    let current = match hash {
        H_DESC_FG_BACKEND | H_DESC_FG_MODE => return config::generation_note(draft::generation(), draft::multiplier()),
        H_DESC_UPS_ACTIVE => {
            let cur = draft::upscaler_backend();
            if st.fsr_missing && matches!(UpscalerBackend::from_i32(cur), UpscalerBackend::Fsr3 | UpscalerBackend::Fsr4) {
                return Some("FSR files missing. Install them in Setup.".to_owned());
            }
            if pengvin_hle::modules::fidelityfx::switching() {
                use pengvin_gpu::upscaler::{self, Provider};
                let current = match upscaler::dispatch().provider() {
                    Provider::Dlss => UpscalerBackend::Dlss,
                    Provider::Fsr3 => UpscalerBackend::Fsr3,
                    Provider::Fsr4 => UpscalerBackend::Fsr4,
                    Provider::Xess => UpscalerBackend::XeSS,
                    Provider::Unknown => return None,
                };
                if !matches!(UpscalerBackend::from_i32(cur), UpscalerBackend::Native | UpscalerBackend::BuiltIn) {
                    return (cur != current as i32).then(|| format!("Current: {}.", current.name()));
                }
                return Some(format!("Restart required. Current: {}.", current.name()));
            }
            let booted = config::on_this_gpu(st.upscaler);
            (cur != booted).then(|| UpscalerBackend::from_i32(booted).name().to_owned())
        }
        H_DESC_UPS_QUAL => {
            if pengvin_hle::modules::fidelityfx::switching()
                && !matches!(UpscalerBackend::from_i32(draft::upscaler_backend()), UpscalerBackend::Native | UpscalerBackend::BuiltIn)
            {
                return None;
            }
            if draft::upscaler_backend() == UpscalerBackend::BuiltIn as i32 && crate::settings::get().display.render_scale.is_some() {
                return Some("Overridden by Render Scale.".to_owned());
            }
            (st.upscaler != UpscalerBackend::Native as i32 && draft::quality() != st.quality)
                .then(|| config::quality_name(st.upscaler, st.quality).to_owned())
        }
        H_DESC_ASPECT => (draft::aspect_ratio() != st.aspect).then(|| config::aspect_ratio_name(st.aspect).to_owned()),
        H_DESC_FPS_CAP => {
            let booted = crate::settings::get().display.frame_interval;
            let cur = draft::frame_rate_interval();
            if shared::rate_waits_for_restart(cur, booted) {
                Some(shared::rate_name(booted))
            } else if !shared::slider_holds(cur) {
                return Some(format!("Current: {}. Moving the slider replaces this setting.", shared::rate_name(cur)));
            } else {
                None
            }
        }
        H_DESC_HUD if st.use_vi_ultrawide => {
            if draft::hud_scale() == st.hud_scale {
                return Some("Changes apply on the next launch.".to_owned());
            }
            Some(format!("{:.0}%", st.hud_scale * 100.0))
        }
        H_DESC_DOF => {
            let active = crate::title::depth_of_field_active();
            (draft::depth_of_field() != active).then(|| if active { "On" } else { "Off" }.to_owned())
        }
        H_DESC_OUT_RES => (draft::output_res_preset() != st.res_preset)
            .then(|| boot_size(&st)),
        _ => None,
    }?;
    Some(format!("Restart required. Current: {current}."))
}

/// The config.toml key of a row the menu shares with it.
fn shared_key(hash: u32) -> Option<&'static str> {
    match hash {
        H_DESC_WIN_MODE => Some(shared::FULLSCREEN),
        H_DESC_OUT_RES => Some(shared::OUTPUT),
        H_DESC_FPS_CAP => Some(shared::FRAME_INTERVAL),
        H_DESC_VSYNC => Some(shared::VSYNC),
        H_DESC_UPS_ACTIVE => Some(shared::UPSCALER),
        H_DESC_UPS_QUAL => Some(shared::UPSCALER_QUALITY),
        H_DESC_FRAME_GEN | H_DESC_FG_BACKEND => Some(shared::FRAME_GENERATION),
        H_DESC_FG_MODE => Some(shared::MULTIPLIER),
        H_DESC_FRAME_START => Some(shared::FRAME_START),
        H_DESC_VIGNETTE => Some(shared::VIGNETTE),
        H_DESC_DOF => Some(shared::DEPTH_OF_FIELD),
        H_DESC_HEAT_HAZE => Some(shared::HEAT_HAZE),
        _ => None,
    }
}

/// The note a shared row's description gets when this run's `--set` gives its key.
fn pinned_note(hash: u32) -> Option<&'static str> {
    let key = shared_key(hash)?;
    let pinned = config::pinned(key)
        || (hash == H_DESC_FG_BACKEND && (config::pinned(shared::DLSS_GENERATION) || config::pinned(shared::XEFG)))
        || (hash == H_DESC_UPS_ACTIVE && config::pinned(shared::DLSS));
    pinned.then_some("Launch options override saved settings.")
}

fn dynamic_desc(hash: u32) -> Option<*const u8> {
    let boot = boot_note(hash);
    let pinned = pinned_note(hash);
    if boot.is_none() && pinned.is_none() {
        return None;
    }
    let mut descs = DYN_DESC.lock().ok()?;
    let buf = descs.entry(hash).or_default();
    buf.clear();
    for note in [boot.as_deref(), pinned].into_iter().flatten() {
        if !buf.is_empty() {
            buf.push(b'\n');
        }
        buf.extend_from_slice(note.as_bytes());
    }
    buf.push(0);
    Some(buf.as_ptr())
}

unsafe extern "win64" fn hk_ctext_get(ctx: usize, hash: u32, flag: u32) -> *const u8 {
    if hash & 0xffff_0000 == H_BENCHMARK_REASON_BASE
        && let Some(reason) = benchmark_reason_text(hash)
    {
        return reason;
    }
    if (hash & 0xffff_0000) == 0x5056_0000 {
        match hash {
            H_DESC_ABOUT_VER => return about_strings().ver_desc.as_ptr(),
            H_DESC_ABOUT_BUILD => return about_strings().build_desc.as_ptr(),
            H_DESC_ABOUT_TITLE => return about_strings().title_desc.as_ptr(),
            H_DESC_ABOUT_GPU => return about_strings().gpu_desc.as_ptr(),
            H_DESC_UPS_ACTIVE | H_DESC_UPS_QUAL | H_DESC_ASPECT | H_DESC_OUT_RES | H_DESC_WIN_MODE | H_DESC_FPS_CAP
            | H_DESC_VSYNC | H_DESC_FG_BACKEND | H_DESC_FG_MODE | H_DESC_FRAME_GEN | H_DESC_FRAME_START | H_DESC_VIGNETTE | H_DESC_DOF | H_DESC_HEAT_HAZE | H_DESC_HUD => {
                if let Some(p) = dynamic_desc(hash) {
                    return p;
                }
            }
            _ => {}
        }
        for &(k, v) in PENGVIN_STRINGS {
            if k == hash {
                return v.as_ptr();
            }
        }
    }
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) && hash == SETTINGS_PAGE_HEADER_HASH {
        return PENGVIN_HEADER_CSTR.as_ptr();
    }
    let orig: extern "win64" fn(usize, u32, u32) -> *const u8 =
        unsafe { std::mem::transmute(ORIG_CTEXT_GET.load(Ordering::Acquire)) };
    orig(ctx, hash, flag)
}

unsafe extern "win64" fn hk_uiflow_trigger_event(flow: usize, event_hash: u32) -> u8 {
    let active = is_active();
    if active && queue_native_action(event_hash) {
        return 1;
    }
    let orig: extern "win64" fn(usize, u32) -> u8 =
        unsafe { std::mem::transmute(ORIG_UIFLOW_TRIGGER.load(Ordering::Acquire)) };
    let result = orig(flow, event_hash);
    if active || super::menu::pause_is_open() {
        tracing::debug!(
            target: "pengvin_menu",
            flow = format_args!("{flow:#x}"),
            event = format_args!("{event_hash:#x}"),
            pengvin_page = active,
            handled = result != 0,
            "Pause menu: UIFlow::TriggerEvent"
        );
    }
    if active && config::verbose_logging() {
        super::log(&format!("[PengVIn] UIFlow::TriggerEvent(flow={flow:#x}, hash={event_hash:#x})"));
    }
    result
}

unsafe extern "win64" fn hk_populate_tabs(vm: usize) {
    if !PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        let orig: extern "win64" fn(usize) =
            unsafe { std::mem::transmute(ORIG_POPULATE_TABS.load(Ordering::Acquire)) };
        orig(vm);
        return;
    }
    config::reconcile_with_gpu_caps();

    let base = GAME_BASE.load(Ordering::Relaxed);
    unsafe {
        let clear_tabs: extern "win64" fn(usize) =
            std::mem::transmute(base + FN_CLEAR_TABS_RVA);
        clear_tabs(vm + 0xed8);

        let get_db_mgr: extern "win64" fn() -> usize =
            std::mem::transmute(base + FN_GET_DB_MGR_RVA);
        let db_mgr = get_db_mgr();
        let prop_hash = TAB_RESET_PROP_HASH;
        let reset_idx: extern "win64" fn(usize, i32, usize, usize, *const u32) =
            std::mem::transmute(base + FN_RESET_TAB_IDX_RVA);
        reset_idx(vm + 0x1b6c, -1, db_mgr, vm + 0xe00, &prop_hash);

        let add_tab: extern "win64" fn(usize, *const u32, u32, u32, u32) =
            std::mem::transmute(base + FN_ADD_TAB_RVA);
        for &(tab_id, title_hash) in &[
            (TAB_DISPLAY_ID, H_TAB_DISPLAY),
            (TAB_GRAPHICS_ID, H_TAB_GRAPHICS),
            (TAB_ADVANCED_ID, H_TAB_ADVANCED),
        ] {
            if tab_id == TAB_ADVANCED_ID && !crate::settings::get().dev.menu_diagnostics {
                continue;
            }
            add_tab(vm, &tab_id, title_hash, title_hash, TAB_LAYOUT_LIST);
        }
    }
    super::theme::sync_background_tint(true);
    if config::verbose_logging() {
        super::log("[PengVIn] Settings tabs ready");
    }
    SETTINGS_ACCEPT_APP.store(vm - SETTINGS_VM, Ordering::Release);
}

unsafe extern "win64" fn hk_populate_for_tab(items: usize, tab_id_ptr: *const u32) {
    let orig: extern "win64" fn(usize, *const u32) =
        unsafe { std::mem::transmute(ORIG_POPULATE_FOR_TAB.load(Ordering::Acquire)) };
    if !PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        orig(items, tab_id_ptr);
        return;
    }
    let tab_id = if tab_id_ptr.is_null() { 0 } else { unsafe { *tab_id_ptr } };

    // Hide the tab from the input poll before native code frees its rows.
    let prev_tab = ACTIVE_TAB_ID.swap(0, Ordering::AcqRel);
    if let Ok(mut items_vec) = ACTIVE_TAB_ITEMS.lock() {
        items_vec.clear();
    }
    let zero: u32 = 0;
    orig(items, &zero);
    if tab_id == 0 {
        return;
    }

    BENCHMARK_ACCEPT_ROW_TRACED.store(false, Ordering::Relaxed);
    if prev_tab != tab_id {
        if let Ok(mut map) = ROW_SID_MAP.lock() {
            map.clear();
        }
        if let Ok(mut titles) = ROW_TITLE_NODES.lock() {
            titles.clear();
        }
    }
    REPOLL_PENDING.store(true, Ordering::Release);
    REPOLL_AFTER_TITLES.store(0, Ordering::Release);

    let base = GAME_BASE.load(Ordering::Relaxed);
    let cc = compact_choices();

    unsafe {
        std::ptr::write_volatile((items + 0x22c) as *mut u32, tab_id);
        let get_sec: extern "win64" fn(usize, *const SectionKey) -> *mut SectionVec =
            std::mem::transmute(base + FN_GET_OR_CREATE_SEC_RVA);

        LIVE_STATE.store(live_state(), Ordering::Relaxed);
        match tab_id {
            TAB_DISPLAY_ID => {
                let benchmark = get_sec(
                    items,
                    &SectionKey { hash: H_SEC_BENCHMARK, sort_order: 110 },
                );
                push_item_to_section(base, benchmark, new_benchmark_item(benchmark_state()));
                let win_val = draft::window_mode().min(1);
                let s1 = get_sec(items, &SectionKey { hash: H_SEC_DISPLAY, sort_order: 100 });
                push_item_to_section(base, s1, new_int_item(1000, H_OPT_WIN_MODE, H_DESC_WIN_MODE, SID_WIN_MODE, win_val, 0, 1, 1, false, 0));
                push_item_to_section(base, s1, new_int_item(995, H_OPT_ASPECT, H_DESC_ASPECT, SID_ASPECT_RATIO, draft::aspect_ratio(), 0, config::LAST_ASPECT, 1, false, 0));
                push_item_to_section(base, s1, new_int_item(990, H_OPT_OUT_RES, H_DESC_OUT_RES, SID_OUT_RES, draft::output_res_preset(), 0, config::output_res_last(), 1, false, 0));
                push_item_to_section(base, s1, new_float_item(980, H_OPT_FPS_CAP, H_DESC_FPS_CAP, SID_FPS_CAP, draft::frame_rate_fps(), shared::FPS_MIN, shared::FPS_UNCAPPED, shared::FPS_STEP, false, 0));
                push_item_to_section(base, s1, new_bool_item(970, H_OPT_VSYNC, H_DESC_VSYNC, SID_VSYNC, draft::vsync_enabled(), false, 0));
                push_item_to_section(base, s1, new_int_item(965, H_OPT_FRAME_START, H_DESC_FRAME_START, SID_FRAME_START, draft::frame_start(), 0, config::frame_start_last(), 1, false, 0));
                push_item_to_section(base, s1, new_float_item(960, H_OPT_GAMMA, H_DESC_GAMMA, SID_GAMMA, draft::gamma(), 0.0, 30.0, 1.0, false, 0));

                let s2 = get_sec(items, &SectionKey { hash: H_SEC_CAMERA_HUD, sort_order: 90 });
                push_item_to_section(base, s2, new_float_item(1000, H_OPT_FOV, H_DESC_FOV, SID_FOV, draft::fov_scale(), 0.5, 2.0, 0.05, false, 0));
                push_item_to_section(base, s2, new_float_item(990, H_OPT_HUD, H_DESC_HUD, SID_HUD, draft::hud_scale(), 0.8, 1.5, 0.05, false, 0));
                if super::hook::minimap_zoom_available() {
                    push_item_to_section(base, s2, new_int_item(980, H_OPT_MINIMAP_ZOOM, H_DESC_MINIMAP_ZOOM, SID_MINIMAP_ZOOM, draft::minimap_zoom(), 1, 10, 1, false, 0));
                }

                let s3 = get_sec(items, &SectionKey { hash: H_SEC_PERF_HUD, sort_order: 85 });
                let off = !draft::perf_hud_shown();
                let off_why = if off { H_DIS_PERF_HUD_OFF } else { 0 };
                push_item_to_section(base, s3, new_int_item(1000, H_OPT_PERF_HUD, H_DESC_PERF_HUD, SID_PERF_HUD, draft::perf_hud(), 0, LBL_PERF_HUD.len() as i32 - 1, 1, false, 0));
                push_item_to_section(base, s3, new_int_item(990, H_OPT_PERF_CORNER, H_DESC_PERF_CORNER, SID_PERF_CORNER, draft::perf_hud_corner(), 0, LBL_PERF_CORNER.len() as i32 - 1, 1, off, off_why));
                push_item_to_section(base, s3, new_float_item(980, H_OPT_PERF_SCALE, H_DESC_PERF_SCALE, SID_PERF_SCALE, draft::perf_hud_scale(), 0.5, 2.0, 0.1, off, off_why));
                push_item_to_section(base, s3, new_float_item(970, H_OPT_PERF_ALPHA, H_DESC_PERF_ALPHA, SID_PERF_ALPHA, draft::opacity(), 0.1, 1.0, 0.05, off, off_why));
                let (no_background, why) = perf_hud_row_disabled(SID_PERF_BACKGROUND);
                push_item_to_section(base, s3, new_float_item(960, H_OPT_PERF_BACKGROUND, H_DESC_PERF_BACKGROUND, SID_PERF_BACKGROUND, draft::perf_hud_background(), 0.0, 1.0, 0.05, no_background, why));
                let controller = get_sec(items, &SectionKey { hash: H_SEC_CONTROLLER, sort_order: 80 });
                push_item_to_section(base, controller, new_bool_item(1000, H_OPT_ADAPTIVE_TRIGGERS, H_DESC_ADAPTIVE_TRIGGERS, SID_ADAPTIVE_TRIGGERS, draft::adaptive_triggers(), false, 0));
            }
            TAB_GRAPHICS_ID => {
                let active_ups = draft::upscaler_backend();
                let ups_is_off = active_ups == UpscalerBackend::Native as i32;
                let ups_max = (cc.upscalers.len().saturating_sub(1)) as i32;

                let s1 = get_sec(items, &SectionKey { hash: H_SEC_UPSCALER, sort_order: 100 });
                push_item_to_section(base, s1, new_int_item(1000, H_OPT_UPS_ACTIVE, H_DESC_UPS_ACTIVE, SID_UPS_ACTIVE, upscaler_compact_idx(active_ups), 0, ups_max, 1, false, 0));
                push_item_to_section(base, s1, new_int_item(990, H_OPT_UPS_QUAL, H_DESC_UPS_QUAL, SID_UPS_QUAL, draft::quality(), 0, draft::quality_last(), 1, ups_is_off, H_DIS_UPS_OFF));
                let fg = draft::generation();
                let disabled = ups_is_off || active_ups == UpscalerBackend::BuiltIn as i32;
                push_item_to_section(base, s1, new_int_item(988, H_OPT_FG_BACKEND, H_DESC_FG_BACKEND, SID_FG_BACKEND,
                    fg_backend_compact_idx(fg), 0, cc.fg_backends.len() as i32 - 1, 1, disabled, H_DIS_FRAME_GEN));
                push_item_to_section(base, s1, new_int_item(987, H_OPT_FG_MODE, H_DESC_FG_MODE, SID_FG_MODE,
                    draft::multiplier(), 0, if matches!(fg, 2 | 3) { 4 } else { 0 }, 1, !matches!(fg, 2 | 3),
                    if matches!(fg, 1 | 4) { H_DIS_FSR3_2X_ONLY } else { H_DIS_FG_OFF }));
                push_item_to_section(base, s1, new_int_item(985, H_OPT_TAA, H_DESC_TAA, SID_TAA, draft::taa_mode(), 0, 2, 1, !ups_is_off, H_DIS_UPS_ACTIVE_AA));

                let s1 = get_sec(items, &SectionKey { hash: H_SEC_POSTFX, sort_order: 90 });
                push_item_to_section(base, s1, new_bool_item(990, H_OPT_MBLUR, H_DESC_MBLUR, SID_MBLUR, draft::motion_blur(), false, 0));
                push_item_to_section(base, s1, new_float_item(1000, H_OPT_VIEW_DIST, H_DESC_VIEW_DIST, SID_VIEW_DIST, draft::view_distance(), 1.0, 3.0, 0.25, false, 0));
                push_item_to_section(base, s1, new_float_item(980, H_OPT_MBLUR_SCALE, H_DESC_MBLUR_SCALE, SID_MBLUR_SCALE, draft::motion_blur_scale(), 0.25, 2.0, 0.25, !draft::motion_blur(), H_DIS_NEED_MBLUR));
                push_item_to_section(base, s1, new_bool_item(970, H_OPT_VIGNETTE, H_DESC_VIGNETTE, SID_VIGNETTE, draft::vignette(), false, 0));
                push_item_to_section(base, s1, new_bool_item(960, H_OPT_DOF, H_DESC_DOF, SID_DOF, draft::depth_of_field(), false, 0));
                if crate::heat_haze::available() {
                    push_item_to_section(base, s1, new_bool_item(950, H_OPT_HEAT_HAZE, H_DESC_HEAT_HAZE, SID_HEAT_HAZE, draft::heat_haze(), false, 0));
                }
            }
            TAB_ADVANCED_ID => {
                let diagnostics = get_sec(items, &SectionKey { hash: H_SEC_RUNTIME, sort_order: 100 });
                push_item_to_section(base, diagnostics, new_bool_item(1000, H_OPT_VERBOSE, H_DESC_VERBOSE, SID_VERBOSE, draft::verbose_logging(), false, 0));
                push_item_to_section(base, diagnostics, new_action_item(990, H_OPT_DIAG, H_DESC_DIAG, ACT_LOG_DIAG, None));
                if pengvin_gpu::light::available() {
                    let title = if pengvin_gpu::light::capturing() { H_END_CAPTURE } else { H_OPT_CAPTURE };
                    push_item_to_section(base, diagnostics, new_action_item(980, title, H_DESC_CAPTURE, ACT_CAPTURE, None));
                }
                let about = get_sec(items, &SectionKey { hash: H_SEC_ABOUT, sort_order: 90 });
                for (index, (title, desc)) in ABOUT.into_iter().enumerate() {
                    push_item_to_section(base, about, new_action_item(1000 - 10 * index as u32, title, desc, 0, Some(desc)));
                }
            }
            _ => {}
        }

        let finalize: extern "win64" fn(usize, *mut u32) -> u32 =
            std::mem::transmute(base + FN_FINALIZE_SECTIONS_RVA);
        let mut vis_items: u32 = 0;
        let mut total_rows = finalize(items, &mut vis_items);
        if total_rows >= 2 {
            total_rows -= 1;
        }
        let set_rows: extern "win64" fn(usize, u32) =
            std::mem::transmute(base + FN_SET_TOTAL_ROWS_RVA);
        set_rows(items, total_rows);

        let notify_cnt: extern "win64" fn(usize, u32, u32) =
            std::mem::transmute(base + FN_NOTIFY_COUNT_RVA);
        notify_cnt(items + 0x228, vis_items, 0);
    }
    ACTIVE_TAB_ID.store(tab_id, Ordering::Release);
}

pub fn install(base: usize, cave_cursor: &mut usize) {
    GAME_BASE.store(base, Ordering::SeqCst);

    unsafe {
        VT_BASE_08 = [
            noop_dtor as *const () as usize,
            base + FN_VT08_S1_RVA,
            base + FN_VT08_S2_RVA,
            base + FN_VT08_S3_RVA,
            base + FN_VT08_S4_RVA,
        ];
        VT_BASE_10 = [
            noop_dtor as *const () as usize,
            base + FN_VT10_S1_RVA,
            base + FN_VT10_S2_RVA,
            base + FN_VT10_S3_RVA,
            base + FN_VT10_S4_RVA,
            base + FN_VT10_S5_RVA,
            base + FN_VT10_S6_RVA,
            base + FN_VT10_S7_RVA,
        ];

        VT_BOOL_MAIN = [
            dtor_bool as *const () as usize,
            base + FN_REG_QI_RVA,
            base + FN_PAR_BOOL_RVA,
            base + FN_REG_IS_TYPE_RVA,
            base + FN_REG_GET_TYPE_RVA,
            base + FN_REG_S05_RVA,
            base + FN_REG_S06_RVA,
            noop_sync as *const () as usize,
            eval_visibility as *const () as usize,
            push_binding_bool as *const () as usize,
        ];
        VT_BOOL_OBS = [noop_dtor as *const () as usize, on_changed_bool as *const () as usize];

        VT_FLOAT_MAIN = [
            dtor_float as *const () as usize,
            base + FN_REG_QI_RVA,
            base + FN_PAR_FLOAT_RVA,
            base + FN_REG_IS_TYPE_RVA,
            base + FN_REG_GET_TYPE_RVA,
            base + FN_REG_S05_RVA,
            base + FN_REG_S06_RVA,
            noop_sync as *const () as usize,
            eval_visibility as *const () as usize,
            push_binding_float as *const () as usize,
        ];
        VT_FLOAT_OBS = [noop_dtor as *const () as usize, on_changed_float as *const () as usize];

        VT_INT_MAIN = [
            dtor_int as *const () as usize,
            base + FN_REG_QI_RVA,
            base + FN_PAR_INT32_RVA,
            base + FN_REG_IS_TYPE_RVA,
            base + FN_REG_GET_TYPE_RVA,
            base + FN_REG_S05_RVA,
            base + FN_REG_S06_RVA,
            noop_sync as *const () as usize,
            eval_visibility as *const () as usize,
            push_binding_int as *const () as usize,
        ];
        VT_INT_OBS = [noop_dtor as *const () as usize, on_changed_int as *const () as usize];

        VT_ACTION_MAIN = [
            dtor_action as *const () as usize,
            base + FN_BASE_QI_RVA,
            base + FN_PAR_ACTION_RVA,
            base + FN_BASE_IS_TYPE_RVA,
            base + FN_BASE_GET_TYPE_RVA,
            base + FN_BASE_S05_RVA,
            base + FN_BASE_S06_RVA,
            base + FN_RET_VOID_RVA,
            eval_visibility as *const () as usize,
            push_binding_action as *const () as usize,
        ];
    }

    hook_vtable_slot("SettingsApp::OnExit", base + VT_SETTINGS_APP_RVA, SLOT_SETTINGS_ON_EXIT, base + FN_SETTINGS_ON_EXIT_RVA, hk_settings_on_exit as *const () as usize, &ORIG_ON_EXIT);
    hook_vtable_slot("SettingsApp::Update", base + VT_SETTINGS_APP_RVA, SLOT_SETTINGS_UPDATE, base + FN_SETTINGS_UPDATE_RVA, hk_settings_update as *const () as usize, &ORIG_UPDATE);

    hook_inline_n("CText::Get", base + FN_CTEXT_GET_RVA, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40], hk_ctext_get as *const () as usize, &ORIG_CTEXT_GET, cave_cursor);
    hook_inline_n("UIFlow::TriggerEvent", base + FN_UIFLOW_TRIGGER_EVENT_RVA, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28], hk_uiflow_trigger_event as *const () as usize, &ORIG_UIFLOW_TRIGGER, cave_cursor);
    hook_inline_n("SettingsVM::PopulateTabs", base + FN_POPULATE_TABS_RVA, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x58], hk_populate_tabs as *const () as usize, &ORIG_POPULATE_TABS, cave_cursor);
    hook_inline_n("SettingsItems::PopulateForTab", base + FN_POPULATE_FOR_TAB_RVA, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], hk_populate_for_tab as *const () as usize, &ORIG_POPULATE_FOR_TAB, cave_cursor);

    // Intercepts every Restore dispatcher so PengVIn never resets the title's own settings.
    hook_inline_n("SettingsVM::RestoreFocused", base + FN_RESTORE_FOCUSED_RVA, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x58], hk_restore_focused as *const () as usize, &ORIG_RESTORE_FOCUSED, cave_cursor);
    hook_inline_n("SettingsVM::RestoreAllUI", base + FN_RESTORE_ALL_UI_RVA, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30], hk_restore_all_ui as *const () as usize, &ORIG_RESTORE_ALL_UI, cave_cursor);
    hook_inline_n("SettingsVM::RestoreTabUI", base + FN_RESTORE_TAB_UI_RVA, &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28], hk_restore_tab_ui as *const () as usize, &ORIG_RESTORE_TAB_UI, cave_cursor);
    hook_inline_n("SettingsVM::RestoreAllConfirm", base + FN_RESTORE_ALL_CONFIRM_RVA, &[0x56, 0x48, 0x83, 0xec, 0x50, 0x48, 0x89, 0xce], hk_restore_all_confirm as *const () as usize, &ORIG_RESTORE_ALL_CONFIRM, cave_cursor);
    hook_inline_n("SettingsVM::RestoreAllDefaults", base + FN_RESTORE_ALL_RVA, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53], hk_restore_all as *const () as usize, &ORIG_RESTORE_ALL, cave_cursor);
    hook_inline_n("SettingsVM::RestoreSingleDefault", base + FN_RESTORE_SINGLE_RVA, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53], hk_restore_single as *const () as usize, &ORIG_RESTORE_SINGLE, cave_cursor);
}

#[cfg(test)]
mod tests {
    use super::*;
    use pengvin_hle::SettingsAcceptInput;
    use std::cell::Cell;
    use std::ffi::CStr;

    const FIRST: SettingsAcceptTarget =
        SettingsAcceptTarget { page: 1, tab: TAB_ADVANCED_ID, row: 0, action: ACT_LOG_DIAG };

    #[test]
    fn focused_action_rows_dispatch_a_matching_accept() {
        let benchmark = new_benchmark_item(BenchmarkAvailability::Available);
        let rows = [
            (benchmark, ACT_RUN_BENCHMARK),
            (new_action_item(990, H_OPT_DIAG, H_DESC_DIAG, ACT_LOG_DIAG, None), ACT_LOG_DIAG),
        ];

        for (row, expected) in rows {
            let row = unsafe { Box::from_raw(row.cast::<PengActionItem>()) };
            for input in [SettingsAcceptInput::Enter, SettingsAcceptInput::PadA] {
                let mut dispatched = Vec::new();
                let target = SettingsAcceptTarget { action: expected, ..FIRST };
                let mut presses = [SettingsAcceptPress { input, target }].into_iter();
                dispatch_focused_action(
                    None,
                    || presses.next(),
                    || {
                        let (action, title) =
                            read_action_row(Some((0, (&raw const *row) as usize, ItemKind::Action)))?;
                        Ok((SettingsAcceptTarget { action, ..FIRST }, title))
                    },
                    |hash| {
                        dispatched.push(hash);
                        true
                    },
                );
                assert_eq!(dispatched, [expected], "row {:#x} via {input:?}", row.hdr.title_hash);
            }
        }
    }

    #[test]
    fn native_action_events_identify_the_requested_row() {
        let actions = [
            (H_OPT_DIAG, H_DESC_DIAG, ACT_LOG_DIAG),
            (H_OPT_RUN_BENCHMARK, H_DESC_RUN_BENCHMARK, ACT_RUN_BENCHMARK),
        ];
        let rows: Vec<_> = actions
            .iter()
            .map(|&(title, desc, action)| {
                let item = new_action_item(1000, title, desc, action, None);
                unsafe { Box::from_raw(item.cast::<PengActionItem>()) }
            })
            .collect();
        let items: Vec<_> = rows
            .iter()
            .map(|row| (0, (&raw const **row) as usize, ItemKind::Action))
            .collect();

        for (index, row) in rows.iter().enumerate() {
            let (target, title) = bound_action(&items, 1, TAB_ADVANCED_ID, row.hdr.action_hash).unwrap();
            assert_eq!(target.row as usize, index);
            assert_eq!(title, actions[index].0);
        }
    }

    #[test]
    fn accept_drops_when_the_page_or_focused_row_no_longer_matches() {
        let disabled = new_benchmark_item(BenchmarkAvailability::Unavailable("unavailable".into()));
        let toggle = new_bool_item(1000, H_OPT_VSYNC, H_DESC_VSYNC, SID_VSYNC, false, false, 0);
        let disabled = unsafe { Box::from_raw(disabled.cast::<PengActionItem>()) };
        let toggle = unsafe { Box::from_raw(toggle.cast::<PengBoolItem>()) };

        for current in [
            Ok((SettingsAcceptTarget { page: 2, ..FIRST }, 0)),
            Ok((SettingsAcceptTarget { row: 1, ..FIRST }, 0)),
            Ok((SettingsAcceptTarget { tab: TAB_DISPLAY_ID, ..FIRST }, 0)),
            Ok((SettingsAcceptTarget { action: ACT_SAVE_NOW, ..FIRST }, 0)),
            Err("page_inactive"),
            read_action_row(Some((0, (&raw const *disabled) as usize, ItemKind::Action)))
                .map(|(action, title)| (SettingsAcceptTarget { action, ..FIRST }, title)),
            read_action_row(Some((SID_VSYNC, (&raw const *toggle) as usize, ItemKind::Bool)))
                .map(|(action, title)| (SettingsAcceptTarget { action, ..FIRST }, title)),
        ] {
            let mut presses = [SettingsAcceptInput::Enter, SettingsAcceptInput::PadA]
                .map(|input| SettingsAcceptPress { input, target: FIRST })
                .into_iter();
            dispatch_focused_action(
                None,
                || presses.next(),
                || current,
                |hash| panic!("unexpected dispatch {hash:#x} with focus {current:?}"),
            );
            assert_eq!(presses.len(), 0);
        }
    }

    #[test]
    fn queued_accepts_recheck_focus_on_the_next_update_after_an_action() {
        let next = SettingsAcceptTarget { row: 1, action: ACT_SAVE_NOW, ..FIRST };
        let mut presses = [
            SettingsAcceptPress { input: SettingsAcceptInput::Enter, target: FIRST },
            SettingsAcceptPress { input: SettingsAcceptInput::PadA, target: FIRST },
            SettingsAcceptPress { input: SettingsAcceptInput::Enter, target: next },
        ].into_iter();
        let focus = Cell::new(FIRST);
        let mut dispatched = Vec::new();

        dispatch_focused_action(
            None,
            || presses.next(),
            || Ok((focus.get(), 0)),
            |action| {
                dispatched.push(action);
                focus.set(next);
                true
            },
        );
        assert_eq!(dispatched, [ACT_LOG_DIAG]);
        assert_eq!(presses.len(), 2);

        dispatch_focused_action(
            None,
            || presses.next(),
            || Ok((focus.get(), 0)),
            |action| {
                dispatched.push(action);
                true
            },
        );
        assert_eq!(dispatched, [ACT_LOG_DIAG, ACT_SAVE_NOW]);
        assert_eq!(presses.len(), 0);
    }

    #[test]
    fn the_benchmark_action_remains_visible_and_explains_why_it_is_disabled() {
        let unavailable = "benchmark route cannot be opened";
        let disabled = new_benchmark_item(BenchmarkAvailability::Unavailable(unavailable.into()));
        let enabled = new_benchmark_item(BenchmarkAvailability::Available);

        let mut disabled = unsafe { Box::from_raw(disabled.cast::<PengActionItem>()) };
        let enabled = unsafe { Box::from_raw(enabled.cast::<PengActionItem>()) };
        let text = benchmark_reason_text(disabled.hdr.disabled_hash).expect("native reason string");
        let reason = unsafe { CStr::from_ptr(text.cast()) };

        assert_eq!(unsafe { eval_visibility(&mut disabled.hdr) }, 1);
        assert_eq!(disabled.hdr.state, 1);
        assert_eq!(disabled.hdr.desc_hash, disabled.hdr.disabled_hash);
        assert_eq!(disabled.hdr.action_hash, 0);
        assert_eq!(reason.to_str().unwrap(), unavailable);
        assert_eq!(enabled.hdr.state, 0);
        assert_eq!(enabled.hdr.disabled_hash, 0);
        assert_eq!(enabled.hdr.preview_hash, 0);
        assert_eq!(enabled.hdr.action_hash, ACT_RUN_BENCHMARK);
    }
}
