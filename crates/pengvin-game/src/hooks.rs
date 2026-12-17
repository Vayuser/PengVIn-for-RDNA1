mod bvh;
mod effects;
mod frame_trace;
mod gates;
mod mips;
mod pager;
mod pieces;
mod place_count;
mod render_phases;
mod slot2;
mod table;
#[cfg(test)]
mod tests;
mod title_writes;

use std::fmt;

pub use bvh::*;
pub use effects::*;
pub use frame_trace::*;
pub use gates::*;
pub use mips::*;
pub use pager::*;
pub use pieces::*;
pub use place_count::*;
pub use render_phases::*;
pub use slot2::*;
pub use title_writes::*;

use table::HOOKS;

#[derive(Debug, Clone, Copy)]
pub struct Function {
    pub rva: usize,
    /// Its first whole instructions, five bytes or more: what a detour's jump
    /// displaces. None is a relative branch or a branch's target.
    pub entry: &'static [u8],
    /// Offsets in `entry` of the 32-bit displacements of RIP-relative operands.
    pub rip_relative: &'static [usize],
}

#[derive(Debug, Clone, Copy)]
pub struct Hooks {
    pub blake3: &'static str,
    pub pieces: Option<Pieces>,
    pub streamed: Option<StreamedChunks>,
    pub stream_pager: Option<StreamPager>,
    pub mips: Option<Mips>,
    pub gate_store: Option<GateStore>,
    pub bvh: Option<Bvh>,
    pub vignette: Option<Vignette>,
    pub heat_haze: Option<Function>,
    pub depth_of_field: Option<DepthOfField>,
    pub slot2: Option<Slot2>,
    pub place_count: Option<PlaceCount>,
    pub title_writes: Option<TitleWrites>,
    pub frame_trace: Option<FrameTrace>,
    pub render_phases: Option<RenderPhases>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub group: &'static str,
    pub entry: String,
    pub rva: usize,
    pub expect: &'static [u8],
}

pub trait Checks {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>);
}

impl Function {
    pub(crate) fn push(&self, group: &'static str, entry: &str, out: &mut Vec<Check>) {
        out.push(Check {
            group,
            entry: entry.to_owned(),
            rva: self.rva,
            expect: self.entry,
        });
    }
}

pub trait Image {
    fn bytes_at(&self, rva: usize, len: usize) -> Option<&[u8]>;
}

pub struct FileImage<'a> {
    info: pengvin_pe::ImageInfo,
    data: &'a [u8],
}

impl<'a> FileImage<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self, pengvin_pe::PeError> {
        Ok(Self {
            info: pengvin_pe::ImageInfo::parse(data)?,
            data,
        })
    }
}

impl Image for FileImage<'_> {
    fn bytes_at(&self, rva: usize, len: usize) -> Option<&[u8]> {
        let first = self.info.rva_to_file_offset(u32::try_from(rva).ok()?)? as usize;
        // The whole range must lie in one section's raw data: the last byte maps
        // to the file offset the first one implies.
        let last = self
            .info
            .rva_to_file_offset(u32::try_from(rva.checked_add(len.checked_sub(1)?)?).ok()?)?
            as usize;
        if last.checked_sub(first)? != len - 1 {
            return None;
        }
        self.data.get(first..first + len)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mismatch {
    pub group: &'static str,
    pub entry: String,
    pub rva: usize,
    pub expected: Vec<u8>,
    pub found: Option<Vec<u8>>,
}

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hex = |b: &[u8]| {
            b.iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        write!(
            f,
            "{}.{} at {:#x}: expected {}",
            self.group,
            self.entry,
            self.rva,
            hex(&self.expected)
        )?;
        match &self.found {
            Some(found) => write!(f, ", found {}", hex(found)),
            None => write!(f, ", the image has no bytes there"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookError {
    UnknownBuild { blake3: String },
    Mismatch(Vec<Mismatch>),
}

impl fmt::Display for HookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HookError::UnknownBuild { blake3 } => {
                write!(
                    f,
                    "no hook table for the executable {blake3}; the title runs only as {}",
                    crate::RETAIL_BLAKE3
                )
            }
            HookError::Mismatch(all) => {
                write!(
                    f,
                    "{} hook byte string(s) differ from the executable:",
                    all.len()
                )?;
                for m in all.iter().take(8) {
                    write!(f, "\n  {m}")?;
                }
                if all.len() > 8 {
                    write!(f, "\n  and {} more", all.len() - 8)?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for HookError {}

impl Hooks {
    pub fn checks(&self) -> Vec<Check> {
        let mut out = Vec::new();
        if let Some(g) = &self.pieces {
            g.checks("pieces", &mut out);
        }
        if let Some(g) = &self.streamed {
            g.checks("streamed", &mut out);
        }
        if let Some(g) = &self.stream_pager {
            g.checks("stream_pager", &mut out);
        }
        if let Some(g) = &self.mips {
            g.checks("mips", &mut out);
        }
        if let Some(g) = &self.gate_store {
            g.checks("gate_store", &mut out);
        }
        if let Some(g) = &self.bvh {
            g.checks("bvh", &mut out);
        }
        if let Some(g) = &self.vignette {
            g.checks("vignette", &mut out);
        }
        if let Some(g) = &self.heat_haze {
            g.push("heat_haze", "active", &mut out);
        }
        if let Some(g) = &self.depth_of_field {
            g.checks("depth_of_field", &mut out);
        }
        if let Some(g) = &self.slot2 {
            g.checks("slot2", &mut out);
        }
        if let Some(g) = &self.place_count {
            g.checks("place_count", &mut out);
        }
        if let Some(g) = &self.title_writes {
            g.checks("title_writes", &mut out);
        }
        if let Some(g) = &self.frame_trace {
            g.checks("frame_trace", &mut out);
        }
        out
    }

    pub fn verify(&self, image: &dyn Image) -> Result<(), HookError> {
        verify_checks(self.checks(), image)
    }
}

impl RenderPhases {
    pub fn verify(&self, image: &dyn Image) -> Result<(), HookError> {
        let mut out = Vec::new();
        self.checks("render_phases", &mut out);
        verify_checks(out, image)
    }
}

fn verify_checks(checks: Vec<Check>, image: &dyn Image) -> Result<(), HookError> {
    let bad: Vec<Mismatch> = checks
        .into_iter()
        .filter_map(|c| {
            let found = image.bytes_at(c.rva, c.expect.len());
            (found != Some(c.expect)).then(|| Mismatch {
                group: c.group,
                entry: c.entry,
                rva: c.rva,
                expected: c.expect.to_vec(),
                found: found.map(<[u8]>::to_vec),
            })
        })
        .collect();
    if bad.is_empty() {
        Ok(())
    } else {
        Err(HookError::Mismatch(bad))
    }
}

/// The table of the build with this BLAKE3 hash (hex), unchecked. [`for_build`]
/// is the way to get hooks to place; this is for the tests.
fn hooks(blake3_hex: &str) -> Option<&'static Hooks> {
    HOOKS
        .iter()
        .find(|h| h.blake3.eq_ignore_ascii_case(blake3_hex))
}

pub fn names(blake3_hex: &str) -> Vec<(u32, String)> {
    hooks(blake3_hex)
        .map(Hooks::checks)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|check| Some((u32::try_from(check.rva).ok()?, format!("{}.{}", check.group, check.entry))))
        .collect()
}

pub fn for_build(blake3_hex: &str, image: &dyn Image) -> Result<&'static Hooks, HookError> {
    let hooks = hooks(blake3_hex).ok_or_else(|| HookError::UnknownBuild {
        blake3: blake3_hex.to_owned(),
    })?;
    hooks.verify(image)?;
    Ok(hooks)
}
