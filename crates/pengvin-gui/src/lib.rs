use std::cell::RefCell;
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

pub fn pick_file(title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new().set_title(title).pick_file()
}

pub fn pick_save_file(title: &str, name: &str) -> Option<PathBuf> {
    rfd::FileDialog::new().set_title(title).set_file_name(name).save_file()
}

struct Platform {
    surface: Rc<MinimalSoftwareWindow>,
    clipboard: Rc<RefCell<String>>,
}

impl slint::platform::Platform for Platform {
    fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
        Ok(self.surface.clone())
    }

    fn set_clipboard_text(&self, text: &str, clipboard: slint::platform::Clipboard) {
        if clipboard == slint::platform::Clipboard::DefaultClipboard {
            *self.clipboard.borrow_mut() = text.to_owned();
        }
    }

    fn clipboard_text(&self, clipboard: slint::platform::Clipboard) -> Option<String> {
        (clipboard == slint::platform::Clipboard::DefaultClipboard).then(|| self.clipboard.borrow().clone())
    }
}

pub struct Offscreen {
    surface: Rc<MinimalSoftwareWindow>,
    clipboard: Rc<RefCell<String>>,
    width: u32,
    height: u32,
}

impl Offscreen {
    pub fn new(width: u32, height: u32) -> Result<Self, slint::PlatformError> {
        let surface = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clipboard = Rc::new(RefCell::new(String::new()));
        slint::platform::set_platform(Box::new(Platform { surface: surface.clone(), clipboard: clipboard.clone() }))
            .map_err(|error| slint::PlatformError::Other(error.to_string()))?;
        surface.set_size(slint::PhysicalSize::new(width, height));
        Ok(Self { surface, clipboard, width, height })
    }

    /// What the window last put on the clipboard: an offscreen window keeps its own.
    pub fn clipboard(&self) -> String {
        self.clipboard.borrow().clone()
    }

    /// The window as it shows now, row by row, after running due timers and animations.
    pub fn frame(&self) -> Vec<slint::Rgb8Pixel> {
        slint::platform::update_timers_and_animations();
        let mut pixels = vec![slint::Rgb8Pixel::default(); (self.width * self.height) as usize];
        self.surface.request_redraw();
        self.surface.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, self.width as usize);
        });
        pixels
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let pixels = self.frame();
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
