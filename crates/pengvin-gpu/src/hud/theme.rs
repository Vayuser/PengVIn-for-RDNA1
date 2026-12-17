//! The HUD's colours, taken from the launcher's own palette (`launcher/ui/kit.slint`, its original
//! theme) so the game's overlays and the launcher read as one product: near-black surfaces, grey
//! ink and dividers, and the launcher red as the only accent. Green and amber appear only where
//! they carry meaning, never as a second accent.

use super::paint::Colour;

/// The launcher's page: the surface an overlay floats on.
pub(crate) const PAGE: Colour = Colour(0x0d, 0x0c, 0x0e, 255);
/// A card that sits on the page.
pub(crate) const RAISED: Colour = Colour(0x19, 0x17, 0x1a, 255);
/// A sunken plot or chart well.
pub(crate) const WELL: Colour = Colour(0x08, 0x07, 0x09, 255);
/// Figures, values and headings.
pub(crate) const TEXT: Colour = Colour(0xf5, 0xf2, 0xf2, 255);
/// Names, units and the quieter half of a line.
pub(crate) const MUTED: Colour = Colour(0xb4, 0xab, 0xae, 255);
/// The quietest ink: section captions and axis labels.
pub(crate) const DISABLED: Colour = Colour(0x7c, 0x74, 0x77, 255);
/// Dividers, panel borders and empty tracks.
pub(crate) const LINE: Colour = Colour(0x32, 0x2b, 0x2e, 255);
/// The one accent.
pub(crate) const ACCENT: Colour = Colour(0xdc, 0x1a, 0x43, 255);
/// Text and glyphs on the accent.
pub(crate) const ON_ACCENT: Colour = Colour(0xff, 0xff, 0xff, 255);
/// A run or a figure that counts.
pub(crate) const OK: Colour = Colour(0x4c, 0xc3, 0x8a, 255);
/// A warning, or a figure outside the band.
pub(crate) const WARN: Colour = Colour(0xff, 0xb0, 0x2e, 255);
