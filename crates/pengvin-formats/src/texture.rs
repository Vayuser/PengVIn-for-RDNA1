//! Units: an element is a texel, or a 4x4 block of a block-compressed
//! format. Mips of one array slice (or one depth slab of a thick 3D texture)
//! are stored together, smallest first: the mip tail (the small mips sharing
//! one block) at offset 0, mip 0 last.
//!
//! Copyright (C) 2007-2026 Advanced Micro Devices, Inc. All rights reserved.
//! SPDX-License-Identifier: MIT
//!
//! Permission is hereby granted, free of charge, to any person obtaining a
//! copy of this software and associated documentation files (the
//! "Software"), to deal in the Software without restriction, including
//! without limitation the rights to use, copy, modify, merge, publish,
//! distribute, sublicense, and/or sell copies of the Software, and to permit
//! persons to whom the Software is furnished to do so, subject to the
//! following conditions: the above copyright notice and this permission
//! notice shall be included in all copies or substantial portions of the
//! Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! EXPRESS OR IMPLIED.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

/// A swizzle mode, by its hardware number (addrlib's `ADDR_SW_*` order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Swizzle(pub u32);

impl Swizzle {
    pub const LINEAR: Swizzle = Swizzle(0);
    pub const SW_256B_S: Swizzle = Swizzle(1);
    pub const SW_256B_D: Swizzle = Swizzle(2);
    pub const SW_4KB_S: Swizzle = Swizzle(5);
    pub const SW_4KB_D: Swizzle = Swizzle(6);
    pub const SW_64KB_S: Swizzle = Swizzle(9);
    pub const SW_64KB_D: Swizzle = Swizzle(10);
    #[cfg(test)]
    pub(crate) const SW_64KB_S_T: Swizzle = Swizzle(17);
    #[cfg(test)]
    pub(crate) const SW_64KB_D_T: Swizzle = Swizzle(18);
    pub const SW_4KB_S_X: Swizzle = Swizzle(21);
    #[cfg(test)]
    pub(crate) const SW_4KB_D_X: Swizzle = Swizzle(22);
    pub const SW_64KB_Z_X: Swizzle = Swizzle(24);
    #[cfg(test)]
    pub(crate) const SW_64KB_S_X: Swizzle = Swizzle(25);
    #[cfg(test)]
    pub(crate) const SW_64KB_D_X: Swizzle = Swizzle(26);
    pub const SW_64KB_R_X: Swizzle = Swizzle(27);

    /// log2 of the block size in bytes (0 for linear); `None` for modes
    /// the console does not lay out.
    pub(crate) fn block_log2(self) -> Option<u32> {
        Some(match self.0 {
            0 => 0,
            1 | 2 => 8,
            5 | 6 | 21 | 22 => 12,
            9 | 10 | 17 | 18 | 24..=27 => 16,
            _ => return None,
        })
    }

    fn standard(self) -> bool {
        matches!(self.0, 1 | 5 | 9 | 17 | 21 | 25)
    }

    fn display(self) -> bool {
        matches!(self.0, 2 | 6 | 10 | 18 | 22 | 26)
    }

    fn z_order(self) -> bool {
        self.0 == 24
    }

    /// Pipe and bank XOR modes (`_T`, `_X`): their addresses depend on the
    /// GPU's pipe configuration.
    pub fn xor(self) -> bool {
        self.0 >= 16
    }
}

/// The GPU's pipe and packer counts (log2), from its address configuration
/// (`GB_ADDR_CONFIG`): the addresses of the XOR modes depend on them, the
/// others' do not. Pipe interleave is 256 bytes on every console.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Pipes {
    pub pipes_log2: u32,
    pub packers_log2: u32,
}

impl Pipes {
    /// Xbox Series X: 32 pipes, 8 packers.
    pub const SERIES_X: Pipes = Pipes {
        pipes_log2: 5,
        packers_log2: 3,
    };
    /// Xbox Series S: 8 pipes, 4 packers.
    pub const SERIES_S: Pipes = Pipes {
        pipes_log2: 3,
        packers_log2: 2,
    };
}

#[rustfmt::skip]
mod patterns;

mod resource;
pub use resource::{
    ALLOW_DCC, DEPTH_STENCIL, LAYOUT_64KB_UNDEFINED, LAYOUT_PICK, LAYOUT_ROW_MAJOR, LAYOUT_SWIZZLE,
    MAX_REPORTED_MIPS, MipReport, PlaneReport, RENDER_TARGET, Report, Resource, UNORDERED_ACCESS,
    USAGE_CHROMA, USAGE_DATA, USAGE_DEPTH, USAGE_LUMA, USAGE_STENCIL,
};

/// A block's swizzle pattern (generated in `patterns.rs`): for each address
/// bit inside the block, low to high, the element coordinate bits whose
/// parity it takes ([`x`], [`y`] and [`z`] bits; 0 for the bytes inside an
/// element). Coordinates above the block take part in the XOR modes.
struct Pattern {
    swizzle: Swizzle,
    /// The 3D pattern of a thick block; else z is the array or depth slice.
    thick: bool,
    gfx11: bool,
    /// The configuration an XOR mode's pattern is for; `None` for the modes
    /// without XOR, whose patterns hold for every one.
    pipes: Option<Pipes>,
    element_log2: u32,
    bits: &'static [u64],
}

/// Coordinate bits of a pattern's address bit: x in bits 0-15, y 16-31, z
/// 32-47.
const fn x(bit: u32) -> u64 {
    1 << bit
}

const fn y(bit: u32) -> u64 {
    1 << (16 + bit)
}

const fn z(bit: u32) -> u64 {
    1 << (32 + bit)
}

/// Bits of a coordinate: every extent is below 2^14 ([`MAX_EXTENT`]).
const COORD_BITS: usize = 14;

/// For each axis and coordinate bit, the address bits inside a block it
/// flips: a pattern's address bits read the other way round.
type Flips = [[u32; COORD_BITS]; 3];

/// The pattern of a mode, if this module has it: every mode the console
/// lays out but the variable-block ones, single-sampled.
fn flips(
    swizzle: Swizzle,
    thick: bool,
    element_log2: u32,
    pipes: Pipes,
    gfx11: bool,
) -> Option<Flips> {
    let p = patterns::PATTERNS.iter().find(|p| {
        p.swizzle == swizzle
            && p.gfx11 == gfx11
            && p.thick == thick
            && p.element_log2 == element_log2
            && p.pipes.is_none_or(|q| q == pipes)
    })?;
    let mut flips = [[0; COORD_BITS]; 3];
    for (bit, &coords) in p.bits.iter().enumerate() {
        for (axis, f) in flips.iter_mut().enumerate() {
            let mask = (coords >> (16 * axis)) & 0xffff;
            for (c, f) in f.iter_mut().enumerate() {
                if mask >> c & 1 != 0 {
                    *f |= 1 << bit;
                }
            }
        }
    }
    Some(flips)
}

fn flip(flips: &[u32; COORD_BITS], c: u32) -> u32 {
    flips
        .iter()
        .enumerate()
        .filter(|&(bit, _)| c >> bit & 1 != 0)
        .fold(0, |acc, (_, &f)| acc ^ f)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dimension {
    Tex1d,
    Tex2d,
    Tex3d,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Unsupported,
    TooSmall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Desc {
    pub dimension: Dimension,
    pub width: u32,
    pub height: u32,
    /// Depth of a 3D texture, else the array size.
    pub depth: u32,
    pub mips: u32,
    pub element_bytes: u32,
    /// Texels per element side: 1, or 4 for block compression.
    pub block: u32,
    pub samples: u32,
    pub swizzle: Swizzle,
}

/// Elements along one side of mip `mip`, as data and copies see it: texels
/// halve rounding down (to at least 1), then round up to whole elements.
fn dim(texels: u32, mip: u32, block: u32) -> u32 {
    (texels >> mip).max(1).div_ceil(block)
}

/// Elements along one side of mip `mip` for placement (padding, tail,
/// offsets): addrlib halves mip 0's elements rounding up, which can be one
/// more than [`dim`] for odd sizes.
fn padded_dim(texels: u32, mip: u32, block: u32) -> u32 {
    texels.max(1).div_ceil(block).div_ceil(1 << mip)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mip {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub pitch: u32,
    pub rows: u32,
    pub depth_pitch: u32,
    pub offset: u64,
    /// In the mip tail: byte offset inside the tail block and the element
    /// position the mip starts at.
    pub tail: Option<Tail>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tail {
    pub offset: u32,
    pub x: u32,
    pub y: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub desc: Desc,
    /// Block dimensions in elements (linear: the pitch alignment, 1, 1).
    pub block: [u32; 3],
    /// 3D blocks span `block[2]` depth slices (GFX10 3D `S` and `D` modes).
    pub thick: bool,
    /// Array slices, depth slabs of `block[2]` slices (thick), or depth
    /// slices (thin and linear 3D).
    pub slices: u32,
    pub slice_size: u64,
    pub size: u64,
    pub alignment: u64,
    pub first_tail_mip: u32,
    pub mips: Vec<Mip>,
    /// The pipe configuration the XOR modes' addresses follow.
    pub pipes: Pipes,
    /// The base swizzle (addrlib's `pipeBankXor`) of an XOR mode, 0 for the
    /// others: pipe bits, then bank bits, XORed into every block from
    /// address bit 8.
    pub pipe_bank_xor: u32,
    /// The pattern, read by coordinate bit; `None` for linear and the
    /// layouts without addressing.
    flips: Option<Flips>,
    xor: u32,
}

const MAX_MIPS: u32 = 16;

/// The largest width, height and depth (or array size) accepted, in texels.
/// GFX10's image descriptors hold at most 16384 texels per side, so no
/// texture the GPU can use is refused. The bound also keeps every size
/// computed below within `u64` (and its `u32` steps), which unchecked
/// values from a title would otherwise overflow.
const MAX_EXTENT: u32 = 1 << 14;

const BLOCK_256_2D: [[u32; 2]; 5] = [[16, 16], [16, 8], [8, 8], [8, 4], [4, 4]];
const BLOCK_256_3D: [[u32; 3]; 5] = [[8, 4, 8], [4, 4, 8], [4, 4, 4], [4, 2, 4], [2, 2, 4]];
const BLOCK_1K_3D: [[u32; 3]; 5] = [[16, 8, 8], [8, 8, 8], [8, 8, 4], [8, 4, 4], [4, 4, 4]];

impl Layout {
    pub fn new(desc: &Desc) -> Result<Layout, Error> {
        Layout::for_gpu(desc, Pipes::SERIES_X, 0)
    }

    /// The layout on a GPU of `pipes`, whose XOR modes take base swizzle
    /// `pipe_bank_xor` (its bits past the configuration's pipe and bank bits
    /// are ignored, as the GPU does).
    pub fn for_gpu(desc: &Desc, pipes: Pipes, pipe_bank_xor: u32) -> Result<Layout, Error> {
        Layout::build(desc, pipes, pipe_bank_xor, false)
    }

    pub fn for_gfx11(desc: &Desc) -> Result<Layout, Error> {
        if desc.swizzle.xor() {
            return Err(Error::Unsupported);
        }
        Layout::build(desc, Pipes::SERIES_X, 0, true)
    }

    fn build(desc: &Desc, pipes: Pipes, pipe_bank_xor: u32, gfx11: bool) -> Result<Layout, Error> {
        let d = *desc;
        let block_log2 = d.swizzle.block_log2().ok_or(Error::Invalid)?;
        let valid = (1..=MAX_EXTENT).contains(&d.width)
            && (1..=MAX_EXTENT).contains(&d.height)
            && (1..=MAX_EXTENT).contains(&d.depth)
            && (1..=MAX_MIPS).contains(&d.mips)
            && d.element_bytes.is_power_of_two()
            && d.element_bytes <= 16
            && matches!(d.block, 1 | 4)
            && d.samples.is_power_of_two()
            && d.samples <= 8
            && (d.samples == 1
                || (d.block == 1
                    && d.dimension == Dimension::Tex2d
                    && d.mips == 1
                    && matches!(d.swizzle.0, 24 | 27)))
            && (d.dimension != Dimension::Tex1d || (d.height == 1 && d.block == 1))
            && (!d.swizzle.z_order() || (d.block == 1 && d.element_bytes <= 8))
            && match d.dimension {
                Dimension::Tex1d => matches!(d.swizzle.0, 0 | 24 | 27),
                Dimension::Tex2d => true,
                Dimension::Tex3d => matches!(d.swizzle.0, 0 | 5 | 9 | 17 | 21 | 24..=27),
            };
        if !valid {
            return Err(Error::Invalid);
        }
        if block_log2 == 0 {
            Ok(Layout::linear(d, pipes))
        } else {
            Ok(Layout::tiled(d, block_log2, pipes, pipe_bank_xor, gfx11))
        }
    }

    /// `HwlComputeSurfaceInfoLinear`: rows aligned to 256 bytes, mips packed
    /// smallest first, a 3D texture's depth slices each hold the chain.
    fn linear(d: Desc, pipes: Pipes) -> Layout {
        let bpe = u64::from(d.element_bytes);
        let align = 256 / d.element_bytes;
        let three_d = d.dimension == Dimension::Tex3d;
        let mut mips = vec![];
        let mut offset = 0;
        for i in (0..d.mips).rev() {
            let h = padded_dim(d.height, i, d.block);
            let pitch = padded_dim(d.width, i, d.block).next_multiple_of(align);
            mips.push(Mip {
                width: dim(d.width, i, d.block),
                height: dim(d.height, i, d.block),
                depth: if three_d { dim(d.depth, i, 1) } else { 1 },
                pitch,
                rows: h,
                depth_pitch: if three_d { d.depth } else { 1 },
                offset,
                tail: None,
            });
            offset += u64::from(pitch) * u64::from(h) * bpe;
        }
        mips.reverse();
        Layout {
            desc: d,
            block: [align, 1, 1],
            thick: false,
            slices: d.depth,
            slice_size: offset,
            size: offset * u64::from(d.depth),
            alignment: 256,
            first_tail_mip: d.mips,
            mips,
            pipes,
            pipe_bank_xor: 0,
            flips: None,
            xor: 0,
        }
    }

    fn tiled(d: Desc, block_log2: u32, pipes: Pipes, pipe_bank_xor: u32, gfx11: bool) -> Layout {
        let element_log2 = d.element_bytes.trailing_zeros();
        let bpe = u64::from(d.element_bytes);
        let block_bytes = 1u64 << block_log2;
        let thick =
            d.dimension == Dimension::Tex3d && (d.swizzle.standard() || d.swizzle.display());
        let block = if thick {
            let amp = (block_log2 - 10) / 3;
            let rest = (block_log2 - 10) % 3;
            let b = BLOCK_1K_3D[element_log2 as usize];
            [
                b[0] << amp,
                b[1] << (amp + rest / 2),
                b[2] << (amp + u32::from(rest != 0)),
            ]
        } else {
            let samples_log2 = d.samples.trailing_zeros();
            let elements_log2 = block_log2 - element_log2 - samples_log2;
            let wide = samples_log2 & 1 == 0 || block_log2 & 1 != 0;
            let w = (elements_log2 + u32::from(wide)) / 2;
            [1 << w, 1 << (elements_log2 - w), 1]
        };
        let slices = d.depth.next_multiple_of(block[2]);
        let three_d = d.dimension == Dimension::Tex3d;
        let mip_depth = |i: u32| if thick { padded_dim(d.depth, i, 1) } else { 1 };
        let depth_of = |i: u32| if three_d { dim(d.depth, i, 1) } else { 1 };
        let (width, height) = (|i| dim(d.width, i, d.block), |i| dim(d.height, i, d.block));
        let padded = |i| {
            (
                padded_dim(d.width, i, d.block),
                padded_dim(d.height, i, d.block),
            )
        };
        let mut mips = Vec::with_capacity(d.mips as usize);
        let mut first_tail_mip = d.mips;
        let mut slice_size = 0u64;
        if d.mips == 1 {
            mips.push(Mip {
                width: width(0),
                height: height(0),
                depth: depth_of(0),
                pitch: width(0).next_multiple_of(block[0]),
                rows: height(0).next_multiple_of(block[1]),
                depth_pitch: if three_d { slices } else { 1 },
                offset: 0,
                tail: None,
            });
            slice_size =
                u64::from(mips[0].pitch) * u64::from(mips[0].rows) * bpe * u64::from(d.samples);
        } else {
            // GetMipTailDim: the largest mip the tail takes.
            let mut tail_max = block;
            if thick {
                match block_log2 % 3 {
                    0 => tail_max[1] >>= 1,
                    1 => tail_max[0] >>= 1,
                    _ => tail_max[2] >>= 1,
                }
            } else {
                tail_max[0] >>= 1;
            }
            // GetMaxNumMipsInTail; 256-byte blocks have no tail
            // (`ComputeSurfaceInfoMicroTiled`).
            let effective = if thick {
                block_log2 - (block_log2 - 8) / 3
            } else {
                block_log2
            };
            let max_in_tail = match effective {
                8 => 0,
                9..=11 => 1 + (1 << (effective - 9)),
                _ => effective - 4,
            };
            // dsMipmapHtileFix: 8- and 16-bit depth enter the tail as 32-bit.
            let mut fixed = tail_max;
            if d.swizzle.z_order() && element_log2 <= 1 {
                let b = BLOCK_256_2D[element_log2 as usize];
                fixed[0] /= b[0] / BLOCK_256_2D[2][0];
                fixed[1] /= b[1] / BLOCK_256_2D[2][1];
            }
            let mut sizes = vec![];
            for i in 0..d.mips {
                let (w, h) = padded(i);
                if w <= fixed[0] && h <= fixed[1] && d.mips - i <= max_in_tail {
                    first_tail_mip = i;
                    slice_size += block_bytes / u64::from(block[2]);
                    break;
                }
                let pitch = w.next_multiple_of(block[0]);
                let rows = h.next_multiple_of(block[1]);
                let depth = mip_depth(i).next_multiple_of(block[2]);
                let one = u64::from(pitch) * u64::from(rows) * bpe;
                slice_size += one;
                sizes.push(one * u64::from(block[2]));
                mips.push(Mip {
                    width: width(i),
                    height: height(i),
                    depth: depth_of(i),
                    pitch,
                    rows,
                    depth_pitch: if three_d { depth } else { 1 },
                    offset: 0,
                    tail: None,
                });
            }
            let mut offset = if first_tail_mip < d.mips {
                block_bytes
            } else {
                0
            };
            for i in (0..first_tail_mip as usize).rev() {
                mips[i].offset = offset;
                offset += sizes[i];
            }
            let micro = if thick {
                let b = BLOCK_256_3D[element_log2 as usize];
                [b[0], b[1]]
            } else {
                BLOCK_256_2D[element_log2 as usize]
            };
            let (mut pitch, mut rows) = (tail_max[0], tail_max[1]);
            for i in first_tail_mip..d.mips {
                let m = max_in_tail - 1 - (i - first_tail_mip);
                let offset = if m > 6 { 16 << m } else { m << 8 };
                // Address bits 8.. of the offset, odd ones x, even ones y.
                let bits = |from: u32| (0..6).map(|b| ((offset >> (from + 2 * b)) & 1) << b).sum();
                let (mut x, mut y): (u32, u32) = (bits(9), bits(8));
                if block_log2 & 1 != 0 {
                    std::mem::swap(&mut x, &mut y);
                    if element_log2 & 1 != 0 {
                        y = (y << 1) | (x & 1);
                        x >>= 1;
                    }
                }
                mips.push(Mip {
                    width: width(i),
                    height: height(i),
                    depth: depth_of(i),
                    pitch,
                    rows,
                    depth_pitch: if thick {
                        mip_depth(i).next_multiple_of(BLOCK_256_3D[element_log2 as usize][2])
                    } else {
                        1
                    },
                    offset: 0,
                    tail: Some(Tail {
                        offset,
                        x: x * micro[0],
                        y: y * micro[1],
                    }),
                });
                pitch = (pitch >> 1).max(micro[0]);
                rows = (rows >> 1).max(micro[1]);
            }
        }
        let slab = if thick { u64::from(block[2]) } else { 1 };
        let slice_size = slice_size * slab;
        let slices = slices / block[2];
        let flips = if d.samples == 1 {
            flips(d.swizzle, thick, element_log2, pipes, gfx11)
        } else {
            None
        };
        // ComputeSurfaceAddrFromCoordMacroTiled: the pipe bits and the bank
        // bits above them (GetBankXorBits, 2 column bits between), shifted
        // past the 256-byte pipe interleave, inside the block.
        let xor = if d.swizzle.xor() {
            let p = pipes.pipes_log2;
            let banks = block_log2.saturating_sub(8 + p + 2).min(4);
            let mask = ((1 << p) - 1) | (((1 << banks) - 1) << (p + 2));
            ((pipe_bank_xor & mask) << 8) & ((1 << block_log2) - 1)
        } else {
            0
        };
        Layout {
            desc: d,
            block,
            thick,
            slices,
            slice_size,
            size: slice_size * u64::from(slices),
            alignment: block_bytes,
            first_tail_mip,
            mips,
            pipes,
            pipe_bank_xor: if d.swizzle.xor() { pipe_bank_xor } else { 0 },
            flips,
            xor,
        }
    }

    /// shortcut: no addressing for MSAA; titles render those on the host
    /// GPU. Add the sample patterns (`*_2xaa` to `*_8xaa`) when a title
    /// copies one through the CPU.
    pub(crate) fn addressable(&self) -> bool {
        self.desc.swizzle == Swizzle::LINEAR || self.flips.is_some()
    }

    fn split(&self, z: u32) -> (u32, u32) {
        if self.thick {
            (z / self.block[2], z % self.block[2])
        } else {
            (z, 0)
        }
    }

    pub fn offset(&self, mip: u32, x: u32, y: u32, z: u32) -> Result<u64, Error> {
        let m = self.mips.get(mip as usize).ok_or(Error::Invalid)?;
        let depth = if self.desc.dimension == Dimension::Tex3d {
            m.depth
        } else {
            self.slices
        };
        let inside = x < m.width && y < m.height && z < depth;
        if !inside || !self.addressable() {
            return Err(if inside {
                Error::Unsupported
            } else {
                Error::Invalid
            });
        }
        let (slice, _) = self.split(z);
        let base = u64::from(slice) * self.slice_size + m.offset;
        let Some(flips) = &self.flips else {
            let row = u64::from(y) * u64::from(m.pitch) + u64::from(x);
            return Ok(base + row * u64::from(self.desc.element_bytes));
        };
        let (row, xor) = self.row(flips, m, y, z);
        Ok(base + row + (self.column(flips, m, x) ^ u64::from(xor)))
    }

    /// The part of an address that depends on the row and the slice: whole
    /// blocks, and the bits it XORs into the block offset (y, slice and the
    /// base swizzle). `z` is the array slice or depth slice: thick blocks
    /// take its bits inside the block, the XOR modes its bits above too.
    fn row(&self, flips: &Flips, m: &Mip, y: u32, z: u32) -> (u64, u32) {
        let [bw, bh, _] = self.block;
        let log2 = self.alignment.trailing_zeros();
        // In the tail the pattern of the shifted position gives the mip's
        // offset inside the tail block.
        let y = y + m.tail.map_or(0, |t| t.y);
        let blocks = u64::from(y / bh) * u64::from(m.pitch / bw);
        let xor = flip(&flips[1], y) ^ flip(&flips[2], z) ^ self.xor;
        (blocks << log2, xor)
    }

    /// The part of an address that depends on the column: whole blocks plus
    /// the bits the column flips inside the block. A row's XOR applies to
    /// the low bits alone, so it combines with this by XOR.
    fn column(&self, flips: &Flips, m: &Mip, x: u32) -> u64 {
        let bw = self.block[0];
        let x = x + m.tail.map_or(0, |t| t.x);
        (u64::from(x / bw) << self.alignment.trailing_zeros()) | u64::from(flip(&flips[0], x))
    }

    pub fn subresource_depth(&self, mip: u32) -> u32 {
        self.mips.get(mip as usize).map_or(0, |m| m.depth)
    }

    /// The bytes from the texture's start that mip `first` and the smaller
    /// ones take: the smaller a mip, the nearer the start it lies, so a
    /// title that streams textures has memory for the smaller mips only and
    /// another texture right behind them. All of the layout where slices
    /// follow each other (each holds its whole chain).
    pub fn bytes_from(&self, first: u32) -> u64 {
        let whole = first == 0
            || self.slices != 1
            || self.thick
            || self.desc.dimension == Dimension::Tex3d
            || self.desc.samples != 1
            || first >= self.desc.mips;
        if whole {
            return self.size;
        }
        self.mips[first as usize..]
            .iter()
            .map(|m| match m.tail {
                Some(_) => self.alignment,
                None => {
                    m.offset
                        + u64::from(m.pitch)
                            * u64::from(m.rows)
                            * u64::from(self.desc.element_bytes)
                }
            })
            .max()
            .unwrap_or(self.size)
            .min(self.size)
    }

    pub fn detile(
        &self,
        tiled: &[u8],
        mip: u32,
        slice: u32,
        linear: &mut [u8],
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        self.walk::<true>(tiled, linear, mip, slice, row_pitch, depth_pitch)
    }

    pub fn tile(
        &self,
        tiled: &mut [u8],
        mip: u32,
        slice: u32,
        linear: &[u8],
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        self.walk::<false>(linear, tiled, mip, slice, row_pitch, depth_pitch)
    }

    #[allow(clippy::too_many_arguments)]
    fn walk<const DETILE: bool>(
        &self,
        src: &[u8],
        dst: &mut [u8],
        mip: u32,
        slice: u32,
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        let m = self.mips.get(mip as usize).ok_or(Error::Invalid)?;
        let depth = m.depth;
        let first = if self.desc.dimension == Dimension::Tex3d {
            if slice != 0 {
                return Err(Error::Invalid);
            }
            0
        } else {
            slice
        };
        if first >= self.slices {
            return Err(Error::Invalid);
        }
        if !self.addressable() {
            return Err(Error::Unsupported);
        }
        let n = self.desc.element_bytes as usize;
        let bytes = m.width as usize * n;
        let slice_bytes = (m.height as usize - 1)
            .checked_mul(row_pitch)
            .and_then(|offset| offset.checked_add(bytes))
            .ok_or(Error::TooSmall)?;

        if depth > 1 && depth_pitch < slice_bytes {
            return Err(Error::TooSmall);
        }

        let need = (depth as usize - 1)
            .checked_mul(depth_pitch)
            .and_then(|offset| offset.checked_add(slice_bytes))
            .ok_or(Error::TooSmall)?;
        let (tiled_len, linear_len) = if DETILE {
            (src.len(), dst.len())
        } else {
            (dst.len(), src.len())
        };
        let tiled_need = if DETILE {
            self.bytes_from(mip)
        } else {
            self.size
        };
        if tiled_len < tiled_need as usize || linear_len < need || row_pitch < bytes {
            return Err(Error::TooSmall);
        }
        // The row and slice add whole blocks to every column and XOR the same
        // bits into each block offset, so the same runs repeat on every row,
        // including mip tails: no run reaches the lowest bit a row may flip,
        // since that bit is the row's own, which no column sets (checked for
        // every pattern by `rows_flip_a_low_bit_of_their_own`).
        let mut runs = Vec::new();
        if let Some(flips) = &self.flips {
            let mut first_linear = 0;
            let mut first_tiled = self.column(flips, m, 0) as usize;
            for x in 1..m.width {
                let offset = self.column(flips, m, x) as usize;
                let at = x as usize * n;
                if offset != first_tiled + (at - first_linear) {
                    runs.push((first_tiled, first_linear, at - first_linear));
                    first_tiled = offset;
                    first_linear = at;
                }
            }
            runs.push((first_tiled, first_linear, bytes - first_linear));
        }
        // A mip can end partway through the last run. Check the other runs
        // once so each row can copy them as fixed-size chunks.
        let (body, last) = runs.split_at(runs.len().saturating_sub(1));
        let chunk_size = body.first().map(|run| run.2).filter(|&size| {
            body.iter()
                .all(|&(offset, _, len)| len == size && offset.is_multiple_of(size))
        });
        // Multi-threaded row-band detile for large (>= 16 MiB) mips. The
        // pitch gates above (`row_pitch >= bytes`, `depth_pitch >=
        // slice_bytes`, checked `need`) guarantee rows and slices do not
        // overlap, so bands split at row boundaries are disjoint. Only the
        // detile direction bands; `tile` and small mips keep the serial walk.
        const PARALLEL_MIN_BYTES: usize = 16 << 20;
        let height = m.height as usize;
        let units = depth as usize * height;
        let total = units.saturating_mul(bytes);
        let wanted = if DETILE && height > 0 && units >= 8 && total >= PARALLEL_MIN_BYTES {
            std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(4)
                .min(total / (2 << 20))
                .min(units)
        } else {
            1
        };
        let helpers = Helpers::take(&DETILE_HELPERS_BUSY, wanted.saturating_sub(1));
        let workers = 1 + helpers.0;
        if workers > 1 {
            let unit_at = |u: usize| (u / height) * depth_pitch + (u % height) * row_pitch;
            let per_band = units.div_ceil(workers);
            let end = need;
            let runs_ref = &runs;
            std::thread::scope(|scope| {
                let mut rest = &mut dst[..end];
                let mut at = 0usize;
                let mut u0 = 0usize;
                while u0 < units {
                    let u1 = (u0 + per_band).min(units);
                    let band_end = if u1 < units { unit_at(u1) } else { end };
                    debug_assert!(band_end >= at);
                    let (band, tail) = std::mem::take(&mut rest).split_at_mut(band_end - at);
                    rest = tail;
                    let band_start = at;
                    at = band_end;
                    let mut run = move || {
                        for u in u0..u1 {
                            let z = (u / height) as u32;
                            let y = (u % height) as u32;
                            let (s, _) = self.split(first + z);
                            let base = u64::from(s) * self.slice_size + m.offset;
                            let linear_row = z as usize * depth_pitch + y as usize * row_pitch
                                - band_start;
                            let Some(flips) = &self.flips else {
                                let tiled_row =
                                    base + u64::from(y) * u64::from(m.pitch) * n as u64;
                                copy_run::<true>(src, band, tiled_row as usize, linear_row, bytes);
                                continue;
                            };
                            let (row, xor) = self.row(flips, m, y, first + z);
                            let mut tiled_row = (base + row) as usize;
                            let columns = flips[0].iter().fold(0, |a, &f| a | f);
                            if xor & columns == 0 {
                                tiled_row += xor as usize;
                            }
                            if xor & columns != 0 {
                                for &(tiled, linear, len) in runs_ref {
                                    copy_run::<true>(
                                        src,
                                        band,
                                        tiled_row + (tiled ^ xor as usize),
                                        linear_row + linear,
                                        len,
                                    );
                                }
                            } else {
                                match chunk_size {
                                    Some(8) if tiled_row.is_multiple_of(8) => {
                                        copy_runs::<8, true>(
                                            src,
                                            band,
                                            body,
                                            tiled_row,
                                            linear_row,
                                        )
                                    }
                                    Some(16) if tiled_row.is_multiple_of(16) => {
                                        copy_runs::<16, true>(
                                            src,
                                            band,
                                            body,
                                            tiled_row,
                                            linear_row,
                                        )
                                    }
                                    Some(32) if tiled_row.is_multiple_of(32) => {
                                        copy_runs::<32, true>(
                                            src,
                                            band,
                                            body,
                                            tiled_row,
                                            linear_row,
                                        )
                                    }
                                    _ => copy_runs::<0, true>(
                                        src,
                                        band,
                                        body,
                                        tiled_row,
                                        linear_row,
                                    ),
                                }
                                copy_runs::<0, true>(src, band, last, tiled_row, linear_row);
                            }
                        }
                    };
                    if u1 < units {
                        scope.spawn(run);
                    } else {
                        run();
                    }
                    u0 = u1;
                }
            });
            drop(helpers);
            return Ok(());
        }
        for z in 0..depth {
            let (s, _) = self.split(first + z);
            let base = u64::from(s) * self.slice_size + m.offset;
            for y in 0..m.height {
                let linear_row = z as usize * depth_pitch + y as usize * row_pitch;
                let Some(flips) = &self.flips else {
                    let tiled_row = base + u64::from(y) * u64::from(m.pitch) * n as u64;
                    copy_run::<DETILE>(src, dst, tiled_row as usize, linear_row, bytes);
                    continue;
                };
                let (row, xor) = self.row(flips, m, y, first + z);
                let mut tiled_row = (base + row) as usize;
                let columns = flips[0].iter().fold(0, |a, &f| a | f);
                if xor & columns == 0 {
                    // No column sets the bits the row flips: they add.
                    tiled_row += xor as usize;
                }
                if xor & columns != 0 {
                    // XOR modes: the row flips bits the columns set too.
                    for &(tiled, linear, len) in &runs {
                        copy_run::<DETILE>(
                            src,
                            dst,
                            tiled_row + (tiled ^ xor as usize),
                            linear_row + linear,
                            len,
                        );
                    }
                } else {
                    match chunk_size {
                        Some(8) if tiled_row.is_multiple_of(8) => {
                            copy_runs::<8, DETILE>(src, dst, body, tiled_row, linear_row)
                        }
                        Some(16) if tiled_row.is_multiple_of(16) => {
                            copy_runs::<16, DETILE>(src, dst, body, tiled_row, linear_row)
                        }
                        Some(32) if tiled_row.is_multiple_of(32) => {
                            copy_runs::<32, DETILE>(src, dst, body, tiled_row, linear_row)
                        }
                        _ => copy_runs::<0, DETILE>(src, dst, body, tiled_row, linear_row),
                    }
                    copy_runs::<0, DETILE>(src, dst, last, tiled_row, linear_row);
                }
            }
        }
        Ok(())
    }
}

/// Process-wide budget of helper threads across concurrent large detiles.
/// `PENGVIN_DETILE_HELPERS` (default 3, clamped to 16) sizes it; `0` keeps
/// detile serial. The budget counts helpers excluding the calling thread.
fn detile_helpers_cap() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("PENGVIN_DETILE_HELPERS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map_or(3, |n| n.min(16))
    })
}

static DETILE_HELPERS_BUSY: AtomicUsize = AtomicUsize::new(0);

struct Helpers<'a>(usize, &'a AtomicUsize);

impl<'a> Helpers<'a> {
    fn take(busy: &'a AtomicUsize, want: usize) -> Self {
        if want == 0 {
            return Helpers(0, busy);
        }
        let mut now = busy.load(Ordering::Relaxed);
        loop {
            let n = want.min(detile_helpers_cap().saturating_sub(now));
            if n == 0 {
                return Helpers(0, busy);
            }
            match busy.compare_exchange_weak(now, now + n, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return Helpers(n, busy),
                Err(seen) => now = seen,
            }
        }
    }
}

impl Drop for Helpers<'_> {
    fn drop(&mut self) {
        if self.0 > 0 {
            self.1.fetch_sub(self.0, Ordering::AcqRel);
        }
    }
}

fn copy_run<const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    tiled: usize,
    linear: usize,
    len: usize,
) {
    let (from, to) = if DETILE {
        (tiled, linear)
    } else {
        (linear, tiled)
    };
    dst[to..][..len].copy_from_slice(&src[from..][..len]);
}

fn copy_runs<const N: usize, const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    runs: &[(usize, usize, usize)],
    tiled_row: usize,
    linear_row: usize,
) {
    if N == 0 {
        for &(tiled, linear, len) in runs {
            copy_run::<DETILE>(src, dst, tiled_row + tiled, linear_row + linear, len);
        }
    } else if DETILE {
        let tiled = src.as_chunks::<N>().0;
        let linear = dst[linear_row..][..runs.len() * N].as_chunks_mut::<N>().0;
        for (out, &(offset, ..)) in linear.iter_mut().zip(runs) {
            *out = tiled[(tiled_row + offset) / N];
        }
    } else {
        let tiled = dst.as_chunks_mut::<N>().0;
        let linear = src[linear_row..][..runs.len() * N].as_chunks::<N>().0;
        for (input, &(offset, ..)) in linear.iter().zip(runs) {
            tiled[(tiled_row + offset) / N] = *input;
        }
    }
}

/// What a DXGI format stores per element: bytes, texels per element side
/// (4 for block compression), and whether its stencil is a second plane
/// (the GPU keeps depth and stencil apart).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Format {
    pub bytes: u32,
    pub block: u32,
    pub stencil: bool,
}

/// By DXGI format number. `None` for 96-bit, 1-bit, packed 4:2:2 and video
/// formats.
///
/// shortcut: those formats have no layout here; add them when a title uses
/// one.
pub(crate) fn format(dxgi: u32) -> Option<Format> {
    let (bytes, block, stencil) = match dxgi {
        1..=4 => (16, 1, false),
        9..=18 => (8, 1, false),
        19..=22 | 44..=47 => (4, 1, true),
        23..=43 | 67 | 87..=93 | 116 | 117 | 189 | 191 => (4, 1, false),
        48..=59 | 85 | 86 | 115 => (2, 1, false),
        118..=120 => (2, 1, true),
        60..=65 | 190 => (1, 1, false),
        70..=72 | 79..=81 => (8, 4, false),
        73..=78 | 82..=84 | 94..=99 => (16, 4, false),
        _ => return None,
    };
    Some(Format {
        bytes,
        block,
        stencil,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureDesc {
    pub dimension: Dimension,
    pub width: u32,
    pub height: u32,
    /// Depth of a 3D texture, else the array size.
    pub depth_or_array: u32,
    /// 0: the full chain.
    pub mips: u32,
    pub format: u32,
    pub samples: u32,
    pub swizzle: Swizzle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane {
    pub offset: u64,
    /// The second plane of a pair (stencil beside depth, chroma beside luma).
    pub stencil: bool,
    /// What the console's library calls the plane.
    pub usage: u32,
    pub layout: Layout,
}

/// Every data plane of a texture (depth then stencil, luma then chroma),
/// placed one after the other, as the console's layout library places them
/// (the GDK's `xg_xs.dll`).
///
/// shortcut: no compression metadata planes (HTILE before the depth of a
/// one-mip depth target, CMASK and FMASK after a render target, DCC where
/// asked): such textures are smaller here than on the console and their
/// depth plane starts earlier. The host GPU renders them, so nothing reads
/// that memory; add the planes if a title sizes a pool from console sizes
/// and runs out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Texture {
    pub planes: Vec<Plane>,
    pub empty: Option<u32>,
    pub size: u64,
    pub alignment: u64,
}

impl Texture {
    pub fn new(desc: &TextureDesc) -> Result<Texture, Error> {
        Texture::for_gpu(desc, Pipes::SERIES_X, 0)
    }

    /// The texture on a GPU of `pipes`; every plane takes base swizzle
    /// `pipe_bank_xor` (see [`Layout::for_gpu`]). A description without the
    /// title's layout and flags: a depth mode stands for a depth target.
    /// [`Texture::of`] takes the title's own description.
    pub fn for_gpu(desc: &TextureDesc, pipes: Pipes, pipe_bank_xor: u32) -> Result<Texture, Error> {
        Texture::place(
            &Resource {
                dimension: desc.dimension,
                width: desc.width,
                height: desc.height,
                depth_or_array: desc.depth_or_array,
                mips: desc.mips,
                format: desc.format,
                samples: desc.samples,
                layout: LAYOUT_SWIZZLE | desc.swizzle.0,
                flags: if desc.swizzle.z_order() {
                    DEPTH_STENCIL
                } else {
                    0
                },
            },
            pipes,
            pipe_bank_xor,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(w: u32, h: u32, mips: u32, bpe: u32, swizzle: Swizzle) -> Desc {
        Desc {
            dimension: Dimension::Tex2d,
            width: w,
            height: h,
            depth: 1,
            mips,
            element_bytes: bpe,
            block: 1,
            samples: 1,
            swizzle,
        }
    }

    #[test]
    fn addresses_are_a_bijection_and_copies_round_trip() {
        let cases = [
            desc(70, 66, 7, 16, Swizzle::SW_64KB_D),
            desc(100, 12, 7, 4, Swizzle::SW_64KB_D),
            desc(40, 20, 6, 8, Swizzle::SW_4KB_S),
            desc(33, 17, 6, 1, Swizzle::SW_4KB_D),
            desc(40, 9, 3, 2, Swizzle::SW_64KB_S),
            desc(30, 20, 5, 4, Swizzle::LINEAR),
            desc(35, 19, 6, 1, Swizzle::SW_256B_S),
            Desc {
                block: 4,
                ..desc(37, 23, 6, 16, Swizzle::SW_256B_D)
            },
            Desc {
                depth: 3,
                ..desc(20, 18, 4, 16, Swizzle::SW_4KB_S)
            },
            Desc {
                dimension: Dimension::Tex3d,
                depth: 10,
                ..desc(20, 20, 5, 4, Swizzle::SW_4KB_S)
            },
            desc(132, 130, 8, 4, Swizzle::SW_64KB_R_X),
            desc(9, 260, 9, 1, Swizzle::SW_64KB_R_X),
            desc(66, 66, 7, 16, Swizzle::SW_64KB_S_X),
            desc(10, 68, 7, 8, Swizzle::SW_64KB_D_X),
            desc(258, 6, 9, 2, Swizzle::SW_64KB_Z_X),
            desc(65, 33, 7, 1, Swizzle::SW_64KB_Z_X),
            desc(40, 20, 6, 2, Swizzle::SW_64KB_S_T),
            desc(66, 66, 7, 16, Swizzle::SW_64KB_D_T),
            desc(34, 34, 6, 4, Swizzle::SW_4KB_S_X),
            desc(34, 18, 6, 8, Swizzle::SW_4KB_D_X),
            Desc {
                block: 4,
                ..desc(264, 20, 6, 16, Swizzle::SW_64KB_S_X)
            },
            Desc {
                depth: 5,
                ..desc(130, 6, 3, 4, Swizzle::SW_64KB_R_X)
            },
            Desc {
                depth: 3,
                ..desc(40, 24, 4, 2, Swizzle::SW_4KB_D_X)
            },
            Desc {
                dimension: Dimension::Tex3d,
                depth: 18,
                ..desc(18, 18, 5, 16, Swizzle::SW_64KB_S_X)
            },
            Desc {
                dimension: Dimension::Tex3d,
                depth: 9,
                ..desc(34, 20, 5, 8, Swizzle::SW_64KB_D_X)
            },
            Desc {
                dimension: Dimension::Tex3d,
                depth: 18,
                ..desc(18, 18, 5, 1, Swizzle::SW_4KB_S_X)
            },
            Desc {
                dimension: Dimension::Tex3d,
                depth: 6,
                ..desc(18, 18, 5, 16, Swizzle::SW_64KB_S_T)
            },
            Desc {
                dimension: Dimension::Tex3d,
                depth: 6,
                ..desc(70, 12, 4, 4, Swizzle::SW_64KB_Z_X)
            },
        ];
        let gpus = [
            (Pipes::SERIES_X, 0),
            (Pipes::SERIES_S, 0x2d),
            (Pipes::SERIES_X, 0x1f3),
        ];
        let layouts = cases.iter().flat_map(|d| {
            let gpus = if d.swizzle.xor() {
                &gpus[..]
            } else {
                &gpus[..1]
            };
            gpus.iter()
                .map(|&(pipes, xor)| (*d, Layout::for_gpu(d, pipes, xor).unwrap()))
        });
        for (d, l) in layouts {
            assert!(l.addressable(), "{d:?}");
            let mut seen = vec![false; l.size as usize];
            let mut tiled = vec![0u8; l.size as usize];
            let n = d.element_bytes as usize;
            let slices = if d.dimension == Dimension::Tex3d {
                1
            } else {
                d.depth
            };
            for slice in 0..slices {
                for mip in 0..d.mips {
                    let m = l.mips[mip as usize];
                    let active = m.width as usize * n;
                    let row = active + 13;
                    let plane = row * m.height as usize + 11;
                    let linear: Vec<u8> = (0..plane * m.depth as usize)
                        .map(|i| (i * 7 + mip as usize * 13 + slice as usize) as u8)
                        .collect();
                    l.tile(&mut tiled, mip, slice, &linear, row, plane).unwrap();
                    let mut back = vec![0xcc; linear.len()];
                    l.detile(&tiled, mip, slice, &mut back, row, plane).unwrap();
                    for z in 0..m.depth {
                        let base = z as usize * plane;
                        for y in 0..m.height {
                            let start = base + y as usize * row;
                            assert_eq!(back[start..start + active], linear[start..start + active]);
                            assert!(back[start + active..start + row].iter().all(|&b| b == 0xcc));
                            for x in 0..m.width {
                                let at = l.offset(mip, x, y, slice + z).unwrap() as usize;
                                let source = start + x as usize * n;
                                assert_eq!(tiled[at..at + n], linear[source..source + n]);
                                assert!(at + n <= seen.len(), "{d:?} mip {mip} outside");
                                assert!(at.is_multiple_of(n));
                                assert!(!seen[at], "{d:?} mip {mip} ({x},{y},{z}) twice");
                                seen[at] = true;
                            }
                        }
                        assert!(
                            back[base + plane - 11..base + plane]
                                .iter()
                                .all(|&b| b == 0xcc)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn tiled_chunks_match_element_offsets_with_odd_row_pitches() {
        for swizzle in [
            Swizzle::SW_256B_S,
            Swizzle::SW_256B_D,
            Swizzle::SW_4KB_S,
            Swizzle::SW_4KB_D,
            Swizzle::SW_64KB_S,
            Swizzle::SW_64KB_D,
            Swizzle::SW_4KB_S_X,
            Swizzle::SW_4KB_D_X,
            Swizzle::SW_64KB_Z_X,
            Swizzle::SW_64KB_S_X,
            Swizzle::SW_64KB_D_X,
            Swizzle::SW_64KB_R_X,
        ] {
            for (n, pipes, pipe_bank_xor) in [1, 2, 4, 8, 16].into_iter().flat_map(|n| {
                let gpus = [
                    (n, Pipes::SERIES_X, 0),
                    (n, Pipes::SERIES_S, 0),
                    (n, Pipes::SERIES_S, 5),
                ];
                gpus.into_iter().take(if swizzle.xor() { 3 } else { 1 })
            }) {
                if swizzle == Swizzle::SW_64KB_Z_X && n == 16 {
                    continue;
                }
                let l = Layout::for_gpu(
                    &Desc {
                        depth: 2,
                        ..desc(37, 21, 6, n, swizzle)
                    },
                    pipes,
                    pipe_bank_xor,
                )
                .unwrap();
                let n = n as usize;
                let tiled: Vec<_> = (0..l.size)
                    .map(|i| (i.wrapping_mul(0x9e37_79b9) >> 24) as u8)
                    .collect();
                let mut retiled = vec![0xbb; tiled.len()];
                let mut expected_tiled = retiled.clone();
                for slice in 0..l.slices {
                    for (mip, m) in l.mips.iter().enumerate() {
                        let mip = mip as u32;
                        let bytes = m.width as usize * n;
                        let pitch = bytes + 3;
                        let len = (m.height as usize - 1) * pitch + bytes;
                        let mut linear = vec![0xcc; len];
                        let mut expected = linear.clone();
                        for y in 0..m.height {
                            for x in 0..m.width {
                                let src = l.offset(mip, x, y, slice).unwrap() as usize;
                                let dst = y as usize * pitch + x as usize * n;
                                expected[dst..][..n].copy_from_slice(&tiled[src..][..n]);
                                expected_tiled[src..][..n].copy_from_slice(&tiled[src..][..n]);
                            }
                        }
                        l.detile(&tiled, mip, slice, &mut linear, pitch, len)
                            .unwrap();
                        assert_eq!(
                            linear, expected,
                            "{swizzle:?} {n} {pipes:?} mip {mip} slice {slice}"
                        );
                        l.tile(&mut retiled, mip, slice, &expected, pitch, len)
                            .unwrap();
                    }
                }
                assert_eq!(retiled, expected_tiled, "{swizzle:?} {n} {pipes:?}");
            }
        }
    }

    /// Hand-checked: in a 64 KiB `D` block of 4-byte elements, x bits go to
    /// address bits 2, 3, 6, 9, 11, 13, 15 and y bits to 4, 5, 7, 8, 10, 12,
    /// 14; a 4 KiB `S` block of 16-byte elements is 16x16 with y first.
    #[test]
    fn hand_checked_addresses() {
        let l = Layout::new(&desc(128, 128, 1, 4, Swizzle::SW_64KB_D)).unwrap();
        assert_eq!(l.offset(0, 1, 0, 0), Ok(1 << 2));
        assert_eq!(l.offset(0, 4, 0, 0), Ok(1 << 6));
        assert_eq!(l.offset(0, 0, 4, 0), Ok(1 << 7));
        assert_eq!(l.offset(0, 0, 8, 0), Ok(1 << 8));
        assert_eq!(l.offset(0, 64, 64, 0), Ok((1 << 15) | (1 << 14)));
        let l = Layout::new(&desc(32, 32, 1, 16, Swizzle::SW_4KB_S)).unwrap();
        assert_eq!(l.block, [16, 16, 1]);
        assert_eq!(l.offset(0, 0, 1, 0), Ok(1 << 4));
        assert_eq!(l.offset(0, 1, 0, 0), Ok(1 << 6));
        assert_eq!(l.offset(0, 16, 0, 0), Ok(4096));
        assert_eq!(l.offset(0, 0, 16, 0), Ok(8192));
    }

    /// A 256x256 BC7 chain in 64 KiB `D`: one tail block holding mips 1-8,
    /// then mip 0; mip 1 sits at x = 32 elements, 32 KiB into the tail.
    #[test]
    fn mip_tail_comes_first() {
        let l = Layout::new(&desc(64, 64, 9, 16, Swizzle::SW_64KB_D)).unwrap();
        assert_eq!(l.first_tail_mip, 1);
        assert_eq!(l.size, 2 * 65536);
        assert_eq!(l.mips[0].offset, 65536);
        assert_eq!(
            l.mips[1].tail,
            Some(Tail {
                offset: 32768,
                x: 32,
                y: 0
            })
        );
        assert_eq!(l.offset(1, 0, 0, 0), Ok(32768));
        // 4 KiB blocks hold fewer tail mips: 16x16 BC7 mips stay outside.
        let l = Layout::new(&desc(64, 64, 9, 16, Swizzle::SW_4KB_S)).unwrap();
        assert_eq!(l.first_tail_mip, 3);
        assert_eq!(l.mips[2].offset, 4096);
        assert_eq!(l.mips[1].offset, 8192);
        assert_eq!(l.mips[0].offset, 8192 + 16384);
    }

    /// A volume deeper than its block keeps its whole chain in the tail when
    /// every mip's width and height fit it (addrlib's `mipChainInTail`): each
    /// depth slab has its own tail block, holding that slab's slices of
    /// every mip. 16x16x64 in 64 KiB `S` blocks of 32x32x16 is four slabs
    /// of one block; mip 1's 32 slices span the first two. Addresses from
    /// addrlib, as in [`layouts_match_addrlib`].
    #[test]
    fn deep_volumes_keep_their_chain_in_each_slabs_tail() {
        let l = Layout::new(&Desc {
            dimension: Dimension::Tex3d,
            depth: 64,
            ..desc(16, 16, 4, 4, Swizzle::SW_64KB_S)
        })
        .unwrap();
        assert_eq!(l.block, [32, 32, 16]);
        assert_eq!((l.first_tail_mip, l.size), (0, 4 * 65536));
        for (mip, x, y, z, address) in [
            (0, 0, 0, 0, 32768),
            (0, 0, 0, 15, 42128),
            (0, 0, 0, 16, 65536 + 32768),
            (0, 15, 15, 63, 3 * 65536 + 49148),
            (1, 0, 0, 0, 16384),
            (1, 0, 0, 16, 65536 + 16384),
            (1, 0, 0, 31, 65536 + 25744),
            (2, 0, 0, 0, 4096),
            (3, 1, 1, 7, 3740),
        ] {
            let at = l.offset(mip, x, y, z);
            assert_eq!(at, Ok(address), "mip {mip} ({x},{y},{z})");
        }
    }

    /// Layouts as AMD's addrlib computes them (Mesa `src/amd/addrlib` at ed09d38,
    /// `Addr2ComputeSurfaceInfo` and `Addr2ComputeSurfaceAddrFromCoord`,
    /// Navi 21 settings, no pipe-bank XOR): its surface size, its first mip
    /// in the tail (`mipChainInTail` is 0; linear has no tail) and an
    /// FNV-1a hash of the address of every element (mips in order, then
    /// slices, rows and columns; 8 little-endian bytes each). Element sizes
    /// 1-16 bytes, block compression, arrays, mip tails and deep volumes, in
    /// every mode [`Layout::offset`] addresses.
    #[test]
    fn layouts_match_addrlib() {
        use Dimension::{Tex1d, Tex2d, Tex3d};
        #[rustfmt::skip]
        let cases = [
            // mode, dimension, element bytes, texels per element side,
            // [width, height, depth or array], mips,
            //     (size, first tail mip, hash)
            (Swizzle::SW_256B_S, Tex2d, 1, 1, [83, 31, 1], 6,
                (5120, 6, 0x435e_9cad_96ff_dd81)),
            (Swizzle::SW_256B_D, Tex2d, 16, 4, [109, 71, 1], 6,
                (13824, 6, 0xbc2b_b84f_c528_7cb3)),
            (Swizzle::SW_4KB_S, Tex2d, 8, 1, [250, 175, 1], 8,
                (495616, 4, 0x1e87_7240_4dcd_c56e)),
            (Swizzle::SW_4KB_S, Tex2d, 16, 1, [70, 70, 3], 4,
                (479232, 4, 0xf948_6d1d_511c_d75c)),
            (Swizzle::SW_4KB_D, Tex2d, 1, 1, [33, 17, 1], 6,
                (8192, 1, 0xaae1_0e3f_15a1_892e)),
            (Swizzle::SW_64KB_S, Tex2d, 2, 1, [40, 9, 1], 3,
                (65536, 0, 0xf7a3_7fe6_41c2_d565)),
            (Swizzle::SW_64KB_S, Tex2d, 4, 1, [100, 60, 6], 7,
                (786432, 1, 0xe6b7_50a0_b65e_09a3)),
            (Swizzle::SW_64KB_S, Tex2d, 8, 1, [65, 33, 1], 7,
                (131072, 1, 0xdf0a_7ddb_9b93_41ee)),
            (Swizzle::SW_64KB_D, Tex2d, 16, 4, [256, 256, 1], 9,
                (131072, 1, 0xe569_7630_03d8_3e28)),
            (Swizzle::SW_64KB_D, Tex2d, 4, 1, [100, 60, 1], 7,
                (131072, 1, 0xb1db_1641_adaf_77a6)),
            (Swizzle::SW_64KB_D, Tex2d, 1, 1, [255, 129, 2], 8,
                (262144, 1, 0xd706_42f5_9a01_5115)),
            (Swizzle::LINEAR, Tex2d, 4, 1, [30, 20, 1], 5,
                (10240, 5, 0x819a_9c12_81e6_40f2)),
            (Swizzle::LINEAR, Tex2d, 2, 1, [17, 9, 3], 5,
                (15360, 5, 0xbf1a_74f1_7803_df62)),
            (Swizzle::LINEAR, Tex1d, 4, 1, [1000, 1, 1], 10,
                (9216, 10, 0xd37e_f9ac_a5de_cab4)),
            (Swizzle::SW_4KB_S, Tex3d, 4, 1, [64, 32, 16], 7,
                (188416, 3, 0xf06b_d42a_7183_90e6)),
            (Swizzle::SW_4KB_S, Tex3d, 4, 1, [4, 4, 16], 5,
                (8192, 0, 0xbf87_001b_ad72_d375)),
            (Swizzle::SW_4KB_S, Tex3d, 1, 1, [1, 1, 17], 2,
                (8192, 0, 0xcdf4_4ee3_33e5_e03d)),
            (Swizzle::SW_64KB_S, Tex3d, 4, 1, [16, 16, 64], 4,
                (262144, 0, 0x5d1a_a7af_c371_e8e5)),
            (Swizzle::SW_64KB_S, Tex3d, 1, 1, [8, 8, 128], 4,
                (262144, 0, 0x8fec_f010_6542_6225)),
            (Swizzle::SW_64KB_S, Tex3d, 16, 1, [33, 17, 40], 6,
                (1966080, 3, 0xec9c_fd44_b89c_2fd5)),
            (Swizzle::LINEAR, Tex3d, 4, 1, [9, 7, 5], 3,
                (16640, 3, 0x6d5b_351d_4a3d_7b5a)),
        ];
        for (swizzle, dimension, element_bytes, block, extent, mips, expected) in cases {
            let [width, height, depth] = extent;
            let d = Desc {
                dimension,
                width,
                height,
                depth,
                mips,
                element_bytes,
                block,
                samples: 1,
                swizzle,
            };
            let l = Layout::new(&d).unwrap();
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            for (mip, m) in (0..).zip(&l.mips) {
                let slices = if dimension == Tex3d { m.depth } else { depth };
                for z in 0..slices {
                    for y in 0..m.height {
                        for x in 0..m.width {
                            for byte in l.offset(mip, x, y, z).unwrap().to_le_bytes() {
                                h = (h ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
                            }
                        }
                    }
                }
            }
            assert_eq!((l.size, l.first_tail_mip, h), expected, "{d:?}");
        }
    }

    #[test]
    fn depth_stencil_is_two_planes() {
        let t = Texture::new(&TextureDesc {
            dimension: Dimension::Tex2d,
            width: 1920,
            height: 1080,
            depth_or_array: 1,
            mips: 1,
            format: 20,
            samples: 1,
            swizzle: Swizzle::SW_64KB_Z_X,
        })
        .unwrap();
        assert_eq!(t.planes.len(), 2);
        // 4-byte depth in 128x128 blocks, 1-byte stencil in 256x256 blocks.
        assert_eq!(t.planes[0].layout.size, 1920 * 1152 * 4);
        assert_eq!(t.planes[1].offset, t.planes[0].layout.size);
        assert_eq!(t.planes[1].layout.size, 2048 * 1280);
        assert!(t.planes.iter().all(|p| p.layout.addressable()));
    }

    fn pattern_offset(bits: &[u64], x: u32, y: u32, z: u32) -> u64 {
        let coords = u64::from(x) | (u64::from(y) << 16) | (u64::from(z) << 32);
        bits.iter()
            .enumerate()
            .map(|(i, &b)| u64::from((b & coords).count_ones() & 1) << i)
            .sum()
    }

    fn generated(l: &Layout) -> &'static Pattern {
        let e = l.desc.element_bytes.trailing_zeros();
        patterns::PATTERNS
            .iter()
            .find(|p| {
                p.swizzle == l.desc.swizzle
                    && p.thick == l.thick
                    && p.element_log2 == e
                    && p.pipes.is_none_or(|q| q == l.pipes)
            })
            .unwrap()
    }

    #[test]
    fn every_pattern_is_a_permutation_of_its_block() {
        for p in patterns::PATTERNS {
            let d = Desc {
                dimension: if p.thick {
                    Dimension::Tex3d
                } else {
                    Dimension::Tex2d
                },
                ..desc(1, 1, 1, 1 << p.element_log2, p.swizzle)
            };
            let made = Layout::for_gpu(&d, p.pipes.unwrap_or(Pipes::SERIES_X), 0);
            // Z order is for depth, which has no 16-byte elements.
            if p.swizzle == Swizzle::SW_64KB_Z_X && p.element_log2 == 4 {
                assert_eq!(made.err(), Some(Error::Invalid), "{d:?} {:?}", p.pipes);
                continue;
            }
            let l = made.unwrap_or_else(|e| panic!("{d:?} {:?}: {e:?}", p.pipes));
            let [bw, bh, bd] = l.block;
            let elements = 1usize << (p.bits.len() as u32 - p.element_log2);
            assert_eq!((bw * bh * bd) as usize, elements);
            let inside_element = &p.bits[..p.element_log2 as usize];
            assert!(
                inside_element.iter().all(|&b| b == 0),
                "{d:?} {:?}",
                p.pipes
            );
            // XOR-linear, so it permutes the block exactly when the coordinate bits' images are independent.
            let mut basis = Vec::new();
            for (axis, size) in l.block.into_iter().enumerate() {
                for bit in 0..size.trailing_zeros() {
                    let mut at = [0; 3];
                    at[axis] = 1 << bit;
                    let image = pattern_offset(p.bits, at[0], at[1], at[2]);
                    let reduced = basis.iter().fold(image, |v: u64, &b| v.min(v ^ b));
                    assert_ne!(reduced, 0, "{d:?} {:?} axis {axis} bit {bit}", p.pipes);
                    basis.push(reduced);
                }
            }
        }
    }

    #[test]
    fn xor_addresses_follow_addrlib() {
        let cases = [
            desc(132, 130, 8, 4, Swizzle::SW_64KB_R_X),
            desc(514, 6, 10, 1, Swizzle::SW_64KB_R_X),
            desc(66, 68, 7, 16, Swizzle::SW_64KB_R_X),
            desc(258, 6, 9, 2, Swizzle::SW_64KB_Z_X),
            desc(130, 66, 8, 8, Swizzle::SW_64KB_S_X),
            desc(258, 6, 8, 2, Swizzle::SW_64KB_D_X),
            desc(40, 20, 6, 1, Swizzle::SW_64KB_S_T),
            desc(66, 66, 7, 16, Swizzle::SW_64KB_D_T),
            desc(34, 34, 6, 4, Swizzle::SW_4KB_S_X),
            desc(34, 18, 6, 8, Swizzle::SW_4KB_D_X),
            Desc {
                depth: 9,
                ..desc(8, 70, 2, 4, Swizzle::SW_64KB_D_X)
            },
            Desc {
                dimension: Dimension::Tex3d,
                depth: 18,
                ..desc(18, 18, 5, 16, Swizzle::SW_64KB_S_X)
            },
            Desc {
                dimension: Dimension::Tex3d,
                depth: 9,
                ..desc(18, 18, 5, 16, Swizzle::SW_64KB_D_X)
            },
            Desc {
                dimension: Dimension::Tex3d,
                depth: 10,
                ..desc(18, 18, 5, 4, Swizzle::SW_4KB_S_X)
            },
            Desc {
                dimension: Dimension::Tex3d,
                depth: 6,
                ..desc(34, 10, 4, 1, Swizzle::SW_64KB_R_X)
            },
        ];
        for d in cases {
            for (pipes, base) in [(Pipes::SERIES_X, 0x5a5), (Pipes::SERIES_S, 0x0d3)] {
                let l = Layout::for_gpu(&d, pipes, base).unwrap();
                let bits = generated(&l).bits;
                let log2 = l.alignment.trailing_zeros();
                let [bw, bh, bd] = l.block;
                let p = pipes.pipes_log2;
                let banks = if log2 > 10 + p {
                    (log2 - 10 - p).min(4)
                } else {
                    0
                };
                let mask = ((1 << p) - 1) | (((1 << banks) - 1) << (p + 2));
                let xor = (u64::from(base & mask) << 8) & ((1 << log2) - 1);
                for (mip, m) in l.mips.iter().enumerate() {
                    let depth = if d.dimension == Dimension::Tex3d {
                        m.depth
                    } else {
                        d.depth
                    };
                    let (tx, ty) = m.tail.map_or((0, 0), |t| (t.x, t.y));
                    for z in 0..depth {
                        let slice = if l.thick { z / bd } else { z };
                        for y in 0..m.height {
                            for x in 0..m.width {
                                let block = u64::from(y / bh * (m.pitch / bw) + x / bw);
                                let want = u64::from(slice) * l.slice_size
                                    + m.offset
                                    + (block << log2)
                                    + (pattern_offset(bits, x + tx, y + ty, z) ^ xor);
                                let got = l.offset(mip as u32, x, y, z);
                                assert_eq!(
                                    got,
                                    Ok(want),
                                    "{d:?} {pipes:?} mip {mip} ({x},{y},{z})"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// Hand-checked from addrlib's `GFX10_SW_64K_R_X_1xaa_RBPLUS_PATINFO`
    /// row for 32 pipes, 8 packers, 4-byte elements (nibbles 39, 307, 674):
    /// address bits 8-15 are y4^x7^y7, z2^x4^y4, z1^y5^x6, z0^x5^y6,
    /// x6^x8^y8, x3, y3, y6^x7. Blocks are 128 x 128.
    #[test]
    fn hand_checked_xor_addresses() {
        let l = Layout::new(&Desc {
            depth: 2,
            ..desc(512, 256, 1, 4, Swizzle::SW_64KB_R_X)
        })
        .unwrap();
        assert_eq!(l.block, [128, 128, 1]);
        assert_eq!(l.offset(0, 1, 0, 0), Ok(1 << 2));
        assert_eq!(l.offset(0, 0, 16, 0), Ok((1 << 8) | (1 << 9)));
        // x7 is the next block, and flips bits 8 and 15 inside it.
        assert_eq!(l.offset(0, 128, 0, 0), Ok(65536 | (1 << 8) | (1 << 15)));
        // y = 128: the row of blocks below (4 blocks a row); y7 flips bit 8.
        assert_eq!(l.offset(0, 0, 128, 0), Ok((4 * 65536) | (1 << 8)));
        // The array slice flips bit 11 (z0).
        assert_eq!(l.offset(0, 0, 0, 1), Ok(l.slice_size | (1 << 11)));
        // A base swizzle of pipe 1 flips bit 8 of every element.
        let l2 = Layout::for_gpu(&l.desc, Pipes::SERIES_X, 1).unwrap();
        assert_eq!(l2.offset(0, 0, 16, 0), Ok(1 << 9));
        // 64 KiB blocks of 32 pipes have one bank bit: base swizzle bit 7
        // lands on address bit 15; bits above it are ignored.
        let l3 = Layout::for_gpu(&l.desc, Pipes::SERIES_X, 0x180).unwrap();
        assert_eq!(l3.offset(0, 0, 0, 0), Ok(1 << 15));
    }

    /// A mip large enough to band (>= 16 MiB) detiles identically to the
    /// offset-by-offset expectation, whatever the helper budget allows.
    #[test]
    fn detile_of_a_large_mip_bands_its_rows() {
        let d = desc(2048, 2048, 1, 4, Swizzle::SW_64KB_S);
        assert!(d.width as usize * d.height as usize * d.element_bytes as usize >= 16 << 20);
        let l = Layout::new(&d).unwrap();
        let m = l.mips[0];
        let n = d.element_bytes as usize;
        let bytes = m.width as usize * n;
        let pitch = bytes + 3;
        let len = (m.height as usize - 1) * pitch + bytes;
        let tiled: Vec<_> = (0..l.size as usize)
            .map(|i| (i.wrapping_mul(0x9e37_79b9) >> 24) as u8)
            .collect();
        let mut linear = vec![0xcc; len];
        let mut expected = linear.clone();
        for y in 0..m.height {
            for x in 0..m.width {
                let s = l.offset(0, x, y, 0).unwrap() as usize;
                let dst = y as usize * pitch + x as usize * n;
                expected[dst..][..n].copy_from_slice(&tiled[s..][..n]);
            }
        }
        l.detile(&tiled, 0, 0, &mut linear, pitch, len).unwrap();
        assert_eq!(linear, expected);
    }

    /// A large 3D mip bands rows across its slices without overlap.
    #[test]
    fn detile_of_a_large_3d_mip_bands_rows_across_slices() {
        let d = Desc {
            dimension: Dimension::Tex3d,
            depth: 4,
            ..desc(1024, 1024, 1, 4, Swizzle::SW_64KB_S)
        };
        let l = Layout::new(&d).unwrap();
        let m = l.mips[0];
        assert_eq!(m.depth, 4);
        let n = d.element_bytes as usize;
        let bytes = m.width as usize * n;
        let pitch = bytes + 5;
        let plane = (m.height as usize - 1) * pitch + bytes;
        let depth_pitch = plane + 7;
        let len = (m.depth as usize - 1) * depth_pitch + plane;
        let tiled: Vec<_> = (0..l.size as usize)
            .map(|i| (i.wrapping_mul(0x85eb_ca6b) >> 24) as u8)
            .collect();
        let mut linear = vec![0xcc; len];
        let mut expected = linear.clone();
        for z in 0..m.depth {
            for y in 0..m.height {
                for x in 0..m.width {
                    let s = l.offset(0, x, y, z).unwrap() as usize;
                    let dst = z as usize * depth_pitch + y as usize * pitch + x as usize * n;
                    expected[dst..][..n].copy_from_slice(&tiled[s..][..n]);
                }
            }
        }
        l.detile(&tiled, 0, 0, &mut linear, pitch, depth_pitch)
            .unwrap();
        assert_eq!(linear, expected);
    }

    #[test]
    fn detile_helpers_are_bounded_and_returned_on_drop() {
        let busy = AtomicUsize::new(0);
        let all = Helpers::take(&busy, usize::MAX);
        assert_eq!(busy.load(Ordering::Relaxed), all.0);
        let none = Helpers::take(&busy, 1);
        assert_eq!(none.0, 0, "budget exhausted while held");
        drop(none);
        drop(all);
        assert_eq!(busy.load(Ordering::Relaxed), 0);
        let again = Helpers::take(&busy, 1);
        assert!(again.0 <= detile_helpers_cap());
        drop(again);
        assert_eq!(busy.load(Ordering::Relaxed), 0);
    }

}
