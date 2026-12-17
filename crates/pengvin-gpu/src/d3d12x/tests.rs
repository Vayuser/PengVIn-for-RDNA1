
use crate::d3d12x::{barriers, fence, heap, list, queue, textures, views};
use crate::device;
use crate::object::{HRESULT, Iid, S_OK, This, guid, slot};
use crate::resource::{self, ResourceDesc};
use crate::root::{
    self, Desc as RootDesc, DescriptorRange, RootConstants, RootDescriptor, RootDescriptorTable,
    RootParameter, RootParameterPayload,
};

const FENCE_IID: Iid = guid(
    0x0a753dcf,
    0xc4d8,
    0x4b91,
    [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
);
const QUEUE_IID: Iid = guid(
    0x0ec870a6,
    0x5d7e,
    0x4c22,
    [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
);
const ALLOCATOR_IID: Iid = guid(
    0x6102dee4,
    0xaf59,
    0x4b09,
    [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
);
const LIST_IID: Iid = guid(
    0x7116d91c,
    0xe7e4,
    0x47ce,
    [0xb8, 0xc6, 0xec, 0x81, 0x68, 0xf4, 0x37, 0xe5],
);
const DESC_HEAP_IID: Iid = guid(
    0x8efb471d,
    0x616c,
    0x4f49,
    [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
);
const ROOT_SIG_IID: Iid = guid(
    0xc54a6b66,
    0x72df,
    0x4ee8,
    [0x8b, 0xe5, 0xa9, 0x46, 0xa1, 0x42, 0x92, 0x14],
);
const RESOURCE_IID: Iid = guid(
    0x696442be,
    0xa72e,
    0x4059,
    [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad],
);
fn release_com(obj: This) -> u32 {
    slot::<extern "win64" fn(This) -> u32>(obj, 0x10)(obj)
}

fn watcher_lets_go(f: This) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while crate::object::refs(f) > 1 {
        assert!(
            std::time::Instant::now() < deadline,
            "the fence watcher kept its reference"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(crate::object::refs(f), 1);
}

fn make_buffer_resource(va: u64, size: u64) -> This {
    let desc = ResourceDesc {
        dimension: 1,
        alignment: 0,
        width: size,
        height: 1,
        depth_or_array_size: 1,
        mip_levels: 1,
        format: 0,
        sample_count: 1,
        sample_quality: 0,
        layout: 1,
        flags: 0,
    };
    let mut out = std::ptr::null();
    let hr = resource::create_at_address(
        device::device(),
        va,
        &desc,
        0,
        std::ptr::null(),
        &RESOURCE_IID,
        &mut out,
    );
    assert_eq!(hr, S_OK);
    out
}

fn make_texture_resource(va: u64, width: u64, height: u32, format: u32, flags: u32) -> This {
    make_resource(va, width, height, format, flags, 3, 1)
}

fn make_resource(va: u64, width: u64, height: u32, format: u32, flags: u32, dimension: u32, depth: u16) -> This {
    let desc = ResourceDesc {
        dimension,
        alignment: 0,
        width,
        height,
        depth_or_array_size: depth,
        mip_levels: 1,
        format,
        sample_count: 1,
        sample_quality: 0,
        layout: 0,
        flags,
    };
    let mut out = std::ptr::null();
    let hr = resource::create_at_address(
        device::device(),
        va,
        &desc,
        0,
        std::ptr::null(),
        &RESOURCE_IID,
        &mut out,
    );
    assert_eq!(hr, S_OK);
    out
}

#[test]
fn out_of_line_device_and_command_list_headers() {
    let dev = device::device();
    assert_eq!(unsafe { dev.cast::<u8>().add(0x18).read() }, 1);

    let create_alloc =
        slot::<extern "win64" fn(This, u32, *const Iid, *mut This) -> HRESULT>(dev, 9 * 8);
    let mut alloc = std::ptr::null();
    assert_eq!(create_alloc(dev, 0, &ALLOCATOR_IID, &mut alloc), S_OK);
    assert!(!alloc.is_null());

    let create_list = slot::<
        extern "win64" fn(This, u32, u32, This, This, *const Iid, *mut This) -> HRESULT,
    >(dev, 12 * 8);
    let mut cmd_list = std::ptr::null();
    assert_eq!(
        create_list(dev, 0, 0, alloc, std::ptr::null(), &LIST_IID, &mut cmd_list),
        S_OK
    );
    assert!(!cmd_list.is_null());

    let put = unsafe { cmd_list.cast::<u8>().add(0x18).cast::<usize>().read() };
    let limit = unsafe { cmd_list.cast::<u8>().add(0x20).cast::<usize>().read() };
    assert_eq!(put, 0, "CommandList.put must stay 0 for out-of-line mode");
    assert_eq!(limit, 0, "CommandList.limit must stay 0 for out-of-line mode");

    let close = slot::<extern "win64" fn(This) -> HRESULT>(cmd_list, 9 * 8);
    assert_eq!(close(cmd_list), S_OK);

    let reset_alloc = slot::<extern "win64" fn(This) -> HRESULT>(alloc, 8 * 8);
    assert_eq!(reset_alloc(alloc), S_OK);

    assert_eq!(release_com(cmd_list), 0);
    assert_eq!(release_com(alloc), 0);
}

#[test]
fn unified_descriptor_heaps_and_views_32b_16b_copy() {
    let dev = device::device();
    let inc = slot::<extern "win64" fn(This, u32) -> u32>(dev, 15 * 8);
    assert_eq!(inc(dev, 0), 32, "CBV_SRV_UAV stride must be 32B");
    assert_eq!(inc(dev, 1), 16, "SAMPLER stride must be 16B");
    assert_eq!(inc(dev, 2), 64, "RTV stride must be 64B");
    assert_eq!(inc(dev, 3), 64, "DSV stride must be 64B");

    let create_heap = slot::<
        extern "win64" fn(This, *const [u32; 4], *const Iid, *mut This) -> HRESULT,
    >(dev, 14 * 8);
    let mut cbv_heap = std::ptr::null();
    let cbv_desc = [0u32, 16, 1, 0];
    assert_eq!(create_heap(dev, &cbv_desc, &DESC_HEAP_IID, &mut cbv_heap), S_OK);

    let cpu_start = slot::<extern "win64" fn(This) -> u64>(cbv_heap, 9 * 8)(cbv_heap);
    let gpu_start = slot::<extern "win64" fn(This) -> u64>(cbv_heap, 10 * 8)(cbv_heap);
    assert_ne!(cpu_start, 0);
    assert_eq!(cpu_start, gpu_start, "unified heap must have CPU VA == GPU VA");

    let cbv_va = 0x0000_0001_2345_6000u64;
    let cbv_info = [cbv_va as u32, (cbv_va >> 32) as u32, 256, 0];
    views::create_cbv(dev, &cbv_info, cpu_start);
    let slot0 = unsafe { (cpu_start as *const [u32; 8]).read_unaligned() };
    assert_eq!(&slot0[0..4], &views::encode_cbv_vsharp(cbv_va, 256));
    assert_eq!(&slot0[4..8], &[0, 0, 0, 0], "CBV upper 16 bytes must be zero");

    let slot1_va = cpu_start + 32;
    unsafe { (slot1_va as *mut [u32; 8]).write_unaligned([0xDEAD_BEEF; 8]) };
    views::create_srv(dev, std::ptr::null(), std::ptr::null(), slot1_va);
    assert_eq!(
        unsafe { (slot1_va as *const [u32; 8]).read_unaligned() },
        [0u32; 8],
        "Null SRV must zero all 32 bytes"
    );

    let buf_backing = vec![0u8; 4096];
    let buf_res = make_buffer_resource(buf_backing.as_ptr() as u64, 4096);
    let mut srv_desc = [0u32; 10];
    srv_desc[0] = 0; // DXGI_FORMAT_UNKNOWN (structured)
    srv_desc[1] = 1; // BUFFER
    srv_desc[2] = views::DEFAULT_MAPPING;
    srv_desc[6] = 64; // NumElements
    srv_desc[7] = 32; // StructureByteStride
    let slot2_va = cpu_start + 64;
    views::create_srv(dev, buf_res, &srv_desc, slot2_va);
    let slot2 = unsafe { (slot2_va as *const [u32; 8]).read_unaligned() };
    assert_eq!(
        &slot2[0..4],
        &views::encode_structured_buffer_vsharp(buf_backing.as_ptr() as u64, 64, 32)
    );
    assert_eq!(&slot2[4..8], &[0; 4]);

    let tex_backing = vec![0u8; 65536];
    let tex_res = make_texture_resource(tex_backing.as_ptr() as u64, 64, 64, 28, 0);
    let slot3_va = cpu_start + 96;
    views::create_srv(dev, tex_res, std::ptr::null(), slot3_va);
    let slot3 = unsafe { (slot3_va as *const [u32; 8]).read_unaligned() };
    assert!(slot3.iter().any(|&w| w != 0), "Texture SRV must produce non-zero 32B T#");
    assert!(textures::held(tex_backing.as_ptr() as u64, 4096));

    let slot4_va = cpu_start + 128;
    heap::copy_simple(dev, 1, slot4_va, slot3_va, 0);
    assert_eq!(unsafe { (slot4_va as *const [u32; 8]).read_unaligned() }, slot3);

    let mut samp_heap = std::ptr::null();
    let samp_desc = [1u32, 8, 1, 0];
    assert_eq!(create_heap(dev, &samp_desc, &DESC_HEAP_IID, &mut samp_heap), S_OK);
    let samp_va = slot::<extern "win64" fn(This) -> u64>(samp_heap, 9 * 8)(samp_heap);
    let mut d3d_samp = [0u32; 13];
    d3d_samp[0] = 0x15; // MIN_MAG_MIP_LINEAR
    d3d_samp[1] = 1; // WRAP
    d3d_samp[2] = 1;
    d3d_samp[3] = 1;
    d3d_samp[12] = 15.0f32.to_bits();
    views::create_sampler(dev, &d3d_samp, samp_va);
    let ssharp = unsafe { (samp_va as *const [u32; 4]).read_unaligned() };
    assert!(ssharp.iter().any(|&w| w != 0), "Sampler must write non-zero 16B S#");

    heap::copy_simple(dev, 1, samp_va + 16, samp_va, 1);
    assert_eq!(
        unsafe { ((samp_va + 16) as *const [u32; 4]).read_unaligned() },
        ssharp
    );

    assert_eq!(release_com(tex_res), 0);
    assert_eq!(release_com(buf_res), 0);
    assert_eq!(release_com(samp_heap), 0);
    assert_eq!(release_com(cbv_heap), 0);
}

#[test]
fn timeline_fence_signal_wait_and_queue_submit() {
    let dev = device::device();
    let mut q = std::ptr::null();
    let q_desc = [0u32, 0, 0, 0]; // DIRECT graphics queue
    assert_eq!(queue::create(dev, &q_desc, &QUEUE_IID, &mut q), S_OK);

    let mut f = std::ptr::null();
    assert_eq!(fence::create(dev, 10, 0, &FENCE_IID, &mut f), S_OK);

    let get_val = slot::<extern "win64" fn(This) -> u64>(f, 8 * 8);
    let wait_ev = slot::<extern "win64" fn(This, u64, *mut std::ffi::c_void) -> HRESULT>(f, 9 * 8);
    let cpu_sig = slot::<extern "win64" fn(This, u64) -> HRESULT>(f, 10 * 8);
    let gpu_va = slot::<extern "win64" fn(This) -> u64>(f, 12 * 8);

    assert_eq!(get_val(f), 10);
    assert_ne!(gpu_va(f), 0);

    assert_eq!(cpu_sig(f, 25), S_OK);
    assert_eq!(get_val(f), 25);

    let sig_slot = if queue::is_newer(q) { 16 } else { 14 };
    let wait_slot = if queue::is_newer(q) { 17 } else { 15 };
    let q_signal = slot::<extern "win64" fn(This, This, u64) -> HRESULT>(q, sig_slot * 8);
    let q_wait = slot::<extern "win64" fn(This, This, u64) -> HRESULT>(q, wait_slot * 8);
    assert_eq!(q_wait(q, f, 25), S_OK);
    assert_eq!(q_signal(q, f, 42), S_OK);
    assert_eq!(wait_ev(f, 42, std::ptr::null_mut()), S_OK);
    assert!(get_val(f) >= 42);

    assert!(release_com(f) <= 1);
    assert_eq!(release_com(q), 0);
}

#[test]
fn root_arguments_dynamic_rendering_and_barriers() {
    let dev = device::device();

    let range = DescriptorRange {
        range_type: 0,
        num_descriptors: 4,
        base_shader_register: 0,
        register_space: 0,
        offset_in_descriptors_from_table_start: 0,
    };
    let params = [
        RootParameter {
            parameter_type: 0,
            payload: RootParameterPayload {
                descriptor_table: RootDescriptorTable {
                    num_descriptor_ranges: 1,
                    descriptor_ranges: &range,
                },
            },
            shader_visibility: 0,
        },
        RootParameter {
            parameter_type: 1,
            payload: RootParameterPayload {
                constants: RootConstants {
                    shader_register: 0,
                    register_space: 0,
                    num_32bit_values: 4,
                },
            },
            shader_visibility: 0,
        },
        RootParameter {
            parameter_type: 2,
            payload: RootParameterPayload {
                descriptor: RootDescriptor {
                    shader_register: 1,
                    register_space: 0,
                },
            },
            shader_visibility: 0,
        },
    ];
    let rs_desc = RootDesc {
        parameter_count: params.len() as u32,
        parameters: params.as_ptr().cast(),
        sampler_count: 0,
        samplers: std::ptr::null(),
        flags: 0x0C01, // ALLOW_IA | CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED | SAMPLER_HEAP_DIRECTLY_INDEXED
    };
    let (mut blob_ptr, mut err_ptr) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: a local description and local out slots.
    assert_eq!(unsafe { root::serialize(&rs_desc, 1, &mut blob_ptr, &mut err_ptr) }, S_OK);
    let blob_obj = blob_ptr.cast_const().cast();
    let get_ptr = slot::<extern "win64" fn(This) -> *const u8>(blob_obj, 0x18);
    let get_sz = slot::<extern "win64" fn(This) -> usize>(blob_obj, 0x20);
    let mut rs = std::ptr::null();
    assert_eq!(
        root::create(dev, 0, get_ptr(blob_obj), get_sz(blob_obj), &ROOT_SIG_IID, &mut rs),
        S_OK
    );

    let mut alloc = std::ptr::null();
    assert_eq!(list::create_allocator(dev, 0, &ALLOCATOR_IID, &mut alloc), S_OK);
    let mut cmd_list = std::ptr::null();
    assert_eq!(
        list::create_list(dev, 0, 0, alloc, std::ptr::null(), &LIST_IID, &mut cmd_list),
        S_OK
    );

    let set_gfx_rs = slot::<extern "win64" fn(This, This)>(cmd_list, 34 * 8);
    let set_gfx_table = slot::<extern "win64" fn(This, u32, u64)>(cmd_list, 36 * 8);
    let set_gfx_consts = slot::<extern "win64" fn(This, u32, u32, *const u32, u32)>(cmd_list, 40 * 8);
    let set_gfx_cbv = slot::<extern "win64" fn(This, u32, u64)>(cmd_list, 42 * 8);

    set_gfx_rs(cmd_list, rs);
    let table_va = 0x0000_0002_1122_3340u64;
    let cbv_va = 0x0000_0003_4455_6680u64;
    let consts = [0x1111_1111u32, 0x2222_2222, 0x3333_3333, 0x4444_4444];
    set_gfx_table(cmd_list, 0, table_va);
    set_gfx_consts(cmd_list, 1, 4, consts.as_ptr(), 0);
    set_gfx_cbv(cmd_list, 2, cbv_va);

    let cl = unsafe { &*(cmd_list as *const list::CommandList) };
    let sgprs = cl.graphics_user();
    assert_eq!(sgprs[8], table_va as u32);
    assert_eq!(&sgprs[9..13], &consts);
    assert_eq!(sgprs[13], cbv_va as u32);
    assert_eq!(sgprs[14], (cbv_va >> 32) as u32);

    let draw = slot::<extern "win64" fn(This, u32, u32, u32, u32)>(cmd_list, 12 * 8);
    let dispatch = slot::<extern "win64" fn(This, u32, u32, u32)>(cmd_list, 14 * 8);
    draw(cmd_list, 3, 1, 0, 0);
    assert_eq!(cl.stats(), (1, 0, false));
    dispatch(cmd_list, 1, 1, 1);
    assert_eq!(cl.stats(), (1, 1, false));

    let b = barriers::D3d12ResourceBarrier {
        ty: 2, // UAV
        flags: 0,
        transition: barriers::D3d12TransitionBarrier {
            resource: std::ptr::null(),
            subresource: 0,
            state_before: 0,
            state_after: 0,
        },
    };
    let barrier_fn = slot::<extern "win64" fn(This, u32, *const barriers::D3d12ResourceBarrier) -> u32>(
        cmd_list,
        26 * 8,
    );
    barrier_fn(cmd_list, 1, &b);
    assert!(!cl.stats().2, "ResourceBarrier must close active dynamic render pass");

    let close = slot::<extern "win64" fn(This) -> HRESULT>(cmd_list, 9 * 8);
    assert_eq!(close(cmd_list), S_OK);

    let mut q = std::ptr::null();
    let q_desc = [0u32, 0, 0, 0];
    assert_eq!(queue::create(dev, &q_desc, &QUEUE_IID, &mut q), S_OK);
    let exec = slot::<extern "win64" fn(This, u32, *const This)>(q, 10 * 8);
    let lists = [cmd_list];
    exec(q, 1, lists.as_ptr());

    let mut f = std::ptr::null();
    assert_eq!(fence::create(dev, 0, 0, &FENCE_IID, &mut f), S_OK);
    let sig_slot = if queue::is_newer(q) { 16 } else { 14 };
    let q_signal = slot::<extern "win64" fn(This, This, u64) -> HRESULT>(q, sig_slot * 8);
    let wait_ev = slot::<extern "win64" fn(This, u64, *mut std::ffi::c_void) -> HRESULT>(f, 9 * 8);
    assert_eq!(q_signal(q, f, 1), S_OK);
    assert_eq!(wait_ev(f, 1, std::ptr::null_mut()), S_OK);
    watcher_lets_go(f);

    assert_eq!(release_com(f), 0);
    assert_eq!(release_com(q), 0);
    assert_eq!(release_com(cmd_list), 0);
    assert_eq!(release_com(alloc), 0);
    assert_eq!(release_com(rs), 0);
    assert_eq!(release_com(blob_obj), 0);
}

#[test]
fn multithreaded_command_list_recording_and_submission() {
    let dev = device::device();
    let mut q = std::ptr::null();
    let q_desc = [0u32, 0, 0, 0];
    assert_eq!(queue::create(dev, &q_desc, &QUEUE_IID, &mut q), S_OK);

    let handles: Vec<_> = (0..4)
        .map(|_| {
            std::thread::spawn(move || {
                let d = device::device();
                let mut alloc = std::ptr::null();
                assert_eq!(list::create_allocator(d, 0, &ALLOCATOR_IID, &mut alloc), S_OK);
                let mut cl = std::ptr::null();
                assert_eq!(
                    list::create_list(d, 0, 0, alloc, std::ptr::null(), &LIST_IID, &mut cl),
                    S_OK
                );
                let draw = slot::<extern "win64" fn(This, u32, u32, u32, u32)>(cl, 12 * 8);
                let close = slot::<extern "win64" fn(This) -> HRESULT>(cl, 9 * 8);
                draw(cl, 3, 1, 0, 0);
                assert_eq!(close(cl), S_OK);
                (alloc as usize, cl as usize)
            })
        })
        .collect();

    let recorded: Vec<(This, This)> = handles
        .into_iter()
        .map(|h| {
            let (a, l) = h.join().expect("recorder thread succeeded");
            (a as This, l as This)
        })
        .collect();
    let lists: Vec<This> = recorded.iter().map(|&(_, l)| l).collect();

    let exec = slot::<extern "win64" fn(This, u32, *const This)>(q, 10 * 8);
    exec(q, lists.len() as u32, lists.as_ptr());

    let mut f = std::ptr::null();
    assert_eq!(fence::create(dev, 0, 0, &FENCE_IID, &mut f), S_OK);
    let sig_slot = if queue::is_newer(q) { 16 } else { 14 };
    let q_signal = slot::<extern "win64" fn(This, This, u64) -> HRESULT>(q, sig_slot * 8);
    let wait_ev = slot::<extern "win64" fn(This, u64, *mut std::ffi::c_void) -> HRESULT>(f, 9 * 8);
    assert_eq!(q_signal(q, f, 1), S_OK);
    assert_eq!(wait_ev(f, 1, std::ptr::null_mut()), S_OK);
    watcher_lets_go(f);

    assert_eq!(release_com(f), 0);
    for (alloc, cl) in recorded {
        assert_eq!(release_com(cl), 0);
        assert_eq!(release_com(alloc), 0);
    }
    assert_eq!(release_com(q), 0);
}

#[test]
fn a_resource_at_a_handle_is_never_backed_by_it_as_an_address() {
    assert!(!crate::d3d12x::streamed::started());
    let desc = ResourceDesc {
        dimension: 3,
        alignment: 0,
        width: 64,
        height: 64,
        depth_or_array_size: 1,
        mip_levels: 7,
        format: 28,
        sample_count: 1,
        sample_quality: 0,
        layout: 0,
        flags: 0,
    };
    let handle = crate::d3d12x::streamed::HANDLE | 1 << 24 | 9;
    let mut out = std::ptr::null();
    let hr = resource::create_at_address(
        device::device(),
        handle,
        &desc,
        0,
        std::ptr::null(),
        &RESOURCE_IID,
        &mut out,
    );
    assert_eq!(hr, crate::object::E_INVALIDARG);
    assert!(out.is_null());
}

#[test]
fn streamed_object_at_a_loaded_handle_is_a_resource_at_its_title_memory() {
    use crate::d3d12x::streamed::AtHandle;
    let desc = ResourceDesc {
        dimension: 3,
        alignment: 0,
        width: 64,
        height: 64,
        depth_or_array_size: 1,
        mip_levels: 7,
        format: 28,
        sample_count: 1,
        sample_quality: 0,
        layout: 0,
        flags: 0,
    };
    let memory = vec![0u8; 64 * 64 * 4 * 2];
    let at = memory.as_ptr() as u64;
    let ask = |answer: AtHandle| {
        let mut out: This = std::ptr::null();
        let hr = resource::object_at_handle(
            answer,
            desc,
            6,
            std::ptr::null(),
            &RESOURCE_IID,
            &mut out,
        );
        (hr, out)
    };
    let (hr, object) = ask(AtHandle::Loaded { memory: at });
    assert_eq!(hr, S_OK);
    let made = resource::made(object).expect("one of the layer's resources");
    assert_eq!(made.address, at);
    assert_eq!(
        (made.desc.width, made.desc.height, made.desc.mip_levels, made.desc.format),
        (64, 64, 7, 28)
    );
    let gpu_va = slot::<extern "win64" fn(This) -> u64>(object, 0x58)(object);
    assert_eq!(gpu_va, at);
    assert_eq!(release_com(object), 0);
    assert_eq!(ask(AtHandle::Mip), (S_OK, std::ptr::null()));
    assert_eq!(ask(AtHandle::Refused).0, crate::object::E_OUTOFMEMORY);
    assert_eq!(ask(AtHandle::Dead).0, crate::object::E_INVALIDARG);
    drop(memory);
}
