//! Works only on the **title's** memory and code and the Windows API, never on the runtime's internals;
//! a runtime reaches it through `keyboard_events::start(image_base)` and the flags it exports.
//!
//! Credits: the key-cap art follows a prompt sheet by PRBC; the retail build's prompt offsets come
//! from PengVIn-AMD.

#![warn(clippy::undocumented_unsafe_blocks)]

pub mod gfx;
pub(crate) mod hooks;
pub mod image;
pub mod keyboard_events;
pub mod mouse_tune;
pub mod pad;
pub mod prompts;
pub mod settings;
pub mod turn;

#[must_use]
pub fn enabled() -> bool {
    settings::settings().keyboard_mouse
}
