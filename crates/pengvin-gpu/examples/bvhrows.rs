use std::f64::consts::TAU;
use std::fmt::Write as _;

use pengvin_gpu::vk::VkContext;
use pengvin_gpu::vk::harness::Runner;
use pengvin_shader::gfx10::exec::Program;
use pengvin_shader::harness::asm::{Arg, END, Mods, assemble};
use pengvin_shader::harness::dispatch::{self, Shadow};
use pengvin_shader::native::ComputeIo;
use pengvin_shader::{HostGfx, ShaderOptions, ShaderStage, translate_gfx10_to_spirv};

const USAGE: &str = "bvhrows [--seed N] [--each N] [--out FILE] [--against FILE]
  image_bvh64_intersect_ray on this card over generated cases, to compare one card with another and
  each with the interpreter's model: the console's code through our translation, the descriptor as
  the title writes it, one hand-made node a ray in the console's layout. Eleven classes: box32
  ordinary, far from the origin, on an integer grid, rays aimed at a box edge or corner, NaN,
  infinity and denormals in ray or box; box16; triangles ordinary, shared edges and corners,
  NaN, infinity and denormals in the ray, zero determinant, coordinates at 1e-30 to 1e30.
  --seed N        the cases (4); the same seed gives the same cases on every machine
  --each N        rays in a class (2000; the edge class has twice, box16 half)
  --out FILE      one line a ray: its class, node kind, ray words, node bytes, the card's four
                  words and the model's
  --against FILE  another card's --out of the same seed: how many rays got the same four words
bvhrows [--seed N] [--each N] --compare-only LEFT RIGHT
  compare two saved --out files by class without opening Vulkan. Exit 0 if identical, 1 if
  card words differ, or 2 if either file does not match the generated inputs or is malformed.
  Use the captures' seed, each, and a compatible generator revision. Model words are ignored.";

const NODES: u64 = 0x10_0000_0000;
const RAYS: u64 = 0x10_4000_0000;
const OUT: u64 = 0x10_4100_0000;
const SLOT: usize = 128;
const PAGE: usize = 64 << 10;
const TITLE: [u32; 4] = [0, 0x8000_0000, 0xffff_ffff, 0x8900_03ff];
const MISS: u32 = u32::MAX;
const RAY_IO: ComputeIo = ComputeIo {
    rsrc2: 12 << 1,
    threads: [64, 1, 1],
};
const CORNERS: [[usize; 3]; 4] = [[0, 1, 2], [1, 3, 2], [2, 3, 4], [2, 4, 0]];
const ODD: [f64; 9] = [
    0.0,
    -0.0,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::NAN,
    1e-45,
    3.4e38,
    1.0,
    -1.0,
];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ z >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ z >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ z >> 31
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn within(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.unit()
    }

    fn normal(&mut self, mean: f64, spread: f64) -> f64 {
        let (far, turn) = (1.0 - self.unit(), self.unit());
        mean + spread * (-2.0 * far.ln()).sqrt() * (TAU * turn).cos()
    }

    fn normals(&mut self, mean: [f64; 3], spread: f64) -> [f64; 3] {
        mean.map(|m| self.normal(m, spread))
    }

    fn below(&mut self, count: u64) -> usize {
        (self.next() % count) as usize
    }

    fn whole(&mut self, low: i64, high: i64) -> f64 {
        (low + self.below((high - low) as u64) as i64) as f64
    }

    fn wholes(&mut self, low: i64, high: i64) -> [f64; 3] {
        [0; 3].map(|_| self.whole(low, high))
    }

    fn chance(&mut self, of: f64) -> bool {
        self.unit() < of
    }

    fn pick(&mut self, from: &[f64]) -> f64 {
        from[self.below(from.len() as u64)]
    }

    fn word(&mut self) -> u32 {
        (self.next() >> 32) as u32
    }
}

#[derive(Clone, Copy)]
struct Ray {
    tmax: f32,
    origin: [f32; 3],
    dir: [f32; 3],
    inv: [f32; 3],
}

struct Case {
    class: &'static str,
    kind: u32,
    node: Vec<u8>,
    ray: Ray,
}

fn narrow(wide: [f64; 3]) -> [f32; 3] {
    wide.map(|x| x as f32)
}

fn ray(tmax: f64, origin: [f64; 3], dir: [f64; 3]) -> Ray {
    let dir = narrow(dir);
    Ray {
        tmax: tmax as f32,
        origin: narrow(origin),
        dir,
        inv: dir.map(|x| 1.0 / x),
    }
}

type Corners = ([f32; 3], [f32; 3]);

fn put(node: &mut [u8], at: usize, words: &[u32]) {
    for (k, w) in words.iter().enumerate() {
        node[at + 4 * k..at + 4 * k + 4].copy_from_slice(&w.to_le_bytes());
    }
}

fn box_node(boxes: &[Corners; 4], children: [u32; 4], wide: bool) -> Vec<u8> {
    let mut node = vec![0u8; if wide { 128 } else { 64 }];
    put(&mut node, 0, &children);
    for (i, (low, high)) in boxes.iter().enumerate() {
        for (c, x) in low.iter().chain(high).enumerate() {
            if wide {
                put(&mut node, 16 + 24 * i + 4 * c, &[x.to_bits()]);
            } else {
                let to = 16 + 12 * i + 2 * c;
                node[to..to + 2].copy_from_slice(
                    &pengvin_shader::gfx10::exec::num::f32_to_f16(*x, false).to_le_bytes(),
                );
            }
        }
    }
    node
}

fn triangle_node(corners: &[[f32; 3]; 5], id: u32) -> Vec<u8> {
    let mut words: Vec<u32> = corners.iter().flatten().map(|x| x.to_bits()).collect();
    words.push(id);
    let mut node = vec![0u8; 64];
    put(&mut node, 0, &words);
    node
}

fn children() -> [u32; 4] {
    std::array::from_fn(|i| 0x1000 + 8 * i as u32 + 5)
}

fn a_box(rng: &mut Rng, scale: f64, centre: f64) -> Corners {
    let middle = rng.normals([centre; 3], scale);
    let half = rng.normals([0.0; 3], scale).map(f64::abs);
    (
        narrow(std::array::from_fn(|c| middle[c] - half[c])),
        narrow(std::array::from_fn(|c| middle[c] + half[c])),
    )
}

fn a_direction(rng: &mut Rng) -> [f64; 3] {
    let mut dir = rng.normals([0.0; 3], 1.0);
    if rng.chance(0.3) {
        dir[rng.below(3)] = 0.0;
    }
    dir
}

fn corners(rng: &mut Rng) -> [[f32; 3]; 5] {
    [0; 5].map(|_| narrow(rng.normals([0.0, 0.0, 5.0], 2.0)))
}

fn odd_or(rng: &mut Rng, of: f64, usual: f64) -> f64 {
    if rng.chance(of) {
        rng.pick(&ODD)
    } else {
        usual
    }
}

fn odd_ray(rng: &mut Rng, of: f64, tmax: f64, origin: [f64; 3], dir: [f64; 3]) -> Ray {
    let origin = narrow(origin.map(|x| odd_or(rng, of, x)));
    let dir = narrow(dir.map(|x| odd_or(rng, of, x)));
    let inv = dir.map(|x| {
        if rng.chance(of) {
            rng.pick(&ODD) as f32
        } else {
            1.0 / x
        }
    });
    let limits = [tmax, f64::INFINITY, f64::NAN, -1.0, 0.0];
    Ray {
        tmax: rng.pick(&limits) as f32,
        origin,
        dir,
        inv,
    }
}

fn cases(seed: u64, each: usize) -> Vec<Case> {
    let rng = &mut Rng(seed);
    let mut out = Vec::new();
    for _ in 0..each {
        let boxes = [0; 4].map(|_| a_box(rng, 2.0, 0.0));
        let ray = ray(
            rng.within(0.0, 20.0),
            rng.normals([0.0; 3], 3.0),
            a_direction(rng),
        );
        out.push(Case {
            class: "box32 ordinary",
            kind: 5,
            node: box_node(&boxes, children(), true),
            ray,
        });
    }
    for _ in 0..each {
        let far = rng.pick(&[1e3, 1e5, 1e6, 1e7, 3e7]);
        let origin = rng.normals([0.0; 3], far);
        let boxes = [0; 4].map(|_| {
            let (scale, centre) = (rng.pick(&[1e-2, 1.0, 100.0]), rng.normal(0.0, far));
            a_box(rng, scale, centre)
        });
        let tmax = if rng.chance(0.5) { 1e30 } else { f64::INFINITY };
        out.push(Case {
            class: "box32 far from the origin",
            kind: 5,
            node: box_node(&boxes, children(), true),
            ray: ray(tmax, origin, a_direction(rng)),
        });
    }
    for _ in 0..each {
        let origin = rng.wholes(-4, 4);
        let boxes = [0; 4].map(|_| {
            let low = rng.wholes(-4, 4);
            let size = rng.wholes(0, 3);
            (
                narrow(low),
                narrow(std::array::from_fn(|c| low[c] + size[c])),
            )
        });
        let dir = rng.wholes(-2, 3);
        let tmax = rng.pick(&[0.0, 1.0, 4.0, f64::INFINITY]);
        out.push(Case {
            class: "box32 integer grid",
            kind: 5,
            node: box_node(&boxes, children(), true),
            ray: ray(tmax, origin, dir),
        });
    }
    for _ in 0..2 * each {
        let far = rng.pick(&[1.0, 1e2, 1e4, 1e6, 1e7]);
        let boxes = [0; 4].map(|_| {
            let (scale, centre) = (rng.pick(&[1e-3, 1.0, 10.0]), rng.normal(0.0, far));
            a_box(rng, scale, centre)
        });
        let (low, high) = (boxes[0].0.map(f64::from), boxes[0].1.map(f64::from));
        let aim: [f64; 3] = std::array::from_fn(|c| {
            if rng.chance(0.8) {
                rng.pick(&[low[c], high[c]])
            } else {
                (low[c] + high[c]) / 2.0
            }
        });
        let back = rng.normals([0.0; 3], far);
        let reach = rng.pick(&[1e-3, 1.0, 10.0]);
        let origin: [f64; 3] = std::array::from_fn(|c| aim[c] + back[c] * reach);
        let dir = std::array::from_fn(|c| aim[c] - origin[c]);
        out.push(Case {
            class: "box32 ray at an edge or corner",
            kind: 5,
            node: box_node(&boxes, children(), true),
            ray: ray(3e38, origin, dir),
        });
    }
    for _ in 0..each {
        let origin = rng.normals([0.0; 3], 2.0);
        let dir = rng.normals([0.0; 3], 1.0);
        let tmax = rng.within(0.0, 10.0);
        let ray = odd_ray(rng, 0.25, tmax, origin, dir);
        let boxes = [0; 4].map(|_| {
            let (low, high) = a_box(rng, 2.0, 0.0);
            (
                low.map(|x| odd_or(rng, 0.1, f64::from(x)) as f32),
                high.map(|x| odd_or(rng, 0.1, f64::from(x)) as f32),
            )
        });
        let children = [0; 4].map(|_| if rng.chance(0.15) { MISS } else { rng.word() });
        out.push(Case {
            class: "box32 NaN, infinity, denormal",
            kind: 5,
            node: box_node(&boxes, children, true),
            ray,
        });
    }
    for _ in 0..each / 2 {
        let boxes = [0; 4].map(|_| a_box(rng, 2.0, 0.0));
        let ray = ray(
            rng.within(0.0, 20.0),
            rng.normals([0.0; 3], 3.0),
            a_direction(rng),
        );
        out.push(Case {
            class: "box16 ordinary",
            kind: 4,
            node: box_node(&boxes, children(), false),
            ray,
        });
    }
    for _ in 0..each {
        let node = triangle_node(&corners(rng), rng.word());
        let ray = ray(
            rng.within(0.0, 20.0),
            rng.normals([0.0; 3], 1.0),
            rng.normals([0.0, 0.0, 1.0], 0.4),
        );
        out.push(Case {
            class: "triangle ordinary",
            kind: rng.below(4) as u32,
            node,
            ray,
        });
    }
    for _ in 0..each {
        let grid = [0; 5].map(|_| rng.wholes(-2, 3));
        let kind = rng.below(4);
        let mut aim = grid[CORNERS[kind][rng.below(3)]];
        if rng.chance(0.5) {
            let other = grid[CORNERS[kind][rng.below(3)]];
            aim = std::array::from_fn(|c| (aim[c] + other[c]) / 2.0);
        }
        let mut dir = rng.wholes(-2, 3);
        if dir == [0.0; 3] {
            dir[2] = 1.0;
        }
        let steps = rng.whole(1, 4);
        let origin = std::array::from_fn(|c| aim[c] - dir[c] * steps);
        let node = triangle_node(&grid.map(narrow), rng.word());
        out.push(Case {
            class: "triangle shared edge or corner",
            kind: kind as u32,
            node,
            ray: ray(f64::INFINITY, origin, dir),
        });
    }
    for _ in 0..each {
        let origin = rng.normals([0.0; 3], 1.0);
        let dir = rng.normals([0.0, 0.0, 1.0], 0.4);
        let tmax = rng.within(0.0, 20.0);
        let ray = odd_ray(rng, 0.2, tmax, origin, dir);
        let node = triangle_node(&corners(rng), rng.word());
        out.push(Case {
            class: "triangle NaN, infinity, denormal",
            kind: rng.below(4) as u32,
            node,
            ray,
        });
    }
    for _ in 0..each {
        let (flat, origin, dir);
        if rng.chance(0.5) {
            flat = [0; 5].map(|_| narrow([rng.normal(0.0, 2.0), rng.normal(0.0, 2.0), 5.0]));
            dir = [rng.normal(0.0, 1.0), rng.normal(0.0, 1.0), 0.0];
            origin = [
                rng.normal(0.0, 3.0),
                rng.normal(0.0, 3.0),
                rng.pick(&[5.0, 4.0]),
            ];
        } else {
            let (from, along) = (rng.normals([0.0; 3], 2.0), rng.normals([0.0; 3], 2.0));
            flat = [0; 5].map(|_| {
                let steps = rng.whole(-2, 3);
                narrow(std::array::from_fn(|c| from[c] + along[c] * steps))
            });
            dir = rng.normals([0.0, 0.0, 1.0], 0.4);
            origin = rng.normals([0.0, 0.0, -3.0], 1.0);
        }
        let node = triangle_node(&flat, rng.word());
        out.push(Case {
            class: "triangle zero determinant",
            kind: rng.below(4) as u32,
            node,
            ray: ray(f64::INFINITY, origin, dir),
        });
    }
    for _ in 0..each {
        let scale = rng.pick(&[1e-30, 1e-20, 1e20, 1e30]);
        let scaled = [0; 5].map(|_| narrow(rng.normals([0.0, 0.0, 5.0], 2.0).map(|x| x * scale)));
        let node = triangle_node(&scaled, rng.word());
        let origin = rng.normals([0.0; 3], 1.0).map(|x| x * scale);
        let ray = ray(f64::INFINITY, origin, rng.normals([0.0, 0.0, 1.0], 0.4));
        out.push(Case {
            class: "triangle 1e-30 to 1e30",
            kind: rng.below(4) as u32,
            node,
            ray,
        });
    }
    out
}

fn code() -> Vec<u8> {
    let shift = |to: u8, by: u16| {
        assemble(
            "v_lshlrev_b32",
            Some(Arg::V(to)),
            &[Arg::Code(128 + by), Arg::V(0)],
            Mods::default(),
        )
        .expect("v_lshlrev_b32")
    };
    let load = |to: u32, offset: u32| vec![0xdc38_8000 | offset, to << 24 | 1];
    let intersect = vec![0xf19c_8f01, 0x0002_0004];
    let store = vec![0xdc78_8000, 2 << 16 | 20];
    [
        shift(1, 6),
        shift(20, 4),
        load(4, 0),
        load(8, 16),
        load(12, 32),
        intersect,
        store,
        vec![END],
    ]
    .iter()
    .flatten()
    .flat_map(|w| w.to_le_bytes())
    .collect()
}

fn ray_words(ray: &Ray) -> Vec<u32> {
    std::iter::once(&ray.tmax)
        .chain(&ray.origin)
        .chain(&ray.dir)
        .chain(&ray.inv)
        .map(|x| x.to_bits())
        .collect()
}

fn record(index: usize, case: &Case) -> [u32; 16] {
    let pointer = (NODES + (SLOT * index) as u64) >> 3 | u64::from(case.kind);
    let mut words = vec![pointer as u32, (pointer >> 32) as u32];
    words.extend(ray_words(&case.ray));
    words.resize(16, 0);
    words.try_into().unwrap()
}

/// The 64 records of one dispatch. Every lane runs the instruction, so the spare ones repeat the
/// last ray: a zero record would make them read node 0.
fn batch(first: usize, cases: &[Case]) -> Vec<u32> {
    (0..64)
        .flat_map(|lane| {
            record(
                first + lane.min(cases.len() - 1),
                &cases[lane.min(cases.len() - 1)],
            )
        })
        .collect()
}

fn fill(first: usize, cases: &[Case]) {
    let input = unsafe { std::slice::from_raw_parts_mut(RAYS as *mut u32, 64 * 16) };
    input.copy_from_slice(&batch(first, cases));
}

fn output_fill(pass: usize) -> u32 {
    let first = 0x5a5a_5a5a;
    if pass == 0 { first } else { !first }
}

fn results(output: &[u32], count: usize) -> Vec<[u32; 4]> {
    output[..count * 4].as_chunks::<4>().0.to_vec()
}

fn hex(words: &[u32]) -> String {
    words
        .iter()
        .map(|w| format!("{w:08x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn input_line(case: &Case) -> String {
    let mut out = format!(
        "{}\t{}\t{}\t",
        case.class,
        case.kind,
        hex(&ray_words(&case.ray))
    );
    for byte in &case.node {
        write!(out, "{byte:02x}").unwrap();
    }
    out
}

fn line(case: &Case, card: [u32; 4], model: Option<[u32; 4]>) -> String {
    format!(
        "{}\t{}\t{}",
        input_line(case),
        hex(&card),
        model.map_or("stopped".into(), |m| hex(&m))
    )
}

fn card_words(field: &str) -> Option<[u32; 4]> {
    let mut fields = field.split_ascii_whitespace();
    let mut out = [0; 4];
    for value in &mut out {
        let word = fields.next()?;
        if word.len() != 8 || !word.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        *value = u32::from_str_radix(word, 16).ok()?;
    }
    fields.next().is_none().then_some(out)
}

#[derive(Debug, PartialEq, Eq)]
enum BadRow {
    Missing(usize),
    Fields(usize),
    Inputs(usize),
    CardWords(usize),
    Extra(usize),
}

impl std::fmt::Display for BadRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (line, why) = match *self {
            BadRow::Missing(line) => (line, "missing case"),
            BadRow::Fields(line) => (line, "expected six tab-separated fields"),
            BadRow::Inputs(line) => (line, "case inputs do not match"),
            BadRow::CardWords(line) => (line, "expected four hexadecimal card words"),
            BadRow::Extra(line) => (line, "unexpected extra case"),
        };
        write!(f, "line {line}: {why}")
    }
}

fn reference(cases: &[Case], text: &str) -> Result<Vec<[u32; 4]>, BadRow> {
    let mut rows = text.lines();
    let mut out = Vec::with_capacity(cases.len());
    for (i, case) in cases.iter().enumerate() {
        let line = i + 1;
        let row = rows
            .next()
            .ok_or(BadRow::Missing(line))?;
        if row.split('\t').count() != 6 {
            return Err(BadRow::Fields(line));
        }
        let mut parts = row.rsplitn(3, '\t');
        parts.next();
        let card = parts.next().unwrap();
        if parts.next().unwrap() != input_line(case) {
            return Err(BadRow::Inputs(line));
        }
        out.push(
            card_words(card)
                .ok_or(BadRow::CardWords(line))?,
        );
    }
    if rows.next().is_some() {
        return Err(BadRow::Extra(cases.len() + 1));
    }
    Ok(out)
}

fn digest(words: impl Iterator<Item = u32>) -> u64 {
    words
        .flat_map(u32::to_le_bytes)
        .fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        })
}

fn hit(words: [u32; 4]) -> bool {
    f32::from_bits(words[0]).is_finite()
}

fn read_reference(cases: &[Case], path: &str, seed: u64, each: usize) -> Vec<[u32; 4]> {
    std::fs::read_to_string(path)
        .map_err(|err| err.to_string())
        .and_then(|text| reference(cases, &text).map_err(|bad| bad.to_string()))
        .unwrap_or_else(|reason| {
            eprintln!("{path}: {reason} (expected cases of --seed {seed} --each {each})");
            std::process::exit(2);
        })
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Comparison {
    rays: usize,
    exact: usize,
    same_triangle_hit: usize,
    triangle_rays: usize,
    first_difference: Option<usize>,
}

impl Comparison {
    fn add(&mut self, line: usize, case: &Case, a: [u32; 4], b: [u32; 4]) {
        self.rays += 1;
        self.exact += usize::from(a == b);
        if a != b {
            self.first_difference.get_or_insert(line);
        }
        if case.class.starts_with("triangle") {
            self.triangle_rays += 1;
            self.same_triangle_hit += usize::from(hit(a) == hit(b));
        }
    }
}

fn compare_words(
    cases: &[Case],
    a: &[[u32; 4]],
    b: &[[u32; 4]],
) -> (Vec<(&'static str, Comparison)>, Comparison) {
    assert_eq!(cases.len(), a.len());
    assert_eq!(cases.len(), b.len());
    let mut classes = Vec::<(&str, Comparison)>::new();
    let mut total = Comparison::default();
    for ((line, case), (&a, &b)) in cases.iter().enumerate().zip(a.iter().zip(b)) {
        if classes.last().is_none_or(|(class, _)| *class != case.class) {
            classes.push((case.class, Comparison::default()));
        }
        classes.last_mut().unwrap().1.add(line + 1, case, a, b);
        total.add(line + 1, case, a, b);
    }
    (classes, total)
}

fn compare_only(cases: &[Case], left: &str, right: &str, seed: u64, each: usize) -> i32 {
    let left = read_reference(cases, left, seed, each);
    let right = read_reference(cases, right, seed, each);
    let (classes, total) = compare_words(cases, &left, &right);
    println!(
        "seed {seed}, {each} rays per ordinary class; exact equality of all four recorded words"
    );
    println!(
        "triangle hit agreement uses the finiteness of word 0; first difference is a TSV line"
    );
    println!(
        "{:34} {:>7} {:>7} {:>13} {:>12}",
        "class", "rays", "exact", "triangle hit", "first diff"
    );
    for (class, row) in classes
        .iter()
        .map(|(c, r)| (*c, r))
        .chain([("all", &total)])
    {
        let triangle = if row.triangle_rays == 0 {
            "-".into()
        } else {
            format!("{}/{}", row.same_triangle_hit, row.triangle_rays)
        };
        let first = row.first_difference.map_or("-".into(), |n| n.to_string());
        println!(
            "{class:34} {:7} {:7} {triangle:>13} {first:>12}",
            row.rays, row.exact
        );
    }
    i32::from(total.first_difference.is_some())
}

fn main() {
    let (mut seed, mut each, mut out, mut against) = (4u64, 2000usize, None, None);
    let mut compare = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = args.next();
        match (arg.as_str(), value) {
            ("--seed", Some(v)) if v.parse::<u64>().is_ok() => seed = v.parse().unwrap(),
            ("--each", Some(v)) if v.parse::<usize>().is_ok_and(|n| n >= 2) => {
                each = v.parse().unwrap()
            }
            ("--out", Some(v)) => out = Some(v),
            ("--against", Some(v)) => against = Some(v),
            ("--compare-only", Some(left)) if compare.is_none() && !left.starts_with("--") => {
                let Some(right) = args.next().filter(|arg| !arg.starts_with("--")) else {
                    eprintln!("{USAGE}");
                    std::process::exit(2);
                };
                compare = Some((left, right));
            }
            _ => {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
        }
    }
    if compare.is_some() && (out.is_some() || against.is_some()) {
        eprintln!("--compare-only cannot be combined with --out or --against");
        std::process::exit(2);
    }
    let cases = cases(seed, each);
    if let Some((left, right)) = compare {
        std::process::exit(compare_only(&cases, &left, &right, seed, each));
    }
    let other = against
        .as_ref()
        .map(|path| read_reference(&cases, path, seed, each));
    let mut nodes = vec![0u8; (SLOT * cases.len()).next_multiple_of(PAGE)];
    for (index, case) in cases.iter().enumerate() {
        nodes[SLOT * index..SLOT * index + case.node.len()].copy_from_slice(&case.node);
    }
    let held = nodes.len() as u64;

    let ctx = VkContext::global().expect("Vulkan");
    let host = ctx.host().generation().unwrap_or(HostGfx::Gfx12);
    let runner = Runner::new(ctx).expect("harness runner");
    runner
        .declare((4 << 20, 1 << 37))
        .expect("the driver maps memory at chosen addresses (VK_DRIVER_FILES of the patched Mesa)");
    runner
        .place(&[(NODES, nodes), (RAYS, vec![0; PAGE]), (OUT, vec![0; PAGE])])
        .expect("the nodes at their address");

    let code = code();
    let program = Program::new(&code, true).expect("the test program decodes");
    assert!(
        program
            .insts
            .iter()
            .any(|i| i.name() == Some("image_bvh64_intersect_ray"))
            && program
                .insts
                .iter()
                .any(|i| i.name() == Some("global_store_dwordx4"))
    );
    let options = ShaderOptions {
        stage: ShaderStage::Compute,
        wave64: true,
        vgprs: 32,
        workgroup_size: RAY_IO.threads,
        user_sgpr_count: 12,
        compute_rsrc2: RAY_IO.rsrc2,
        target: ctx.host().shader_facts.target(host),
        ..ShaderOptions::default()
    };
    let compiled = translate_gfx10_to_spirv(&code, &options).expect("the test program translates");
    let pipeline = runner
        .pipeline(&compiled.words, true)
        .expect("the test program builds");
    let mut push = [0u32; 64];
    push[..4].copy_from_slice(&[
        RAYS as u32,
        (RAYS >> 32) as u32,
        OUT as u32,
        (OUT >> 32) as u32,
    ]);
    push[8..12].copy_from_slice(&TITLE);
    let memory = |addr: u64, bytes: &mut [u8]| {
        let inside = [(NODES, held), (RAYS, PAGE as u64), (OUT, PAGE as u64)]
            .iter()
            .any(|&(base, len)| addr >= base && addr + bytes.len() as u64 <= base + len);
        if inside {
            unsafe {
                std::ptr::copy_nonoverlapping(addr as *const u8, bytes.as_mut_ptr(), bytes.len())
            };
        }
        inside
    };

    let (mut card, mut again, mut model) = (Vec::new(), Vec::new(), Vec::new());
    for (k, chunk) in cases.chunks(64).enumerate() {
        fill(64 * k, chunk);
        let mut shadow = Shadow::new(memory);
        let ran = dispatch::Dispatch::new(&program, &RAY_IO, &push).run([1, 1, 1], &mut shadow, 1 << 16);
        match (&ran.stuck, shadow.written.get(&OUT)) {
            (None, Some(written)) => model.extend(
                written.bytes[..16 * chunk.len()]
                    .as_chunks::<16>().0.iter()
                    .map(|ray| {
                        let words: [u32; 4] = std::array::from_fn(|w| {
                            u32::from_le_bytes(ray[4 * w..4 * w + 4].try_into().unwrap())
                        });
                        Some(words)
                    }),
            ),
            (stuck, _) => {
                if let Some(stuck) = stuck {
                    println!(
                        "rays {} to {}: the interpreter stopped: {}",
                        64 * k,
                        64 * k + chunk.len() - 1,
                        stuck.trap
                    );
                }
                model.extend(chunk.iter().map(|_| None));
            }
        }
        for (index, pass) in [&mut card, &mut again].into_iter().enumerate() {
            unsafe { std::slice::from_raw_parts_mut(OUT as *mut u32, 64 * 4) }.fill(output_fill(index));
            runner
                .dispatch_title(pipeline, &push, [1, 1, 1])
                .expect("the dispatch");
            let output = unsafe { std::slice::from_raw_parts(OUT as *const u32, 64 * 4) };
            pass.extend(results(output, chunk.len()));
        }
    }
    runner.destroy(pipeline);

    let lines: Vec<String> = cases
        .iter()
        .zip(&card)
        .zip(&model)
        .map(|((case, card), model)| line(case, *card, *model))
        .collect();
    let masked = if host == HostGfx::Gfx12 {
        [
            TITLE[0],
            TITLE[1] & 0xff80_00ff,
            TITLE[2],
            TITLE[3] & 0xf100_03ff,
        ]
    } else {
        TITLE
    };
    println!(
        "this card is {host:?}; seed {seed}, {} rays; the title's descriptor {TITLE:08x?} reaches the card as {masked:08x?}",
        cases.len()
    );
    println!(
        "the card gave the same words twice on {} of {} rays",
        card.iter().zip(&again).filter(|(a, b)| a == b).count(),
        cases.len()
    );
    println!();
    let theirs = if other.is_some() {
        "  = the other card"
    } else {
        ""
    };
    println!(
        "{:34} {:>6} {:>11} {:>16}{theirs}  digest of the card's words",
        "class", "rays", "= the model", "same hit or miss"
    );
    let mut classes: Vec<&str> = cases.iter().map(|c| c.class).collect();
    classes.dedup();
    let (mut all_model, mut all_other) = (0, 0);
    for class in classes {
        let rows: Vec<usize> = (0..cases.len())
            .filter(|&k| cases[k].class == class)
            .collect();
        let same = rows.iter().filter(|&&k| model[k] == Some(card[k])).count();
        all_model += same;
        let verdicts = if class.starts_with("triangle") {
            rows.iter()
                .filter(|&&k| model[k].is_some_and(|m| hit(m) == hit(card[k])))
                .count()
                .to_string()
        } else {
            String::new()
        };
        let theirs = other.as_ref().map_or(String::new(), |other| {
            let same = rows.iter().filter(|&&k| other[k] == card[k]).count();
            all_other += same;
            format!(" {same:>17}")
        });
        println!(
            "{class:34} {:>6} {same:>11} {verdicts:>16}{theirs}  {:016x}",
            rows.len(),
            digest(rows.iter().flat_map(|&k| card[k]))
        );
    }
    let theirs = if other.is_some() {
        format!(" {all_other:>17}")
    } else {
        String::new()
    };
    println!(
        "{:34} {:>6} {all_model:>11} {:>16}{theirs}  {:016x}",
        "all",
        cases.len(),
        "",
        digest(card.iter().flatten().copied())
    );
    if let Some(path) = out {
        std::fs::write(&path, lines.join("\n") + "\n").expect("the --out file");
        println!(
            "\n{path}: one line a ray (class, node kind, tmax origin direction inverse, node, the card's words, the model's)"
        );
    }
}
