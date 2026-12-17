use super::{Interval, shared};
use crate::pengvin_menu::{engine, gpu_caps, ultrawide};
use pengvin_core::hud::Level;
use pengvin_probe::Mutex;

#[derive(Clone, Copy, Default)]
enum Edit<T> {
    #[default]
    Keep,
    Set(T),
    Reset,
}

static DRAFT: Mutex<Option<Draft>> = Mutex::new(None);

fn read<T: Copy>(field: impl FnOnce(&Draft) -> Edit<T>) -> Edit<T> {
    DRAFT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map_or(Edit::Keep, field)
}

fn edit(change: impl FnOnce(&mut Draft)) {
    if let Some(draft) = DRAFT.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        change(draft);
    }
}

pub fn begin() {
    DRAFT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_default();
}

fn display() -> &'static crate::settings::Display {
    &super::inherited_settings().display
}

macro_rules! rows {
    ($($id:ident = $number:literal: $field:ident, $set:ident, $ty:ty, $default:expr $(=> $reset:expr)?;)+) => {
        pub mod ids {
            $(pub const $id: u32 = $number;)+
        }

        #[derive(Default)]
        struct Draft {
            $($field: Edit<$ty>,)+
        }

        $(
            pub fn $field() -> $ty {
                match read(|draft| draft.$field) {
                    Edit::Keep => super::$field(),
                    Edit::Set(value) => value,
                    Edit::Reset => $default,
                }
            }

            pub fn $set(value: $ty) {
                edit(|draft| draft.$field = Edit::Set(value));
            }
        )+

        pub fn reset_single(sid: u32) {
            edit(|draft| {
                match sid {
                    $(ids::$id => draft.$field = Edit::Reset,)+
                    _ => (),
                }
                if sid == ids::SID_FG_BACKEND {
                    draft.frame_gen_mode = Edit::Keep;
                }
            });
        }

        pub fn reset_defaults() {
            edit(|draft| {
                $(draft.$field = Edit::Reset;)+
                draft.frame_gen_mode = Edit::Keep;
            });
        }

        impl Draft {
            fn apply(self) {
                $(match self.$field {
                    Edit::Keep => (),
                    Edit::Set(value) if value == super::$field() => (),
                    edit => {
                        if let Edit::Set(value) = edit {
                            super::$set(value);
                        } else {
                            rows!(@reset super::$set, $default $(, $reset)?);
                        }
                        super::mark_dirty();
                    }
                })+
            }
        }
    };
    (@reset $set:path, $default:expr, $reset:expr) => { $reset };
    (@reset $set:path, $default:expr) => { $set($default) };
}

rows! {
    SID_WIN_MODE = 1: window_mode, set_window_mode, i32, i32::from(!display().fullscreen) => super::reset_window_mode();
    SID_ASPECT_RATIO = 8: aspect_ratio, set_aspect_ratio, i32, super::DEFAULT_ASPECT_RATIO;
    SID_OUT_RES = 2: output_res_preset, set_output_res_preset, i32, super::inherited_output() => super::reset_output_res();
    SID_FPS_CAP = 3: frame_rate_interval, set_frame_rate_interval, Interval, display().frame_interval => super::reset_frame_rate();
    SID_VSYNC = 4: vsync_enabled, set_vsync_enabled, bool, display().vsync => super::reset_vsync();
    SID_GAMMA = 5: gamma, set_gamma, f32, super::DEFAULT_GAMMA;
    SID_FOV = 6: fov_scale, set_fov_scale, f32, super::DEFAULT_FOV_SCALE;
    SID_HUD = 7: hud_scale, set_hud_scale, f32, super::DEFAULT_HUD_SCALE;
    SID_MINIMAP_ZOOM = 9: minimap_zoom, set_minimap_zoom, i32, super::DEFAULT_MINIMAP_ZOOM;
    SID_PERF_HUD = 59: perf_hud, set_perf_hud, i32, shared::perf_hud_index(display().perf_hud) => super::reset_perf_hud();
    SID_PERF_CORNER = 60: perf_hud_corner, set_perf_hud_corner, i32, shared::perf_hud_corner_index(display().perf_hud_corner) => super::reset_perf_hud_look(shared::PERF_HUD_CORNER);
    SID_PERF_SCALE = 61: perf_hud_scale, set_perf_hud_scale, f32, display().perf_hud_scale => super::reset_perf_hud_look(shared::PERF_HUD_SCALE);
    SID_PERF_ALPHA = 62: perf_hud_alpha, set_perf_hud_alpha, f32, alpha(display().perf_hud_alpha) => super::reset_perf_hud_look(shared::PERF_HUD_ALPHA);
    SID_PERF_BACKGROUND = 63: perf_hud_background, set_perf_hud_background, f32, display().perf_hud_background => super::reset_perf_hud_look(shared::PERF_HUD_BACKGROUND);
    SID_UPS_ACTIVE = 10: upscaler_backend, set_upscaler_backend, i32, super::on_this_gpu(shared::backend_of(display().selected_upscaler()) as i32) => super::reset_upscaler();
    SID_UPS_QUAL = 11: upscaler_quality, set_upscaler_quality, i32, shared::quality_index(display().upscaler_quality) => super::reset_upscaler_quality();
    SID_DLSS_PRESET = 12: dlss_preset, set_dlss_preset, i32, super::DEFAULT_DLSS_PRESET;
    SID_SHARPNESS = 13: upscaler_sharpness, set_upscaler_sharpness, f32, super::DEFAULT_SHARPNESS;
    SID_FG_BACKEND = 20: frame_gen_backend, set_frame_gen_backend, i32, inherited_generation() => super::reset_frame_generation();
    SID_FG_MODE = 19: frame_gen_mode, set_frame_gen_mode, i32, super::DEFAULT_FG_MODE;
    SID_REFLEX = 22: reflex_mode, set_reflex_mode, i32, super::DEFAULT_REFLEX;
    SID_FRAME_START = 23: frame_start, set_frame_start, i32, shared::frame_start_index(display().frame_start).min(super::frame_start_last()) => super::reset_frame_start();
    SID_TAA = 30: taa_mode, set_taa_mode, i32, super::DEFAULT_TAA_MODE;
    SID_MBLUR = 31: motion_blur, set_motion_blur, bool, super::DEFAULT_MOTION_BLUR;
    SID_MBLUR_SCALE = 32: motion_blur_scale, set_motion_blur_scale, f32, super::DEFAULT_MOTION_BLUR_SCALE;
    SID_VIEW_DIST = 50: view_distance, set_view_distance, f32, super::DEFAULT_VIEW_DISTANCE;
    SID_TEX_DETAIL = 33: texture_detail, set_texture_detail, i32, super::DEFAULT_TEXTURE_DETAIL;
    SID_HDR_MODE = 34: hdr_mode, set_hdr_mode, i32, shared::hdr_mode_of(display().hdr) => super::reset_hdr();
    SID_HDR_TM = 35: hdr_tonemapper, set_hdr_tonemapper, i32, super::DEFAULT_HDR_TONEMAPPER;
    SID_HDR_PEAK = 36: hdr_peak_nits, set_hdr_peak_nits, f32, super::DEFAULT_HDR_PEAK;
    SID_INPUT = 37: input_method, set_input_method, i32, super::DEFAULT_INPUT_METHOD;
    SID_PROMPTS = 38: prompt_style, set_prompt_style, i32, super::DEFAULT_PROMPT_STYLE;
    SID_INV_Y = 39: mouse_invert_y, set_mouse_invert_y, bool, super::DEFAULT_MOUSE_INVERT_Y;
    SID_ADAPTIVE_TRIGGERS = 58: adaptive_triggers, set_adaptive_triggers, bool, super::inherited_settings().input.adaptive_triggers => super::reset_adaptive_triggers();
    SID_RED_BG = 40: red_background_tint, set_red_background_tint, bool, super::DEFAULT_RED_BG_TINT;
    SID_SOLID_ICON = 41: solid_unfocused_icon, set_solid_unfocused_icon, bool, super::DEFAULT_SOLID_UNFOCUSED;
    SID_STROKE_W = 42: icon_stroke_width, set_icon_stroke_width, f32, super::DEFAULT_STROKE_WIDTH;
    SID_ICON_COLOR = 43: icon_color, set_icon_color, i32, super::DEFAULT_ICON_COLOR;
    SID_ICON_SIZE = 44: icon_size_preset, set_icon_size_preset, i32, super::DEFAULT_ICON_SIZE_PRESET;
    SID_OPACITY = 45: icon_opacity, set_icon_opacity, f32, super::DEFAULT_ICON_OPACITY;
    SID_VERBOSE = 46: verbose_logging, set_verbose_logging, bool, super::DEFAULT_VERBOSE_LOGGING;
    SID_VIGNETTE = 48: vignette, set_vignette, bool, display().vignette => super::reset_vignette();
    SID_DOF = 49: depth_of_field, set_depth_of_field, bool, display().depth_of_field => super::reset_depth_of_field();
    SID_HEAT_HAZE = 51: heat_haze, set_heat_haze, bool, display().heat_haze => super::reset_heat_haze();
}

fn inherited_generation() -> i32 {
    let backend = if display().xefg { 4 } else { super::generation_backend(display().dlss_frame_generation, display().frame_generation) };
    if gpu_caps::supported_fg_backends().contains(&backend) {
        backend
    } else {
        0
    }
}

pub fn generation() -> i32 {
    if super::supports_generation(upscaler_backend()) {
        frame_gen_backend()
    } else {
        0
    }
}

pub fn multiplier() -> i32 {
    if !matches!(generation(), 2 | 3) {
        return 0;
    }
    if matches!(read(|d| d.frame_gen_mode), Edit::Keep) {
        if matches!(read(|d| d.frame_gen_backend), Edit::Reset) {
            return display().dlss_frame_generation_frames.get() as i32 - 2;
        }
        return super::selected_multiplier();
    }
    frame_gen_mode()
}

pub fn quality_last() -> i32 {
    super::quality_limit(upscaler_backend())
}

pub fn quality() -> i32 {
    upscaler_quality().min(quality_last())
}

pub fn frame_rate_fps() -> f32 {
    shared::slider_fps(frame_rate_interval())
}

pub fn set_frame_rate_fps(fps: f32) {
    let picked = shared::slider_interval(fps);
    let current = frame_rate_fps();
    if fps != current && shared::slider_fps(picked) != current {
        set_frame_rate_interval(picked);
    }
}

fn level() -> Level {
    shared::perf_hud_of(perf_hud())
}

fn alpha(value: Option<f32>) -> f32 {
    pengvin_gpu::hud::drawn_alpha(value, level())
}

pub fn opacity() -> f32 {
    if matches!(read(|d| d.perf_hud_alpha), Edit::Keep) {
        alpha(pengvin_gpu::hud::look().alpha)
    } else {
        perf_hud_alpha()
    }
}

pub fn perf_hud_shown() -> bool {
    level() != Level::Off
}

pub fn perf_hud_has_background() -> bool {
    !matches!(level(), Level::Off | Level::Mini)
}

pub fn picked_view_distance() -> bool {
    super::picked_view_distance() || view_distance() != super::view_distance()
}

pub fn upscaling_changed() -> bool {
    super::different_upscaler(upscaler_backend(), quality())
}

pub fn display_changed() -> bool {
    upscaling_changed()
        || super::different_pacing(
            window_mode(),
            frame_rate_interval(),
            vsync_enabled(),
            frame_start(),
        )
}

pub fn finish() {
    let Some(draft) = DRAFT.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    let upscaler = (super::upscaler_backend(), super::upscaler_quality());
    let generation = (super::frame_gen_backend(), super::frame_gen_mode());
    let pacing = (super::frame_rate_interval(), super::vsync_enabled());
    draft.apply();
    if upscaler != (super::upscaler_backend(), super::upscaler_quality()) {
        ultrawide::sync_upscaler_scale();
    }
    if generation != (super::frame_gen_backend(), super::frame_gen_mode()) {
        super::apply_generation();
    }
    if pacing != (super::frame_rate_interval(), super::vsync_enabled()) {
        engine::sync_gpu_pacing();
    }
}
