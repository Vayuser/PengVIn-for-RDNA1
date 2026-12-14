use pengvin_core::{exit_sign, menu};

use crate::vk::context::VkContext;
use crate::vk::ffi::{
    VK_IMAGE_ASPECT_COLOR_BIT, VkClearAttachment, VkClearRect, VkClearValue, VkCommandBuffer,
    VkExtent2D, VkOffset2D, VkRect2D,
};

const PANEL: [f32; 4] = [0.03, 0.03, 0.03, 1.0];
const SELECTED: [f32; 4] = [0.14, 0.19, 0.28, 1.0];
const TITLE: [f32; 4] = [1.0, 0.82, 0.18, 1.0];
const TEXT: [f32; 4] = [0.94, 0.94, 0.94, 1.0];
const HINT: [f32; 4] = [0.62, 0.62, 0.62, 1.0];

pub(crate) fn draw(ctx: &VkContext, cmd: VkCommandBuffer, extent: VkExtent2D) {
    let menu = menu::shown().map(|shown| paint(&shown, extent));
    let exit = exit_sign::shown().map(|held| paint_exit(held, extent));
    for group in menu.into_iter().chain(exit).flatten() {
        let clear = VkClearAttachment {
            aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
            colorAttachment: 0,
            clearValue: VkClearValue { color: group.color },
        };
        // SAFETY: inside the rendering `Composer::begin` opened on the target image; the rects
        // are inside the render area and live for the call.
        unsafe {
            (ctx.dev.cmd_clear_attachments)(
                cmd,
                1,
                &clear,
                group.rects.len() as u32,
                group.rects.as_ptr(),
            );
        }
    }
}

pub(crate) fn paint_exit(held: f32, extent: VkExtent2D) -> Vec<Group> {
    let mut out = Groups::default();
    if extent.width < 160 || extent.height < 120 {
        return out.groups;
    }
    let held = held.clamp(0.0, 1.0);
    let line = if held >= 1.0 {
        "EXITING".to_string()
    } else {
        format!("HOLD TO EXIT: {}", exit_sign::seconds_left(held))
    };
    let widest = "HOLD TO EXIT: 0".len() as i64;
    let scale = i64::from((extent.height / 240).clamp(1, 8))
        .min(i64::from(extent.width) / (widest * 4 + 8))
        .max(1);
    let (cell_w, cell_h) = (4 * scale, 6 * scale);
    let pad = 4 * scale;
    let panel_w = (widest * cell_w + 2 * pad).min(extent.width as i64);
    let panel_h = (2 * cell_h + 2 * pad).min(extent.height as i64);
    let x0 = (extent.width as i64 - panel_w) / 2;
    let y0 = (extent.height as i64 / 20).clamp(0, extent.height as i64 - panel_h);
    out.rect(PANEL, rect(x0, y0, panel_w, panel_h, extent));
    // The track goes in before anything in the bar's colour: groups are painted in the order
    // their colour first appears, and the part done has to land on top of the track.
    let bar_w = panel_w - 2 * pad;
    let bar_y = y0 + pad + cell_h + scale;
    out.rect(SELECTED, rect(x0 + pad, bar_y, bar_w, 3 * scale, extent));
    text(&mut out, &line, x0 + pad, y0 + pad, scale, TITLE, extent);
    let done = (bar_w as f32 * held).round() as i64;
    out.rect(TITLE, rect(x0 + pad, bar_y, done, 3 * scale, extent));
    out.groups
}

pub(crate) fn paint(shown: &menu::Shown, extent: VkExtent2D) -> Vec<Group> {
    let mut out = Groups::default();
    if extent.width < 160 || extent.height < 120 {
        return out.groups;
    }
    let rows = shown.rows.len() as i64 + 5;
    let widest = shown
        .rows
        .iter()
        .map(|row| row.chars().count() as i64)
        .chain([
            shown.title.chars().count() as i64,
            shown.status.chars().count() as i64,
            shown.hint.chars().count() as i64,
        ])
        .max()
        .unwrap_or(1);
    let scale = i64::from((extent.height / 360).clamp(1, 5))
        .min(i64::from(extent.width) / (widest * 4 + 8))
        .max(1);
    let (cell_w, cell_h) = (4 * scale, 6 * scale);
    let pad = 4 * scale;
    let panel_w = (widest * cell_w + 2 * pad).min(extent.width as i64);
    let panel_h = (rows * cell_h + 2 * pad).min(extent.height as i64);
    let x0 = (extent.width as i64 / 25).clamp(0, extent.width as i64 - panel_w);
    let y0 = (extent.height as i64 - panel_h) / 2;
    let text_x = x0 + pad;
    let row_y = |row: i64| y0 + pad + row * cell_h;

    out.rect(PANEL, rect(x0, y0, panel_w, panel_h, extent));

    text(&mut out, &shown.title, text_x, row_y(0), scale, TITLE, extent);
    text(
        &mut out,
        &shown.status,
        text_x,
        row_y(1),
        scale,
        HINT,
        extent,
    );
    let first = 3;
    let selected_y = row_y(first + shown.selected as i64);
    out.rect(
        SELECTED,
        rect(
            x0 + scale,
            selected_y - scale / 2,
            panel_w - 2 * scale,
            cell_h,
            extent,
        ),
    );
    for (n, label) in shown.rows.iter().enumerate() {
        let y = row_y(first + n as i64);
        text(&mut out, label, text_x, y, scale, TEXT, extent);
    }
    text(
        &mut out,
        &shown.hint,
        text_x,
        row_y(first + shown.rows.len() as i64 + 1),
        scale,
        HINT,
        extent,
    );
    out.groups
}

fn rect(x: i64, y: i64, width: i64, height: i64, extent: VkExtent2D) -> Option<VkRect2D> {
    let left = x.max(0);
    let top = y.max(0);
    let right = (x + width).min(extent.width as i64);
    let bottom = (y + height).min(extent.height as i64);
    (right > left && bottom > top).then(|| VkRect2D {
        offset: VkOffset2D {
            x: left as i32,
            y: top as i32,
        },
        extent: VkExtent2D {
            width: (right - left) as u32,
            height: (bottom - top) as u32,
        },
    })
}

fn text(
    out: &mut Groups,
    line: &str,
    x: i64,
    y: i64,
    scale: i64,
    color: [f32; 4],
    extent: VkExtent2D,
) {
    let mut pen = x;
    for character in line.chars() {
        let glyph = glyph(character.to_ascii_uppercase());
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..3 {
                if bits & (1 << (2 - col)) != 0 {
                    out.rect(
                        color,
                        rect(
                            pen + i64::from(col) * scale,
                            y + row as i64 * scale,
                            scale,
                            scale,
                            extent,
                        ),
                    );
                }
            }
        }
        pen += 4 * scale;
    }
}

#[derive(Debug, Default)]
pub(crate) struct Groups {
    pub(crate) groups: Vec<Group>,
}

pub(crate) struct Group {
    pub(crate) color: [f32; 4],
    pub(crate) rects: Vec<VkClearRect>,
}

impl std::fmt::Debug for Group {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Group {{ color: {:?}, rects: {} }}",
            self.color,
            self.rects.len()
        )
    }
}

impl Groups {
    fn rect(&mut self, color: [f32; 4], rect: Option<VkRect2D>) {
        let Some(rect) = rect else { return };
        let at = match self.groups.iter().position(|g| g.color == color) {
            Some(at) => at,
            None => {
                self.groups.push(Group {
                    color,
                    rects: Vec::new(),
                });
                self.groups.len() - 1
            }
        };
        self.groups[at].rects.push(VkClearRect {
            rect,
            baseArrayLayer: 0,
            layerCount: 1,
        });
    }
}

fn glyph(character: char) -> [u8; 5] {
    match character {
        'A' => [0b010, 0b101, 0b111, 0b101, 0b101],
        'B' => [0b110, 0b101, 0b110, 0b101, 0b110],
        'C' => [0b011, 0b100, 0b100, 0b100, 0b011],
        'D' => [0b110, 0b101, 0b101, 0b101, 0b110],
        'E' => [0b111, 0b100, 0b110, 0b100, 0b111],
        'F' => [0b111, 0b100, 0b110, 0b100, 0b100],
        'G' => [0b011, 0b100, 0b101, 0b101, 0b011],
        'H' => [0b101, 0b101, 0b111, 0b101, 0b101],
        'I' => [0b111, 0b010, 0b010, 0b010, 0b111],
        'J' => [0b001, 0b001, 0b001, 0b101, 0b010],
        'K' => [0b101, 0b101, 0b110, 0b101, 0b101],
        'L' => [0b100, 0b100, 0b100, 0b100, 0b111],
        'M' => [0b101, 0b111, 0b111, 0b101, 0b101],
        'N' => [0b110, 0b101, 0b101, 0b101, 0b101],
        'O' => [0b010, 0b101, 0b101, 0b101, 0b010],
        'P' => [0b110, 0b101, 0b110, 0b100, 0b100],
        'Q' => [0b010, 0b101, 0b101, 0b110, 0b011],
        'R' => [0b110, 0b101, 0b110, 0b101, 0b101],
        'S' => [0b011, 0b100, 0b010, 0b001, 0b110],
        'T' => [0b111, 0b010, 0b010, 0b010, 0b010],
        'U' => [0b101, 0b101, 0b101, 0b101, 0b011],
        'V' => [0b101, 0b101, 0b101, 0b101, 0b010],
        'W' => [0b101, 0b101, 0b111, 0b111, 0b101],
        'X' => [0b101, 0b101, 0b010, 0b101, 0b101],
        'Y' => [0b101, 0b101, 0b010, 0b010, 0b010],
        'Z' => [0b111, 0b001, 0b010, 0b100, 0b111],
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b011, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b001, 0b001, 0b001],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        ':' => [0b000, 0b010, 0b000, 0b010, 0b000],
        '.' => [0b000, 0b000, 0b000, 0b000, 0b010],
        ',' => [0b000, 0b000, 0b000, 0b010, 0b100],
        '-' => [0b000, 0b000, 0b111, 0b000, 0b000],
        '+' => [0b000, 0b010, 0b111, 0b010, 0b000],
        '/' => [0b001, 0b001, 0b010, 0b100, 0b100],
        '(' => [0b001, 0b010, 0b010, 0b010, 0b001],
        ')' => [0b100, 0b010, 0b010, 0b010, 0b100],
        '[' => [0b011, 0b010, 0b010, 0b010, 0b011],
        ']' => [0b110, 0b010, 0b010, 0b010, 0b110],
        '<' => [0b000, 0b001, 0b010, 0b001, 0b000],
        '>' => [0b000, 0b100, 0b010, 0b100, 0b000],
        '$' => [0b010, 0b111, 0b110, 0b011, 0b010],
        '%' => [0b101, 0b001, 0b010, 0b100, 0b101],
        '!' => [0b010, 0b010, 0b010, 0b000, 0b010],
        '?' => [0b111, 0b001, 0b011, 0b000, 0b010],
        '_' => [0b000, 0b000, 0b000, 0b000, 0b111],
        '\'' => [0b010, 0b010, 0b000, 0b000, 0b000],
        '&' => [0b010, 0b101, 0b010, 0b101, 0b011],
        _ => [0; 5],
    }
}
