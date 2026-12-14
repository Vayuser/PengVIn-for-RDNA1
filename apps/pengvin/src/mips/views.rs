use super::*;

pub(super) fn texture_address(t: &At, texture: usize) -> u64 {
    // SAFETY: the title's texture and, if it has one, its resource object.
    unsafe {
        let resource = get::<usize>(texture + 0x20);
        if resource != 0 {
            t.method0(resource, 0x58)
        } else {
            get(texture + 0x18)
        }
    }
}

/// In place of `tex_get_gpu_address(texture) -> address` 0x4ECC8F0.
pub(super) extern "win64" fn gpu_address(texture: u64) -> u64 {
    gpu_address_with(at(), texture as usize)
}

pub(super) fn gpu_address_with(t: &At, texture: usize) -> u64 {
    let address = texture_address(t, texture);
    if streamed::is_handle(address) && !t.is_loaded(address) {
        t.note_not_loaded(address, streamed::Reader::GpuAddress);
        warn(Warn::AddressOfHandle, || {
            format!(
                "tex_get_gpu_address asked of texture {texture:#x}, whose memory is a handle \
                 ({address:#x})"
            )
        });
    }
    address
}

fn placed_view(t: &At, resource: &Block<56>, view: &Block<64>, slot: u64) -> u64 {
    // SAFETY: `desc_create_placed_srv(resource desc, view desc, slot)`; the blocks live through it.
    unsafe {
        t.call3(
            t.m.calls.create_placed_srv,
            resource.at() as u64,
            view.at() as u64,
            slot,
        )
    }
}

fn view_words(t: &At, texture: usize, srv: &Block<40>) -> Block<64> {
    let mut view = Block::<64>::new();
    // SAFETY: `sub_144ECC890(out, srv)`; the blocks live through the call.
    unsafe { t.call2(t.m.calls.view_desc, view.at_mut() as u64, srv.at() as u64) };
    view.u64(0x28, texture_address(t, texture));
    // SAFETY: the title's texture.
    let flags = unsafe { get::<u8>(texture + 0x45) };
    view.u32(0x3C, if flags & 0x40 != 0 { 0xFFFF_FFFC } else { 3 });
    view
}

/// In place of `desc_write_texture_srv(view, texture, params) -> bool` 0x501F530.
pub(super) extern "win64" fn write_view(view: u64, texture: u64, params: u64) -> u64 {
    write_view_with(at(), view as usize, texture as usize, params as usize)
}

pub(super) fn write_view_with(t: &At, view: usize, tex: usize, p: usize) -> u64 {
    let mut slot = 0u64;
    // SAFETY: `desc_view_pool_alloc_thunk(&slot)`; the title's view.
    unsafe {
        t.call1(t.m.calls.view_alloc, &mut slot as *mut u64 as u64);
        put::<u64>(view + 0x18, slot);
    }
    // SAFETY: the title's texture and view parameters, alive for the call.
    let pb = |o: usize| unsafe { get::<u8>(p + o) };
    let tb = |o: usize| unsafe { get::<u8>(tex + o) };
    let p32 = |o: usize| unsafe { get::<u32>(p + o) };
    let p64 = |o: usize| unsafe { get::<u64>(p + o) };
    let mut srv = Block::<40>::new();
    let texture_format = u32::from(tb(0x3F));
    let mut format = if pb(0x1A) != 0 {
        u32::from(pb(0x1A))
    } else {
        texture_format
    };
    let mapping = p32(0);
    srv.u32(
        8,
        if mapping == 2 {
            0x1688
        } else {
            (mapping & 0xFFFF_EFFF) ^ 0x1924
        },
    );
    let c = u32::from(pb(0x18));
    // 0x501F5AD
    match texture_format {
        0x37 => {
            if c != 1 {
                return 0;
            }
            format = 0x38;
        }
        0x76 => {
            if c.wrapping_sub(1) as u8 > 1 {
                return 0;
            }
            format = 0x77 + u32::from(c == 2);
        }
        0x14 => {
            if c.wrapping_sub(1) as u8 > 1 {
                return 0;
            }
            format = 0x15 + u32::from(c == 2);
        }
        0x28 => {
            if c != 1 {
                return 0;
            }
            format = 0x29;
        }
        _ => {
            if c != 0 && !(c == 1 && texture_format == 0x38) {
                return 0;
            }
        }
    }
    srv.u32(0, format);
    let f14 = p32(0x14) as f32;
    // SAFETY: as above.
    let (array, dim, msaa, flags13) = unsafe {
        (
            get::<u16>(tex + 0x3C),
            tb(0x3E),
            tb(0x41),
            get::<i8>(tex + 0x45),
        )
    };
    let arrayed = |more_than: u16| array > more_than || flags13 < 0;
    // 0x501F5F5
    let kind = match pb(0x19) {
        0 => match dim {
            1 if msaa != 0 => {
                if arrayed(1) {
                    7
                } else {
                    6
                }
            }
            1 => {
                if arrayed(1) {
                    5
                } else {
                    4
                }
            }
            0 => {
                if arrayed(1) {
                    3
                } else {
                    2
                }
            }
            2 => {
                if arrayed(6) {
                    10
                } else {
                    9
                }
            }
            3 => 8,
            _ => return 0,
        },
        1 | 12 => return 0,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 6,
        6 => 5,
        7 => 7,
        8 => 9,
        9 => 10,
        10 | 11 => 8,
        _ => 0,
    };
    match kind {
        4 => {
            // 0x501F630
            srv.u32(4, 4);
            srv.f32(0x1C, f14);
            srv.u64(0x10, p64(4));
            srv.u32(0x18, u32::from(format == 0x16 || format == 0x78));
        }
        2 | 9 | 8 => {
            // 0x501F72F, 0x501F780, 0x501F7EF
            srv.u32(4, kind);
            srv.u64(0x10, p64(4));
            srv.f32(0x18, f14);
        }
        5 => {
            // 0x501F7C0
            srv.u32(4, 5);
            // SAFETY: the parameters' 16 bytes from +4.
            unsafe { srv.copy16(0x10, p + 4) };
            srv.f32(0x24, f14);
        }
        10 => {
            // 0x501F851
            srv.u32(4, 10);
            srv.u64(0x10, p64(4));
            srv.u32(0x18, p32(0xC).wrapping_mul(6));
            srv.u32(0x1C, p32(0x10));
            srv.f32(0x20, f14);
        }
        3 => {
            // 0x501F8D5
            srv.u32(4, 3);
            // SAFETY: the parameters' 16 bytes from +4.
            unsafe { srv.copy16(0x10, p + 4) };
            srv.f32(0x20, f14);
        }
        6 => {
            // 0x501F8AB
            srv.u32(4, 6);
            srv.u32(0x10, 0);
        }
        7 => {
            // 0x501F8EA
            srv.u32(4, 7);
            srv.u64(0x10, p64(0xC));
        }
        _ => {}
    }
    // 0x501F664
    let alias = if pb(0x1B) == 1 {
        u32::from(tb(0x4B))
    } else {
        0
    };
    if alias != 0 {
        srv.u32(0, alias);
    } else if t.tracked(tex) {
        // 0x501F753
        // SAFETY: the texture's resource object; the block lives through it.
        unsafe {
            t.call3(
                t.m.calls.create_srv,
                get::<u64>(tex + 0x20),
                srv.at() as u64,
                slot,
            )
        };
        return 1;
    }
    // 0x501F686
    let words = view_words(t, tex, &srv);
    let mut resource = Block::<56>::new();
    if alias != 0 {
        // 0x501F7FC
        // SAFETY: the texture's resource object, which the title's path takes as there.
        unsafe {
            let object = get::<usize>(tex + 0x20);
            if streamed::is_handle(get::<u64>(tex + 0x18)) {
                warn(Warn::ViewOfHandle, || {
                    format!("an alias-format view of texture {tex:#x}, whose memory is a handle")
                });
            }
            let describe: extern "win64" fn(usize, usize) -> u64 =
                std::mem::transmute(get::<usize>(get::<usize>(object) + 0x50));
            describe(object, resource.at_mut());
        }
        resource.u32(0x20, alias);
        resource.0[0x30] &= 0xFA;
    } else {
        // SAFETY: the title's texture: its bind flags (+0xE).
        t.d3d_desc(&mut resource, tex + 0x38, unsafe { get::<u16>(tex + 0xE) });
    }
    // 0x501F6FE
    placed_view(t, &resource, &words, slot);
    1
}

/// In place of `desc_rewrite_texture_srv_mip_range(view, first level, mode)` 0x4ECC510.
pub(super) extern "win64" fn rewrite_view(view: u64, first: u64, mode: u64) -> u64 {
    rewrite_view_with(at(), view as usize, first as u32, mode as u32)
}

fn rewrite_view_with(t: &At, view: usize, first: u32, mode: u32) -> u64 {
    // SAFETY: the title's view and its texture.
    let (tex, slot) = unsafe { (get::<usize>(view + 8), get::<u64>(view + 0x18)) };
    let tb = |o: usize| unsafe { get::<u8>(tex + o) };
    let format = u32::from(tb(0x3F));
    let levels = u32::from(tb(0x42));
    let mut first = first;
    if first == 15 {
        // 0x4ECC66C
        first = levels.wrapping_sub(1);
    }
    let mut srv = Block::<40>::new();
    srv.u32(0, format);
    srv.u32(
        8,
        if mode == 2 {
            0x1688
        } else {
            (mode & 0xFFFF_EFFF) ^ 0x1924
        },
    );
    // SAFETY: as above.
    let (array, dim, flags12, flags13) = unsafe {
        (
            get::<u16>(tex + 0x3C),
            tb(0x3E),
            tb(0x44),
            get::<i8>(tex + 0x45),
        )
    };
    let mut shifted = false;
    if (dim < 2 && array >= 2) || (dim == 2 && array >= 7) || flags13 < 0 {
        // 0x4ECC758
        srv.u32(4, 5);
        srv.u32(0x10, first);
        srv.u32(0x14, levels.wrapping_sub(first));
        srv.u32(0x18, 0);
        srv.u32(0x1C, if dim == 3 { 1 } else { u32::from(array) });
        srv.u32(0x20, u32::from(format == 0x16));
        srv.u32(0x24, 0);
    } else if dim == 2 {
        // 0x4ECC67F
        srv.u32(4, 9);
        srv.u32(0x10, first);
        srv.u32(0x14, levels.wrapping_sub(first));
        srv.u32(0x18, 0);
        // SAFETY: as above.
        let handle =
            unsafe { get::<usize>(tex + 0x20) == 0 && streamed::is_handle(get::<u64>(tex + 0x18)) };
        shifted =
            flags12 & 0x10 == 0 && !t.tracked(tex) && first != levels.wrapping_sub(1) && !handle;
    } else if dim == 3 && array >= 2 {
        // 0x4ECC79C
        srv.u32(4, 8);
        srv.u32(0x10, first);
        srv.u32(0x14, levels.wrapping_sub(first));
        srv.u32(0x18, 0);
    } else {
        // 0x4ECC5B0
        srv.u32(4, 4);
        srv.u32(0x10, first);
        srv.u32(0x14, levels.wrapping_sub(first));
        srv.u32(0x18, u32::from(format == 0x16));
        srv.u32(0x1C, 0);
    }
    if !shifted && t.tracked(tex) {
        // 0x4ECC7D5
        // SAFETY: the texture's resource object; the block lives through it.
        return unsafe {
            t.call3(
                t.m.calls.create_srv,
                get::<u64>(tex + 0x20),
                srv.at() as u64,
                slot,
            )
        };
    }
    if shifted {
        // 0x4ECC6C6
        srv.u32(0x10, 0);
    }
    let words = view_words(t, tex, &srv);
    let mut resource = Block::<56>::new();
    // SAFETY: the title's texture: its bind flags (+0xE).
    t.d3d_desc(&mut resource, tex + 0x38, unsafe { get::<u16>(tex + 0xE) });
    if shifted {
        let shift = first & 0x3F;
        resource.u64(0x10, resource.get64(0x10) >> shift);
        resource.u32(0x18, resource.get32(0x18) >> (first & 0x1F));
        resource.u16(0x1E, resource.get_u16(0x1E).wrapping_sub(first as u16));
    }
    // 0x4ECC658
    placed_view(t, &resource, &words, slot)
}

pub(super) fn replaced(m: &Mips) -> [(&'static str, &Function, usize); 3] {
    [
        (
            "mips.gpu_address",
            &m.gpu_address,
            gpu_address as *const () as usize,
        ),
        (
            "mips.write_view",
            &m.write_view,
            write_view as *const () as usize,
        ),
        (
            "mips.rewrite_view",
            &m.rewrite_view,
            rewrite_view as *const () as usize,
        ),
    ]
}

#[cfg(test)]
#[path = "views_tests.rs"]
mod tests;
