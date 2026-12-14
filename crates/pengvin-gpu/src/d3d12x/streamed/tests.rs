
use std::sync::atomic::AtomicU64;

use pengvin_formats::texture::{Desc as ConsoleDesc, Dimension, Pipes, Swizzle};

use super::*;
use crate::d3d12x::textures::ImageViewKey;
use crate::resource::ResourceDesc;
use crate::vk::context::VkContext;



const DXGI: u32 = 28;
const SIDE: u32 = 64;
const LEVELS: u32 = 7;
const NO_SHAPE: u64 = 0xBAD;

fn console() -> Layout {
    let desc = ConsoleDesc {
        dimension: Dimension::Tex2d,
        width: SIDE,
        height: SIDE,
        depth: 1,
        mips: LEVELS,
        element_bytes: 4,
        block: 1,
        samples: 1,
        swizzle: Swizzle::SW_4KB_S,
    };
    Layout::for_gpu(&desc, Pipes::SERIES_X, 0).expect("a console layout")
}

fn test_shape(range: &Range) -> Result<RangeShape, ShapeError> {
    if range.class == NO_SHAPE {
        return Err(ShapeError::Format(0));
    }
    let layout = Arc::new(console());
    let shape = Shape {
        dxgi: DXGI,
        width: SIDE,
        height: SIDE,
        depth: 1,
        levels: LEVELS,
        slices: 1,
        cube: false,
        volume: false,
        size: layout.size,
        full: NativeImageDesc::tex2d(DXGI, SIDE, SIDE, LEVELS),
    };
    Ok(RangeShape {
        shape,
        layout,
        shift: 0,
    })
}

#[derive(Default)]
struct Numbered {
    next: AtomicU64,
    stored: AtomicU64,
}

impl Card for Numbered {
    type Texture = HostTexture;
    type View = u64;

    fn levels(&self, texture: &HostTexture) -> u32 {
        texture.image().desc.mip_levels
    }

    fn make(&self, _: &HostTexture, _: &ImageViewKey) -> Option<u64> {
        Some(1 + self.next.fetch_add(1, Relaxed))
    }

    fn placeholder(&self, _: &ImageViewKey) -> Option<u64> {
        Some(1 + self.next.fetch_add(1, Relaxed))
    }

    fn words(
        &self,
        host: u64,
        _: Option<&Arc<HostTexture>>,
        _: &HandleView,
        _: u64,
    ) -> Option<crate::d3d12x::descriptors::ImageSlotWords> {
        let mut slot = [0u32; 8];
        slot[0] = host as u32;
        Some(crate::d3d12x::descriptors::ImageSlotWords { slot })
    }

    fn store(
        &self,
        _: u64,
        _: &HandleView,
        _: Option<&Arc<HostTexture>>,
        _: &[u32; 8],
        store: &mut dyn FnMut(),
    ) {
        self.stored.fetch_add(1, Relaxed);
        store();
    }

    fn repoint(
        &self,
        _: u64,
        _: u64,
        _: u64,
        _: Option<&Arc<HostTexture>>,
        _: &Arc<HostTexture>,
    ) -> usize {
        1
    }

    fn unregister(&self, _: u64, _: u64) {}

    fn destroy(&self, _: u64) {}
}

pub(super) fn bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed;
    let mut out = vec![0u8; len];
    for chunk in out.chunks_mut(8) {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        chunk.copy_from_slice(&x.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes()[..chunk.len()]);
    }
    out
}

struct Source {
    tiled: Vec<u8>,
    plain: Vec<Vec<u8>>,
}

fn source(seed: u64) -> Source {
    let layout = console();
    let mut tiled = vec![0u8; layout.size as usize];
    let mut plain = Vec::new();
    for level in 0..LEVELS {
        let m = &layout.mips[level as usize];
        let row = (m.width * 4) as usize;
        let image = bytes(seed + u64::from(level), row * m.height as usize);
        layout
            .tile(&mut tiled, level, 0, &image, row, row * m.height as usize)
            .expect("tile a level");
        plain.push(image);
    }
    Source { tiled, plain }
}

struct Rig {
    ctx: &'static VkContext,
    retiler: &'static GpuRetiler,
    front: Front<Numbered>,
}

fn retiler(ctx: &'static VkContext) -> &'static GpuRetiler {
    static RETILER: OnceLock<GpuRetiler> = OnceLock::new();
    RETILER.get_or_init(|| GpuRetiler::new(ctx).expect("GpuRetiler::new"))
}

impl Rig {
    fn new() -> Self {
        Self::with(test_shape)
    }

    fn with(shape: fn(&Range) -> Result<RangeShape, ShapeError>) -> Self {
        let ctx = VkContext::global().expect("VkContext::global");
        eprintln!("streamed facade: adapter {}", ctx.device_name);
        let hosts = HostTextures::new(ctx, drop);
        let views = HandleViews::new(Numbered::default(), drop);
        let retiler = retiler(ctx);
        let front = Front::new(hosts, views, shape).sending_by(move |record| {
            ctx.submit_one_shot(ctx.graphics_queue(), |cmd| {
                record(retiler, cmd);
                Ok(())
            })
            .is_ok()
        });
        Self {
            ctx,
            retiler,
            front,
        }
    }

    fn send(&self) {
        let mut recorded = None;
        self.ctx
            .submit_one_shot(self.ctx.graphics_queue(), |cmd| {
                recorded = Some(self.front.record(self.retiler, cmd));
                Ok(())
            })
            .expect("the ops' submission");
        let (sent, shows) = self.front.submitted(recorded.expect("recorded"));
        self.front.make_shows(shows, false);
        drop(sent);
    }

    fn land(&self, at: usize, bytes: &[u8]) {
        let half = bytes.len() / 2;
        for (a, b) in [(half, bytes.len()), (0, half)] {
            let into = self.front.model.destination(at + a, b - a);
            let Destination::Buffer(hold) = &into else {
                panic!("a read's destination is its buffer");
            };
            // SAFETY: the hold's bytes, which this request alone writes.
            unsafe { std::ptr::copy_nonoverlapping(bytes[a..].as_ptr(), hold.at(), b - a) };
            self.front.landed(into, true);
        }
    }
}

fn in_place(class: u64) -> Range {
    Range {
        kind: Kind::InPlace,
        texinfo: 0x1000,
        class,
        desc: [0; 14],
        first: 0,
        size: console().size,
        levels: LEVELS,
        slices: 1,
        shifted: false,
    }
}

#[test]
fn a_mip_handle_is_handed_out_read_landed_shown_and_read_back_through_the_facade() {
    let rig = Rig::new();
    let f = &rig.front;
    let src = source(1);
    let h = f.hand_out(&in_place(1));
    assert_eq!(f.model.kind(h), Some(Kind::InPlace));
    assert_eq!(
        f.views.keys(),
        (0, 0),
        "its views' entry is open, with none yet"
    );
    let at = f.read_into(h, 0, src.tiled.len() as u64) as usize;
    assert!(f.model.reads_pending(h));
    rig.land(at, &src.tiled);
    assert!(
        !f.model.reads_pending(h),
        "landed and staged on the landing thread"
    );
    assert_eq!(f.try_level(h, 0, 0).unwrap(), None, "not yet: not issued");
    f.issued(h);
    assert_eq!(f.try_level(h, 0, 0).unwrap(), None, "not yet: not sent");
    rig.send();
    assert_eq!(f.model.shown(h).map(|(first, _)| first), Some(0));
    for level in 0..LEVELS {
        let plain = f.try_level(h, level, 0).unwrap().expect("sent");
        assert_eq!(plain.bytes, src.plain[level as usize], "level {level}");
    }
    assert_eq!(f.level(h, 3, 0).unwrap().bytes, src.plain[3]);
    assert!(matches!(
        f.level(h, LEVELS, 0),
        Err(ReadError::NotHeld { .. })
    ));
    let s = f.stats();
    assert_eq!(s.handed_out, [0, 1, 0]);
    assert_eq!(
        (s.reads_asked, s.issued, s.reads),
        (1, 1, LEVELS as u64 + 1)
    );
    assert_eq!((s.not_yet, s.reads_flushed, s.refused[2]), (2, 0, 1));
    assert_eq!((s.shows, s.hosts.uploads), (1, 1));
    f.release(h);
    assert_eq!(f.model.kind(h), None);
    assert!(matches!(
        f.try_level(h, 0, 0),
        Err(ReadError::NotShown { .. })
    ));
    let s = f.stats();
    assert_eq!((s.released, s.refused[0]), (1, 1));
    assert_eq!(s.hosts.made, s.hosts.destroyed, "every texture let go");
    eprintln!("streamed facade: {}", s.line());
}

#[test]
fn a_loaded_handle_is_staged_from_its_bytes_and_shown_at_the_next_submission() {
    let rig = Rig::new();
    let f = &rig.front;
    let src = source(2);
    let h = f.hand_out_loaded(&Loaded {
        texture: 0x2000,
        desc: [0; 14],
        bytes: &src.tiled,
        row_prefix: 256,
    });
    assert_eq!(f.model.kind(h), Some(Kind::Loaded));
    assert_eq!(
        f.try_level(h, 0, 0).unwrap(),
        None,
        "not yet: its show not sent"
    );
    assert_eq!(f.row_prefix(h, 256).as_deref(), Some(&src.tiled[..256]));
    assert_eq!(f.row_prefix(h, 512), None, "a prefix shorter than asked");
    rig.send();
    for level in 0..LEVELS {
        let plain = f.try_level(h, level, 0).unwrap().expect("sent");
        assert_eq!(plain.bytes, src.plain[level as usize], "level {level}");
    }
    let first = f.cached_level0(h).unwrap();
    assert_eq!(first.bytes, src.plain[0]);
    assert!(
        Arc::ptr_eq(&first, &f.cached_level0(h).unwrap()),
        "read once"
    );
    assert_eq!(f.stats().handed_out, [0, 0, 1]);
    assert_eq!(f.stats().premises, [0; 7]);
    f.release(h);
    assert_eq!(f.row_prefix(h, 16), None);
    assert!(locked(&f.level0).is_empty());
}

#[test]
fn a_view_of_a_handle_is_published_at_the_titles_slot_through_the_facade() {
    let rig = Rig::new();
    let f: &dyn Facade = &rig.front;
    let h = f.hand_out(&in_place(1));
    let view = HandleView {
        handle: h,
        key: ImageViewKey {
            dxgi_format: DXGI,
            view_type: 1,
            base_mip: 0,
            mip_count: LEVELS,
            base_layer: 0,
            layer_count: 1,
            swizzle_mapping: 0x1688,
            usage: crate::vk::ffi::VK_IMAGE_USAGE_SAMPLED_BIT,
            min_lod: 0,
            plane_slice: 0,
        },
        levels: LEVELS,
        // SAFETY: a description of integers only, all 0.
        desc: unsafe { std::mem::zeroed::<ResourceDesc>() },
    };
    let mut slot = [0xFFFF_FFFFu32; 8];
    let at = std::ptr::from_mut(&mut slot) as u64;
    let words = f.publish_view(&view, at).expect("words");
    assert_eq!(slot, words);
    assert_ne!(words[0], 0, "a placeholder's view, numbered");
    assert_eq!(rig.front.views.card().stored.load(Relaxed), 1);
    f.release(h);
    assert_eq!(f.publish_view(&view, at), None, "released");
    let bare = HandleView {
        handle: HANDLE,
        ..view
    };
    assert_eq!(f.publish_view(&bare, at), None);
    assert_eq!(rig.front.views.card().stored.load(Relaxed), 1);
}

#[test]
fn a_blocking_read_of_a_level_not_yet_sent_flushes_the_ops_first() {
    let rig = Rig::new();
    let f = &rig.front;
    let src = source(3);
    let h = f.hand_out_loaded(&Loaded {
        texture: 0x3000,
        desc: [0; 14],
        bytes: &src.tiled,
        row_prefix: 0,
    });
    assert_eq!(f.level(h, 2, 0).unwrap().bytes, src.plain[2]);
    assert_eq!(f.stats().reads_flushed, 1);
    assert_eq!(f.level(h, 0, 0).unwrap().bytes, src.plain[0]);
    assert_eq!(f.stats().reads_flushed, 1);
    f.release(h);
}

pub(super) fn words(
    dimension: u32,
    format: u32,
    side: (u32, u32),
    pieces: u16,
    levels: u16,
) -> Desc {
    let desc = ResourceDesc {
        dimension,
        alignment: 0x1_0000,
        width: u64::from(side.0),
        height: side.1,
        depth_or_array_size: pieces,
        mip_levels: levels,
        format,
        sample_count: 1,
        sample_quality: 0,
        layout: 0,
        flags: 0,
    };
    let mut words: Desc = [0; 14];
    // SAFETY: 56 bytes of a plain description into 56 bytes.
    unsafe {
        words
            .as_mut_ptr()
            .cast::<ResourceDesc>()
            .write_unaligned(desc)
    };
    words
}

#[test]
fn a_descriptions_shape_is_its_host_texture_and_console_layout() {
    let s = shape(&words(3, DXGI, (SIDE, SIDE), 1, LEVELS as u16)).expect("a shape");
    assert_eq!(
        (s.dxgi, s.width, s.height, s.depth, s.levels, s.slices),
        (DXGI, SIDE, SIDE, 1, LEVELS, 1)
    );
    assert!(!s.cube && !s.volume && s.size > 0);
    assert_eq!(s.plain(LEVELS - 1, 0).unwrap().size, 4);
    let (_, layout) = shaped(&words(3, DXGI, (SIDE, SIDE), 1, LEVELS as u16)).unwrap();
    assert_eq!((layout.desc.mips, layout.size), (LEVELS, s.size));
    let cube = shape(&words(3, 71, (128, 128), 6, 8)).expect("a cube");
    assert!(cube.cube && !cube.volume);
    assert_eq!((cube.slices, cube.depth, cube.full.array_layers), (6, 1, 6));
    assert_eq!(
        cube.plain(7, 5).unwrap().size,
        8,
        "a 1x1 level is one BC1 block"
    );
    assert!(!shape(&words(3, 28, (64, 32), 6, 7)).unwrap().cube);
    let v = shape(&words(4, 28, (64, 32), 16, 7)).expect("a volume");
    assert!(v.volume && !v.cube);
    assert_eq!((v.slices, v.depth), (1, 16));
    let p = v.plain(1, 0).unwrap();
    assert_eq!(
        (p.width, p.height, p.depth, p.size),
        (32, 16, 8, 32 * 4 * 16 * 8)
    );
    let line = shape(&words(2, 29, (133, 1), 1, 1)).expect("a 1D texture");
    assert_eq!(line.full.image_type, crate::vk::ffi::VK_IMAGE_TYPE_1D);
    assert_eq!(
        (
            line.width,
            line.height,
            line.depth,
            line.slices,
            line.levels
        ),
        (133, 1, 1, 1, 1)
    );
    assert!(!line.cube && !line.volume);
    assert_eq!(line.plain(0, 0).unwrap().size, 133 * 4);
    let lines = shape(&words(2, 28, (1, 1), 6, 1)).expect("a 1D array");
    assert!(!lines.cube, "six slices of a 1D texture are no cube");
    assert_eq!(
        (lines.slices, lines.full.array_layers, lines.full.height),
        (6, 6, 1)
    );
    assert_eq!(lines.plain(0, 5).unwrap().size, 4);
    let lines = shape(&words(2, 28, (64, 1), 4, 7)).expect("a 1D array");
    assert_eq!((lines.slices, lines.levels), (4, 7));
    assert_eq!(lines.plain(6, 3).unwrap().size, 4);
}

#[test]
fn can_hold_is_true_exactly_where_a_description_has_a_shape() {
    let colour_table = {
        let mut d: Desc = [0; 14];
        d[..10].copy_from_slice(&[2, 0, 0, 0, 133, 0, 1, 0x1_0001, 29, 1]);
        d
    };
    let line = shape(&colour_table).expect("a 1D texture has a shape");
    assert_eq!(line.full.image_type, crate::vk::ffi::VK_IMAGE_TYPE_1D);
    let mut two_samples = words(3, 28, (64, 64), 1, 1);
    two_samples[9] = 2;
    let mut descs = Vec::new();
    for (what, d, held) in [
        ("a 1D colour table", colour_table, true),
        ("DXGI 121", words(3, 121, (64, 64), 1, 1), false),
        ("two samples", two_samples, false),
        ("a buffer", words(1, 0, (4096, 1), 1, 1), false),
    ] {
        assert_eq!(can_hold(&d), held, "{what}: {:?}", shape(&d));
        descs.push(d);
    }
    for dimension in 0..=5 {
        descs.push(words(dimension, 28, (64, 64), 1, 1));
    }
    for format in [0, 2, 28, 29, 40, 61, 71, 77, 98, 121, 122, 123, 124, 200] {
        descs.push(words(3, format, (64, 64), 1, 7));
    }
    for (side, pieces, levels) in [
        ((128, 128), 6, 7),
        ((64, 32), 6, 1),
        ((100, 36), 4, 1),
        ((133, 1), 1, 1),
        ((0, 64), 1, 1),
        ((64, 0), 1, 1),
        ((64, 64), 0, 1),
        ((64, 64), 1, 0),
    ] {
        descs.push(words(3, 28, side, pieces, levels));
    }
    let mut sampled = words(3, 28, (64, 64), 1, 1);
    sampled[9] = 4;
    descs.push(sampled);
    let (mut held, mut not) = (0, 0);
    for d in &descs {
        let shaped = shape(d);
        assert_eq!(can_hold(d), shaped.is_ok(), "{d:?}: {shaped:?}");
        if shaped.is_ok() {
            held += 1
        } else {
            not += 1
        }
    }
    assert!(held > 0 && not > 0, "both answers met: {held} held, {not} not");
}

#[test]
fn a_shapes_plain_levels_are_the_titles_measures() {
    for (dxgi, (w, h), level, measures) in [
        (28, (64, 64), 0, (256, 64, 16_384)),
        (28, (64, 64), 3, (32, 8, 256)),
        (71, (6, 6), 0, (16, 2, 32)),
        (71, (6, 6), 1, (8, 1, 8)),
        (77, (100, 36), 0, (400, 9, 3600)),
        (77, (100, 36), 2, (112, 3, 336)),
        (98, (2048, 512), 0, (8192, 128, 1_048_576)),
        (98, (2048, 512), 11, (16, 1, 16)),
    ] {
        let levels = 32 - u32::max(w, h).leading_zeros();
        let s = shape(&words(3, dxgi, (w, h), 1, levels as u16)).expect("a shape");
        let p = s.plain(level, 0).unwrap();
        let (row, rows, size) = measures;
        assert_eq!(
            (p.row_pitch, p.rows, p.slice_pitch, p.size),
            (row, rows, size, size),
            "format {dxgi} {w}x{h} level {level}"
        );
    }
}

#[test]
fn an_in_place_range_has_the_full_layout_from_level_0() {
    let desc = words(3, DXGI, (SIDE, SIDE), 1, LEVELS as u16);
    let mut range = Range {
        desc,
        ..in_place(1)
    };
    let rs = range_shape(&range).expect("a shape");
    assert_eq!((rs.shift, rs.shape.levels), (0, LEVELS));
    let full_size = rs.layout.size;
    range.first = 3;
    assert_eq!(range_shape(&range).expect("a shape").shift, 0);
    range.kind = Kind::Whole;
    let whole = range_shape(&range).expect("a whole range");
    assert_eq!((whole.shift, whole.layout.size), (0, full_size));
    range.shifted = true;
    let shifted = range_shape(&range).expect("a whole range viewed shifted");
    assert_eq!(shifted.shift, 3);
    assert_eq!(
        (shifted.layout.desc.mips, shifted.layout.desc.width),
        (LEVELS - 3, SIDE >> 3)
    );
    assert_eq!(
        shifted.shape.levels, LEVELS,
        "the shape is the full texture's"
    );
    range.first = LEVELS;
    assert!(matches!(range_shape(&range), Err(ShapeError::Layout(_))));
}

#[test]
fn a_title_range_is_shaped_by_its_description_and_read_back() {
    let rig = Rig::with(range_shape);
    let f = &rig.front;
    for (dimension, dxgi, element_bytes, block, width, height, slices, levels) in [
        (3u32, 28u32, 4u32, 1u32, 64u32, 64u32, 1u16, 7u32),
        (3, 71, 8, 4, 16, 16, 1, 5),
        (2, 29, 4, 1, 133, 1, 1, 1),
        (2, 28, 4, 1, 16, 1, 4, 5),
    ] {
        let range = Range {
            desc: words(dimension, dxgi, (width, height), slices, levels as u16),
            levels,
            ..in_place(1)
        };
        let rs = range_shape(&range).expect("a shape");
        let layout = &rs.layout;
        let mut tiled = vec![0u8; layout.size as usize];
        let mut plain = Vec::new();
        for level in 0..levels {
            let m = &layout.mips[level as usize];
            let row = (m.width * element_bytes) as usize;
            let mut images = Vec::new();
            for slice in 0..u32::from(slices) {
                let seed = u64::from(dimension * 100_000 + dxgi * 1000 + level * 10 + slice);
                let image = bytes(seed, row * m.height as usize);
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
                images.push(image);
            }
            plain.push(images);
        }
        let range = Range {
            size: layout.size,
            ..range
        };
        let h = f.hand_out(&range);
        let at = f.read_into(h, 0, layout.size) as usize;
        rig.land(at, &tiled);
        f.issued(h);
        rig.send();
        assert!(
            f.model.shown(h).is_some(),
            "dimension {dimension} format {dxgi}: shown"
        );
        for level in 0..levels {
            for slice in 0..u32::from(slices) {
                let p = f.try_level(h, level, slice).unwrap().expect("sent");
                assert_eq!(p.layout.block, block);
                assert_eq!(
                    p.bytes, plain[level as usize][slice as usize],
                    "dimension {dimension} format {dxgi} level {level} slice {slice}"
                );
            }
        }
        f.release(h);
    }
    let h = f.hand_out(&Range {
        desc: words(3, 121, (64, 64), 1, 7),
        ..in_place(1)
    });
    assert!(f.model.shown(h).is_none());
    let s = f.stats();
    assert_eq!((s.no_texture, s.formats_121_124), ([1, 0], 1));
    assert_eq!(s.premises, [0; 7]);
    f.release(h);
    assert_eq!(f.stats().hosts.made, f.stats().hosts.destroyed);
}

#[test]
fn a_resource_object_at_a_loaded_handle_is_answered_with_its_title_memory() {
    let rig = Rig::new();
    let f: &dyn Facade = &rig.front;
    let src = source(4);
    let loaded = f.hand_out_loaded(&Loaded {
        texture: 0x4000,
        desc: [0; 14],
        bytes: &src.tiled,
        row_prefix: 0,
    });
    let memory = src.tiled.as_ptr() as u64;
    assert_eq!(f.at_handle(loaded), AtHandle::Loaded { memory });
    assert_eq!(f.at_handle(loaded), AtHandle::Loaded { memory });
    let s = f.stats();
    assert_eq!(s.objects_at_loaded, 2);
    assert!(s.line().contains(" objects_at_loaded=2 "));
    assert_eq!(s.premises, [0; 7]);
    assert_eq!(f.model().kind(loaded), Some(Kind::Loaded));
    f.release(loaded);
    assert_eq!(f.at_handle(loaded), AtHandle::Dead);
    assert_eq!(f.stats().objects_at_loaded, 2);
    let bare = f.hand_out_loaded(&Loaded {
        texture: 0x5000,
        desc: [0; 14],
        bytes: &[],
        row_prefix: 0,
    });
    assert_eq!(f.at_handle(bare), AtHandle::Refused);
    let s = f.stats();
    assert_eq!(s.objects_at_loaded, 2);
    assert_eq!(s.premises[Premise::OtherKind as usize], 1);
    f.release(bare);
}

#[test]
fn a_named_handle_released_and_handed_out_again_takes_the_kept_texture() {
    const CONTENT: Content = Content { name_hash: 0x73 };
    let rig = Rig::new();
    let f = &rig.front;
    f.keep(512 << 20, true, |_| {
        Some(Room {
            target: 8 << 30,
            ..Room::default()
        })
    });
    let src = source(5);
    let h1 = f.hand_out_named(&in_place(1), CONTENT);
    assert!(f.wants_reads(h1), "nothing kept yet: it reads");
    let at = f.read_into(h1, 0, src.tiled.len() as u64) as usize;
    rig.land(at, &src.tiled);
    f.issued(h1);
    rig.send();
    assert_eq!(f.model.shown(h1).map(|(first, _)| first), Some(0));
    f.release(h1);
    let k = f.stats().kept.expect("kept textures on");
    assert_eq!((k.entered, k.kept), (1, 1), "its texture is kept");
    let made = f.stats().hosts.made;

    let h2 = f.hand_out_named(&in_place(1), CONTENT);
    assert_ne!(h2, HANDLE);
    assert!(!f.wants_reads(h2), "answered by the store: no read");
    f.issued(h2);
    rig.send();
    assert_eq!(f.model.shown(h2).map(|(first, _)| first), Some(0));
    for level in 0..LEVELS {
        let plain = f.try_level(h2, level, 0).unwrap().expect("sent");
        assert_eq!(plain.bytes, src.plain[level as usize], "level {level}");
    }
    let s = f.stats();
    let k = s.kept.expect("kept textures on");
    assert_eq!((k.from_kept, k.kept), (1, 0));
    assert_eq!(s.hosts.made, made, "no texture made for it");
    assert_eq!(s.hosts.uploads, 1, "one upload: the first handle's");
    assert_eq!(s.reads_asked, 1);
    assert!(s.line().contains(" kept_from_kept=1 "), "{}", s.line());
    f.release(h2);
    eprintln!("streamed facade: {}", s.line());

    let off = Rig::new();
    let h = off.front.hand_out_named(&in_place(1), CONTENT);
    assert!(off.front.wants_reads(h));
    assert_eq!(off.front.stats().kept, None);
    assert!(off.front.stats().line().contains(" kept=off "));
    off.front.release(h);
}
