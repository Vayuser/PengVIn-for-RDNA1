use std::sync::Arc;
use pengvin_probe::Mutex;

use pengvin_formats::texture::{Desc, Dimension, Layout, Pipes, Swizzle};

use super::pieces::place;
use super::readback::ReadError;
use super::send::{Sent, ShowSeam};
use super::{HostOp, HostTexture, HostTextures, Model, Retiring, Shown};
use crate::d3d12x::streamed_textures::{Destination, Kind, Op, Premise, Range};
use crate::vk::context::VkContext;
use crate::vk::ffi::*;
use crate::vk::image::{NativeImageDesc, dxgi_format_info};
use crate::vk::retile::{GpuRetiler, writes_directly, writes_staged};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, self.below(i as u64 + 1) as usize);
        }
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        for chunk in out.chunks_mut(8) {
            chunk.copy_from_slice(&self.next().to_le_bytes()[..chunk.len()]);
        }
        out
    }
}

#[derive(Clone, Copy, Debug)]
struct Case {
    name: &'static str,
    dxgi: u32,
    element_bytes: u32,
    block: u32,
    side: u32,
    swizzle: Swizzle,
    xor: u32,
    slices: u32,
    cube: bool,
    depth: u32,
}

const FORMATS: [(&str, u32, u32, u32); 4] = [
    ("BC1", 71, 8, 4),
    ("BC3", 77, 16, 4),
    ("BC7", 98, 16, 4),
    ("RGBA8", 28, 4, 1),
];

const BC7: usize = 2;
// BC3 shares BC7's element and block size, so it lays out the same.
const LAYOUTS: [usize; 3] = [0, BC7, 3];

const SIDES: [(u32, Swizzle, u32); 3] = [
    (64, Swizzle::SW_4KB_S, 0),
    (256, Swizzle::SW_64KB_S, 0),
    (2048, Swizzle::SW_64KB_R_X, 0x0B),
];

impl Case {
    fn new(format: usize, side: usize) -> Self {
        let (name, dxgi, element_bytes, block) = FORMATS[format];
        let (side, swizzle, xor) = SIDES[side];
        Self {
            name,
            dxgi,
            element_bytes,
            block,
            side,
            swizzle,
            xor,
            slices: 1,
            cube: false,
            depth: 1,
        }
    }

    fn of(name: &'static str, dxgi: u32, side: usize) -> Self {
        let info = dxgi_format_info(dxgi).expect("a format");
        let (side, swizzle, xor) = SIDES[side];
        Self {
            name,
            dxgi,
            element_bytes: info.element_bytes,
            block: info.block_dim,
            side,
            swizzle,
            xor,
            slices: 1,
            cube: false,
            depth: 1,
        }
    }

    fn volume(self) -> Self {
        Self {
            depth: self.side,
            ..self
        }
    }

    fn array(self, slices: u32) -> Self {
        Self { slices, ..self }
    }

    fn cube(self) -> Self {
        Self {
            slices: 6,
            cube: true,
            ..self
        }
    }

    fn levels(&self) -> u32 {
        32 - self.side.leading_zeros()
    }

    fn full(&self) -> NativeImageDesc {
        if self.depth > 1 {
            return NativeImageDesc::tex3d(
                self.dxgi,
                self.side,
                self.side,
                self.depth,
                self.levels(),
            );
        }
        NativeImageDesc {
            is_cube: self.cube,
            ..NativeImageDesc::tex2d_array(
                self.dxgi,
                self.side,
                self.side,
                self.slices,
                self.levels(),
            )
        }
    }

    fn layout(&self) -> Layout {
        let desc = Desc {
            dimension: if self.depth > 1 {
                Dimension::Tex3d
            } else {
                Dimension::Tex2d
            },
            width: self.side,
            height: self.side,
            depth: self.slices.max(self.depth),
            mips: self.levels(),
            element_bytes: self.element_bytes,
            block: self.block,
            samples: 1,
            swizzle: self.swizzle,
        };
        Layout::for_gpu(&desc, Pipes::SERIES_X, self.xor).expect("a console layout")
    }

    fn range(&self, layout: &Layout, first: u32) -> Range {
        Range {
            kind: Kind::InPlace,
            texinfo: 0x1000,
            class: 0,
            desc: [0; 14],
            first,
            size: layout.size,
            levels: self.levels(),
            slices: self.slices,
            shifted: false,
        }
    }
}

struct Source {
    layout: Arc<Layout>,
    tiled: Vec<u8>,
    plain: Vec<Vec<u8>>,
    slices: u32,
}

impl Source {
    fn plain(&self, level: u32, slice: u32) -> &[u8] {
        &self.plain[(level * self.slices + slice) as usize]
    }
}

fn source(case: &Case, rng: &mut Rng) -> Source {
    let layout = case.layout();
    let mut tiled = vec![0u8; layout.size as usize];
    let mut plain = Vec::new();
    for level in 0..case.levels() {
        for slice in 0..case.slices {
            let m = &layout.mips[level as usize];
            let row = (m.width * case.element_bytes) as usize;
            let depth = if case.depth > 1 { m.depth } else { 1 };
            let image = rng.bytes(row * m.height as usize * depth as usize);
            layout
                .tile(
                    &mut tiled,
                    level,
                    slice,
                    &image,
                    row,
                    row * m.height as usize,
                )
                .expect("tile a level");
            plain.push(image);
        }
    }
    Source {
        layout: Arc::new(layout),
        tiled,
        plain,
        slices: case.slices,
    }
}

fn spans(layout: &Layout, from: u32, to: u32) -> Vec<(u64, u64)> {
    let span = |a: u32, b: u32| {
        (a..b)
            .map(|l| place(layout, l, 0))
            .fold((u64::MAX, 0), |(s, e), (a, b)| (s.min(a), e.max(b)))
    };
    if to - from >= 2 {
        let (big, rest) = (span(from, from + 1), span(from + 1, to));
        if big.0 >= rest.1 || big.1 <= rest.0 {
            return vec![big, rest];
        }
    }
    vec![span(from, to)]
}

#[derive(Clone, Default)]
struct Retired(Arc<Mutex<Vec<Retiring>>>);

impl Retired {
    fn drain(&self) -> Vec<u64> {
        let gone: Vec<Retiring> = std::mem::take(&mut *self.0.lock().unwrap());
        gone.iter().map(Retiring::id).collect()
    }

    fn holds(&self, id: u64) -> bool {
        self.0.lock().unwrap().iter().any(|r| r.id() == id)
    }
}

#[derive(Default)]
struct Shows(Vec<(u64, u32, u64)>, Vec<u64>);

impl ShowSeam for Shows {
    fn shows(&mut self, handle: u64, first: u32, texture: &Arc<HostTexture>, order: u64, _: bool) {
        self.0.push((handle, first, texture.id()));
        self.1.push(order);
    }
}

struct Rig {
    ctx: &'static VkContext,
    retiler: GpuRetiler,
    host: Arc<HostTextures>,
    retired: Retired,
    shows: Shows,
    rng: Rng,
    peak: (u64, u64),
}

fn names(ops: &[HostOp]) -> Vec<String> {
    ops.iter()
        .map(|op| match op {
            Op::Upload { into, .. } => format!("U{}", into.id()),
            Op::Copy { from, into, .. } => format!("C{}>{}", from.id(), into.id()),
            Op::Shows { first, texture, .. } => format!("S{}@{first}", texture.id()),
        })
        .collect()
}

impl Rig {
    fn new(seed: u64) -> Self {
        let ctx = VkContext::global().expect("VkContext::global");
        let retiler = GpuRetiler::new(ctx).expect("GpuRetiler::new");
        let retired = Retired::default();
        let keep = retired.clone();
        let host = HostTextures::new(ctx, move |r| keep.0.lock().unwrap().push(r));
        eprintln!("host textures: adapter {}", ctx.device_name);
        Self {
            ctx,
            retiler,
            host,
            retired,
            shows: Shows::default(),
            rng: Rng(seed),
            peak: (0, 0),
        }
    }

    fn texture(&mut self, case: &Case, first: u32) -> Option<Arc<HostTexture>> {
        let t = self
            .host
            .create(&case.full(), first)
            .expect("a host texture");
        let s = self.host.heap().stats();
        self.peak = (self.peak.0.max(s.blocks), self.peak.1.max(s.used_bytes));
        Some(t)
    }

    fn read(&self, model: &Model, handle: u64, span: (u64, u64)) -> (usize, (u64, u64)) {
        let at = model.read_into(handle, span.0, span.1 - span.0);
        (at as usize, span)
    }

    fn land(
        &mut self,
        model: &Model,
        src: &Source,
        read: (usize, (u64, u64)),
        most: Option<usize>,
    ) -> Vec<(usize, usize)> {
        let (at, (start, end)) = read;
        let len = (end - start) as usize;
        let mut cuts: Vec<usize> = (0..6)
            .map(|_| self.rng.below(len as u64) as usize)
            .collect();
        cuts.extend([0, len]);
        cuts.sort_unstable();
        cuts.dedup();
        let mut pieces: Vec<(usize, usize)> = cuts.windows(2).map(|w| (w[0], w[1])).collect();
        self.rng.shuffle(&mut pieces);
        let rest = pieces.split_off(most.unwrap_or(pieces.len()).min(pieces.len()));
        for (a, b) in pieces {
            self.land_piece(model, src, at, start, (a, b));
        }
        rest
    }

    fn land_piece(
        &mut self,
        model: &Model,
        src: &Source,
        at: usize,
        start: u64,
        piece: (usize, usize),
    ) {
        let (a, b) = piece;
        let into = model.destination(at + a, b - a);
        let Destination::Buffer(hold) = &into else {
            panic!("a read's destination is its buffer");
        };
        let from = &src.tiled[start as usize + a..start as usize + b];
        // SAFETY: the hold's bytes, which this request alone writes.
        unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), hold.at(), from.len()) };
        if let Some(landed) = model.landed(into, true) {
            self.host.stage(model, landed, &src.layout, 0);
        }
    }

    fn send(&mut self, model: &Model) -> (Vec<String>, Sent) {
        let ops = model.take();
        let named = names(&ops);
        let mut recorded = None;
        let (host, retiler) = (&self.host, &self.retiler);
        self.ctx
            .submit_one_shot(self.ctx.graphics_queue(), |cmd| {
                recorded = Some(host.record(model, retiler, cmd, ops));
                Ok(())
            })
            .expect("the ops' submission");
        let (sent, shows) = recorded.expect("recorded").submitted();
        shows.made(&mut self.shows, false);
        (named, sent)
    }

    fn send_seeing_inits(&mut self, model: &Model) -> (Vec<String>, Vec<u64>, Sent) {
        let ops = model.take();
        let named = names(&ops);
        let mut recorded = None;
        let (host, retiler) = (&self.host, &self.retiler);
        self.ctx
            .submit_one_shot(self.ctx.graphics_queue(), |cmd| {
                recorded = Some(host.record(model, retiler, cmd, ops));
                Ok(())
            })
            .expect("the ops' submission");
        let recorded = recorded.expect("recorded");
        let inited = recorded.inited();
        let (sent, shows) = recorded.submitted();
        shows.made(&mut self.shows, false);
        (named, inited, sent)
    }

    fn read_back(&self, texture: &HostTexture) -> Vec<Vec<u8>> {
        self.read_back_slice(texture, 0)
    }

    fn read_back_slice(&self, texture: &HostTexture, slice: u32) -> Vec<Vec<u8>> {
        let ctx = self.ctx;
        let image = texture.image().expect("the card makes the image");
        let levels = image.desc.mip_levels;
        let element = u64::from(image.format_info.element_bytes);
        let mut regions = Vec::new();
        let mut at = 0u64;
        let mut lens = Vec::new();
        for level in 0..levels {
            let (w, h, d) = image.mip_extent(level);
            let (ew, eh, _) = image.mip_element_extent(level);
            let len = u64::from(ew) * u64::from(eh) * element;
            regions.push(VkBufferImageCopy2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                pNext: std::ptr::null(),
                bufferOffset: at,
                bufferRowLength: 0,
                bufferImageHeight: 0,
                imageSubresource: VkImageSubresourceLayers {
                    aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                    mipLevel: level,
                    baseArrayLayer: slice,
                    layerCount: 1,
                },
                imageOffset: VkOffset3D::default(),
                imageExtent: VkExtent3D {
                    width: w,
                    height: h,
                    depth: d,
                },
            });
            lens.push(len);
            at = (at + len).next_multiple_of(16);
        }
        let host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
        let buffer = ctx
            .create_buffer(at.max(16), VK_BUFFER_USAGE_TRANSFER_DST_BIT, host, false)
            .expect("a readback buffer");
        ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
            let copy = VkCopyImageToBufferInfo2 {
                sType: VK_STRUCTURE_TYPE_COPY_IMAGE_TO_BUFFER_INFO_2,
                pNext: std::ptr::null(),
                srcImage: image.image,
                srcImageLayout: VK_IMAGE_LAYOUT_GENERAL,
                dstBuffer: buffer.buffer,
                regionCount: regions.len() as u32,
                pRegions: regions.as_ptr(),
            };
            unsafe { (ctx.dev.cmd_copy_image_to_buffer2)(cmd, &copy) };
            let to_host = VkMemoryBarrier2 {
                sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
                pNext: std::ptr::null(),
                srcStageMask: VK_PIPELINE_STAGE_2_COPY_BIT,
                srcAccessMask: VK_ACCESS_2_TRANSFER_WRITE_BIT,
                dstStageMask: VK_PIPELINE_STAGE_2_HOST_BIT,
                dstAccessMask: VK_ACCESS_2_HOST_READ_BIT,
            };
            let dep = VkDependencyInfo {
                sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                pNext: std::ptr::null(),
                dependencyFlags: 0,
                memoryBarrierCount: 1,
                pMemoryBarriers: &to_host,
                bufferMemoryBarrierCount: 0,
                pBufferMemoryBarriers: std::ptr::null(),
                imageMemoryBarrierCount: 0,
                pImageMemoryBarriers: std::ptr::null(),
            };
            unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep) };
            Ok(())
        })
        .expect("read back");
        let out = regions
            .iter()
            .zip(&lens)
            .map(|(r, &len)| {
                // SAFETY: the mapped readback buffer, written by the copy just finished.
                unsafe {
                    std::slice::from_raw_parts(
                        buffer.mapped.add(r.bufferOffset as usize),
                        len as usize,
                    )
                }
                .to_vec()
            })
            .collect();
        ctx.destroy_buffer_alloc(buffer);
        out
    }

    fn check_shown(&self, model: &Model, handle: u64, src: &Source, case: &Case, first: u32) {
        let (shown_first, texture) = model.shown(handle).expect("a texture shown");
        assert_eq!(shown_first, first, "{case:?}");
        assert_eq!(texture.first(), first);
        let got = self.read_back(&texture);
        assert_eq!(got.len() as u32, case.levels() - first);
        for (i, level) in got.iter().enumerate() {
            let title = first as usize + i;
            assert!(
                level[..] == *src.plain(title as u32, 0),
                "{} {}x{}: title level {title} (the texture's {i}) read back other bytes",
                case.name,
                case.side,
                case.side
            );
        }
    }
}

fn grow_and_drop(rig: &mut Rig, case: &Case) {
    let model = Model::default();
    let src = source(case, &mut rig.rng);
    let n = case.levels();
    let first = 4.min(n - 2);
    let images = rig.host.heap().images();

    let t1 = rig.texture(case, first);
    let id1 = t1.as_ref().unwrap().id();
    let h = model.hand_out(&case.range(&src.layout, first), t1);
    let read: Vec<_> = spans(&src.layout, first, n)
        .into_iter()
        .map(|s| rig.read(&model, h, s))
        .collect();
    model.issued(h);
    for read in read.into_iter().rev() {
        rig.land(&model, &src, read, None);
    }
    let shown = model.shown(h).expect("the first change complete").1;
    assert_eq!(
        shown.shown(),
        Shown::No,
        "its show still in the model's queue"
    );
    let (named, sent) = rig.send(&model);
    assert_eq!(shown.shown(), Shown::Made);
    drop(shown);
    assert!(
        named.iter().rev().skip(1).all(|n| n == &format!("U{id1}")),
        "{named:?}"
    );
    assert_eq!(named.last(), Some(&format!("S{id1}@{first}")));
    assert_eq!(rig.shows.0.last(), Some(&(h, first, id1)));
    drop(sent);
    rig.check_shown(&model, h, &src, case, first);

    let t2 = rig.texture(case, 0);
    let (id2, bytes1) = (t2.as_ref().unwrap().id(), model.shown(h).unwrap().1.bytes());
    model.set_levels(h, 0, t2);
    let read: Vec<_> = spans(&src.layout, 0, first)
        .into_iter()
        .map(|s| rig.read(&model, h, s))
        .collect();
    model.issued(h);
    for read in read {
        rig.land(&model, &src, read, None);
    }
    let staged = rig.host.counts().staged;
    let (named, sent) = rig.send(&model);
    let tail = [format!("C{id1}>{id2}"), format!("S{id2}@0")];
    assert_eq!(named[named.len() - 2..], tail, "{named:?}");
    assert!(
        named[..named.len() - 2]
            .iter()
            .all(|n| n == &format!("U{id2}")),
        "{named:?}"
    );
    assert!(
        !named[..named.len() - 2].is_empty(),
        "the new levels are uploaded"
    );
    assert_eq!(rig.shows.0.last(), Some(&(h, 0, id2)));
    assert!(
        !rig.retired.holds(id1),
        "the copy's source let go before its submission is done"
    );
    let used = rig.host.heap().stats().used_bytes;
    drop(sent);
    assert!(rig.retired.holds(id1));
    assert_eq!(rig.retired.drain(), [id1]);
    assert_eq!(
        rig.host.heap().stats().used_bytes,
        used - bytes1,
        "its range given back"
    );
    rig.check_shown(&model, h, &src, case, 0);

    let t3 = rig.texture(case, 3);
    let id3 = t3.as_ref().unwrap().id();
    model.set_levels(h, 3, t3);
    model.issued(h);
    let (named, sent) = rig.send(&model);
    assert_eq!(named, [format!("C{id2}>{id3}"), format!("S{id3}@3")]);
    assert_eq!(rig.host.counts().staged, staged, "a drop reads nothing");
    drop(sent);
    assert_eq!(rig.retired.drain(), [id2]);
    rig.check_shown(&model, h, &src, case, 3);

    model.release(h);
    assert_eq!(rig.retired.drain(), [id3]);
    assert_eq!(rig.host.heap().images(), images);
    assert_eq!(model.premises(), [0; 7], "{case:?}");
}

fn landing_out_of_order(rig: &mut Rig, case: &Case) {
    let model = Model::default();
    let src = source(case, &mut rig.rng);
    let n = case.levels();

    let ta = rig.texture(case, 4);
    let ida = ta.as_ref().unwrap().id();
    let h = model.hand_out(&case.range(&src.layout, 4), ta);
    let a: Vec<_> = spans(&src.layout, 4, n)
        .into_iter()
        .map(|s| rig.read(&model, h, s))
        .collect();
    model.issued(h);
    let tb = rig.texture(case, 2);
    let idb = tb.as_ref().unwrap().id();
    model.set_levels(h, 2, tb);
    let b: Vec<_> = spans(&src.layout, 2, 4)
        .into_iter()
        .map(|s| rig.read(&model, h, s))
        .collect();
    model.issued(h);
    for read in b {
        rig.land(&model, &src, read, None);
    }
    let (named, sent) = rig.send(&model);
    assert!(
        named.iter().all(|n| n == &format!("U{idb}")),
        "{named:?}: no show before change 1's"
    );
    drop(sent);
    let shows = rig.shows.0.len();
    for read in a {
        rig.land(&model, &src, read, None);
    }
    let (named, sent) = rig.send(&model);
    let at = |name: String| named.iter().position(|n| *n == name).expect("in the queue");
    let (show_a, copy, show_b) = (
        at(format!("S{ida}@4")),
        at(format!("C{ida}>{idb}")),
        at(format!("S{idb}@2")),
    );
    assert!(
        named[..show_a].iter().all(|n| n == &format!("U{ida}")),
        "{named:?}"
    );
    assert!(
        show_a < copy && copy < show_b && show_b == named.len() - 1,
        "{named:?}"
    );
    assert_eq!(rig.shows.0[shows..], [(h, 4, ida), (h, 2, idb)]);
    let orders = &rig.shows.1[shows..];
    assert!(orders[0] < orders[1], "{orders:?}: places in queue order");
    drop(sent);
    assert_eq!(rig.retired.drain(), [ida]);
    rig.check_shown(&model, h, &src, case, 2);
    model.release(h);
    rig.retired.drain();

    let t1 = rig.texture(case, 4);
    let t2 = rig.texture(case, 4);
    let (id1, id2) = (t1.as_ref().unwrap().id(), t2.as_ref().unwrap().id());
    let h1 = model.hand_out(&case.range(&src.layout, 4), t1);
    let h2 = model.hand_out(&case.range(&src.layout, 4), t2);
    let r1 = rig.read(&model, h1, (0, src.layout.bytes_from(4)));
    let r2 = rig.read(&model, h2, (0, src.layout.bytes_from(4)));
    model.issued(h1);
    model.issued(h2);
    rig.land(&model, &src, r2, None);
    rig.land(&model, &src, r1, None);
    let shows = rig.shows.0.len();
    let (named, sent) = rig.send(&model);
    eprintln!("host textures: two handles opened 1 then 2, landing 2 then 1: queue {named:?}");
    assert_eq!(rig.shows.0[shows..], [(h2, 4, id2), (h1, 4, id1)]);
    drop(sent);
    rig.check_shown(&model, h1, &src, case, 4);
    rig.check_shown(&model, h2, &src, case, 4);
    model.release(h1);
    model.release(h2);
    rig.retired.drain();
    assert_eq!(model.premises(), [0; 7]);
}

fn released_in_flight(rig: &mut Rig, case: &Case) {
    let model = Model::default();
    let src = source(case, &mut rig.rng);
    let n = case.levels();
    let t = rig.texture(case, 0);
    let id = t.as_ref().unwrap().id();
    let h = model.hand_out(&case.range(&src.layout, 0), t);
    let reads: Vec<_> = spans(&src.layout, 0, n)
        .into_iter()
        .map(|s| rig.read(&model, h, s))
        .collect();
    assert_eq!(reads.len(), 2, "{case:?}: two reads");
    model.issued(h);
    rig.land(&model, &src, reads[0], None);
    let rest = rig.land(&model, &src, reads[1], Some(2));
    assert!(!rest.is_empty());
    model.release(h);
    assert!(
        !rig.retired.holds(id),
        "the upload queued holds the texture"
    );
    for piece in rest {
        rig.land_piece(&model, &src, reads[1].0, reads[1].1.0, piece);
    }
    assert_eq!(
        model.buffered(),
        0,
        "the buffer of a released handle is let go as it lands"
    );
    let shows = rig.shows.0.len();
    let (named, sent) = rig.send(&model);
    assert_eq!(named, [format!("U{id}")]);
    assert_eq!(
        rig.shows.0.len(),
        shows,
        "nothing shown for a released handle"
    );
    drop(sent);
    assert_eq!(rig.retired.drain(), [id]);
    assert_eq!(model.premises()[Premise::Unlanded as usize], 1);
}

#[test]
fn streamed_textures_are_uploaded_copied_and_shown_on_the_card() {
    let mut rig = Rig::new(0x4e56_3065);
    let small = (0..FORMATS.len()).flat_map(|format| [(format, 0), (format, 1)]);
    for (format, side) in small.chain([(BC7, 2)]) {
        let case = Case::new(format, side);
        let before = rig.host.counts();
        grow_and_drop(&mut rig, &case);
        let c = rig.host.counts();
        eprintln!(
            "host textures: {:>5} {:>4}x{:<4} {:>2} levels: uploads {} retiles {} copies {} \
             regions {} shows {} staged {} B",
            case.name,
            case.side,
            case.side,
            case.levels(),
            c.uploads - before.uploads,
            c.retiles - before.retiles,
            c.copies - before.copies,
            c.regions - before.regions,
            c.shows - before.shows,
            c.staged_bytes - before.staged_bytes,
        );
    }
    landing_out_of_order(&mut rig, &Case::new(2, 1));
    landing_out_of_order(&mut rig, &Case::new(3, 2));
    released_in_flight(&mut rig, &Case::new(0, 2));
    released_in_flight(&mut rig, &Case::new(2, 0));

    let c = rig.host.counts();
    let s = rig.host.heap().stats();
    let mib = |b: u64| b as f64 / f64::from(1 << 20);
    eprintln!(
        "host textures: | textures made | destroyed | uploads | retiles | copies | regions | shows | staged | staged MiB | not recorded | heap blocks (peak) | heap used MiB (peak) | heap images, used at the end |"
    );
    eprintln!(
        "host textures: | {} | {} | {} | {} | {} | {} | {} | {} | {:.2} | {} | {} ({}) | {:.2} ({:.2}) | {}, {} |",
        c.made,
        c.destroyed,
        c.uploads,
        c.retiles,
        c.copies,
        c.regions,
        c.shows,
        c.staged,
        mib(c.staged_bytes),
        c.not_recorded,
        s.blocks,
        rig.peak.0,
        mib(s.used_bytes),
        mib(rig.peak.1),
        rig.host.heap().images(),
        s.used_bytes,
    );
    assert_eq!(c.not_recorded, 0);
    assert_eq!(
        (c.made, c.staged_live),
        (c.destroyed, 0),
        "a texture or a staging buffer left"
    );
    assert_eq!((rig.host.heap().images(), s.used_bytes), (0, 0));
}

fn read_every_level(rig: &Rig, model: &Model, handle: u64, src: &Source, case: &Case, first: u32) {
    let n = case.levels();
    for level in first..n {
        for slice in 0..case.slices {
            let got = rig
                .host
                .read_shown(model, handle, level, slice)
                .unwrap_or_else(|why| panic!("{case:?}: level {level} slice {slice}: {why}"));
            let want = src.plain(level, slice);
            assert_eq!(got.layout.size, got.bytes.len() as u64);
            assert_eq!(
                got.layout.slice_pitch * u64::from(got.layout.depth),
                got.layout.size
            );
            assert!(
                got.bytes == want,
                "{} {}x{} x{}: title level {level} slice {slice} read back other bytes ({} of {})",
                case.name,
                case.side,
                case.side,
                case.slices,
                got.bytes.len(),
                want.len()
            );
        }
    }
    let refused = |level, slice| rig.host.read_shown(model, handle, level, slice);
    if first > 0 {
        assert!(matches!(
            refused(first - 1, 0),
            Err(ReadError::NotHeld { first: f, .. }) if f == first
        ));
    }
    assert!(matches!(refused(n, 0), Err(ReadError::NotHeld { .. })));
    assert!(matches!(
        refused(first, case.slices),
        Err(ReadError::NoSlice { .. })
    ));
}

fn reads_of(case: &Case, layout: &Layout, from: u32, to: u32) -> Vec<(u64, u64)> {
    if case.slices > 1 {
        vec![(0, layout.size)]
    } else {
        spans(layout, from, to)
    }
}

fn read_back_grow_and_drop(rig: &mut Rig, case: &Case) {
    let model = Model::default();
    let src = source(case, &mut rig.rng);
    let n = case.levels();
    let first = 4.min(n - 2);

    let t1 = rig.texture(case, first);
    let h = model.hand_out(&case.range(&src.layout, first), t1);
    let reads: Vec<_> = reads_of(case, &src.layout, first, n)
        .into_iter()
        .map(|s| rig.read(&model, h, s))
        .collect();
    model.issued(h);
    for read in reads {
        rig.land(&model, &src, read, None);
    }
    let id1 = model.shown(h).expect("complete").1.id();
    assert!(matches!(
        rig.host.read_shown(&model, h, first, 0),
        Err(ReadError::Unsent { texture }) if texture == id1
    ));
    drop(rig.send(&model).1);
    read_every_level(rig, &model, h, &src, case, first);

    let t2 = rig.texture(case, 0);
    model.set_levels(h, 0, t2);
    let reads: Vec<_> = reads_of(case, &src.layout, 0, first)
        .into_iter()
        .map(|s| rig.read(&model, h, s))
        .collect();
    model.issued(h);
    for read in reads {
        rig.land(&model, &src, read, None);
    }
    let (named, sent) = rig.send(&model);
    assert!(
        named.iter().any(|n| n.starts_with('C')),
        "{named:?}: a copy"
    );
    drop(sent);
    read_every_level(rig, &model, h, &src, case, 0);

    let t3 = rig.texture(case, 3);
    model.set_levels(h, 3, t3);
    model.issued(h);
    let (named, sent) = rig.send(&model);
    assert_eq!(named.len(), 2, "{named:?}: a copy and a show");
    drop(sent);
    read_every_level(rig, &model, h, &src, case, 3);

    model.release(h);
    assert!(matches!(
        rig.host.read_shown(&model, h, 3, 0),
        Err(ReadError::NotShown { handle }) if handle == h
    ));
    let mut premises = [0; 7];
    premises[Premise::Stale as usize] = 1;
    assert_eq!(
        model.premises(),
        premises,
        "{case:?}: the stale readback counted"
    );
    rig.retired.drain();
}

fn read_back_after_record(rig: &mut Rig, case: &Case) {
    let model = Model::default();
    let src = source(case, &mut rig.rng);
    let n = case.levels();
    let upload = |rig: &mut Rig, model: &Model| {
        let t = rig.texture(case, 0);
        let h = model.hand_out(&case.range(&src.layout, 0), t);
        let reads: Vec<_> = spans(&src.layout, 0, n)
            .into_iter()
            .map(|s| rig.read(model, h, s))
            .collect();
        model.issued(h);
        for read in reads {
            rig.land(model, &src, read, None);
        }
        h
    };

    let h = upload(rig, &model);
    let texture = model.shown(h).expect("complete").1;
    let ops = model.take();
    let waits = rig.host.counts().read_waits;
    let (ctx, host, retiler) = (rig.ctx, &rig.host, &rig.retiler);
    let (got, sent) = std::thread::scope(|scope| {
        let mut reader = None;
        let mut recorded = None;
        ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
            recorded = Some(host.record(&model, retiler, cmd, ops));
            assert_eq!(texture.shown(), Shown::Recorded);
            let texture = &texture;
            reader = Some(scope.spawn(move || {
                (0..n)
                    .map(|level| host.read_level(texture, level, 0))
                    .collect::<Vec<_>>()
            }));
            while host.counts().read_waits == waits {
                std::thread::yield_now();
            }
            Ok(())
        })
        .expect("the ops' submission");
        let (sent, shows) = recorded.expect("recorded").submitted();
        let got = reader.expect("a reader").join().expect("the reader");
        assert_eq!(texture.shown(), Shown::Submitted, "not made before the point retired");
        let made = rig.shows.0.len();
        shows.made(&mut rig.shows, false);
        assert_eq!(rig.shows.0.len(), made + 1);
        assert_eq!(texture.shown(), Shown::Made);
        (got, sent)
    });
    assert!(
        texture.has_layout(),
        "a submitted recording forgot the layout it gave"
    );
    assert_eq!(rig.host.counts().read_waits, waits + 1);
    for (level, got) in got.into_iter().enumerate() {
        let got = got.unwrap_or_else(|why| panic!("{case:?}: level {level}: {why}"));
        assert!(
            got.bytes == src.plain(level as u32, 0),
            "{} {}x{}: level {level} read after its upload was recorded: other bytes",
            case.name,
            case.side,
            case.side
        );
    }
    drop(sent);
    drop(texture);
    model.release(h);

    let h = upload(rig, &model);
    let texture = model.shown(h).expect("complete").1;
    let ops = model.take();
    let named = names(&ops);
    let waits = rig.host.counts().read_waits;
    let counted = rig.host.counts();
    let (host, retiler) = (&rig.host, &rig.retiler);
    let refused = std::thread::scope(|scope| {
        let mut reader = None;
        let done = ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
            let recorded = host.record(&model, retiler, cmd, ops);
            let texture = &texture;
            reader = Some(scope.spawn(move || host.read_level(texture, 0, 0)));
            while host.counts().read_waits == waits {
                std::thread::yield_now();
            }
            drop(recorded);
            Err(crate::vk::VkError::InvalidArgument("not submitted".into()))
        });
        assert!(done.is_err());
        reader.expect("a reader").join().expect("the reader")
    });
    assert!(
        matches!(refused, Err(ReadError::Unsent { texture: t }) if t == texture.id()),
        "{refused:?}"
    );
    assert_eq!(texture.shown(), Shown::No);
    let c = rig.host.counts();
    assert_eq!(
        (c.uploads, c.retiles, c.copies, c.regions, c.not_recorded),
        (
            counted.uploads,
            counted.retiles,
            counted.copies,
            counted.regions,
            counted.not_recorded
        ),
        "a recording let go unsubmitted counts nothing: its ops are counted when sent again"
    );
    assert_eq!(names(&model.take()), named);
    assert!(texture.take_init(), "its layout was never given");
    drop(texture);
    model.release(h);
    rig.retired.drain();
}

fn kept_levels_from_a_submitted_upload(rig: &mut Rig, case: &Case) {
    let model = Model::default();
    let src = source(case, &mut rig.rng);
    let n = case.levels();
    let first = 4.min(n - 2);

    let a = rig.texture(case, first).expect("texture A");
    let ida = a.id();
    let h = model.hand_out(&case.range(&src.layout, first), Some(a.clone()));
    let reads: Vec<_> = spans(&src.layout, first, n)
        .into_iter()
        .map(|s| rig.read(&model, h, s))
        .collect();
    model.issued(h);
    for read in reads {
        rig.land(&model, &src, read, None);
    }
    let (_, inited, sent) = rig.send_seeing_inits(&model);
    assert_eq!(inited, [ida], "the upload's recording gives A its layout");
    drop(sent);
    assert!(a.has_layout(), "A's layout forgotten once its submission was made");

    let b = rig.texture(case, 0).expect("texture B");
    let idb = b.id();
    model.set_levels(h, 0, Some(b.clone()));
    let reads: Vec<_> = spans(&src.layout, 0, first)
        .into_iter()
        .map(|s| rig.read(&model, h, s))
        .collect();
    model.issued(h);
    for read in reads {
        rig.land(&model, &src, read, None);
    }
    let (named, inited, sent) = rig.send_seeing_inits(&model);
    assert!(
        named.contains(&format!("C{ida}>{idb}")),
        "{named:?}: the kept levels copied from A"
    );
    assert_eq!(
        inited,
        [idb],
        "{named:?}: only B is given a layout; A, the copy's source, keeps its own"
    );
    drop(sent);
    let got = rig.read_back(&a);
    for (i, level) in got.iter().enumerate() {
        let title = first + i as u32;
        assert!(
            level[..] == *src.plain(title, 0),
            "{} {}x{}: A's title level {title} read back other bytes after the growth",
            case.name,
            case.side,
            case.side
        );
    }
    rig.check_shown(&model, h, &src, case, 0);
    eprintln!(
        "host textures: {} {}x{}: A ({ida}) given its layout once, B ({idb}) once; both read back",
        case.name, case.side, case.side
    );
    drop((a, b));
    model.release(h);
    rig.retired.drain();
}

#[test]
fn a_texture_a_submitted_recording_gave_a_layout_is_not_given_one_again() {
    let mut rig = Rig::new(0x4e56_306d);
    for format in 0..FORMATS.len() {
        kept_levels_from_a_submitted_upload(&mut rig, &Case::new(format, 1));
    }
    let c = rig.host.counts();
    assert_eq!(c.not_recorded, 0);
    assert_eq!((c.made, c.staged_live), (c.destroyed, 0));
}

#[test]
fn streamed_textures_are_read_back_level_by_level_on_the_card() {
    let mut rig = Rig::new(0x4e56_3067);
    for format in LAYOUTS {
        for side in 0..2 {
            let case = Case::new(format, side);
            for case in [case, case.array(4), case.cube()] {
                read_back_grow_and_drop(&mut rig, &case);
            }
        }
    }
    read_back_grow_and_drop(&mut rig, &Case::new(3, 1).array(3));
    read_back_after_record(&mut rig, &Case::new(2, 1));
    read_back_after_record(&mut rig, &Case::new(3, 0));
    let c = rig.host.counts();
    eprintln!(
        "host textures: read back {} levels, {} B, {} waited for their submission; uploads {} \
         copies {} shows {}",
        c.reads, c.read_bytes, c.read_waits, c.uploads, c.copies, c.shows
    );
    assert_eq!(c.not_recorded, 0);
    assert_eq!(c.read_waits, 4, "each after-record case waits twice");
    assert_eq!(
        (c.made, c.staged_live),
        (c.destroyed, 0),
        "a texture or a staging buffer left"
    );
    assert_eq!(rig.host.heap().images(), 0);
}

fn read_back_card_copied(rig: &mut Rig, case: &Case) {
    let model = Model::default();
    let src = source(case, &mut rig.rng);
    let n = case.levels();
    let texture = rig.texture(case, 0).expect("a texture");
    let range = Range {
        kind: Kind::Loaded,
        ..case.range(&src.layout, 0)
    };
    let h = model.hand_out_loaded(&range, Some(texture.clone()), None);
    let ops = model.take();
    let (ctx, host, retiler) = (rig.ctx, &rig.host, &rig.retiler);
    let total: usize = src.plain.iter().map(Vec::len).sum();
    let hostmem = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    let buffer = ctx
        .create_buffer(
            (total as u64).next_multiple_of(16) * 2,
            VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
            hostmem,
            false,
        )
        .expect("a buffer");
    let image = texture.image().expect("the card makes the image");
    let mut regions = Vec::new();
    let mut at = 0usize;
    for level in 0..n {
        for slice in 0..case.slices {
            let bytes = src.plain(level, slice);
            // SAFETY: the mapped buffer, which no submission reads yet.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.mapped.add(at), bytes.len())
            };
            let (w, h, d) = image.mip_extent(level);
            regions.push(VkBufferImageCopy2 {
                sType: VK_STRUCTURE_TYPE_BUFFER_IMAGE_COPY_2,
                pNext: std::ptr::null(),
                bufferOffset: at as u64,
                bufferRowLength: 0,
                bufferImageHeight: 0,
                imageSubresource: VkImageSubresourceLayers {
                    aspectMask: VK_IMAGE_ASPECT_COLOR_BIT,
                    mipLevel: level,
                    baseArrayLayer: slice,
                    layerCount: 1,
                },
                imageOffset: VkOffset3D::default(),
                imageExtent: VkExtent3D {
                    width: w,
                    height: h,
                    depth: d,
                },
            });
            at = (at + bytes.len()).next_multiple_of(16);
        }
    }
    let mut recorded = None;
    ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
        recorded = Some(host.record(&model, retiler, cmd, ops));
        let info = VkCopyBufferToImageInfo2 {
            sType: VK_STRUCTURE_TYPE_COPY_BUFFER_TO_IMAGE_INFO_2,
            pNext: std::ptr::null(),
            srcBuffer: buffer.buffer,
            dstImage: image.image,
            dstImageLayout: VK_IMAGE_LAYOUT_GENERAL,
            regionCount: regions.len() as u32,
            pRegions: regions.as_ptr(),
        };
        // SAFETY: the texture and the buffer are live; the image is in the general layout.
        unsafe { (ctx.dev.cmd_copy_buffer_to_image2)(cmd, &info) };
        Ok(())
    })
    .expect("the copies' submission");
    let (sent, shows) = recorded.expect("recorded").submitted();
    shows.made(&mut rig.shows, false);
    drop(sent);
    ctx.destroy_buffer_alloc(buffer);
    let mut wrong = Vec::new();
    for level in 0..n {
        for slice in 0..case.slices {
            let got = rig
                .host
                .read_shown(&model, h, level, slice)
                .expect("read back");
            if got.bytes != src.plain(level, slice) {
                wrong.push((level, slice));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} {}x{} x{}: (level, slice) read back other bytes than the card's copy wrote: {wrong:?}",
        case.name,
        case.side,
        case.side,
        case.slices
    );
    drop(texture);
    model.release(h);
    rig.retired.drain();
}

#[test]
fn levels_the_card_copied_in_are_read_back_as_written() {
    let mut rig = Rig::new(0x4e56_3069);
    for format in LAYOUTS {
        for side in 0..2 {
            read_back_card_copied(&mut rig, &Case::new(format, side));
            read_back_card_copied(&mut rig, &Case::new(format, side).array(4));
        }
    }
}

fn wrong_pieces(
    rig: &Rig,
    model: &Model,
    handle: u64,
    src: &Source,
    case: &Case,
    first: u32,
) -> Vec<(u32, u32)> {
    let (shown_first, texture) = model.shown(handle).expect("a texture shown");
    assert_eq!(shown_first, first, "{case:?}");
    let mut wrong = Vec::new();
    for slice in 0..case.slices {
        let got = rig.read_back_slice(&texture, slice);
        assert_eq!(got.len() as u32, case.levels() - first);
        for (i, level) in got.iter().enumerate() {
            let title = first + i as u32;
            if level[..] != *src.plain(title, slice) {
                wrong.push((title, slice));
            }
        }
    }
    wrong
}

fn array_grow_and_drop(rig: &mut Rig, case: &Case) -> Vec<(&'static str, Vec<(u32, u32)>)> {
    let model = Model::default();
    let src = source(case, &mut rig.rng);
    let n = case.levels();
    let first = 4.min(n - 2);
    let whole = (0, src.layout.size);
    let mut wrong = Vec::new();

    let t1 = rig.texture(case, first);
    let h = model.hand_out(&case.range(&src.layout, first), t1);
    let read = rig.read(&model, h, whole);
    model.issued(h);
    rig.land(&model, &src, read, None);
    drop(rig.send(&model).1);
    wrong.push(("uploaded", wrong_pieces(rig, &model, h, &src, case, first)));

    let t2 = rig.texture(case, 0);
    model.set_levels(h, 0, t2);
    let read = rig.read(&model, h, whole);
    model.issued(h);
    rig.land(&model, &src, read, None);
    let (named, sent) = rig.send(&model);
    assert!(
        named.iter().any(|n| n.starts_with('C')),
        "{named:?}: a copy"
    );
    drop(sent);
    wrong.push(("grown", wrong_pieces(rig, &model, h, &src, case, 0)));

    let t3 = rig.texture(case, 3);
    model.set_levels(h, 3, t3);
    model.issued(h);
    let (named, sent) = rig.send(&model);
    assert_eq!(named.len(), 2, "{named:?}: a copy and a show");
    drop(sent);
    wrong.push(("dropped", wrong_pieces(rig, &model, h, &src, case, 3)));

    model.release(h);
    rig.retired.drain();
    assert_eq!(model.premises(), [0; 7], "{case:?}");
    wrong
}

#[test]
fn streamed_texture_arrays_are_uploaded_level_by_level_and_slice_by_slice_on_the_card() {
    let mut rig = Rig::new(0x4e56_306b);
    let mut failed = Vec::new();
    for format in LAYOUTS {
        for side in 0..2 {
            let case = Case::new(format, side);
            for case in [case.array(4), case.cube()] {
                let kind = if case.cube { "cube" } else { "array" };
                for (step, wrong) in array_grow_and_drop(&mut rig, &case) {
                    eprintln!(
                        "host textures: {:>5} {:>4}x{:<4} {kind:>5} x{} {step:>8}: {} of {} \
                         (level, slice) read back other bytes {wrong:?}",
                        case.name,
                        case.side,
                        case.side,
                        case.slices,
                        wrong.len(),
                        case.levels() * case.slices,
                    );
                    if !wrong.is_empty() {
                        failed.push(format!(
                            "{} {}x{} {kind} x{} {step}",
                            case.name, case.side, case.side, case.slices
                        ));
                    }
                }
            }
        }
    }
    let c = rig.host.counts();
    assert!(failed.is_empty(), "read back other bytes: {failed:?}");
    assert_eq!(c.not_recorded, 0);
    assert_eq!(
        (c.made, c.staged_live),
        (c.destroyed, 0),
        "a texture or a staging buffer left"
    );
    assert_eq!(rig.host.heap().images(), 0);
}

fn upload_whole(rig: &mut Rig, case: &Case) -> Result<Vec<(u32, u32)>, String> {
    let model = Model::default();
    let src = source(case, &mut rig.rng);
    let texture = rig
        .host
        .create(&case.full(), 0)
        .map_err(|why| format!("no texture: {why}"))?;
    let h = model.hand_out(&case.range(&src.layout, 0), Some(texture.clone()));
    let read = rig.read(&model, h, (0, src.layout.size));
    model.issued(h);
    rig.land(&model, &src, read, None);
    drop(rig.send(&model).1);
    let mut wrong = Vec::new();
    for level in 0..case.levels() {
        for slice in 0..case.slices {
            match rig.host.read_level(&texture, level, slice) {
                Ok(p) if p.bytes == src.plain(level, slice) => {}
                _ => wrong.push((level, slice)),
            }
        }
    }
    drop(texture);
    model.release(h);
    rig.retired.drain();
    assert_eq!(model.premises(), [0; 7], "{case:?}");
    Ok(wrong)
}

#[test]
fn streamed_textures_with_no_direct_storage_view_are_uploaded_on_the_card() {
    let mut rig = Rig::new(0x4e56_3070);
    let adapter = rig.ctx.device_name.clone();
    let mut staged: Vec<(u32, bool)> = Vec::new();
    for volume in [false, true] {
        let kind = if volume { "volume" } else { "2D" };
        let (mut direct, mut through, mut neither, mut refused) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut formats_seen = Vec::new();
        for dxgi in 0..=255 {
            let Some(info) = dxgi_format_info(dxgi) else {
                continue;
            };
            let case = Case::of("probe", dxgi, 0);
            let case = if volume { case.volume() } else { case };
            let full = NativeImageDesc {
                mip_levels: 1,
                ..case.full()
            };
            let made = rig.host.create(&full, 0);
            match made.as_ref().map(|t| t.image()) {
                Err(why) if why.to_string().contains("neither itself nor") => neither.push(dxgi),
                Err(why) => refused.push(format!("{dxgi} ({why})")),
                Ok(None) => refused.push(format!("{dxgi}")),
                Ok(Some(image)) if writes_directly(image) => direct.push(dxgi),
                Ok(_) if writes_staged(&info) => {
                    through.push(dxgi);
                    if !formats_seen.contains(&info.vk_format) {
                        formats_seen.push(info.vk_format);
                        staged.push((dxgi, volume));
                    }
                }
                Ok(_) => neither.push(dxgi),
            }
        }
        rig.retired.drain();
        eprintln!(
            "host textures: adapter {adapter}: {kind}: no direct storage view: staged {through:?}, \
             neither {neither:?}; refused by the card {refused:?}; direct {}",
            direct.len()
        );
    }

    let mut cases = Vec::new();
    for (name, dxgi) in [("BC4", 80), ("BC5", 83)] {
        for side in 0..2 {
            let case = Case::of(name, dxgi, side);
            cases.extend([case, case.array(4), case.cube(), case.volume()]);
        }
    }
    for &(dxgi, volume) in &staged {
        let name: &'static str = Box::leak(format!("DXGI {dxgi}").into_boxed_str());
        let case = Case::of(name, dxgi, 1);
        if volume {
            cases.push(case.volume());
        } else {
            cases.extend([case, case.array(4), case.cube()]);
        }
    }
    let mut failed = Vec::new();
    for case in &cases {
        let kind = match (case.depth > 1, case.cube, case.slices) {
            (true, ..) => "volume".to_owned(),
            (_, true, _) => "cube".to_owned(),
            (_, _, 1) => "single".to_owned(),
            (_, _, n) => format!("array x{n}"),
        };
        let what = format!("{} {}x{} {kind}", case.name, case.side, case.side);
        let before = rig.host.counts();
        match upload_whole(&mut rig, case) {
            Err(why) => eprintln!("host textures: adapter {adapter}: {what}: skipped, {why}"),
            Ok(wrong) => {
                let c = rig.host.counts();
                eprintln!(
                    "host textures: adapter {adapter}: {what}: {} of {} (level, slice) read back \
                     other bytes or none {wrong:?}; retiles {} not recorded {} shows {}",
                    wrong.len(),
                    case.levels() * case.slices,
                    c.retiles - before.retiles,
                    c.not_recorded - before.not_recorded,
                    c.shows - before.shows,
                );
                if !wrong.is_empty() || c.not_recorded != before.not_recorded {
                    failed.push(what);
                }
            }
        }
    }
    let c = rig.host.counts();
    assert!(failed.is_empty(), "read back other bytes: {failed:?}");
    assert_eq!(c.not_recorded, 0);
    assert_eq!(
        (c.made, c.staged_live),
        (c.destroyed, 0),
        "a texture or a staging buffer left"
    );
    assert_eq!(rig.host.heap().images(), 0);
}

#[test]
fn a_texture_a_retile_was_left_out_of_is_not_shown() {
    let mut rig = Rig::new(0x4e56_3071);
    let case = Case::new(0, 0);
    let src = source(&case, &mut rig.rng);
    let model = Model::default();
    let n = case.levels();
    let every: Vec<(u32, u32)> = (0..n).map(|level| (level, 0)).collect();
    let staged = |rig: &Rig| {
        rig.host
            .stage_bytes(&src.tiled, &src.layout, 0, &every)
            .expect("staging memory")
    };
    let send = |rig: &mut Rig, ops: Vec<HostOp>| {
        let mut recorded = None;
        let (host, retiler) = (&rig.host, &rig.retiler);
        rig.ctx
            .submit_one_shot(rig.ctx.graphics_queue(), |cmd| {
                recorded = Some(host.record(&model, retiler, cmd, ops));
                Ok(())
            })
            .expect("the ops' submission");
        let (sent, shows) = recorded.expect("recorded").submitted();
        shows.made(&mut rig.shows, false);
        drop(sent);
    };
    let before = rig.host.counts();

    let a = rig.texture(&case, 2).expect("texture A");
    let ops = vec![
        Op::Upload {
            into: a.clone(),
            upload: staged(&rig),
        },
        Op::Shows {
            handle: 1,
            first: 2,
            texture: a.clone(),
        },
    ];
    send(&mut rig, ops);
    let c = rig.host.counts();
    assert_eq!(c.not_recorded - before.not_recorded, 2, "levels 0 and 1");
    assert_eq!(c.unshown - before.unshown, 1);
    assert!(rig.shows.0.is_empty(), "{:?}: A shown", rig.shows.0);
    assert_eq!(a.shown(), Shown::No);
    assert!(matches!(
        rig.host.read_level(&a, 2, 0),
        Err(ReadError::Unsent { .. })
    ));

    let b = rig.texture(&case, 3).expect("texture B");
    let ops = vec![
        Op::Copy {
            from: a.clone(),
            into: b.clone(),
            pieces: (3..n).map(|level| (level, 0)).collect(),
        },
        Op::Shows {
            handle: 1,
            first: 3,
            texture: b.clone(),
        },
    ];
    send(&mut rig, ops);
    let c = rig.host.counts();
    assert_eq!(c.not_recorded - before.not_recorded, 2, "the copy is recorded");
    assert_eq!(c.unshown - before.unshown, 2);
    assert!(rig.shows.0.is_empty(), "{:?}: B shown", rig.shows.0);

    let d = rig.texture(&case, 0).expect("texture D");
    let ops = vec![
        Op::Upload {
            into: d.clone(),
            upload: staged(&rig),
        },
        Op::Shows {
            handle: 2,
            first: 0,
            texture: d.clone(),
        },
    ];
    send(&mut rig, ops);
    let c = rig.host.counts();
    assert_eq!(
        (
            c.not_recorded - before.not_recorded,
            c.unshown - before.unshown
        ),
        (2, 2)
    );
    assert_eq!(rig.shows.0, [(2, 0, d.id())]);
    for level in 0..n {
        let got = rig.host.read_level(&d, level, 0).expect("D's level");
        assert!(got.bytes == src.plain(level, 0), "D's level {level}");
    }
    eprintln!(
        "host textures: adapter {}: left out {} retiles, {} shows not made; the texture written \
         whole shown and read back",
        rig.ctx.device_name,
        c.not_recorded - before.not_recorded,
        c.unshown - before.unshown
    );
    drop((a, b, d));
    rig.retired.drain();
    assert_eq!(rig.host.heap().images(), 0);
}

#[test]
fn a_show_recorded_while_a_left_out_upload_waits_to_be_said_submitted_is_left_out() {
    let mut rig = Rig::new(0x4e56_3072);
    let case = Case::new(0, 0);
    let src = source(&case, &mut rig.rng);
    let model = Model::default();
    let n = case.levels();
    let every: Vec<(u32, u32)> = (0..n).map(|level| (level, 0)).collect();
    let staged = |rig: &Rig| {
        rig.host
            .stage_bytes(&src.tiled, &src.layout, 0, &every)
            .expect("staging memory")
    };
    let before = rig.host.counts();

    let a = rig.texture(&case, 2).expect("texture A");
    let b = rig.texture(&case, 3).expect("texture B");
    let first = {
        let ops = vec![Op::Upload {
            into: a.clone(),
            upload: staged(&rig),
        }];
        let mut recorded = None;
        let (host, retiler) = (&rig.host, &rig.retiler);
        rig.ctx
            .submit_one_shot(rig.ctx.graphics_queue(), |cmd| {
                recorded = Some(host.record(&model, retiler, cmd, ops));
                Ok(())
            })
            .expect("the first's submission");
        recorded.expect("the first")
    };
    assert!(!a.unwritten(), "only a submitted recording says A unwritten");

    let ops = vec![
        Op::Shows {
            handle: 1,
            first: 2,
            texture: a.clone(),
        },
        Op::Copy {
            from: a.clone(),
            into: b.clone(),
            pieces: (3..n).map(|level| (level, 0)).collect(),
        },
        Op::Shows {
            handle: 2,
            first: 3,
            texture: b.clone(),
        },
    ];
    let mut recorded = None;
    let (host, retiler) = (&rig.host, &rig.retiler);
    rig.ctx
        .submit_one_shot(rig.ctx.graphics_queue(), |cmd| {
            recorded = Some(host.record(&model, retiler, cmd, ops));
            Ok(())
        })
        .expect("the second's submission");
    let (sent, shows) = recorded.expect("the second").submitted();
    assert_eq!((a.shown(), b.shown()), (Shown::No, Shown::No));
    shows.made(&mut rig.shows, false);
    drop(sent);
    assert!(rig.shows.0.is_empty(), "{:?}: shown", rig.shows.0);

    let (sent, shows) = first.submitted();
    shows.made(&mut rig.shows, false);
    drop(sent);
    assert!(a.unwritten() && b.unwritten());
    assert_eq!((a.shown(), b.shown()), (Shown::No, Shown::No));
    assert!(rig.shows.0.is_empty(), "{:?}: shown", rig.shows.0);
    let c = rig.host.counts();
    assert_eq!(
        (
            c.not_recorded - before.not_recorded,
            c.unshown - before.unshown
        ),
        (2, 2),
        "levels 0 and 1 left out, A's and B's shows"
    );
    assert!(model.take().is_empty());
    drop((a, b));
    rig.retired.drain();
    assert_eq!(rig.host.heap().images(), 0);
}

#[test]
fn an_upload_left_out_of_a_recording_let_go_unsubmitted_does_not_keep_its_texture_unshown() {
    let mut rig = Rig::new(0x4e56_3073);
    let case = Case::new(0, 0);
    let src = source(&case, &mut rig.rng);
    let model = Model::default();
    let n = case.levels();
    let every: Vec<(u32, u32)> = (0..n).map(|level| (level, 0)).collect();
    let staged = |rig: &Rig, pieces: &[(u32, u32)]| {
        rig.host
            .stage_bytes(&src.tiled, &src.layout, 0, pieces)
            .expect("staging memory")
    };
    let a = rig.texture(&case, 0).expect("texture A");
    let short = rig.texture(&case, n - 1).expect("texture from the last level");
    let ops = vec![Op::Copy {
        from: short.clone(),
        into: a.clone(),
        pieces: every.clone(),
    }];
    let mut recorded = None;
    let (host, retiler) = (&rig.host, &rig.retiler);
    rig.ctx
        .submit_one_shot(rig.ctx.graphics_queue(), |cmd| {
            recorded = Some(host.record(&model, retiler, cmd, ops));
            Ok(())
        })
        .expect("the recording's command buffer");
    drop(recorded);
    assert!(!a.unwritten());
    assert_eq!(names(&model.take()), [format!("C{}>{}", short.id(), a.id())]);

    let ops = vec![
        Op::Upload {
            into: a.clone(),
            upload: staged(&rig, &every),
        },
        Op::Shows {
            handle: 1,
            first: 0,
            texture: a.clone(),
        },
    ];
    let before = rig.host.counts();
    let mut recorded = None;
    let (host, retiler) = (&rig.host, &rig.retiler);
    rig.ctx
        .submit_one_shot(rig.ctx.graphics_queue(), |cmd| {
            recorded = Some(host.record(&model, retiler, cmd, ops));
            Ok(())
        })
        .expect("the second recording's submission");
    let (sent, shows) = recorded.expect("recorded").submitted();
    shows.made(&mut rig.shows, false);
    drop(sent);
    let c = rig.host.counts();
    assert_eq!(
        (
            c.not_recorded - before.not_recorded,
            c.unshown - before.unshown
        ),
        (0, 0)
    );
    assert_eq!(rig.shows.0, [(1, 0, a.id())]);
    assert!(!a.unwritten());
    assert_eq!(a.shown(), Shown::Made);
    drop((a, short));
    rig.retired.drain();
    assert_eq!(rig.host.heap().images(), 0);
}
