#![allow(unsafe_code, non_snake_case)]

use super::config;
use super::gpu_caps::{self, UpscalerBackend};
use super::hook::{hook_inline_n, hook_vtable_slot, read32, read64, rva_if_image};
use super::sys;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;
use pengvin_probe::Mutex;

use crate::revision::{BRANCH as GIT_BRANCH, COUNT as GIT_COUNT, DATE as COMMIT_DATE, SHORT as GIT_HASH};

const VT_SETTINGS_APP_RVA: usize = 0x61b31e0;
const SLOT_SETTINGS_ON_EXIT: usize = 12; // +0x60
const FN_SETTINGS_ON_EXIT_RVA: usize = 0x2350ec0;
const SLOT_SETTINGS_UPDATE: usize = 19; // +0x98
const FN_SETTINGS_UPDATE_RVA: usize = 0x2350ff0;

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
const TAB_UPSCALING_ID: u32 = 0x5056_1002;
const TAB_GRAPHICS_ID: u32 = 0x5056_1003;
const TAB_STYLE_ID: u32 = 0x5056_1004;
const TAB_ABOUT_ID: u32 = 0x5056_1005;

const H_TAB_DISPLAY: u32 = 0x5056_0001;
const H_TAB_UPSCALING: u32 = 0x5056_0002;
const H_TAB_GRAPHICS: u32 = 0x5056_0003;
const H_TAB_STYLE: u32 = 0x5056_0004;
const H_TAB_ABOUT: u32 = 0x5056_0005;

const H_SEC_DISPLAY: u32 = 0x5056_0101;
const H_SEC_CAMERA_HUD: u32 = 0x5056_0102;
const H_SEC_UPSCALER: u32 = 0x5056_0103;
const H_SEC_FRAMEGEN: u32 = 0x5056_0105;
const H_SEC_POSTFX: u32 = 0x5056_0106;
const H_SEC_CONTROLS: u32 = 0x5056_0107;
const H_SEC_STYLE: u32 = 0x5056_0108;
const H_SEC_ACTIONS: u32 = 0x5056_0109;
const H_SEC_ABOUT: u32 = 0x5056_010a;
const H_SEC_RUNTIME: u32 = 0x5056_010b;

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
const H_OPT_REFLEX: u32 = 0x5056_0327;
const H_DESC_REFLEX: u32 = 0x5056_0328;
const H_OPT_AMD_ANTILAG: u32 = 0x5056_0329;
const H_DESC_AMD_ANTILAG: u32 = 0x5056_032a;

const H_OPT_TAA: u32 = 0x5056_0401;
const H_DESC_TAA: u32 = 0x5056_0402;
const H_OPT_MBLUR: u32 = 0x5056_0403;
const H_DESC_MBLUR: u32 = 0x5056_0404;
const H_OPT_MBLUR_SCALE: u32 = 0x5056_0405;
const H_DESC_MBLUR_SCALE: u32 = 0x5056_0406;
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
const H_OPT_LOG_FWD: u32 = 0x5056_050f;
const H_DESC_LOG_FWD: u32 = 0x5056_0510;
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
const H_OPT_DIAG: u32 = 0x5056_0609;
const H_DESC_DIAG: u32 = 0x5056_060a;

const H_DIS_NEED_DLSS_ACTIVE: u32 = 0x5056_0704;
const H_DIS_XESS_NO_SHARP: u32 = 0x5056_0705;
const H_DIS_NEED_NVIDIA: u32 = 0x5056_0707;
const H_DIS_NEED_MBLUR: u32 = 0x5056_0708;
const H_DIS_BUILTIN_FIXED: u32 = 0x5056_0709;
const H_DIS_FG_OFF: u32 = 0x5056_070a;
const H_DIS_FSR3_2X_ONLY: u32 = 0x5056_070b;
const H_DIS_UPS_OFF: u32 = 0x5056_070c;
const H_DIS_UPS_ACTIVE_AA: u32 = 0x5056_070d;

pub const ACT_SAVE_NOW: u32 = 0x5056_a001;
pub const ACT_RESET_DEFAULTS: u32 = 0x5056_a002;
pub const ACT_LOG_DIAG: u32 = 0x5056_a003;
pub const ACT_ABOUT_INFO: u32 = 0x5056_a004;

const SID_WIN_MODE: u32 = 1;
const SID_ASPECT_RATIO: u32 = 8;
const SID_OUT_RES: u32 = 2;
const SID_FPS_CAP: u32 = 3;
const SID_VSYNC: u32 = 4;
const SID_GAMMA: u32 = 5;
const SID_FOV: u32 = 6;
const SID_HUD: u32 = 7;

const SID_UPS_ACTIVE: u32 = 10;
const SID_UPS_QUAL: u32 = 11;
const SID_DLSS_PRESET: u32 = 12;
const SID_SHARPNESS: u32 = 13;
const SID_FG_MODE: u32 = 19;
const SID_FG_BACKEND: u32 = 20;
const SID_REFLEX: u32 = 22;
const SID_AMD_ANTILAG: u32 = 23;

const SID_TAA: u32 = 30;
const SID_MBLUR: u32 = 31;
const SID_MBLUR_SCALE: u32 = 32;
const SID_TEX_DETAIL: u32 = 33;
const SID_HDR_MODE: u32 = 34;
const SID_HDR_TM: u32 = 35;
const SID_HDR_PEAK: u32 = 36;
const SID_INPUT: u32 = 37;
const SID_PROMPTS: u32 = 38;
const SID_INV_Y: u32 = 39;

const SID_RED_BG: u32 = 40;
const SID_SOLID_ICON: u32 = 41;
const SID_STROKE_W: u32 = 42;
const SID_ICON_COLOR: u32 = 43;
const SID_ICON_SIZE: u32 = 44;
const SID_OPACITY: u32 = 45;
const SID_VERBOSE: u32 = 46;
const SID_LOG_FWD: u32 = 47;

static PENGVIN_HEADER_CSTR: &[u8] = b"PENGVIN\0";

static PENGVIN_STRINGS: &[(u32, &[u8])] = &[
    (H_TAB_DISPLAY, b"DISPLAY\0"),
    (H_TAB_UPSCALING, b"UPSCALING\0"),
    (H_TAB_GRAPHICS, b"GRAPHICS\0"),
    (H_TAB_STYLE, b"PENGVIN\0"),
    (H_TAB_ABOUT, b"ABOUT\0"),

    (0x5056_0801, b"EXIT GAME\0"),
    (0x5056_0802, b"Are you sure you want to exit the game?\0"),
    (0x5056_0803, b"CONFIRM\0"),
    (0x5056_0804, b"CANCEL\0"),

    (H_SEC_DISPLAY, b"DISPLAY & WINDOW\0"),
    (H_SEC_CAMERA_HUD, b"CAMERA & HUD\0"),
    (H_SEC_UPSCALER, b"SUPER RESOLUTION\0"),
    (H_SEC_FRAMEGEN, b"FRAME GENERATION & LATENCY\0"),
    (H_SEC_POSTFX, b"ENGINE & HDR\0"),
    (H_SEC_CONTROLS, b"INPUT & PROMPTS\0"),
    (H_SEC_STYLE, b"THEME & SIDEBAR VECTOR ICON\0"),
    (H_SEC_ACTIONS, b"DIAGNOSTICS & ACTIONS\0"),
    (H_SEC_ABOUT, b"PENGVIN BUILD INFORMATION\0"),
    (H_SEC_RUNTIME, b"SYSTEM & DIAGNOSTICS\0"),

    (H_OPT_WIN_MODE, b"Window Mode\0"),
    (H_DESC_WIN_MODE, b"Switch live between Fullscreen and Windowed mode.\0"),
    (H_OPT_ASPECT, b"Aspect Ratio\0"),
    (H_DESC_ASPECT, b"Choose display aspect ratio using built-in VI-Ultrawide patches (Auto uses your monitor's native aspect, e.g. 21:9 with no black bars). Applies on next launch.\0"),
    (H_OPT_OUT_RES, b"Output Resolution\0"),
    (H_DESC_OUT_RES, b"Set output resolution. Resizes live in Windowed mode; in Fullscreen, sets the game's native back-buffer resolution on next launch.\0"),
    (H_OPT_FPS_CAP, b"Frame Rate Limit\0"),
    (H_DESC_FPS_CAP, b"Set live frame rate target (Unlocked, 240, 144, 120, 90, 75, 60, 45, or 30 FPS) on PengVIn's frame clock.\0"),
    (H_OPT_VSYNC, b"VSync\0"),
    (H_DESC_VSYNC, b"Toggle live Vulkan swapchain vertical sync (FIFO vs Immediate) in real time.\0"),
    (H_OPT_GAMMA, b"Gamma\0"),
    (H_DESC_GAMMA, b"Adjust live engine gamma level (0 - 30) directly in GTA VI's SettingsManager.\0"),
    (H_OPT_FOV, b"Player FOV Scale\0"),
    (H_DESC_FOV, b"Live camera field-of-view multiplier (0.50x - 2.00x). Applies immediately.\0"),
    (H_OPT_HUD, b"HUD Scale\0"),
    (H_DESC_HUD, b"Live HUD and minimap Scaleform viewport scale (0.80x - 1.50x). Applies immediately.\0"),

    (H_OPT_UPS_ACTIVE, b"Upscaling Method\0"),
    (H_DESC_UPS_ACTIVE, b"Select super-resolution upscaler (applies on next launch).\nOff renders 100% native; AMD FSR 4.1.2 / 3.1 run on AMD FidelityFX Vulkan; Rockstar TAAU uses GTA VI's temporal upscaler managed by PengVIn.\0"),
    (H_OPT_UPS_QUAL, b"Upscaler Quality\0"),
    (H_DESC_UPS_QUAL, b"Choose internal render scale (Native/AA 100%, Ultra Quality 77%, Quality 67%, Balanced 59%, Performance 50%, Ultra Perf 33%; applies on next launch). Never renders above output resolution.\0"),
    (H_OPT_DLSS_PRESET, b"DLSS Model Preset\0"),
    (H_DESC_DLSS_PRESET, b"Select NVIDIA DLSS NGX preset (Auto, A-F, or DLSS 4/4.5 Transformer Presets J, K, L, M).\0"),
    (H_OPT_SHARPNESS, b"Upscaler Sharpness\0"),
    (H_DESC_SHARPNESS, b"Adjust post-upscale RCAS / NIS sharpening strength (0.00 - 1.00). Disabled for Intel XeSS.\0"),

    (H_OPT_FG_MODE, b"Multiplier\0"),
    (H_DESC_FG_MODE, b"Frame Generation multiplier supported by the selected model (2x, 3x, or 4x).\0"),
    (H_OPT_FG_BACKEND, b"Frame Generation\0"),
    (H_DESC_FG_BACKEND, b"Select Frame Generation model (Off, AMD FSR 3 FG, ANR FG, or NVIDIA DLSS-G on RTX 40+).\0"),
    (H_OPT_REFLEX, b"NVIDIA Reflex Low Latency\0"),
    (H_DESC_REFLEX, b"Reduce render queue latency on NVIDIA GPUs (Off, On, or On + Boost).\0"),
    (H_OPT_AMD_ANTILAG, b"AMD Anti-Lag 2\0"),
    (H_DESC_AMD_ANTILAG, b"Reduce render queue input latency on AMD RDNA GPUs via Vulkan Anti-Lag 2.\0"),

    (H_OPT_TAA, b"Anti-Aliasing\0"),
    (H_DESC_TAA, b"Temporal anti-aliasing when Upscaling is Off. TAA 2 is GTA VI's 2nd-gen RAGE temporal pass (sharper and more stable than base TAA). Applies smoothly on exit.\0"),
    (H_OPT_MBLUR, b"Motion Blur\0"),
    (H_DESC_MBLUR, b"Toggle live camera & object motion blur directly in GTA VI's SettingsManager.\0"),
    (H_OPT_MBLUR_SCALE, b"Motion Blur Intensity\0"),
    (H_DESC_MBLUR_SCALE, b"Scale live motion blur intensity (0.25x - 2.00x). Greyed out when Motion Blur is Off.\0"),
    (H_OPT_TEX_DETAIL, b"Texture Detail\0"),
    (H_DESC_TEX_DETAIL, b"Control streamed texture mip level budget (Full, 1 Level Down, 2 Levels Down).\0"),
    (H_OPT_HDR_MODE, b"HDR Output (Next Boot)\0"),
    (H_DESC_HDR_MODE, b"Configure HDR10 output mode (Auto, Off, On) for next launch.\0"),
    (H_OPT_HDR_TM, b"HDR Tonemapper\0"),
    (H_DESC_HDR_TM, b"Choose between Title Default HDR tonemapper or RenoDX PsychoV.\0"),
    (H_OPT_HDR_PEAK, b"HDR Peak Brightness (Nits)\0"),
    (H_DESC_HDR_PEAK, b"Set target HDR display peak brightness (400 - 4000 nits).\0"),
    (H_OPT_INPUT, b"Input Method\0"),
    (H_DESC_INPUT, b"Select input routing mode (Auto, Controller, Mouse & Keyboard).\0"),
    (H_OPT_PROMPTS, b"Button Prompt Icons\0"),
    (H_DESC_PROMPTS, b"Choose on-screen button prompt style (Auto, Xbox, PlayStation, Keyboard).\0"),
    (H_OPT_INV_Y, b"Mouse Invert Y\0"),
    (H_DESC_INV_Y, b"Invert vertical mouse camera axis.\0"),

    (H_OPT_RED_BG, b"Red Background Filter\0"),
    (H_DESC_RED_BG, b"Apply a soft, dim dark red filter over the PengVIn Settings background and palm trees (stock Settings stays purple).\0"),
    (H_OPT_SOLID_ICON, b"Solid Unfocused Icon\0"),
    (H_DESC_SOLID_ICON, b"Draw the unfocused PengVIn pause sidebar icon with the filled solid SVG instead of the outline SVG.\0"),
    (H_OPT_STROKE_W, b"Icon Stroke Width\0"),
    (H_DESC_STROKE_W, b"Set the Scaleform vector stroke thickness (1.0 - 6.0) for the outline PengVIn sidebar icon.\0"),
    (H_OPT_ICON_COLOR, b"Icon Color Tint\0"),
    (H_DESC_ICON_COLOR, b"Choose the live tint color (White, Vice Pink, Cyan, Gold) for the unfocused PengVIn sidebar icon.\0"),
    (H_OPT_ICON_SIZE, b"Icon Size Preset\0"),
    (H_DESC_ICON_SIZE, b"Scale the PengVIn sidebar vector icon geometry: Compact (80%), Standard (100%), or Large (120%).\0"),
    (H_OPT_OPACITY, b"Icon Opacity\0"),
    (H_DESC_OPACITY, b"Set the ARGB alpha opacity (0.2 - 1.0) of the PengVIn pause sidebar vector icon.\0"),
    (H_OPT_VERBOSE, b"Verbose Event Logging\0"),
    (H_DESC_VERBOSE, b"Log detailed PengVIn menu, tab, and vector icon events to pengvin-menu.log.\0"),
    (H_OPT_LOG_FWD, b"Scaleform Logger (Next Boot)\0"),
    (H_DESC_LOG_FWD, b"Toggle log_forwarders in pengvin-menu.ini to capture Scaleform 4 / fwui calls on next launch.\0"),
    (H_OPT_SAVE_NOW, b"Save Settings Now\0"),
    (H_DESC_SAVE_NOW, b"Settings save automatically when exiting PengVIn Settings. Press A to flush pengvin-menu.ini immediately.\0"),
    (H_OPT_RESET, b"Reset PengVIn Defaults\0"),
    (H_DESC_RESET, b"Press A (or Y Restore All) to reset ONLY PengVIn settings to defaults without touching official GTA VI settings.\0"),

    (H_OPT_ABOUT_VER, b"PengVIn Version\0"),
    (H_OPT_ABOUT_BUILD, b"Build Code\0"),
    (H_OPT_ABOUT_TITLE, b"Target Title\0"),
    (H_OPT_ABOUT_GPU, b"Graphics Device\0"),
    (H_OPT_DIAG, b"Log Live Diagnostics\0"),
    (H_DESC_DIAG, b"Press A to dump PengVIn build info, Vulkan GPU capabilities, SettingsManager state, and config to pengvin-menu.log.\0"),

    (H_DIS_NEED_DLSS_ACTIVE, b"Unavailable: Select NVIDIA DLSS as the active upscaler to choose a DLSS preset.\0"),
    (H_DIS_XESS_NO_SHARP, b"Unavailable: Intel XeSS does not support built-in sharpening.\0"),
    (H_DIS_NEED_NVIDIA, b"Unavailable: NVIDIA Reflex requires an NVIDIA GPU.\0"),
    (H_DIS_NEED_MBLUR, b"Unavailable: Enable Motion Blur above to adjust Motion Blur Intensity.\0"),
    (H_DIS_BUILTIN_FIXED, b"Locked: Select an upscaling method above to adjust Upscaler Quality.\0"),
    (H_DIS_FG_OFF, b"Locked: Select a Frame Generation model above to configure Multiplier.\0"),
    (H_DIS_FSR3_2X_ONLY, b"Locked: AMD FSR 3 Frame Generation supports fixed 2x interpolation only.\0"),
    (H_DIS_UPS_OFF, b"Locked: Upscaling is Off (rendering at 100% native resolution).\0"),
    (H_DIS_UPS_ACTIVE_AA, b"Locked: Active super-resolution upscaler handles temporal anti-aliasing.\0"),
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
        let pkg_ver = env!("CARGO_PKG_VERSION");

        let caps = gpu_caps::get();
        let (bw, bh) = super::engine::boot_output_size();
        let res_str = if bw > 0 && bh > 0 {
            format!("{bw}x{bh}")
        } else {
            String::from("1920x1080")
        };

        let ver_desc = leak_cstr(format!(
            "PengVIn v{pkg_ver} ({GIT_BRANCH}) — Native Xbox Series X translation runtime, Vulkan D3D12X backend, and in-game Settings framework."
        ));
        let build_desc = leak_cstr(format!(
            "Build Code: {GIT_HASH} (r{GIT_COUNT}, {COMMIT_DATE}) | Branch: {GIT_BRANCH} | Profile: Release (x86_64-pc-windows-msvc)"
        ));
        let title_desc = leak_cstr(format!(
            "Grand Theft Auto VI v1.0.2.1 (Engine 930.048.020-vb_sub_story, Console: Xbox Series X, Boot Output: {res_str})"
        ));
        let gpu_desc = leak_cstr(format!(
            "{} | PCI {:04x}:{:04x} | Arch: {:?} | Upscalers: {}",
            caps.adapter_name,
            caps.card.vendor,
            caps.card.device,
            caps.amd_rdna,
            gpu_caps::supported_upscalers()
                .iter()
                .map(|b| b.name())
                .collect::<Vec<_>>()
                .join(", "),
        ));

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
static LBL_ASPECT_RATIO: [&[u8]; 6] = [
    b"Auto   1\0",
    b"16:9   2\0",
    b"16:10   3\0",
    b"21:9   4\0",
    b"32:9   5\0",
    b"4:3   6\0",
];
static LBL_OUT_RES: [&[u8]; 9] = [
    b"Native   1\0",
    b"3840x2160   2\0",
    b"3840x1600   3\0",
    b"3440x1440   4\0",
    b"2560x1440   5\0",
    b"2560x1080   6\0",
    b"1920x1080   7\0",
    b"1664x936   8\0",
    b"1280x720   9\0",
];
static LBL_FPS_CAP: [&[u8]; 9] = [
    b"Unlocked   1\0",
    b"240 FPS   2\0",
    b"144 FPS   3\0",
    b"120 FPS   4\0",
    b"90 FPS   5\0",
    b"75 FPS   6\0",
    b"60 FPS   7\0",
    b"45 FPS   8\0",
    b"30 FPS   9\0",
];
static LBL_UPS_QUAL: [&[u8]; 6] = [
    b"Native/AA   1\0",
    b"Ultra Quality   2\0",
    b"Quality   3\0",
    b"Balanced   4\0",
    b"Performance   5\0",
    b"Ultra Perf   6\0",
];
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
static LBL_FG_MODE: [&[u8]; 3] = [
    b"2x   1\0",
    b"3x   2\0",
    b"4x   3\0",
];
static LBL_REFLEX: [&[u8]; 3] = [
    b"Off   1\0",
    b"On   2\0",
    b"On + Boost   3\0",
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
            .map(|(i, &b)| {
                let short = match b {
                    UpscalerBackend::Native => "Off (Native)",
                    UpscalerBackend::Dlss => "NVIDIA DLSS",
                    UpscalerBackend::Fsr3 => "AMD FSR 3.1",
                    UpscalerBackend::Fsr4 => "AMD FSR 4.1.2",
                    UpscalerBackend::XeSS => "Intel XeSS",
                    UpscalerBackend::Sgsr2 => "SGSR 2",
                    UpscalerBackend::BuiltIn => "Rockstar TAAU",
                };
                leak_cstr(format!("{short}   {}", i + 1))
            })
            .collect();

        let fg_backends = gpu_caps::supported_fg_backends();
        let fg_labels = fg_backends
            .iter()
            .enumerate()
            .map(|(i, &id)| {
                let short = match id {
                    1 => "AMD FSR 3 FG",
                    2 => "ANR FG",
                    3 => "NVIDIA DLSS-G",
                    _ => "Off",
                };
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
static ACTIVE_TAB_ID: AtomicU32 = AtomicU32::new(0);
static PENDING_UI_REFRESH: AtomicBool = AtomicBool::new(false);
static REPOLL_PENDING: AtomicBool = AtomicBool::new(false);
static REPOLL_AFTER_TITLES: AtomicU32 = AtomicU32::new(0);
static REPOLL_SECOND_PASS: AtomicU32 = AtomicU32::new(0);
static PAGE_OPEN_COUNT: AtomicU64 = AtomicU64::new(0);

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
    let opens = PAGE_OPEN_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    config::reload_if_changed_on_disk();
    PENGVIN_PAGE_ACTIVE.store(true, Ordering::SeqCst);
    REPOLL_PENDING.store(true, Ordering::Release);
    REPOLL_AFTER_TITLES.store(0, Ordering::Release);
    super::theme::sync_background_tint(true);
    super::log(&format!(
        "[PengVIn] Entering PengVIn page (open #{opens}; {})",
        config::summary()
    ));
}

fn title_to_stepper_sid(s: &str) -> Option<u32> {
    match s {
        "Window Mode" => Some(SID_WIN_MODE),
        "Aspect Ratio" => Some(SID_ASPECT_RATIO),
        "Output Resolution" => Some(SID_OUT_RES),
        "Frame Rate Limit" => Some(SID_FPS_CAP),
        "Upscaling Method" => Some(SID_UPS_ACTIVE),
        "Upscaler Quality" => Some(SID_UPS_QUAL),
        "DLSS Model Preset" => Some(SID_DLSS_PRESET),
        "Frame Generation" => Some(SID_FG_BACKEND),
        "Multiplier" => Some(SID_FG_MODE),
        "NVIDIA Reflex Low Latency" => Some(SID_REFLEX),
        "Anti-Aliasing" | "Anti-Aliasing (TAA)" => Some(SID_TAA),
        "Texture Detail" => Some(SID_TEX_DETAIL),
        "HDR Output (Next Boot)" => Some(SID_HDR_MODE),
        "HDR Tonemapper" => Some(SID_HDR_TM),
        "Input Method" => Some(SID_INPUT),
        "Button Prompt Icons" => Some(SID_PROMPTS),
        "Icon Color Tint" => Some(SID_ICON_COLOR),
        "Icon Size Preset" => Some(SID_ICON_SIZE),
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
    let slice: &[&[u8]] = match sid {
        SID_WIN_MODE => &LBL_WIN_MODE,
        SID_ASPECT_RATIO => &LBL_ASPECT_RATIO,
        SID_OUT_RES => &LBL_OUT_RES,
        SID_FPS_CAP => &LBL_FPS_CAP,
        SID_UPS_QUAL => &LBL_UPS_QUAL,
        SID_DLSS_PRESET => &LBL_DLSS_PRESET,
        SID_FG_MODE => &LBL_FG_MODE,
        SID_REFLEX => &LBL_REFLEX,
        SID_TAA => &LBL_TAA,
        SID_TEX_DETAIL => &LBL_TEX_DETAIL,
        SID_HDR_MODE => &LBL_HDR_MODE,
        SID_HDR_TM => &LBL_HDR_TM,
        SID_INPUT => &LBL_INPUT,
        SID_PROMPTS => &LBL_PROMPTS,
        SID_ICON_COLOR => &LBL_ICON_COLOR,
        SID_ICON_SIZE => &LBL_ICON_SIZE,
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

    let num: usize = s.parse().ok()?;
    if !(1..=16).contains(&num) || !is_stepper_numerator(node) {
        return None;
    }
    resolve_pending_title_rows();
    if let Some(row) = find_exact_row_node(node)
        && let Ok(map) = ROW_SID_MAP.lock()
            && let Some(&(_, sid)) = map.iter().find(|e| e.0 == row) {
                return lookup_stepper_label(sid, num);
            }
    if let Some(sid) = find_row_sid_by_lca(node) {
        return lookup_stepper_label(sid, num);
    }
    None
}

pub fn handle_action_hash(h: u32) -> bool {
    match h {
        ACT_SAVE_NOW => {
            let ok = config::save();
            super::log(&format!(
                "[PengVIn] Action triggered: Save Settings Now -> ok={ok} ({})",
                config::summary()
            ));
            true
        }
        ACT_RESET_DEFAULTS => {
            config::reset_defaults();
            PENDING_UI_REFRESH.store(true, Ordering::SeqCst);
            super::log(&format!(
                "[PengVIn] Action triggered: Reset PengVIn Defaults -> ({})",
                config::summary()
            ));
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
        ACT_ABOUT_INFO => {
            let caps = gpu_caps::get();
            super::log(&format!(
                "[PengVIn] About: PengVIn v{} build {} (r{}, {}, {}) | GPU: {:?}",
                env!("CARGO_PKG_VERSION"),
                GIT_HASH,
                GIT_COUNT,
                GIT_BRANCH,
                COMMIT_DATE,
                caps.adapter_name,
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
            SID_VSYNC => u8::from(config::vsync_enabled()),
            SID_AMD_ANTILAG => u8::from(config::amd_antilag()),
            SID_MBLUR => u8::from(config::motion_blur()),
            SID_INV_Y => u8::from(config::mouse_invert_y()),
            SID_RED_BG => u8::from(config::red_background_tint()),
            SID_SOLID_ICON => u8::from(config::solid_unfocused_icon()),
            SID_VERBOSE => u8::from(config::verbose_logging()),
            SID_LOG_FWD => u8::from(config::log_forwarders()),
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
            SID_GAMMA => config::gamma(),
            SID_FOV => config::fov_scale(),
            SID_HUD => config::hud_scale(),
            SID_SHARPNESS => config::upscaler_sharpness(),
            SID_MBLUR_SCALE => config::motion_blur_scale(),
            SID_HDR_PEAK => config::hdr_peak_nits(),
            SID_STROKE_W => config::icon_stroke_width(),
            SID_OPACITY => config::icon_opacity(),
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
            SID_WIN_MODE => config::window_mode(),
            SID_ASPECT_RATIO => config::aspect_ratio(),
            SID_OUT_RES => config::output_res_preset(),
            SID_FPS_CAP => config::frame_rate_preset(),
            SID_UPS_ACTIVE => upscaler_compact_idx(config::upscaler_backend()),
            SID_UPS_QUAL => config::upscaler_quality(),
            SID_DLSS_PRESET => config::dlss_preset(),
            SID_FG_MODE => config::frame_gen_mode(),
            SID_FG_BACKEND => fg_backend_compact_idx(config::frame_gen_backend()),
            SID_REFLEX => config::reflex_mode(),
            SID_TAA => config::taa_mode(),
            SID_TEX_DETAIL => config::texture_detail(),
            SID_HDR_MODE => config::hdr_mode(),
            SID_HDR_TM => config::hdr_tonemapper(),
            SID_INPUT => config::input_method(),
            SID_PROMPTS => config::prompt_style(),
            SID_ICON_COLOR => config::icon_color(),
            SID_ICON_SIZE => config::icon_size_preset(),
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
    if item.hdr.state == 1 {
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
        SID_VSYNC => { config::set_vsync_enabled(v); "VSync" }
        SID_AMD_ANTILAG => { config::set_amd_antilag(v); "AMD Anti-Lag 2" }
        SID_MBLUR => {
            config::set_motion_blur(v);
            sync_dependent_rows_in_place();
            "Motion Blur"
        }
        SID_INV_Y => { config::set_mouse_invert_y(v); "Mouse Invert Y" }
        SID_RED_BG => { config::set_red_background_tint(v); "Red Background Filter" }
        SID_SOLID_ICON => { config::set_solid_unfocused_icon(v); "Solid Unfocused Icon" }
        SID_VERBOSE => { config::set_verbose_logging(v); "Verbose Event Logging" }
        SID_LOG_FWD => { config::set_log_forwarders(v); "Scaleform Logger (Next Boot)" }
        _ => "Toggle",
    };
    super::log(&format!("[PengVIn] Setting changed: {name} = {}", if v { "ON" } else { "OFF" }));
    config::mark_dirty();
}

unsafe extern "win64" fn on_changed_float(obs_at_60: usize) {
    let item = unsafe { &mut *(obs_at_60.wrapping_sub(0x60) as *mut PengFloatItem) };
    if item.hdr.state == 1 {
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
        SID_GAMMA => { config::set_gamma(v); "Gamma" }
        SID_FOV => { config::set_fov_scale(v); "Player FOV Scale" }
        SID_HUD => { config::set_hud_scale(v); "HUD Scale" }
        SID_SHARPNESS => { config::set_upscaler_sharpness(v); "Upscaler Sharpness" }
        SID_MBLUR_SCALE => { config::set_motion_blur_scale(v); "Motion Blur Intensity" }
        SID_HDR_PEAK => { config::set_hdr_peak_nits(v); "HDR Peak Brightness" }
        SID_STROKE_W => { config::set_icon_stroke_width(v); "Icon Stroke Width" }
        SID_OPACITY => { config::set_icon_opacity(v); "Icon Opacity" }
        _ => "Slider",
    };
    super::log(&format!("[PengVIn] Setting changed: {name} = {v:.2}"));
    config::mark_dirty();
}

unsafe extern "win64" fn on_changed_int(obs_at_60: usize) {
    let item = unsafe { &mut *(obs_at_60.wrapping_sub(0x60) as *mut PengIntItem) };
    if item.hdr.state == 1 {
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
            config::set_window_mode(v);
            super::log(&format!("[PengVIn] Setting changed: Window Mode = {}", super::display::mode_name(v)));
        }
        SID_ASPECT_RATIO => {
            config::set_aspect_ratio(v);
            super::log(&format!("[PengVIn] Setting changed: Aspect Ratio = {}", config::aspect_ratio_name(v)));
        }
        SID_OUT_RES => {
            config::set_output_res_preset(v);
            super::log(&format!("[PengVIn] Setting changed: Output Resolution = {}", super::display::res_name(v)));
        }
        SID_FPS_CAP => {
            config::set_frame_rate_preset(v);
            super::log(&format!("[PengVIn] Setting changed: Frame Rate Limit = {}", config::frame_rate_name(v)));
        }
        SID_UPS_ACTIVE => {
            let cc = compact_choices();
            let backend = cc.upscalers.get(v as usize).copied().unwrap_or(UpscalerBackend::Native);
            config::set_upscaler_backend(backend as i32);
            sync_dependent_rows_in_place();
            super::log(&format!("[PengVIn] Setting changed: Upscaling Method = {}", backend.name()));
        }
        SID_UPS_QUAL => {
            config::set_upscaler_quality(v);
            super::log(&format!("[PengVIn] Setting changed: Upscaler Quality = {}", config::upscaler_quality_name(v)));
        }
        SID_DLSS_PRESET => {
            config::set_dlss_preset(v);
            super::log(&format!("[PengVIn] Setting changed: DLSS Model Preset = {}", config::dlss_preset_name(v)));
        }
        SID_FG_MODE => {
            config::set_frame_gen_mode(v);
            super::log(&format!("[PengVIn] Setting changed: Multiplier = {}", config::frame_gen_mode_name(v)));
        }
        SID_FG_BACKEND => {
            let cc = compact_choices();
            let fg_id = cc.fg_backends.get(v as usize).copied().unwrap_or(0);
            config::set_frame_gen_backend(fg_id);
            // FSR 3 FG (1) caps at 2x (0); ANR FG (2) & DLSS-G (3) support 2x/3x/4x (0..=2)
            let mult_max = if fg_id == 2 || fg_id == 3 { 2 } else { 0 };
            if config::frame_gen_mode() > mult_max {
                config::set_frame_gen_mode(mult_max);
            }
            sync_dependent_rows_in_place();
            super::log(&format!("[PengVIn] Setting changed: Frame Generation = {}", config::frame_gen_backend_name(fg_id)));
        }
        SID_REFLEX => {
            config::set_reflex_mode(v);
            super::log(&format!("[PengVIn] Setting changed: NVIDIA Reflex = {}", config::reflex_mode_name(v)));
        }
        SID_TAA => {
            config::set_taa_mode(v);
            super::log(&format!("[PengVIn] Setting changed: Anti-Aliasing = {}", config::taa_mode_name(v)));
        }
        SID_TEX_DETAIL => {
            config::set_texture_detail(v);
            super::log(&format!("[PengVIn] Setting changed: Texture Detail = {v}"));
        }
        SID_HDR_MODE => {
            config::set_hdr_mode(v);
            super::log(&format!("[PengVIn] Setting changed: HDR Mode = {v}"));
        }
        SID_HDR_TM => {
            config::set_hdr_tonemapper(v);
            super::log(&format!("[PengVIn] Setting changed: HDR Tonemapper = {v}"));
        }
        SID_INPUT => {
            config::set_input_method(v);
            super::log(&format!("[PengVIn] Setting changed: Input Method = {v}"));
        }
        SID_PROMPTS => {
            config::set_prompt_style(v);
            super::log(&format!("[PengVIn] Setting changed: Button Prompts = {v}"));
        }
        SID_ICON_COLOR => {
            config::set_icon_color(v);
            super::log(&format!("[PengVIn] Setting changed: Icon Color Tint = {}", config::icon_color_name(v)));
        }
        SID_ICON_SIZE => {
            config::set_icon_size_preset(v);
            super::log(&format!("[PengVIn] Setting changed: Icon Size Preset = {}", config::icon_size_name(v)));
        }
        _ => {}
    }
    config::mark_dirty();
}

// `cached_*`, `value`, `val_minus_min` and `max_minus_min` start as sentinels so the first `push_binding_*` always diffs.

#[allow(clippy::too_many_arguments)]
fn make_header(
    vt0: *const usize,
    priority: u32,
    title_hash: u32,
    desc_hash: u32,
    preview_or_action_hash: u32,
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
        preview_hash: preview_or_action_hash,
        disabled_hash: if disabled { disabled_hash } else { 0 },
        action_hash: preview_or_action_hash,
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

fn new_action_item(priority: u32, title: u32, desc: u32, action_hash: u32) -> *mut u8 {
    let b = Box::new(PengActionItem {
        hdr: make_header(
            (&raw const VT_ACTION_MAIN) as *const usize,
            priority, title, desc, action_hash, 0, TPL_ACTION, 0, false,
        ),
    });
    Box::into_raw(b) as *mut u8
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
    let saved = if was_pengvin {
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
        config::save_if_dirty()
    } else {
        false
    };

    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_ON_EXIT.load(Ordering::Acquire)) };
    orig(app);

    if was_pengvin {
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
    let ups = config::upscaler_backend();
    let fg_model = config::frame_gen_backend();
    let mblur = config::motion_blur();

    for (sid, ptr, kind) in snapshot {
        if ptr < 0x10000 {
            continue;
        }
        unsafe {
            match (sid, kind) {
                (SID_UPS_QUAL, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    let disabled = ups == UpscalerBackend::Native as i32;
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
                (SID_FG_MODE, ItemKind::Int) => {
                    let item = &mut *(ptr as *mut PengIntItem);
                    let (disabled, reason, new_max) = match fg_model {
                        0 => (true, H_DIS_FG_OFF, 2),
                        1 => (true, H_DIS_FSR3_2X_ONLY, 0),
                        _ => (false, 0, 2),
                    };
                    item.hdr.state = u8::from(disabled);
                    item.hdr.disabled_hash = reason;
                    item.max = new_max;
                    let target_val = config::frame_gen_mode().min(new_max);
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
    let mapped = ROW_SID_MAP.lock().map(|m| m.len()).unwrap_or(0);
    let titles = ROW_TITLE_NODES.lock().map(|t| t.len()).unwrap_or(0);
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

unsafe extern "win64" fn hk_settings_update(app: usize) {
    let orig: extern "win64" fn(usize) =
        unsafe { std::mem::transmute(ORIG_UPDATE.load(Ordering::Acquire)) };
    orig(app);
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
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

fn restore_focused_item(vm: usize, tag: &str) {
    let focused_idx = read32(vm + 0x1b70).unwrap_or(0) as usize;
    let entry = ACTIVE_TAB_ITEMS
        .lock()
        .ok()
        .and_then(|v| v.get(focused_idx).copied());
    if let Some((sid, ptr, kind)) = entry
        && sid != 0 {
            let name = config::reset_single(sid);
            unsafe { push_item_in_place(ptr, kind) };
            super::log(&format!(
                "[PengVIn] {tag} -> reset focused row[{focused_idx}] sid={sid} ({name}) in-place"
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
            let _ = config::reset_single(sid);
            unsafe { push_item_in_place(ptr, kind) };
            reset_cnt += 1;
        }
    }
    super::log(&format!(
        "[PengVIn] {tag} -> reset {reset_cnt} setting(s) on active PengVIn tab in-place (other tabs & official GTA VI settings untouched)"
    ));
}

unsafe extern "win64" fn hk_restore_focused(vm: usize) {
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        restore_focused_item(vm, "RESTORE DEFAULT (X/F)");
        return;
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

static DYN_DESC_UPS_ACTIVE: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static DYN_DESC_UPS_QUAL: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static DYN_DESC_ASPECT: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static DYN_DESC_OUT_RES: Mutex<Vec<u8>> = Mutex::new(Vec::new());

fn dynamic_boot_desc(hash: u32) -> Option<*const u8> {
    let st = super::boot_state()?;
    let (slot, base_s, mismatch_note): (&Mutex<Vec<u8>>, &str, Option<String>) = match hash {
        H_DESC_UPS_ACTIVE => {
            let cur = config::upscaler_backend();
            let note = (cur != st.upscaler).then(|| {
                format!(
                    "\nActive this session: {} (restart game to apply {}).",
                    UpscalerBackend::from_i32(st.upscaler).name(),
                    UpscalerBackend::from_i32(cur).name()
                )
            });
            (
                &DYN_DESC_UPS_ACTIVE,
                "Select super-resolution upscaler (applies on next launch).\nOff renders 100% native; AMD FSR 4.1.2 / 3.1 run on AMD FidelityFX Vulkan; Rockstar TAAU uses GTA VI's temporal upscaler managed by PengVIn.",
                note,
            )
        }
        H_DESC_UPS_QUAL => {
            let cur = config::upscaler_quality();
            let note = (st.upscaler != UpscalerBackend::Native as i32 && cur != st.quality).then(|| {
                format!(
                    "\nActive this session: {} (restart game to apply {}).",
                    config::upscaler_quality_name(st.quality),
                    config::upscaler_quality_name(cur)
                )
            });
            (
                &DYN_DESC_UPS_QUAL,
                "Choose internal render scale (Native/AA 100%, Ultra Quality 77%, Quality 67%, Balanced 59%, Performance 50%, Ultra Perf 33%; applies on next launch). Never renders above output resolution.",
                note,
            )
        }
        H_DESC_ASPECT => {
            let cur = config::aspect_ratio();
            let note = (cur != st.aspect).then(|| {
                format!(
                    "\nActive this session: {} ({}x{}) — restart game to apply {}.",
                    config::aspect_ratio_name(st.aspect),
                    st.rx,
                    st.ry,
                    config::aspect_ratio_name(cur)
                )
            });
            (
                &DYN_DESC_ASPECT,
                "Choose display aspect ratio using built-in VI-Ultrawide patches (Auto uses your monitor's native aspect, e.g. 21:9 with no black bars). Applies on next launch.",
                note,
            )
        }
        H_DESC_OUT_RES => {
            let cur = config::output_res_preset();
            let note = (cur != st.res_preset && config::window_mode() != super::display::MODE_WINDOWED).then(|| {
                format!(
                    "\nActive this session: {}x{} — restart game to apply {}.",
                    st.rx,
                    st.ry,
                    super::display::res_name(cur)
                )
            });
            (
                &DYN_DESC_OUT_RES,
                "Set output resolution. Resizes live in Windowed mode; in Fullscreen, sets the game's native back-buffer resolution on next launch.",
                note,
            )
        }
        _ => return None,
    };
    let note = mismatch_note?;
    if let Ok(mut buf) = slot.lock() {
        buf.clear();
        buf.extend_from_slice(base_s.as_bytes());
        buf.extend_from_slice(note.as_bytes());
        buf.push(0);
        return Some(buf.as_ptr());
    }
    None
}

unsafe extern "win64" fn hk_ctext_get(ctx: usize, hash: u32, flag: u32) -> *const u8 {
    if (hash & 0xffff_0000) == 0x5056_0000 {
        match hash {
            H_DESC_ABOUT_VER => return about_strings().ver_desc.as_ptr(),
            H_DESC_ABOUT_BUILD => return about_strings().build_desc.as_ptr(),
            H_DESC_ABOUT_TITLE => return about_strings().title_desc.as_ptr(),
            H_DESC_ABOUT_GPU => return about_strings().gpu_desc.as_ptr(),
            H_DESC_UPS_ACTIVE | H_DESC_UPS_QUAL | H_DESC_ASPECT | H_DESC_OUT_RES => {
                if let Some(p) = dynamic_boot_desc(hash) {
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
    if PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        if handle_action_hash(event_hash) {
            return 1;
        }
        if config::verbose_logging() {
            super::log(&format!("[PengVIn] UIFlow::TriggerEvent(flow={flow:#x}, hash={event_hash:#x})"));
        }
    }
    let orig: extern "win64" fn(usize, u32) -> u8 =
        unsafe { std::mem::transmute(ORIG_UIFLOW_TRIGGER.load(Ordering::Acquire)) };
    orig(flow, event_hash)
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
            (TAB_UPSCALING_ID, H_TAB_UPSCALING),
            (TAB_GRAPHICS_ID, H_TAB_GRAPHICS),
            (TAB_STYLE_ID, H_TAB_STYLE),
            (TAB_ABOUT_ID, H_TAB_ABOUT),
        ] {
            add_tab(vm, &tab_id, title_hash, title_hash, TAB_LAYOUT_LIST);
        }
    }
    super::theme::sync_background_tint(true);
    if config::verbose_logging() {
        super::log("[PengVIn] PopulateTabs: injected 5 custom tabs (DISPLAY, UPSCALING, GRAPHICS, PENGVIN, ABOUT)");
    }
}

unsafe extern "win64" fn hk_populate_for_tab(items: usize, tab_id_ptr: *const u32) {
    let orig: extern "win64" fn(usize, *const u32) =
        unsafe { std::mem::transmute(ORIG_POPULATE_FOR_TAB.load(Ordering::Acquire)) };
    if !PENGVIN_PAGE_ACTIVE.load(Ordering::Acquire) {
        orig(items, tab_id_ptr);
        return;
    }
    let tab_id = if tab_id_ptr.is_null() { 0 } else { unsafe { *tab_id_ptr } };

    let zero: u32 = 0;
    orig(items, &zero);
    if tab_id == 0 {
        return;
    }

    if let Ok(mut items_vec) = ACTIVE_TAB_ITEMS.lock() {
        items_vec.clear();
    }
    let prev_tab = ACTIVE_TAB_ID.swap(tab_id, Ordering::AcqRel);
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

        match tab_id {
            TAB_DISPLAY_ID => {
                let win_val = config::window_mode().min(1);
                let s1 = get_sec(items, &SectionKey { hash: H_SEC_DISPLAY, sort_order: 100 });
                push_item_to_section(base, s1, new_int_item(1000, H_OPT_WIN_MODE, H_DESC_WIN_MODE, SID_WIN_MODE, win_val, 0, 1, 1, false, 0));
                push_item_to_section(base, s1, new_int_item(995, H_OPT_ASPECT, H_DESC_ASPECT, SID_ASPECT_RATIO, config::aspect_ratio(), 0, 5, 1, false, 0));
                push_item_to_section(base, s1, new_int_item(990, H_OPT_OUT_RES, H_DESC_OUT_RES, SID_OUT_RES, config::output_res_preset(), 0, 8, 1, false, 0));
                push_item_to_section(base, s1, new_int_item(980, H_OPT_FPS_CAP, H_DESC_FPS_CAP, SID_FPS_CAP, config::frame_rate_preset(), 0, 8, 1, false, 0));
                push_item_to_section(base, s1, new_bool_item(970, H_OPT_VSYNC, H_DESC_VSYNC, SID_VSYNC, config::vsync_enabled(), false, 0));
                push_item_to_section(base, s1, new_float_item(960, H_OPT_GAMMA, H_DESC_GAMMA, SID_GAMMA, config::gamma(), 0.0, 30.0, 1.0, false, 0));

                let s2 = get_sec(items, &SectionKey { hash: H_SEC_CAMERA_HUD, sort_order: 90 });
                push_item_to_section(base, s2, new_float_item(1000, H_OPT_FOV, H_DESC_FOV, SID_FOV, config::fov_scale(), 0.5, 2.0, 0.05, false, 0));
                push_item_to_section(base, s2, new_float_item(990, H_OPT_HUD, H_DESC_HUD, SID_HUD, config::hud_scale(), 0.8, 1.5, 0.05, false, 0));
            }
            TAB_UPSCALING_ID => {
                let active_ups = config::upscaler_backend();
                let ups_is_off = active_ups == UpscalerBackend::Native as i32;
                let ups_max = (cc.upscalers.len().saturating_sub(1)) as i32;

                let s1 = get_sec(items, &SectionKey { hash: H_SEC_UPSCALER, sort_order: 100 });
                push_item_to_section(base, s1, new_int_item(1000, H_OPT_UPS_ACTIVE, H_DESC_UPS_ACTIVE, SID_UPS_ACTIVE, upscaler_compact_idx(active_ups), 0, ups_max, 1, false, 0));
                push_item_to_section(base, s1, new_int_item(990, H_OPT_UPS_QUAL, H_DESC_UPS_QUAL, SID_UPS_QUAL, config::upscaler_quality(), 0, 5, 1, ups_is_off, H_DIS_UPS_OFF));
                push_item_to_section(base, s1, new_int_item(985, H_OPT_TAA, H_DESC_TAA, SID_TAA, config::taa_mode(), 0, 2, 1, !ups_is_off, H_DIS_UPS_ACTIVE_AA));
            }
            TAB_GRAPHICS_ID => {
                let s1 = get_sec(items, &SectionKey { hash: H_SEC_POSTFX, sort_order: 100 });
                push_item_to_section(base, s1, new_bool_item(990, H_OPT_MBLUR, H_DESC_MBLUR, SID_MBLUR, config::motion_blur(), false, 0));
                push_item_to_section(base, s1, new_float_item(980, H_OPT_MBLUR_SCALE, H_DESC_MBLUR_SCALE, SID_MBLUR_SCALE, config::motion_blur_scale(), 0.25, 2.0, 0.25, !config::motion_blur(), H_DIS_NEED_MBLUR));
            }
            TAB_STYLE_ID => {
                let s2 = get_sec(items, &SectionKey { hash: H_SEC_ACTIONS, sort_order: 90 });
                push_item_to_section(base, s2, new_bool_item(1000, H_OPT_VERBOSE, H_DESC_VERBOSE, SID_VERBOSE, config::verbose_logging(), false, 0));
                push_item_to_section(base, s2, new_bool_item(990, H_OPT_LOG_FWD, H_DESC_LOG_FWD, SID_LOG_FWD, config::log_forwarders(), false, 0));
            }
            TAB_ABOUT_ID => {
                let s1 = get_sec(items, &SectionKey { hash: H_SEC_ABOUT, sort_order: 100 });
                push_item_to_section(base, s1, new_action_item(1000, H_OPT_ABOUT_VER, H_DESC_ABOUT_VER, ACT_ABOUT_INFO));
                push_item_to_section(base, s1, new_action_item(990, H_OPT_ABOUT_BUILD, H_DESC_ABOUT_BUILD, ACT_ABOUT_INFO));
                push_item_to_section(base, s1, new_action_item(980, H_OPT_ABOUT_TITLE, H_DESC_ABOUT_TITLE, ACT_ABOUT_INFO));

                let s2 = get_sec(items, &SectionKey { hash: H_SEC_RUNTIME, sort_order: 90 });
                push_item_to_section(base, s2, new_action_item(1000, H_OPT_ABOUT_GPU, H_DESC_ABOUT_GPU, ACT_LOG_DIAG));
                push_item_to_section(base, s2, new_action_item(990, H_OPT_DIAG, H_DESC_DIAG, ACT_LOG_DIAG));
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
