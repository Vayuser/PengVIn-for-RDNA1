#![allow(unsafe_code, non_snake_case)]

pub const MODE_WINDOWED: i32 = 1;

pub const RES_PRESETS: &[(u32, u32, &str)] = &[
    (0, 0, "Monitor Native"),
    (3840, 2160, "3840 x 2160"),
    (3840, 1600, "3840 x 1600"),
    (3440, 1440, "3440 x 1440"),
    (2560, 1440, "2560 x 1440"),
    (2560, 1080, "2560 x 1080"),
    (1920, 1080, "1920 x 1080"),
    (1664, 936, "1664 x 936"),
    (1280, 720, "1280 x 720"),
];

pub fn mode_name(mode: i32) -> &'static str {
    match mode {
        MODE_WINDOWED => "Windowed",
        _ => "Fullscreen",
    }
}

pub fn res_name(preset_idx: i32) -> &'static str {
    RES_PRESETS
        .get(preset_idx.clamp(0, (RES_PRESETS.len() - 1) as i32) as usize)
        .map(|x| x.2)
        .unwrap_or("Monitor Native")
}

pub fn install() {}

pub fn apply_saved_on_boot() {
    if !super::config::has_saved_window_mode() {
        return;
    }
    if crate::settings::get().display.fullscreen {
        return;
    }
    let mode = super::config::window_mode();
    let res = super::config::output_res_preset();
    std::thread::spawn(move || {
        for _ in 0..300 {
            if pengvin_win32::window::title_window().is_some() {
                std::thread::sleep(std::time::Duration::from_millis(250));
                super::log(&format!(
                    "display: applying saved boot display mode={} res={}",
                    mode_name(mode),
                    res_name(res)
                ));
                apply_live(mode, res);
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    });
}

pub fn apply_live(mode: i32, res_preset: i32) {
    let want_fullscreen = mode != MODE_WINDOWED;
    pengvin_win32::window::set_fullscreen(want_fullscreen);
    pengvin_gpu::vk::swapchain::request_live_resize();
    super::log(&format!(
        "display: applied native {} (fullscreen={want_fullscreen}, res={})",
        mode_name(mode),
        res_name(res_preset)
    ));
}
