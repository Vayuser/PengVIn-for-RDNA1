
use crate::gfx::{Contour, Point};

use super::art::{BLACK, Face, TextFonts, WHITE, polygon, set_text};

/// The title's pictures that have a Sony counterpart, by number (its table +0x619d170: the face
/// buttons Y B A X are 0x3004..0x3007, then L1 L2 L3 R1 R2 R3, Start and Back).
pub(crate) const PICTURES: [u32; 12] = [30, 31, 32, 33, 34, 35, 16, 36, 37, 25, 39, 38];

type Layers = Vec<([u8; 4], Vec<Contour>)>;

const MID: f64 = 640.0;

fn point(x: f64, y: f64) -> Point {
    Point {
        x: x.round() as i32,
        y: y.round() as i32,
    }
}

fn contour(points: &[Point]) -> Option<Contour> {
    polygon(points)
}

fn circle(cx: f64, cy: f64, r: f64) -> Option<Contour> {
    let points: Vec<Point> = (0..64)
        .map(|i| {
            let a = f64::from(i) * std::f64::consts::TAU / 64.0;
            point(cx + r * a.cos(), cy + r * a.sin())
        })
        .collect();
    contour(&points)
}

fn rounded(x0: f64, y0: f64, x1: f64, y1: f64, r: f64) -> Option<Contour> {
    let corners = [
        (x1 - r, y0 + r, -90.0),
        (x1 - r, y1 - r, 0.0),
        (x0 + r, y1 - r, 90.0),
        (x0 + r, y0 + r, 180.0),
    ];
    let mut points = Vec::new();
    for (cx, cy, from) in corners {
        for step in 0..=8 {
            let a = (from + f64::from(step) * 90.0 / 8.0_f64).to_radians();
            points.push(point(cx + r * a.cos(), cy + r * a.sin()));
        }
    }
    contour(&points)
}

fn plus(half: f64, width: f64, degrees: f64) -> Option<Contour> {
    let (s, c) = degrees.to_radians().sin_cos();
    let w = width / 2.0;
    let at = |x: f64, y: f64| point(MID + x * c - y * s, MID + x * s + y * c);
    contour(&[
        at(-w, -half),
        at(w, -half),
        at(w, -w),
        at(half, -w),
        at(half, w),
        at(w, w),
        at(w, half),
        at(-w, half),
        at(-w, w),
        at(-half, w),
        at(-half, -w),
        at(-w, -w),
    ])
}

fn triangle(cy: f64, r: f64) -> Option<Contour> {
    let points: Vec<Point> = [-90.0_f64, 30.0, 150.0]
        .iter()
        .map(|a| {
            let a = a.to_radians();
            point(MID + r * a.cos(), cy + r * a.sin())
        })
        .collect();
    contour(&points)
}

fn label(
    text: &str,
    cap: f64,
    centre: (i16, i16),
    fonts: &dyn TextFonts,
) -> Option<([u8; 4], Vec<Contour>)> {
    let contours = set_text(text, Face::Bold, cap, centre, 1.0, fonts)?;
    Some((BLACK, super::art::orient(contours)))
}

fn face(symbol: Vec<Contour>) -> Option<Layers> {
    Some(vec![
        (WHITE, vec![circle(MID, MID, 600.0)?]),
        (BLACK, super::art::orient(symbol)),
    ])
}

pub(crate) fn art(number: u32, fonts: &dyn TextFonts) -> Option<Layers> {
    const STROKE: f64 = 105.0;
    let shoulder = |text: &str| -> Option<Layers> {
        Some(vec![
            (WHITE, vec![rounded(60.0, 300.0, 1220.0, 980.0, 230.0)?]),
            label(text, 430.0, (640, 640), fonts)?,
        ])
    };
    let trigger = |text: &str| -> Option<Layers> {
        Some(vec![
            (WHITE, vec![rounded(170.0, 80.0, 1110.0, 1200.0, 330.0)?]),
            label(text, 430.0, (640, 660), fonts)?,
        ])
    };
    let stick = |text: &str| -> Option<Layers> {
        Some(vec![
            (WHITE, vec![circle(MID, MID, 600.0)?]),
            (
                BLACK,
                super::art::orient(vec![circle(MID, MID, 530.0)?, circle(MID, MID, 470.0)?]),
            ),
            label(text, 380.0, (640, 640), fonts)?,
        ])
    };
    match number {
        30 => face(vec![plus(300.0, STROKE, 45.0)?]),
        31 => face(vec![circle(MID, MID, 290.0)?, circle(MID, MID, 290.0 - STROKE)?]),
        32 => {
            let (o, i) = (265.0, 265.0 - STROKE);
            face(vec![
                rounded(MID - o, MID - o, MID + o, MID + o, 20.0)?,
                rounded(MID - i, MID - i, MID + i, MID + i, 8.0)?,
            ])
        }
        33 => face(vec![
            triangle(700.0, 370.0)?,
            triangle(700.0, 370.0 - 2.0 * STROKE)?,
        ]),
        34 => shoulder("L1"),
        36 => shoulder("R1"),
        35 => trigger("L2"),
        37 => trigger("R2"),
        16 => stick("L3"),
        25 => stick("R3"),
        39 => {
            let mut lines = Vec::new();
            for y in [470.0, 640.0, 810.0] {
                lines.push(rounded(380.0, y - 38.0, 900.0, y + 38.0, 38.0)?);
            }
            Some(vec![
                (WHITE, vec![rounded(120.0, 300.0, 1160.0, 980.0, 340.0)?]),
                (BLACK, super::art::orient(lines)),
            ])
        }
        38 => Some(vec![
            (WHITE, vec![rounded(40.0, 250.0, 1240.0, 1030.0, 170.0)?]),
            (
                BLACK,
                super::art::orient(vec![
                    rounded(130.0, 340.0, 1150.0, 940.0, 110.0)?,
                    rounded(180.0, 390.0, 1100.0, 890.0, 80.0)?,
                ]),
            ),
        ]),
        _ => None,
    }
}

/// The Nintendo Switch picture of the title's pad picture `number`: the letter of the button at that place (the
/// Switch's A is on the right, B at the bottom, X at the top, Y on the left), L / R, ZL / ZR, the sticks, minus
/// (View's place) and plus (Menu's).
pub(crate) fn nintendo_art(number: u32, fonts: &dyn TextFonts) -> Option<Layers> {
    let letter = |text: &str| -> Option<Layers> {
        Some(vec![(WHITE, vec![circle(MID, MID, 600.0)?]), label(text, 620.0, (640, 640), fonts)?])
    };
    let shoulder = |text: &str| -> Option<Layers> {
        Some(vec![
            (WHITE, vec![rounded(60.0, 300.0, 1220.0, 980.0, 230.0)?]),
            label(text, 430.0, (640, 640), fonts)?,
        ])
    };
    let stick = |text: &str| -> Option<Layers> {
        Some(vec![
            (WHITE, vec![circle(MID, MID, 600.0)?]),
            (
                BLACK,
                super::art::orient(vec![circle(MID, MID, 530.0)?, circle(MID, MID, 470.0)?]),
            ),
            label(text, 380.0, (640, 640), fonts)?,
        ])
    };
    let round_sign = |sign: Vec<Contour>| -> Option<Layers> {
        Some(vec![(WHITE, vec![circle(MID, MID, 600.0)?]), (BLACK, super::art::orient(sign))])
    };
    match number {
        30 => letter("B"),
        31 => letter("A"),
        32 => letter("Y"),
        33 => letter("X"),
        34 => shoulder("L"),
        36 => shoulder("R"),
        35 => shoulder("ZL"),
        37 => shoulder("ZR"),
        16 => stick("L"),
        25 => stick("R"),
        39 => round_sign(vec![rounded(330.0, 585.0, 950.0, 695.0, 55.0)?]),
        38 => round_sign(vec![plus(310.0, 110.0, 0.0)?]),
        _ => None,
    }
}
