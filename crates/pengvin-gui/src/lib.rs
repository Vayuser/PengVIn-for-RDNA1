use std::path::{Path, PathBuf};
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};

#[allow(clippy::all, clippy::todo)]
mod ui {
    slint::include_modules!();
}

pub use slint;
pub use ui::*;

pub const ICON: &[u8] = include_bytes!("../assets/icon-256.png");

pub fn pick_folder(title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new().set_title(title).pick_folder()
}

struct Platform(Rc<MinimalSoftwareWindow>);

impl slint::platform::Platform for Platform {
    fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

pub struct Offscreen {
    surface: Rc<MinimalSoftwareWindow>,
    width: u32,
    height: u32,
}

impl Offscreen {
    pub fn new(width: u32, height: u32) -> Result<Self, slint::PlatformError> {
        let surface = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Platform(surface.clone())))
            .map_err(|error| slint::PlatformError::Other(error.to_string()))?;
        surface.set_size(slint::PhysicalSize::new(width, height));
        Ok(Self { surface, width, height })
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        slint::platform::update_timers_and_animations();
        let mut pixels = vec![slint::Rgb8Pixel::default(); (self.width * self.height) as usize];
        self.surface.request_redraw();
        self.surface.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, self.width as usize);
        });
        let bytes: Vec<u8> = pixels.iter().flat_map(|pixel| [pixel.r, pixel.g, pixel.b]).collect();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = std::io::BufWriter::new(std::fs::File::create(path)?);
        let mut encoder = png::Encoder::new(file, self.width, self.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .and_then(|mut writer| writer.write_image_data(&bytes))
            .map_err(std::io::Error::other)
    }
}
