//! The title's own CPU writes into memory a card copy may hold, at the sites that make them final
//! (`dev.pager_vram`). The sites are the other developer's writer hooks
//! (`graphics.explicit_writeback`, `memory.entity_batch_*_commit`) and Hufflez's native host's
//! cracked-glass vertex buffer hooks (`graphics.vehicle_glass_vb_{initial,rebuild,tracked}`), CPU
//! map unmap (`stream.cpu_map_unmap`) and software stream decode
//! (`stream.sw_decode_{multi,single}`), each read again in the retail image here.
//!
//! Each site is a run of whole instructions, five bytes or more, that a `call` (or, for a
//! function's epilogue or tail call, a `jmp`: [`Resume`]) to a stub of ours replaces. The stub
//! runs the first `before` of those bytes (the write itself, when the site is the write), tells the
//! written range, then runs the rest and returns behind the site (or to the function's caller).
//! No site's bytes hold a RIP-relative operand, nor a relative branch but a tail call's last `jmp`
//! (which its stub makes an absolute call: [`Resume::TailCall`]), and no relative branch of the
//! image lands inside them past their first byte
//! (`the_title_write_sites_are_no_branch_target_in_the_retail_executable` decodes every
//! `E8`/`E9`/`0F 8x`/`EB`/`7x`/`E0-E3` of the executable sections at every byte offset).

use super::{CallSite, Check, Checks};

/// `CVehicleGlassComponent`'s vertex buffer wrapper (`CVehicleGlassVertexBuffer*`), read by
/// `CVehicleGlassComponent_Draw` at 0x140ef5f67.
pub const COMPONENT_VERTICES: usize = 0x20;
/// The wrapper's `grcBuffer*` (0x140ef5f6b; stored by 0x140f83bd0 at 0x140f83c15).
pub const WRAPPER_BUFFER: usize = 0x20;
/// The `grcBuffer`'s element count (u32), with its packed element stride (u16, low 12 bits) at
/// +0xc: the draw binds `count * (stride & 0xfff)` bytes (0x140ef5f7c..0x140ef5f88, a 32-bit
/// `imul`).
pub const BUFFER_COUNT: usize = 0x08;
/// The `grcBuffer`'s memory: the vertices' first byte (0x140ef5f6f).
pub const BUFFER_MEMORY: usize = 0x18;
pub const STRIDE_MASK: u32 = 0xFFF;

/// A CPU mapping's record (`GfxCpuMapRecord`), as `grcTexture_MapCpu` (0x145121690) fills it and
/// `grcResource_UnmapCpu` (0x144e8abe0) reads it: the mapping's CPU address.
pub const MAP_BASE: usize = 0x00;
/// The bytes mapped (u32).
pub const MAP_SIZE: usize = 0x18;
/// The range the title wrote, from the mapping's first byte: `D3D12_RANGE { begin, end }` (two
/// u64). The unmap hands the device its address, or null where `end` is 0 (0x144e8ac24..0x144e8ac32:
/// `add r8, 0x20; test rax, rax; cmove r8, rax`): the whole mapping written.
pub const MAP_WRITTEN_BEGIN: usize = 0x20;
pub const MAP_WRITTEN_END: usize = 0x28;
/// How the mapping was made (u8), [`MODE_READ_ONLY`] for a read.
pub const MAP_MODE: usize = 0x3C;
pub const MODE_READ_ONLY: u8 = 1;

/// The software stream decoders' destination cursor in their stream context (`[rsi+0x18]` across
/// sub_141330a50's tail calls): the decoders (0x141330cd0, 0x141331380) write the decoded bytes
/// from it and advance it past them when they succeed (al non-zero).
pub const DECODE_CURSOR: usize = 0x18;

/// A CPU mapping's record at its unmap.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CpuMap {
    pub base: usize,
    pub size: u32,
    pub begin: u64,
    pub end: u64,
    pub mode: u8,
}

impl CpuMap {
    /// The record at `at`, none where any of it cannot be read.
    pub fn read(at: usize, read: &dyn Fn(usize) -> Option<u64>) -> Option<CpuMap> {
        let field = |offset: usize| read(at.wrapping_add(offset));
        Some(CpuMap {
            base: field(MAP_BASE)? as usize,
            size: field(MAP_SIZE)? as u32,
            begin: field(MAP_WRITTEN_BEGIN)?,
            end: field(MAP_WRITTEN_END)?,
            mode: (field(MAP_MODE & !7)? >> ((MAP_MODE & 7) * 8)) as u8,
        })
    }

    /// The bytes the unmap tells the device were written, `(address, bytes)`, as the device reads
    /// the range: `end` past `begin`, those bytes (the whole mapping where `end` runs past it); `end`
    /// 0 (no range), the whole mapping; any other range, nothing. None for no bytes or an address
    /// that would wrap.
    pub fn written(&self) -> Option<(usize, usize)> {
        let size = u64::from(self.size);
        let (from, len) = if self.end > self.begin {
            if size > 0 && self.end > size { (0, size) } else { (self.begin, self.end - self.begin) }
        } else if self.end == 0 {
            (0, size)
        } else {
            return None;
        };
        let at = (self.base as u64).checked_add(from)?;
        at.checked_add(len)?;
        (len != 0).then_some((at as usize, len as usize))
    }
}

/// Where a glass vertex buffer's wrapper is at a site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrapper {
    /// `rax` holds it.
    Rax,
    /// The component `rsi` holds it at [`COMPONENT_VERTICES`].
    ComponentInRsi,
    /// The component is the qword at the site's `rsp + slot` and holds it at
    /// [`COMPONENT_VERTICES`].
    ComponentOnStack(usize),
}

/// How a site's stub is entered and left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resume {
    /// A `call` over the site; the stub returns behind it, and its moved instructions run eight
    /// bytes lower on the stack (none names rsp).
    Behind,
    /// A `jmp` over the site, which is the function's epilogue up to and with its `ret`: the stub
    /// runs it at the site's own stack and returns to the function's caller.
    Returns,
    /// A `jmp` over the site, which is a tail call: the callee's argument moves (`before` bytes),
    /// the frame's release, then a `jmp rel32` to the callee, last. The stub keeps what the span
    /// compares (the decoder's cursor, in r10), runs the moves and calls the callee in a frame of
    /// its own below the site's, tells, then runs the release and returns to the function's
    /// caller with the callee's rax.
    TailCall,
}

/// Where a site's written range is, in the registers the stub saved at its point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Span {
    /// `rcx` the first byte and `rdx` the count, none for a count of zero (the explicit
    /// writeback's arguments).
    RcxCount,
    /// `len` bytes from `rcx + offset`.
    Rcx { offset: usize, len: usize },
    /// `len` bytes from `rcx + offset`, when the `lock cmpxchg` the stub has just run stored
    /// (ZF set); none when it found another value (the title's loop tries again).
    RcxIfStored { offset: usize, len: usize },
    /// `len` bytes from `rdx + rax + offset`.
    RdxRax { offset: usize, len: usize },
    /// A cracked-glass vertex buffer, whole: from its `grcBuffer`'s memory, as many bytes as the
    /// draw binds (see [`BUFFER_COUNT`]). None where a pointer on the way is null or unreadable,
    /// or the buffer is empty.
    GlassVertices(Wrapper),
    /// A CPU mapping's written bytes at its unmap's entry ([`CpuMap::written`]): the record in rcx,
    /// the unmap's return address at the site's rsp. Not for a read-only mapping, nor one Bink's
    /// plane setup unmaps (a return address of `bink_returns`, RVAs).
    CpuUnmap { bink_returns: [usize; 5] },
    /// What a software stream decoder wrote: from its destination cursor before the call (r10,
    /// kept by the [`Resume::TailCall`] stub) to the cursor at `rsi + cursor` after it, when it
    /// succeeded (al non-zero) and the cursor moved on.
    DecodeAdvance { cursor: usize },
}

/// The registers a [`Span`] reads, as the stub saved them at the site; `rsp` is the site's own
/// (at its first byte), `image` the title image's base.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SiteRegs {
    pub rax: usize,
    pub rcx: usize,
    pub rdx: usize,
    pub rsi: usize,
    pub r10: usize,
    pub rsp: usize,
    pub rflags: usize,
    pub image: usize,
}

/// The zero flag in `rflags`.
pub const ZF: usize = 1 << 6;

/// What a site tells, or why it tells nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// `(address, bytes)` written.
    Told(usize, usize),
    /// No bytes (a count or a range of zero, a null or unreadable pointer, a lost compare-exchange).
    Nothing,
    /// A read-only CPU mapping's unmap.
    ReadOnly,
    /// An unmap by Bink's plane setup.
    BinkPlanes,
    /// A decoder that failed (al zero).
    Failed,
    /// A decoder that succeeded without moving its cursor on.
    NoAdvance,
}

impl Span {
    /// The written range `(address, bytes)`, as the title's own address arithmetic wraps. `read`
    /// gives the qword at an address of the title's memory, none where it cannot be read.
    pub fn of(self, r: &SiteRegs, read: &dyn Fn(usize) -> Option<u64>) -> Option<(usize, usize)> {
        match self.outcome(r, read) {
            Outcome::Told(at, len) => Some((at, len)),
            _ => None,
        }
    }

    /// What the site tells, or why nothing; as [`Span::of`].
    pub fn outcome(self, r: &SiteRegs, read: &dyn Fn(usize) -> Option<u64>) -> Outcome {
        let told = |range: Option<(usize, usize)>| range.map_or(Outcome::Nothing, |(at, len)| Outcome::Told(at, len));
        match self {
            Span::CpuUnmap { bink_returns } => {
                let Some(map) = (r.rcx != 0).then(|| CpuMap::read(r.rcx, read)).flatten() else {
                    return Outcome::Nothing;
                };
                if map.mode == MODE_READ_ONLY {
                    return Outcome::ReadOnly;
                }
                let returns_to = read(r.rsp).map(|pc| (pc as usize).wrapping_sub(r.image));
                if returns_to.is_some_and(|rva| bink_returns.contains(&rva)) {
                    return Outcome::BinkPlanes;
                }
                told((map.base != 0).then(|| map.written()).flatten())
            }
            Span::DecodeAdvance { cursor } => {
                if r.rax as u8 == 0 {
                    return Outcome::Failed;
                }
                let Some(now) = read(r.rsi.wrapping_add(cursor)).map(|v| v as usize) else {
                    return Outcome::Nothing;
                };
                if now <= r.r10 {
                    return Outcome::NoAdvance;
                }
                Outcome::Told(r.r10, now - r.r10)
            }
            other => told(other.register_range(r, read)),
        }
    }

    /// The ranges of the writer hooks that read registers and pointers only.
    fn register_range(self, r: &SiteRegs, read: &dyn Fn(usize) -> Option<u64>) -> Option<(usize, usize)> {
        match self {
            Span::CpuUnmap { .. } | Span::DecodeAdvance { .. } => None,
            Span::RcxCount => (r.rdx != 0).then_some((r.rcx, r.rdx)),
            Span::Rcx { offset, len } => Some((r.rcx.wrapping_add(offset), len)),
            Span::RcxIfStored { offset, len } => {
                (r.rflags & ZF != 0).then_some((r.rcx.wrapping_add(offset), len))
            }
            Span::RdxRax { offset, len } => {
                Some((r.rdx.wrapping_add(r.rax).wrapping_add(offset), len))
            }
            Span::GlassVertices(w) => {
                // A null pointer is a value the title stores (an empty or failed build), not one
                // to read through.
                let field = |at: usize, offset: usize| {
                    (at != 0).then_some(())?;
                    read(at.wrapping_add(offset)).map(|v| v as usize).filter(|&v| v != 0)
                };
                let wrapper = match w {
                    Wrapper::Rax => Some(r.rax).filter(|&v| v != 0)?,
                    Wrapper::ComponentInRsi => field(r.rsi, COMPONENT_VERTICES)?,
                    Wrapper::ComponentOnStack(slot) => {
                        field(field(r.rsp, slot)?, COMPONENT_VERTICES)?
                    }
                };
                let buffer = field(wrapper, WRAPPER_BUFFER)?;
                let memory = field(buffer, BUFFER_MEMORY)?;
                let shape = read(buffer.wrapping_add(BUFFER_COUNT))?;
                let (count, stride) = (shape as u32, (shape >> 32) as u32 & STRIDE_MASK);
                let len = count.wrapping_mul(stride) as usize;
                (len != 0).then_some((memory, len))
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct WriteSite {
    /// The checked run of whole instructions around the site, from `rva`.
    pub rva: usize,
    pub code: &'static [u8],
    /// The site: `len` bytes from `code[at]`, of which the stub runs `before` ahead of telling the
    /// range and the rest after.
    pub at: usize,
    pub len: usize,
    pub before: usize,
    pub span: Span,
    pub resume: Resume,
}

impl WriteSite {
    /// The site's RVA.
    pub fn site(&self) -> usize {
        self.rva + self.at
    }

    /// The instructions the stub's call displaces.
    pub fn displaced(&self) -> &'static [u8] {
        &self.code[self.at..self.at + self.len]
    }

    /// A [`Resume::TailCall`] site's callee, by its last `jmp rel32` (an RVA when `site_at` is the
    /// site's RVA, an address when it is the site's address).
    pub fn tail_callee(&self, site_at: usize) -> usize {
        let d = self.displaced();
        assert_eq!(d[d.len() - 5], 0xE9, "a tail call's jmp rel32 last");
        let rel = i32::from_le_bytes(d[d.len() - 4..].try_into().unwrap());
        (site_at + self.len).wrapping_add_signed(rel as isize)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TitleWrites {
    /// `fn(address, bytes)` at `0x144e4b670`, the title's explicit cache-line writeback of a range
    /// it has just written (`clwb` per line; 29 direct calls and 4 tail jumps): its entry.
    pub explicit_writeback: WriteSite,
    /// `fwEntityBatch_UpdatePackedInstanceTransform` (`0x144fbbec0`): behind its call of
    /// `Matrix34_PackTranslationInW` (`0x144f14830`), which writes a record's 48-byte packed
    /// transform at rcx (three `vmovaps`, rcx untouched).
    pub entity_transform: WriteSite,
    /// `fwEntityBatch_AdjustParentRecordTranslationZ` (`0x140a124e0`): the `lock cmpxchg` that
    /// stores a record's Z translation (record +0x2c, four bytes).
    pub entity_z: WriteSite,
    /// `fwEntityBatch_CopyChildDistanceToParentRecord` (`0x1455c76f0`): the `vpextrw` that stores
    /// a record's half-float distance (record +0x3c, two bytes).
    pub entity_distance: WriteSite,
    /// `CVehicleGlassComponent_BuildInitialCrackVertexBuffer` (`0x140f833e0`), which writes the
    /// vertices of the buffer it built at component +0x28 and then hands it to the draw at +0x20:
    /// between its load of the wrapper into rax and that store (0x140f838be), so the range is
    /// told before the draw can see the buffer.
    pub glass_initial: WriteSite,
    /// `CVehicleGlassComponent_RebuildCrackVertexBuffer` (`0x1409b1cc0`), which rewrites the
    /// vertices of the buffer at component +0x20 after a new impact: its success epilogue
    /// (0x1409b2385; the failure exit at 0x1409b2399 has its own). The component is the qword
    /// its prologue stores at rsp+0x70 (0x1409b1cd3), which nothing writes again.
    pub glass_rebuild: WriteSite,
    /// `CVehicleGlassComponent_BuildCrackVertexBufferTrackedChunk` (`0x143361680`), the fallback
    /// that builds the buffer in a tracked arena chunk: its epilogue (0x143361d2f), which every
    /// exit shares. The component is rsi from 0x1433616ed on; its +0x20 is null on an empty or
    /// failed build (0x14336170d, 0x143361cc4), and nothing is told then.
    pub glass_tracked: WriteSite,
    /// `grcResource_UnmapCpu` (`0x144e8abe0`; `0x144e8abd0` is a `jmp` to it), every CPU
    /// mapping's unmap, which hands the record's written range to the device's `Unmap`: its entry,
    /// told before its first instruction with the record in rcx and its caller's return address on
    /// the stack.
    pub cpu_unmap: WriteSite,
    /// `sub_141330a50`'s tail call of the multi-chunk software decoder (`0x141330cd0`) at
    /// 0x141330a9c, and of the single-chunk one (`0x141331380`) at 0x141330ab7: each decodes into
    /// the stream's destination cursor ([`DECODE_CURSOR`]) and returns its success in al.
    pub decode_multi: WriteSite,
    pub decode_single: WriteSite,
    /// `Bink_RegisterTexturePlanes` (`0x14442f760`)'s five calls of `grcResource_UnmapCpu`, which
    /// map each plane once at setup, unmap it at once and keep its pointer for the Bink library's
    /// later writes: the unmaps [`Span::CpuUnmap`] leaves out (their return RVAs).
    pub bink_plane_unmaps: [CallSite; 5],
}

impl TitleWrites {
    pub fn sites(&self) -> [(&'static str, WriteSite); 10] {
        [
            ("explicit_writeback", self.explicit_writeback),
            ("entity_transform", self.entity_transform),
            ("entity_z", self.entity_z),
            ("entity_distance", self.entity_distance),
            ("glass_initial", self.glass_initial),
            ("glass_rebuild", self.glass_rebuild),
            ("glass_tracked", self.glass_tracked),
            ("cpu_unmap", self.cpu_unmap),
            ("decode_multi", self.decode_multi),
            ("decode_single", self.decode_single),
        ]
    }
}

impl Checks for TitleWrites {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        for (name, site) in self.sites() {
            out.push(Check {
                group,
                entry: name.into(),
                rva: site.rva,
                expect: site.code,
            });
        }
        for (i, call) in self.bink_plane_unmaps.iter().enumerate() {
            call.push(group, &format!("bink_plane_unmaps[{i}]"), out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No memory: the register-only spans read none.
    fn nothing(_: usize) -> Option<u64> {
        None
    }

    #[test]
    fn a_writeback_tells_its_arguments_and_nothing_for_zero_bytes() {
        let r = SiteRegs { rcx: 0x7000_0010, rdx: 0x90, ..Default::default() };
        assert_eq!(Span::RcxCount.of(&r, &nothing), Some((0x7000_0010, 0x90)));
        assert_eq!(Span::RcxCount.of(&SiteRegs { rdx: 0, ..r }, &nothing), None);
    }

    #[test]
    fn a_record_field_is_at_its_offset_from_the_register_named() {
        let r = SiteRegs { rax: 3 << 6, rcx: 0x5000, rdx: 0x9000, ..Default::default() };
        assert_eq!(Span::Rcx { offset: 0, len: 0x30 }.of(&r, &nothing), Some((0x5000, 0x30)));
        assert_eq!(Span::Rcx { offset: 0xc, len: 4 }.of(&r, &nothing), Some((0x500c, 4)));
        assert_eq!(
            Span::RdxRax { offset: 0x3c, len: 2 }.of(&r, &nothing),
            Some((0x9000 + 0xc0 + 0x3c, 2))
        );
    }

    #[test]
    fn a_compare_exchange_tells_only_a_store() {
        let span = Span::RcxIfStored { offset: 0xc, len: 4 };
        let stored = SiteRegs { rcx: 0x2020, rflags: 0x202 | ZF, ..Default::default() };
        assert_eq!(span.of(&stored, &nothing), Some((0x202c, 4)));
        // Every other flag set, ZF clear: the value changed under it, nothing was written.
        let missed = SiteRegs { rflags: !ZF, ..stored };
        assert_eq!(span.of(&missed, &nothing), None);
    }

    #[test]
    fn addresses_wrap_as_the_titles_arithmetic_does() {
        let r = SiteRegs { rax: 8, rcx: usize::MAX, rdx: usize::MAX - 7, rflags: ZF, ..Default::default() };
        assert_eq!(Span::Rcx { offset: 1, len: 1 }.of(&r, &nothing), Some((0, 1)));
        assert_eq!(Span::RdxRax { offset: 2, len: 2 }.of(&r, &nothing), Some((2, 2)));
    }

    /// A title memory of qwords by address: a component at 0x1000 (stored on the stack at
    /// 0x8070), its wrapper at 0x2000, the wrapper's buffer at 0x3000, vertices at 0x7_0000.
    fn glass(count: u32, stride: u16) -> impl Fn(usize) -> Option<u64> {
        let words = [
            (0x8070, 0x1000),
            (0x1000 + COMPONENT_VERTICES, 0x2000),
            (0x2000 + WRAPPER_BUFFER, 0x3000),
            // The buffer's resource flags, which are not its memory.
            (0x3010, 0xBAD0_0000_0000_0000),
            (0x3000 + BUFFER_COUNT, (stride as u64) << 32 | count as u64),
            (0x3000 + BUFFER_MEMORY, 0x7_0000),
        ];
        move |at| words.iter().find(|w| w.0 == at).map(|w| w.1)
    }

    #[test]
    fn a_glass_buffer_is_its_memory_for_count_times_the_masked_stride() {
        // 0x180 elements of stride 4, the stride's top four bits set (not part of it).
        let mem = glass(0x180, 0x5004);
        let r = SiteRegs { rax: 0x2000, rsi: 0x1000, rsp: 0x8000, ..Default::default() };
        for w in [Wrapper::Rax, Wrapper::ComponentInRsi, Wrapper::ComponentOnStack(0x70)] {
            assert_eq!(Span::GlassVertices(w).of(&r, &mem), Some((0x7_0000, 0x600)), "{w:?}");
        }
        // Another slot, another register: the wrapper is not found.
        assert_eq!(Span::GlassVertices(Wrapper::ComponentOnStack(0x78)).of(&r, &mem), None);
        let elsewhere = SiteRegs { rsi: 0x1008, ..r };
        assert_eq!(Span::GlassVertices(Wrapper::ComponentInRsi).of(&elsewhere, &mem), None);
    }

    #[test]
    fn an_empty_or_unbuilt_glass_buffer_tells_nothing() {
        let r = SiteRegs { rax: 0x2000, rsi: 0x1000, rsp: 0x8000, ..Default::default() };
        let empty = Span::GlassVertices(Wrapper::Rax);
        assert_eq!(empty.of(&r, &glass(0, 4)), None, "no elements");
        assert_eq!(empty.of(&r, &glass(0x100, 0xF000)), None, "a stride of zero once masked");
        assert_eq!(empty.of(&SiteRegs { rax: 0, ..r }, &glass(1, 4)), None, "no wrapper");
        // The tracked build's failure: the component's wrapper cleared.
        let cleared = |at| if at == 0x1000 + COMPONENT_VERTICES { Some(0) } else { glass(1, 4)(at) };
        assert_eq!(Span::GlassVertices(Wrapper::ComponentInRsi).of(&r, &cleared), None);
        assert_eq!(Span::GlassVertices(Wrapper::ComponentInRsi).of(&SiteRegs { rsi: 0, ..r }, &glass(1, 4)), None);
        // Unreadable memory anywhere on the way.
        assert_eq!(Span::GlassVertices(Wrapper::ComponentOnStack(0x70)).of(&r, &nothing), None);
    }

    fn map(begin: u64, end: u64) -> CpuMap {
        CpuMap { base: 0x1_8040_0000, size: 0x1000, begin, end, mode: 2 }
    }

    #[test]
    fn an_unmaps_written_range_is_clipped_to_its_mapping() {
        let whole = Some((0x1_8040_0000, 0x1000));
        let cases = [
            (map(0x100, 0x340), Some((0x1_8040_0100, 0x240)), "from the mapping's first byte"),
            (map(0, 0x1000), whole, "up to the mapping's end"),
            // end 0: the unmap hands the device no range, which writes the whole mapping.
            (map(0, 0), whole, "no range"),
            (map(0x200, 0), whole, "no range, begin ignored"),
            (CpuMap { size: 0, ..map(0, 0) }, None, "an empty mapping"),
            (map(0x800, 0x1001), whole, "past the mapping"),
            (CpuMap { size: 0, ..map(0x10, 0x30) }, Some((0x1_8040_0010, 0x20)), "a size of 0 bounds nothing"),
            (map(0x300, 0x300), None, "empty"),
            (map(0x300, 0x100), None, "reversed"),
            (CpuMap { base: usize::MAX - 0x10, ..map(0x8, 0x20) }, None, "would wrap"),
        ];
        for (m, written, why) in cases {
            assert_eq!(m.written(), written, "{why}");
        }
    }

    /// The qwords of a record at 0x4000 (`map`'s fields, mode `mode`) and a stack at 0x9000 whose
    /// top is `ret`, image at 0x1_4000_0000.
    fn unmap_memory(m: CpuMap, ret: u64) -> impl Fn(usize) -> Option<u64> {
        let words = [
            (0x4000 + MAP_BASE, m.base as u64),
            (0x4010, 0xD3D_0000), // the device resource, not read
            (0x4000 + MAP_SIZE, 0xFFFF_FFFF_0000_0000 | u64::from(m.size)),
            (0x4000 + MAP_WRITTEN_BEGIN, m.begin),
            (0x4000 + MAP_WRITTEN_END, m.end),
            (0x4038, 7 | u64::from(m.mode) << 32 | 0xAB << 40),
            (0x9000, ret),
        ];
        move |at| words.iter().find(|w| w.0 == at).map(|w| w.1)
    }

    const BINK: [usize; 5] = [0x442_F802, 0x442_F869, 0x442_F8D0, 0x442_F937, 0x442_F99E];

    #[test]
    fn an_unmap_reads_its_record_from_rcx_and_leaves_out_reads_and_binks_planes() {
        let span = Span::CpuUnmap { bink_returns: BINK };
        let r = SiteRegs { rcx: 0x4000, rsp: 0x9000, image: 0x1_4000_0000, ..Default::default() };
        let elsewhere = 0x1_4123_4567;
        assert_eq!(span.outcome(&r, &unmap_memory(map(0x100, 0x340), elsewhere)), Outcome::Told(0x1_8040_0100, 0x240));
        assert_eq!(span.outcome(&r, &unmap_memory(map(0, 0), elsewhere)), Outcome::Told(0x1_8040_0000, 0x1000));
        let read_only = CpuMap { mode: MODE_READ_ONLY, ..map(0, 0) };
        assert_eq!(span.outcome(&r, &unmap_memory(read_only, elsewhere)), Outcome::ReadOnly);
        for ret in BINK {
            let mem = unmap_memory(map(0, 0), 0x1_4000_0000 + ret as u64);
            assert_eq!(span.outcome(&r, &mem), Outcome::BinkPlanes, "{ret:#x}");
        }
        // The Bink function's other bytes are no unmap's return: told.
        let mem = unmap_memory(map(0, 0), 0x1_4000_0000 + 0x442_F803);
        assert_eq!(span.outcome(&r, &mem), Outcome::Told(0x1_8040_0000, 0x1000));
        assert_eq!(span.outcome(&r, &unmap_memory(map(0x300, 0x100), elsewhere)), Outcome::Nothing);
        let unmapped = CpuMap { base: 0, ..map(0, 0) };
        assert_eq!(span.outcome(&r, &unmap_memory(unmapped, elsewhere)), Outcome::Nothing);
        assert_eq!(span.outcome(&SiteRegs { rcx: 0, ..r }, &unmap_memory(map(0, 0), elsewhere)), Outcome::Nothing);
        assert_eq!(span.outcome(&r, &nothing), Outcome::Nothing, "an unreadable record");
    }

    #[test]
    fn a_decode_tells_the_bytes_its_cursor_moved_on_when_it_succeeded() {
        let span = Span::DecodeAdvance { cursor: DECODE_CURSOR };
        let cursor_at = |now: u64| move |at| (at == 0x6000 + DECODE_CURSOR).then_some(now);
        // Success in al alone: the bits above it are the decoder's leftovers.
        let r = SiteRegs { rax: 0xFFFF_FF01, rsi: 0x6000, r10: 0x1_9000_0000, ..Default::default() };
        assert_eq!(span.outcome(&r, &cursor_at(0x1_9000_4000)), Outcome::Told(0x1_9000_0000, 0x4000));
        assert_eq!(span.of(&r, &cursor_at(0x1_9000_4000)), Some((0x1_9000_0000, 0x4000)));
        let failed = SiteRegs { rax: 0xFFFF_FF00, ..r };
        assert_eq!(span.outcome(&failed, &cursor_at(0x1_9000_4000)), Outcome::Failed);
        assert_eq!(span.outcome(&r, &cursor_at(0x1_9000_0000)), Outcome::NoAdvance, "no bytes");
        assert_eq!(span.outcome(&r, &cursor_at(0x1_8FFF_0000)), Outcome::NoAdvance, "moved back");
        assert_eq!(span.outcome(&r, &nothing), Outcome::Nothing);
    }

    #[test]
    fn a_glass_size_is_the_draws_32_bit_product() {
        // 0x100_0000 elements of stride 0x100: the draw's `imul r8d` keeps the low 32 bits.
        let r = SiteRegs { rax: 0x2000, ..Default::default() };
        assert_eq!(Span::GlassVertices(Wrapper::Rax).of(&r, &glass(0x100_0000, 0x100)), None);
        assert_eq!(
            Span::GlassVertices(Wrapper::Rax).of(&r, &glass(0x100_0001, 0x100)),
            Some((0x7_0000, 0x100))
        );
    }
}
