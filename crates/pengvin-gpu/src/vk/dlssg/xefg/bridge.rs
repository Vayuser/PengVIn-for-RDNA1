use super::{
    programs::{Kernel, library},
    *,
};
use std::{ptr::null_mut, sync::atomic::AtomicU32};

type Obj = *mut Object;
const FAIL: i32 = 0x80004001u32 as i32;

#[derive(Default, Clone, Copy)]
#[repr(C)]
struct Desc {
    dimension: u32,
    alignment: u64,
    width: u64,
    height: u32,
    layers: u16,
    mips: u16,
    format: u32,
    samples: u32,
    quality: u32,
    layout: u32,
    flags: u32,
}

#[derive(Default)]
pub(super) struct Tensor {
    pub size: [u32; 2],
    pub layers: u32,
    pub format: u32,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct View {
    pub index: usize,
    pub array: bool,
}

pub(super) enum Op {
    Clear(usize),
    Run(Box<Dispatch>),
}

pub(super) struct Dispatch {
    pub kernel: Arc<Kernel>,
    pub groups: [u32; 3],
    pub views: smallvec::SmallVec<[View; 17]>,
    pub push: [u32; 64],
}

#[derive(Default)]
struct Data {
    tensors: Vec<Tensor>,
    views: Vec<usize>,
    ops: Vec<Op>,
    recycled: Vec<Op>,
    failed: bool,
}

#[repr(C)]
struct Object {
    table: *const *const (),
    refs: AtomicU32,
    device: Obj,
    data: Arc<Mutex<Data>>,
    desc: Desc,
    index: usize,
    kernel: Option<Arc<Kernel>>,
    upload: Vec<u8>,
    tables: [usize; 16],
    push: [u32; 64],
    fence: u64,
}

#[repr(transparent)]
struct Methods([*const (); 64]);
unsafe impl Sync for Methods {}

macro_rules! methods {
    ($($slot:literal: $function:ident),* $(,)?) => {{
        static VTABLE: Methods = {
            let mut a = [unsupported as *const (); 64];
            a[0] = query as _;
            a[1] = add as _;
            a[2] = release as _;
            a[6] = ok as _;
            a[7] = device as _;
            $(a[$slot] = $function as _;)*
            Methods(a)
        };
        VTABLE.0.as_ptr()
    }};
}

fn make(table: *const *const (), device: Obj) -> Obj {
    let data = if device.is_null() {
        Arc::new(Mutex::new(Data::default()))
    } else {
        unsafe { (*device).data.clone() }
    };
    Box::into_raw(Box::new(Object {
        table,
        refs: AtomicU32::new(1),
        device,
        data,
        desc: Desc::default(),
        index: 0,
        kernel: None,
        upload: Vec::new(),
        tables: [0; 16],
        push: [0; 64],
        fence: 0,
    }))
}

unsafe extern "win64" fn query(_: Obj, _: usize, out: *mut Obj) -> i32 {
    unsafe { *out = null_mut() };
    0x80004002u32 as i32
}
unsafe extern "win64" fn add(o: Obj) -> u32 {
    unsafe { (*o).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}
unsafe extern "win64" fn release(o: Obj) -> u32 {
    let left = unsafe { (*o).refs.fetch_sub(1, Ordering::AcqRel) } - 1;
    if left == 0 {
        unsafe { drop(Box::from_raw(o)) }
    }
    left
}
unsafe extern "win64" fn device(o: Obj, _: usize, d: *mut Obj) -> i32 {
    unsafe {
        if d.is_null() {
            return FAIL;
        }
        *d = (*o).device;
        if (*d).is_null() {
            return FAIL;
        }
        add(*d);
    }
    0
}
extern "win64" fn unsupported() -> i32 {
    FAIL
}
extern "win64" fn ok() -> i32 {
    0
}
extern "win64" fn one() -> u32 {
    1
}

static PCI: AtomicU64 = AtomicU64::new(0);

unsafe extern "win64" fn factory(iid: *const u32, out: *mut Obj) -> i32 {
    if iid.is_null() || out.is_null() || unsafe { *iid } != 0x1bc6ea02 {
        return FAIL;
    }
    unsafe { *out = make(methods!(7: adapter, 12: adapter, 26: by_luid), null_mut()) };
    0
}
unsafe extern "win64" fn by_luid(o: Obj, _: u64, _: usize, out: *mut Obj) -> i32 {
    unsafe { adapter(o, 0, out) }
}
unsafe extern "win64" fn adapter(_: Obj, index: u32, out: *mut Obj) -> i32 {
    if index != 0 {
        return 0x887a0002u32 as i32;
    }
    unsafe {
        *out = make(
            methods!(8: adapter_desc, 10: adapter_desc, 11: adapter_desc),
            null_mut(),
        )
    };
    0
}
unsafe extern "win64" fn adapter_desc(_: Obj, out: *mut u32) -> i32 {
    let pci = PCI.load(Ordering::Acquire);
    unsafe {
        out.write_bytes(0, 76);
        *out.add(64) = pci as u32;
        *out.add(65) = (pci >> 32) as u32;
        *out.add(74) = 1;
    }
    0
}
unsafe extern "win64" fn luid(_: Obj, out: *mut u64) -> *mut u64 {
    unsafe { *out = 1 };
    out
}
unsafe extern "win64" fn feature(_: Obj, id: u32, a: *mut u32, n: u32) -> i32 {
    match (id, n) {
        (0, 60) => unsafe {
            a.write_bytes(0, 15);
            *a.add(2) = 2;
            *a.add(4) = 3;
            *a.add(6) = 1;
            *a.add(9) = 40;
            *a.add(14) = 2;
        },
        (7, 4) => unsafe { *a = (*a).min(0x66) },
        _ => return FAIL,
    }
    0
}
unsafe extern "win64" fn heap(dev: Obj, desc: *const u32, _: usize, out: *mut Obj) -> i32 {
    let n = unsafe { *desc.add(1) } as usize;
    if n > 65536 {
        return FAIL;
    }
    let o = make(methods!(9: start, 10: start), dev);
    let mut data = unsafe { (*dev).data.lock() }.unwrap_or_else(|e| e.into_inner());
    let base = data.views.len();
    data.views.resize(base + n, 0);
    unsafe {
        (*o).index = base;
        *out = o;
    }
    0
}
unsafe extern "win64" fn start(o: Obj, out: *mut usize) -> *mut usize {
    unsafe { *out = (*o).index };
    out
}
unsafe extern "win64" fn root(
    dev: Obj,
    _: u32,
    _: usize,
    _: usize,
    _: usize,
    out: *mut Obj,
) -> i32 {
    unsafe { *out = make(methods!(), dev) };
    0
}
unsafe extern "win64" fn pipeline(dev: Obj, desc: *const usize, _: usize, out: *mut Obj) -> i32 {
    let (bytes, len) = unsafe { (*desc.add(1) as *const u8, *desc.add(2)) };
    if bytes.is_null() || len == 0 || len > isize::MAX as usize {
        return FAIL;
    }
    let code = unsafe { std::slice::from_raw_parts(bytes, len) };
    let Some(kernel) = Kernel::new(code) else {
        tracing::error!(bytes = code.len(), "XeFG: no matching Vulkan kernel");
        return FAIL;
    };
    let o = make(methods!(), dev);
    unsafe {
        (*o).kernel = Some(Arc::new(kernel));
        *out = o
    };
    0
}
unsafe extern "win64" fn signature(o: Obj, d: *mut Desc) -> *mut Desc {
    unsafe { *d = (*o).desc };
    d
}
unsafe extern "win64" fn map(o: Obj, _: u32, _: usize, out: *mut *mut u8) -> i32 {
    let n = unsafe { (*o).desc.width };
    if n > 16 << 20 {
        return FAIL;
    }
    unsafe {
        (*o).upload.resize(n as usize, 0);
        *out = (*o).upload.as_mut_ptr()
    };
    0
}
unsafe extern "win64" fn address(o: Obj) -> usize {
    unsafe { (*o).index << 32 }
}
fn tensor(dev: Obj, d: Desc, index: usize) -> Obj {
    let o = make(methods!(8: map, 9: ok, 10: signature, 11: address), dev);
    unsafe {
        (*o).index = index;
        (*o).desc = d
    };
    o
}
unsafe extern "win64" fn resource(
    dev: Obj,
    _: usize,
    _: usize,
    desc: *const Desc,
    _: u32,
    _: usize,
    _: usize,
    out: *mut Obj,
) -> i32 {
    let d = unsafe { desc.read_unaligned() };
    if !matches!(d.dimension, 1 | 3) || d.width > u32::MAX as u64 || d.mips != 1 {
        return FAIL;
    }
    let mut data = unsafe { (*dev).data.lock() }.unwrap_or_else(|e| e.into_inner());
    let index = data.tensors.len();
    data.tensors.push(Tensor {
        size: [d.width as u32, d.height],
        layers: d.layers as u32,
        format: d.format,
        data: vec![],
    });
    unsafe { *out = tensor(dev, d, index) };
    0
}
unsafe extern "win64" fn allocation(
    _: Obj,
    out: *mut u64,
    _: u32,
    count: u32,
    d: *const Desc,
) -> *mut u64 {
    let size = (0..count)
        .map(|i| {
            let d = unsafe { d.add(i as usize).read_unaligned() };
            let texel = if d.dimension == 1 { 1 } else { 16 };
            (d.width * d.height as u64 * d.layers as u64 * texel).next_multiple_of(65536)
        })
        .sum();
    unsafe {
        *out = size;
        *out.add(1) = 65536
    };
    out
}
unsafe extern "win64" fn placeholder(dev: Obj, _: usize, _: usize, out: *mut Obj) -> i32 {
    unsafe { *out = make(methods!(8: ok), dev) };
    0
}
unsafe extern "win64" fn view(dev: Obj, res: Obj, _: *const u32, dest: usize) {
    let mut data = unsafe { (*dev).data.lock() }.unwrap_or_else(|e| e.into_inner());
    if let Some(slot) = data.views.get_mut(dest) {
        *slot = if res.is_null() {
            0
        } else {
            unsafe { (*res).index }
        };
    } else {
        data.failed = true
    }
}
unsafe extern "win64" fn writable(o: Obj, res: Obj, _: Obj, d: *const u32, dest: usize) {
    unsafe { view(o, res, d, dest) }
}
unsafe extern "win64" fn uniform(dev: Obj, a: *const u64, dest: usize) {
    let mut data = unsafe { (*dev).data.lock() }.unwrap_or_else(|e| e.into_inner());
    let address = unsafe { *a };
    if address as u32 != 0 {
        data.failed = true;
        return;
    }
    if let Some(slot) = data.views.get_mut(dest) {
        *slot = (address >> 32) as usize;
    } else {
        data.failed = true
    }
}
unsafe extern "win64" fn copy_views(dev: Obj, n: u32, d: usize, s: usize, _: u32) {
    let mut data = unsafe { (*dev).data.lock() }.unwrap_or_else(|e| e.into_inner());
    let n = n as usize;
    if d.max(s).saturating_add(n) <= data.views.len() {
        data.views.copy_within(s..s + n, d)
    } else {
        data.failed = true
    }
}
unsafe extern "win64" fn queue(dev: Obj, _: usize, _: usize, out: *mut Obj) -> i32 {
    unsafe { *out = make(methods!(10: ok, 14: signal), dev) };
    0
}
unsafe extern "win64" fn fence(dev: Obj, v: u64, _: u32, _: usize, out: *mut Obj) -> i32 {
    let o = make(methods!(8: value, 10: set), dev);
    unsafe {
        (*o).fence = v;
        *out = o
    };
    0
}
unsafe extern "win64" fn value(o: Obj) -> u64 {
    unsafe { (*o).fence }
}
unsafe extern "win64" fn set(o: Obj, v: u64) -> i32 {
    unsafe { (*o).fence = v };
    0
}
unsafe extern "win64" fn signal(_: Obj, o: Obj, v: u64) -> i32 {
    unsafe { set(o, v) }
}
unsafe extern "win64" fn commands(
    dev: Obj,
    _: u32,
    _: u32,
    _: Obj,
    _: Obj,
    _: usize,
    out: *mut Obj,
) -> i32 {
    unsafe { *out = list(dev) };
    0
}
fn list(dev: Obj) -> Obj {
    make(
        methods!(
            8: ok,
            9: ok,
            10: ok,
            14: dispatch,
            15: buffer,
            16: texture,
            25: bind,
            26: ok,
            28: ok,
            29: reset,
            31: table,
            33: constant,
            35: constants,
            49: clear,
            56: ok,
            57: ok,
            58: ok,
        ),
        dev,
    )
}
unsafe extern "win64" fn reset(o: Obj, _: Obj) {
    unsafe {
        (*o).push.fill(0);
        (*o).tables.fill(0)
    }
}
unsafe extern "win64" fn table(o: Obj, i: u32, at: usize) {
    if i < 16 {
        unsafe { (*o).tables[i as usize] = at }
    }
}
unsafe extern "win64" fn constant(o: Obj, _: u32, v: u32, at: u32) {
    if at < 64 {
        unsafe { (*o).push[at as usize] = v }
    }
}
unsafe extern "win64" fn constants(o: Obj, _: u32, n: u32, src: *const u32, at: u32) {
    if n != 0 && !src.is_null() && n.saturating_add(at) <= 64 {
        unsafe {
            std::ptr::copy_nonoverlapping(
                src.cast::<u8>(),
                (*o).push.as_mut_ptr().add(at as usize).cast::<u8>(),
                n as usize * 4,
            )
        }
    }
}
unsafe extern "win64" fn bind(o: Obj, p: Obj) {
    unsafe { (*o).kernel = (*p).kernel.clone() }
}
unsafe extern "win64" fn dispatch(o: Obj, x: u32, y: u32, z: u32) {
    let o = unsafe { &*o };
    let mut data = o.data.lock().unwrap_or_else(|e| e.into_inner());
    let Some(kernel) = o.kernel.clone() else {
        data.failed = true;
        return;
    };
    let mut views = smallvec::SmallVec::new();
    for &(table, slot, array) in &kernel.slots {
        let Some(v) = o.tables.get(table).and_then(|b| data.views.get(b + slot)) else {
            data.failed = true;
            return;
        };
        views.push(View { index: *v, array });
    }
    let dispatch = Dispatch {
        kernel,
        groups: [x, y, z],
        views,
        push: o.push,
    };
    let op = if let Some(Op::Run(mut reused)) = data.recycled.pop() {
        *reused = dispatch;
        reused
    } else {
        Box::new(dispatch)
    };
    data.ops.push(Op::Run(op));
}
unsafe extern "win64" fn clear(
    o: Obj,
    _: usize,
    _: usize,
    res: Obj,
    v: *const u32,
    _: u32,
    _: usize,
) {
    let mut data = unsafe { (*o).data.lock() }.unwrap_or_else(|e| e.into_inner());
    if unsafe { *v } != 0 {
        data.failed = true
    } else {
        data.ops.push(Op::Clear(unsafe { (*res).index }))
    }
}
unsafe extern "win64" fn buffer(o: Obj, dst: Obj, d: usize, src: Obj, s: usize, n: usize) {
    let mut data = unsafe { (*o).data.lock() }.unwrap_or_else(|e| e.into_inner());
    let bytes = unsafe { &(*src).upload };
    if d != 0 || s.saturating_add(n) > bytes.len() {
        data.failed = true;
        return;
    }
    let Some(target) = data.tensors.get_mut(unsafe { (*dst).index }) else {
        data.failed = true;
        return;
    };
    target.data = bytes[s..s + n].to_vec();
}
unsafe extern "win64" fn texture(
    o: Obj,
    d: *const Obj,
    _: u32,
    _: u32,
    _: u32,
    s: *const Obj,
    _: usize,
) {
    let mut data = unsafe { (*o).data.lock() }.unwrap_or_else(|e| e.into_inner());
    let Some(target) = data.tensors.get_mut(unsafe { (**d).index }) else {
        data.failed = true;
        return;
    };
    let bytes = unsafe { &(**s).upload };
    if target.size != [32, 32] || target.format != 61 || bytes.len() != 8192 {
        data.failed = true;
        return;
    }
    target.data = bytes
        .as_chunks::<256>()
        .0
        .iter()
        .flat_map(|row| &row[..32])
        .copied()
        .collect();
}
unsafe extern "win64" fn footprints(
    _: Obj,
    d: *const Desc,
    _: u32,
    _: u32,
    base: u64,
    lay: *mut u32,
    rows: *mut u32,
    line: *mut u64,
    total: *mut u64,
) {
    let d = unsafe { d.read_unaligned() };
    let w = d.width as u32;
    let pitch = w.next_multiple_of(256);
    unsafe {
        if !lay.is_null() {
            std::ptr::copy_nonoverlapping(
                [
                    base as u32,
                    (base >> 32) as u32,
                    d.format,
                    w,
                    d.height,
                    1,
                    pitch,
                ]
                .as_ptr(),
                lay,
                7,
            )
        }
        if !rows.is_null() {
            *rows = d.height
        }
        if !line.is_null() {
            *line = d.width
        }
        if !total.is_null() {
            *total = base + (d.height * pitch) as u64
        }
    }
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Region {
    resource: Obj,
    origin: [u32; 2],
    size: [u32; 2],
}
#[repr(C)]
struct Frame {
    color: Region,
    depth: Region,
    motion: Region,
    ui: Region,
    scene: Region,
    view: M4,
    projection: M4,
    size: [f32; 2],
    jitter: [f32; 2],
    scale: [f32; 2],
    reserved: [u32; 2],
}
#[repr(C)]
struct Execute {
    pair: [Frame; 2],
    outputs: *const Obj,
    bases: *const [u32; 2],
    count: u32,
    reserved: [u32; 7],
}
const _: () =
    assert!(size_of::<Desc>() == 56 && size_of::<Frame>() == 280 && size_of::<Execute>() == 608);

pub(super) struct Model {
    handle: usize,
    device: Obj,
    list: Obj,
    external: [Obj; 7],
    size: [u32; 2],
    render: [u32; 2],
    execute: unsafe extern "win64" fn(usize, Obj, *const Execute) -> i32,
    destroy: unsafe extern "win64" fn(usize) -> i32,
}

impl Model {
    pub fn new(
        pci: [u32; 2],
        size: [u32; 2],
        render: [u32; 2],
        format: u32,
        flags: u32,
    ) -> Result<Self, String> {
        let base = library().ok_or("XeFG not loaded")?.base;
        PCI.store(pci[0] as u64 | ((pci[1] as u64) << 32), Ordering::Release);
        let dev = make(
            methods!(
                7: one,
                8: queue,
                9: placeholder,
                11: pipeline,
                12: commands,
                13: feature,
                14: heap,
                15: one,
                16: root,
                17: uniform,
                18: view,
                19: writable,
                24: copy_views,
                25: allocation,
                27: resource,
                28: placeholder,
                29: resource,
                36: fence,
                37: ok,
                38: footprints,
                43: luid,
            ),
            null_mut(),
        );
        {
            let mut data = unsafe { (*dev).data.lock() }.unwrap_or_else(|e| e.into_inner());
            data.views.push(0);
            data.tensors.resize_with(8, Tensor::default);
        }
        let external = std::array::from_fn(|i| {
            let (s, fmt) = match i % 3 {
                0 => (size, format),
                1 => (render, 41),
                _ => (render, 34),
            };
            tensor(
                dev,
                Desc {
                    dimension: 3,
                    width: s[0] as u64,
                    height: s[1],
                    layers: 1,
                    mips: 1,
                    format: fmt,
                    samples: 1,
                    flags: 4,
                    ..Default::default()
                },
                i + 1,
            )
        });
        let mut model = Self {
            handle: 0,
            device: dev,
            list: list(dev),
            external,
            size,
            render,
            execute: unsafe {
                std::mem::transmute::<
                    usize,
                    unsafe extern "win64" fn(usize, Obj, *const Execute) -> i32,
                >(base + 0x185800)
            },
            destroy: unsafe {
                std::mem::transmute::<usize, unsafe extern "win64" fn(usize) -> i32>(
                    base + 0x1874c0,
                )
            },
        };
        let create: unsafe extern "win64" fn(Obj, *mut usize) -> i32 =
            unsafe { std::mem::transmute(base + 0x1853b0) };
        let mut handle = 0;
        let code = unsafe { create(dev, &mut handle) };
        if code != 0 || handle == 0 {
            return Err(format!("XeFG: create {code}"));
        }
        model.handle = handle;
        let init: unsafe extern "win64" fn(usize, *const u32) -> i32 =
            unsafe { std::mem::transmute(base + 0x1871c0) };
        let mut desc = [0u32; 20];
        desc[..7].copy_from_slice(&[size[0], size[1], format, flags, 1, 1, 1]);
        desc[18] = 1;
        let code = unsafe { init(handle, desc.as_ptr()) };
        if code != 0 {
            return Err(format!("XeFG: init {code}"));
        }
        Ok(model)
    }
    fn frame(&self, base: usize, v: &Prepare) -> Frame {
        let input = |index: usize, size| Region {
            resource: self.external[base + index],
            origin: [0; 2],
            size,
        };
        let flags = v.upscaler_flags;
        let (fov, near, far) =
            if v.fov > 0.0001 && v.fov < 3.13 && v.near > 0. && v.far > 0. && v.near != v.far {
                (v.fov, v.near, v.far)
            } else {
                (std::f32::consts::FRAC_PI_3, 0.1, 10000.)
            };
        let size = self.size.map(|n| n as f32);
        let projection = view_to_clip(
            fov,
            size[0] / size[1],
            near.min(far),
            near.max(far),
            flags & FFX_DEPTH_INVERTED != 0,
            flags & FFX_DEPTH_INFINITE != 0,
        );
        Frame {
            color: input(0, self.size),
            depth: input(1, self.render),
            motion: input(2, self.render),
            ui: Region::default(),
            scene: Region::default(),
            view: IDENTITY,
            projection,
            size,
            jitter: v.jitter,
            scale: v.motion_scale,
            reserved: [0; 2],
        }
    }
    pub fn recycle(&mut self, mut ops: Vec<Op>) {
        let mut data = unsafe { (*self.device).data.lock() }.unwrap_or_else(|e| e.into_inner());
        data.recycled
            .extend(ops.drain(..).filter(|op| matches!(op, Op::Run(_))));
        data.ops = ops;
    }
    pub fn run(
        &mut self,
        before: &Prepare,
        current: &Prepare,
    ) -> Result<(Vec<Op>, Vec<Tensor>), String> {
        let args = Execute {
            pair: [self.frame(0, before), self.frame(3, current)],
            outputs: &self.external[6],
            bases: &[0; 2],
            count: 1,
            reserved: [0; 7],
        };
        let code = unsafe { (self.execute)(self.handle, self.list, &args) };
        let mut data = unsafe { (*self.device).data.lock() }.unwrap_or_else(|e| e.into_inner());
        if code != 0 || data.failed || data.ops.is_empty() {
            return Err(format!("XeFG: invalid dispatch ({code})"));
        }
        let tensors = if data.tensors.len() > 8 {
            data.tensors.split_off(8)
        } else {
            vec![]
        };
        Ok((std::mem::take(&mut data.ops), tensors))
    }
}
impl Drop for Model {
    fn drop(&mut self) {
        unsafe {
            if self.handle != 0 {
                (self.destroy)(self.handle);
            }
            for o in self.external {
                release(o);
            }
            release(self.list);
            release(self.device);
        }
    }
}
pub fn factory_address() -> usize {
    factory as *const () as usize
}
