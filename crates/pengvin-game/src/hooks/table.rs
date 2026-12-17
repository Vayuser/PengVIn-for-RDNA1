use super::*;

/// A direct `call` of the place function at `$rva`, its displacement `$rel` bytes.
macro_rules! place {
    ($rva:expr, [$a:expr, $b:expr, $c:expr, $d:expr], $family:expr) => {
        PlaceCaller {
            call: CallSite {
                rva: $rva,
                bytes: &[0xE8, $a, $b, $c, $d],
            },
            family: $family,
        }
    };
}

pub(super) const HOOKS: &[Hooks] = &[Hooks {
    blake3: crate::RETAIL_BLAKE3,
    pieces: Some(Pieces {
        create: Function {
            rva: 0x006_DC20,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56],
            rip_relative: &[],
        },
        lock: Function {
            rva: 0x512_1690,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        graphics_root_view: Function {
            rva: 0x4F8_0240,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        compute_root_view: Function {
            rva: 0x248_FF90,
            entry: &[0x4C, 0x8B, 0x0D, 0x29, 0xDB, 0x98, 0x07],
            rip_relative: &[3],
        },
        bvh_geometry: Function {
            rva: 0x4EE_0430,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56],
            rip_relative: &[],
        },
        uav_alias: Function {
            rva: 0x06E_B570,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        calls: PiecesCalls {
            alloc_gpu_memory: 0x247_4690,
            free_gpu_memory: 0x010_86B0,
            wants_d3d_resource: 0x55A_C2B0,
            check_hresult: 0x4E9_B660,
            view_pool_alloc: 0x006_DE60,
            transient_page_release: 0x4DA_9F50,
            plane_layout: 0x512_1980,
            bits_per_element: 0x4D9_F3C0,
            new_rw: 0x06E_BAA0,
            alias_make_views: 0x06E_B6B0,
            alias_views_release: 0x119_0230,
            buffer_release: 0x4FA_F600,
        },
        globals: PiecesGlobals {
            device: 0x75D_F048,
            device_main: 0x875_9D00,
            resource_iid: 0x63F_A690,
            buffer_desc: 0x615_C080,
            window_a: 0x9E1_DAC0,
            window_size: 0x9E1_DAC8,
            window_b: 0x9E1_DAD0,
            placed_vtable: 0x61E_0350,
            vertex_vtable: 0x65F_6FB0,
        },
        graphics_address_at: 0xDA40,
        graphics_size_at: 0xDA60,
        graphics_dirty_at: 0x24,
        graphics_page_at: 0x4_7A00,
        compute_address_at: 0xDAC0,
        compute_size_at: 0xDAE0,
        compute_dirty_at: 0x1_252C,
    }),
    streamed: Some(StreamedChunks {
        place: Function {
            rva: 0x50F_75C0,
            entry: &[0x48, 0x8B, 0x05, 0xF9, 0x64, 0xD2, 0x04],
            rip_relative: &[3],
        },
        place_caller: CallSite {
            rva: 0x50E_A7F3,
            bytes: &[0xE8, 0xC8, 0xCD, 0x00, 0x00],
        },
        release: Function {
            rva: 0x4F8_EB60,
            entry: &[0x48, 0x81, 0xEC, 0x98, 0x00, 0x00, 0x00],
            rip_relative: &[],
        },
        release_map: Function {
            rva: 0x4F8_EA40,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        allocate_tiny: CallSite {
            rva: 0x501_42AC,
            bytes: &[0xE8, 0xBF, 0xFD, 0x0E, 0xFB],
        },
        release_tiny: CallSite {
            rva: 0x4F8_EB02,
            bytes: &[0xE8, 0x19, 0x49, 0x10, 0xFB],
        },
        mark_tiny: CallSite {
            rva: 0x75_7FC7,
            bytes: &[0xE8, 0xD4, 0xE2, 0xC5, 0x04],
        },
        slab_free: Function {
            rva: 0x550_A450,
            // Eight pushes (r15, r14, r13, r12, rsi, rdi, rbp, rbx).
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        // The slab class's table of functions: allocate (+0x259_1DF0), +0xBB_7060, free.
        slab_free_slot: 0x61F_DF40,
        window_a: 0x9E1_DAC0,
        window_size: 0x9E1_DAC8,
        window_b: 0x9E1_DAD0,
        vertex_copy_fills: [
            Function {
                rva: 0x9B_1CC0,
                entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                rip_relative: &[],
            },
            Function {
                rva: 0xF8_33E0,
                entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                rip_relative: &[],
            },
            Function {
                rva: 0x336_1680,
                entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                rip_relative: &[],
            },
        ],
    }),
    stream_pager: Some(StreamPager {
        init: Function {
            rva: 0x1E6_C110,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
            rip_relative: &[],
        },
        alloc_map: Function {
            rva: 0x14_C640,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        free_map: Function {
            rva: 0x4F8_ED40,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        span_encode: Function {
            rva: 0x4FF_D920,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        record_mapping: Function {
            rva: 0x0F_7C20,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        // sub rsp, 0x28; call the block allocator (+0x221b9e0).
        range_alloc: Function {
            rva: 0x43C_4830,
            entry: &[0x48, 0x83, 0xEC, 0x28, 0xE8, 0xA7, 0x71, 0xE5, 0xFD],
            rip_relative: &[],
        },
        // add rcx, [rip + window A], RIP-relative; then on to the block free (+0x4f8f330).
        range_free: Function {
            rva: 0x41_DBE0,
            entry: &[0x48, 0x03, 0x0D, 0xD9, 0xFE, 0x9F, 0x09],
            rip_relative: &[3],
        },
        // Four pushes (r14, rsi, rdi, rbx) and the frame's allocation.
        range_busy: Function {
            rva: 0x4FD_2870,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28],
            rip_relative: &[],
        },
        mapping_journal_checks: [
            (0xF2_C5D6, &[0x49, 0x8B, 0x55, 0x00, 0x49, 0x3B, 0x55, 0x08, 0x0F, 0x84, 0x84, 0x05, 0x00, 0x00]),
            (0xF2_CB68, &[0x49, 0x89, 0x55, 0x08, 0x41, 0xC7, 0x45, 0x20, 0, 0, 0, 0, 0x49, 0xC7, 0x45, 0x18, 0, 0, 0, 0]),
        ],
        page_list_probe: Function {
            rva: 0x4FF_D8C0,
            // cmp qword ptr [rip + disp32], 0.
            entry: &[0x48, 0x83, 0x3D, 0xE0, 0x21, 0x1C, 0x02, 0x00],
            rip_relative: &[3],
        },
        pool_handle: 0x71B_FAA8,
        // Six pushes (r15, r14, rsi, rdi, rbp, rbx).
        readback_dest: Function {
            rva: 0x97_99E0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        readback_window_check: (
            0x97_9B26,
            &[
                0x48, 0x8B, 0x0D, 0x93, 0x3F, 0x4A, 0x09, // load window A
                0x48, 0x01, 0xC2, // add window B to the size
                0x48, 0x39, 0xFA, 0x77, 0x3E, // translate an address within B to A
                0x48, 0x39, 0xC1, 0x74, 0x12, // equal bases skip the copy decision
            ],
        ),
        readback_calls: ReadbackCalls {
            substitute: 0x248_4B20,
            blocks: 0x515_1F10,
            bits: 0x4D9_F3C0,
            getter: 0x97_9BC0,
            set_getter: 0x19_C380,
            copy_wanted: 0x4F6_68F0,
            new16: 0x4F9_7130,
            plain_size: 0x97_9820,
        },
        block_totals: [0x71B_FAF8, 0x71B_FB00],
        lock: 0x71B_FAD8,
        lock_fn: 0x4B40,
        unlock_fn: 0x4D9_DAB0,
        used: 0x98D_26D8,
        budget: 0x9C3_E060,
        starved: 0x98D_26D0,
        peak: 0x75D_DB98,
        categories: 0x98D_26E0,
        prereserved: 0x71B_F970,
        prereserved_b: 0x71B_F978,
        prereserved_b_load: (0x1E6_C173, &[0x48, 0x8B, 0x15, 0xFE, 0x37, 0x35, 0x05]),
        prereserved_size: 0x71B_F980,
        window_a: 0x9E1_DAC0,
        window_size: 0x9E1_DAC8,
        window_b: 0x9E1_DAD0,
    }),
    mips: Some(Mips {
        residency_update: Function {
            rva: 0x12_2CE0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
            rip_relative: &[],
        },
        release_levels: Function {
            rva: 0x12_1C70,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28],
            rip_relative: &[],
        },
        release_ready: Function {
            rva: 0x4FD_2620,
            entry: &[0x56, 0x48, 0x83, 0xEC, 0x20, 0x4C, 0x89, 0xC6],
            rip_relative: &[],
        },
        drop_ready: Function {
            rva: 0x4FD_26E0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        swap_in: Function {
            rva: 0x43C_4BF0,
            entry: &[0x56, 0x57, 0x55, 0x53, 0x0F, 0xB7, 0x41, 0x06],
            rip_relative: &[],
        },
        slot_free_memory: Function {
            rva: 0x516_B5D0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        gpu_address: Function {
            rva: 0x4EC_C8F0,
            entry: &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xC8],
            rip_relative: &[],
        },
        write_view: Function {
            rva: 0x501_F530,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        rewrite_view: Function {
            rva: 0x4EC_C510,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        readback_once: Function {
            rva: 0x12_3730,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        init_loaded: Function {
            rva: 0x32_5090,
            entry: &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x78],
            rip_relative: &[],
        },
        release: Function {
            rva: 0x4FB_0460,
            entry: &[0x56, 0x48, 0x83, 0xEC, 0x40],
            rip_relative: &[],
        },
        fills: [
            // tex_cpu_view_fill_rgba8_256x128_q
            ViewFill {
                function: Function {
                    rva: 0xB_4670,
                    entry: &[
                        0x48, 0x83, 0xEC, 0x28, 0x48, 0x83, 0x3D, 0x94, 0xBD, 0xE1, 0x07, 0x00,
                    ],
                    rip_relative: &[7],
                },
                view: 0x7ED_0408,
                texture: ViewTexture::Global(0x7C8_4470),
                layout: ViewLayout::Fixed(8),
            },
            // tex_cpu_view_fill_heightmap_bc7_q
            ViewFill {
                function: Function {
                    rva: 0xB_46E0,
                    entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
                    rip_relative: &[],
                },
                view: 0x7EC_8948,
                texture: ViewTexture::Getter {
                    call: 0x5CD_6EE0,
                    thrice: true,
                },
                layout: ViewLayout::Fixed(0),
            },
            // tex_cpu_view_fill_watersystemheightmap_q
            ViewFill {
                function: Function {
                    rva: 0xB_4760,
                    entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
                    rip_relative: &[],
                },
                view: 0x7ED_03C8,
                texture: ViewTexture::Getter {
                    call: 0x504_3E10,
                    thrice: true,
                },
                layout: ViewLayout::Fixed(2),
            },
            // tex_cpu_view_fill_efc05bbf_q
            ViewFill {
                function: Function {
                    rva: 0x1F_2960,
                    entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
                    rip_relative: &[],
                },
                view: 0x7EC_EB48,
                texture: ViewTexture::Getter {
                    call: 0x504_3D40,
                    thrice: true,
                },
                layout: ViewLayout::Fixed(3),
            },
            // tex_cpu_view_fill_9eaefcc6_q
            ViewFill {
                function: Function {
                    rva: 0x2D_EC90,
                    entry: &[
                        0x48, 0x83, 0xEC, 0x28, 0x48, 0x83, 0x3D, 0x94, 0x17, 0xBF, 0x07, 0x00,
                    ],
                    rip_relative: &[7],
                },
                view: 0x7ED_0428,
                texture: ViewTexture::Global(0x7C8_4480),
                layout: ViewLayout::Fixed(9),
            },
            // tex_cpu_view_fill_98d5b7cd_q
            ViewFill {
                function: Function {
                    rva: 0x2E7_8200,
                    entry: &[
                        0x48, 0x83, 0xEC, 0x28, 0x48, 0x83, 0x3D, 0xC4, 0x1F, 0x05, 0x05, 0x00,
                    ],
                    rip_relative: &[7],
                },
                view: 0x7EC_A1C8,
                texture: ViewTexture::Getter {
                    call: 0x504_3D70,
                    thrice: false,
                },
                layout: ViewLayout::ByHeight {
                    height: 2112,
                    at: 0,
                    otherwise: 5,
                },
            },
            // tex_cpu_view_fill_f8abfe2d_q
            ViewFill {
                function: Function {
                    rva: 0x2E7_82A0,
                    entry: &[
                        0x48, 0x83, 0xEC, 0x28, 0x48, 0x83, 0x3D, 0xA4, 0x37, 0x05, 0x05, 0x00,
                    ],
                    rip_relative: &[7],
                },
                view: 0x7EC_BA48,
                texture: ViewTexture::Getter {
                    call: 0x504_3CE0,
                    thrice: false,
                },
                layout: ViewLayout::ByHeight {
                    height: 2112,
                    at: 1,
                    otherwise: 6,
                },
            },
            // tex_cpu_view_fill_230beef4_q
            ViewFill {
                function: Function {
                    rva: 0x2E7_8340,
                    entry: &[
                        0x48, 0x83, 0xEC, 0x28, 0x48, 0x83, 0x3D, 0xA4, 0x80, 0x05, 0x05, 0x00,
                    ],
                    rip_relative: &[7],
                },
                view: 0x7ED_03E8,
                texture: ViewTexture::Getter {
                    call: 0x504_3D10,
                    thrice: false,
                },
                layout: ViewLayout::ByHeight {
                    height: 1056,
                    at: 4,
                    otherwise: 7,
                },
            },
        ],
        bc_level0: Function {
            rva: 0x56E_1990,
            entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28],
            rip_relative: &[],
        },
        wind_levels: Function {
            rva: 0x97_82F0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56],
            rip_relative: &[],
        },
        rows_from_memory: Function {
            rva: 0x404_D770,
            entry: &[0x55, 0x41, 0x57, 0x41, 0x56],
            rip_relative: &[],
        },
        ramp_address: CallSite {
            rva: 0x77_A75D,
            bytes: &[0xE8, 0xDE, 0x81, 0x85, 0x04],
        },
        ramp_layout: CallSite {
            rva: 0x77_A876,
            bytes: &[0xE8, 0x45, 0xF3, 0x1F, 0x00],
        },
        calls: MipsCalls {
            pool_release: 0x221_C130,
            round_size: 0x4FD_2840,
            file_offset: 0x4ED_31E0,
            file_object: 0x55C_4FE0,
            read: 0x19_41B0,
            issued_seq: 0x19_40C0,
            create_texture: 0x520_4E60,
            name_hash: 0x50E_2130,
            take_storage: 0x545_4CA0,
            release_ref: 0x4FB_0380,
            set_min_mip: 0x555_EB70,
            slot_set_min_mip: 0x4EC_C4F0,
            level_bytes: 0x3BD_D2C0,
            requested_bytes: 0x43C_5080,
            push_free: 0x516_B6B0,
            d3d_desc: 0x4EC_C7F0,
            view_alloc: 0x6_DE60,
            create_srv: 0x16_4EE0,
            view_desc: 0x4EC_C890,
            create_placed_srv: 0x4EC_C800,
            publish_record: 0x4EC_C830,
            dict_ready: 0x4E3_EE00,
            texture_by_hash: 0x2E_7220,
            readback_item: 0x5CA_C460,
            item_free_dest: 0x1F7_9130,
            item_free: 0x18E_F680,
            bits_per_element: 0x4D9_F3C0,
            linear_offset: 0x248_4B50,
            tls_init: 0x55D_B994,
            place_base: 0x4EC_5580,
            needs_state_track: 0x4EC_5500,
            alloc_state_track: 0x48_D790,
            plain_size: 0x97_9820,
            create_resource: 0x193_DE10,
            view_init: 0x4EC_5540,
            view_params_clamp: 0x54D_BDA0,
            cpu_address_of: 0x4FD_2940,
            release_parts: 0x4FB_0540,
            readback_sync_level: 0x97_9590,
            new16: 0x4F9_7130,
            item_free_source: 0x97_9E00,
            array_reserve: 0x579_1040,
            row_pitch: 0x16F_7250,
            slice_pitch: 0x16F_7280,
            level_extent: 0x515_1F10,
            level_depth: 0x97_9900,
            archetype_drawable: 0x4E9_1330,
            alloc_aligned: 0x4D9_C140,
            free: 0x4D9_C130,
        },
        globals: MipsGlobals {
            classes: 0x9C3_E1D0,
            slots: 0x9C3_E108,
            jobs_pending: 0x9C3_D808,
            jobs_reading: 0x9C3_D818,
            jobs_reading_tail: 0x9C3_D820,
            tracked: 0xA94_3AB8,
            readback_done: 0x8D4_2B44,
            readback_dict: 0x8D4_2B40,
            readback_texture: 0x8D4_2B48,
            readback_item: 0x8D4_2B50,
            readback_table: 0x8D4_2B60,
            readback_hash: 0xC4A9_C59F_29BB_24DD,
            tls_index: 0x6E0_8B2C,
            loaded_vtable: 0x61E_0370,
            view_params_all: 0x615_C120,
            virtual_free: 0x679_3A70,
            view_layouts: 0x7EC_88A0,
            layout_vtable: 0x61E_CEF0,
            default_view: 0x999_E9E0,
            files: 0x929_CF20,
        },
    }),
    gate_store: Some(GateStore {
        store: Function {
            rva: 0x44_B6B0,
            entry: &[
                0x48, 0x8B, 0x05, 0x19, 0xBF, 0x19, 0x07, 0x48, 0x85, 0xC0, 0x74, 0x0A, 0x48, 0x8B,
                0x0D, 0x3D, 0x63, 0x44, 0x06, 0x48, 0x89, 0x08, 0xC3,
            ],
            rip_relative: &[3, 15],
        },
        init: Function {
            rva: 0x247_9321,
            entry: &[
                0x48, 0x8B, 0x0D, 0xD8, 0x86, 0x41, 0x04, 0x45, 0x31, 0xC0, 0x31, 0xF6, 0x48, 0x89,
                0x08, 0x48, 0x8D, 0x0D, 0xE9, 0x5E, 0x16, 0x05,
            ],
            rip_relative: &[3, 18],
        },
        pointer: 0x75E_75D0,
        counter: 0x689_1A00,
    }),
    bvh: Some(Bvh {
        backing_call: CallSite {
            rva: 0x5B1_A71A,
            bytes: &[0xE8, 0x71, 0x18, 0xB9, 0xFF],
        },
        free_call: CallSite {
            rva: 0x5B1_A79D,
            bytes: &[0xE8, 0xFE, 0x07, 0x0E, 0xFB],
        },
        teardown_call: CallSite {
            rva: 0x248_3991,
            bytes: &[0xE8, 0x0A, 0x76, 0x77, 0xFE],
        },
        backing: Function {
            rva: 0x56A_BF90,
            entry: &[
                0x48, 0x83, 0xEC, 0x28, 0xB2, 0x01, 0xE8, 0x95, 0x92, 0x9C, 0xFA, 0x48, 0x85,
                0xC0, 0x74, 0x05, 0x48, 0x83, 0xC4, 0x28, 0xC3, 0xCC, 0xEB, 0xF8,
            ],
            rip_relative: &[],
        },
        free: Function {
            rva: 0xBF_AFA0,
            entry: &[0xE9, 0x0B, 0x00, 0x00, 0x00],
            rip_relative: &[],
        },
    }),
    vignette: Some(Vignette {
        build_call: CallSite {
            rva: 0x162_DDA4,
            bytes: &[0xE8, 0x07, 0x00, 0x00, 0x00],
        },
        values: 0xAB4_8D40,
        intensity: 0x2E5,
        gradient_colours: [0x2AF, 0x2C5],
        gradient_factors: [0x2BB, 0x2D1],
        requested: [0x765_9A80, 0x765_9B90],
    }),
    // Both the HeatHaze pass decision (0x17B_D8B4) and its shader flag
    // (0xAA_1241) call this predicate with the current view's haze settings.
    heat_haze: Some(Function {
        rva: 0xAA_1290,
        entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
        rip_relative: &[],
    }),
    depth_of_field: Some(DepthOfField {
        mode_store: 0x574_5131,
        mode_store_code: &[0x89, 0x86, 0xB8, 0x01, 0x00, 0x00],
    }),
    slot2: Some(Slot2 {
        // push r14/rsi/rdi/rbx; sub rsp, 0x28; lea r14, [g_MemPool2Lock]
        alloc_low: Function {
            rva: 0x221_A620,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x4C, 0x8D, 0x35, 0x58, 0x54, 0xFA, 0x04],
            rip_relative: &[12],
        },
        // push rsi/rdi/rbx; sub rsp, 0x20; test rdx, rdx; je; lea rbx, [g_MemPool2Lock]
        free: Function {
            rva: 0x53E_A000,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x85, 0xD2, 0x74, 0x37, 0x48, 0x8D],
            rip_relative: &[],
        },
        get_size: Function {
            rva: 0x509_2470,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x85, 0xD2, 0x74, 0x3F, 0x48, 0x8D],
            rip_relative: &[],
        },
        // push rsi/rdi; sub rsp, 0x28; lea rdi, [g_MemPool2Lock]
        largest_free: Function {
            rva: 0x4EE_2960,
            entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x8D, 0x3D, 0x1B, 0xD1, 0x2D, 0x02],
            rip_relative: &[9],
        },
        alloc_high: Function {
            rva: 0x221_A6E0,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x4C, 0x8D, 0x35, 0x98, 0x53, 0xFA, 0x04],
            rip_relative: &[12],
        },
        vtable: Words {
            rva: 0x618_83A0,
            slots: [
                (0, &0x1_4221_A620u64.to_le_bytes()),
                (2, &0x1_453E_A000u64.to_le_bytes()),
                (9, &0x1_4509_2470u64.to_le_bytes()),
                (16, &0x1_44EE_2960u64.to_le_bytes()),
                (39, &0x1_4221_A6E0u64.to_le_bytes()),
            ],
        },
        heap_call: CallSite {
            rva: 0x1E1_D4D6,
            bytes: &[0xE8, 0xE5, 0x27, 0x12, 0x04],
        },
        pipeline_cache_call: CallSite {
            rva: 0x248_EE5E,
            bytes: &[0xE8, 0xBD, 0xBE, 0xD8, 0xFF],
        },
    }),
    place_count: Some(PlaceCount {
        callers: [
            place!(0x23_C424, [0x97, 0xB1, 0xEB, 0x04], PlaceFamily::Other),
            // map data (sub_1404659b0)
            place!(0x46_59ED, [0xCE, 0x1B, 0xC9, 0x04], PlaceFamily::MapData),
            // ray-tracing structures (fwBvhStore_PlaceRoot)
            place!(0x4B_2194, [0x27, 0x54, 0xC4, 0x04], PlaceFamily::HostOnly),
            // drawable
            place!(0x54_BCD7, [0xE4, 0xB8, 0xBA, 0x04], PlaceFamily::Commit),
            // fragment
            place!(0x79_46C7, [0xF4, 0x2E, 0x96, 0x04], PlaceFamily::Commit),
            place!(0x88_ABD4, [0xE7, 0xC9, 0x86, 0x04], PlaceFamily::Other),
            place!(0x93_5923, [0x98, 0x1C, 0x7C, 0x04], PlaceFamily::Other),
            place!(0xCD_F787, [0x34, 0x7E, 0x41, 0x04], PlaceFamily::Commit),
            // particle
            place!(0x103_89C4, [0xF7, 0xEB, 0x0B, 0x04], PlaceFamily::Commit),
            place!(0x12E_82E4, [0xD7, 0xF2, 0xE0, 0x03], PlaceFamily::Other),
            place!(0x157_C9C4, [0xF7, 0xAB, 0xB7, 0x03], PlaceFamily::Other),
            place!(0x162_1437, [0x84, 0x61, 0xAD, 0x03], PlaceFamily::Commit),
            place!(0x169_7CF4, [0xC7, 0xF8, 0xA5, 0x03], PlaceFamily::Other),
            place!(0x185_5660, [0x5B, 0x1F, 0x8A, 0x03], PlaceFamily::Other),
            place!(0x1FC_A973, [0x48, 0xCC, 0x12, 0x03], PlaceFamily::Other),
            // meta data (fwMetaDataStore_PlaceResourceWithFixups)
            place!(0x222_1581, [0x3A, 0x60, 0xED, 0x02], PlaceFamily::PostFixup),
            place!(0x23C_5047, [0x74, 0x25, 0xD3, 0x02], PlaceFamily::Other),
            // texture dictionary (fwTxdStore_PlaceResource)
            place!(0x23C_55C3, [0xF8, 0x1F, 0xD3, 0x02], PlaceFamily::HostOnly),
            place!(0x23C_6AC4, [0xF7, 0x0A, 0xD3, 0x02], PlaceFamily::Other),
            place!(0x23C_D6A4, [0x17, 0x9F, 0xD2, 0x02], PlaceFamily::Other),
            place!(0x299_4AD7, [0xE4, 0x2A, 0x76, 0x02], PlaceFamily::Other),
            place!(0x2BA_EC84, [0x37, 0x89, 0x54, 0x02], PlaceFamily::Commit),
            // map types (fwMapTypesStore_PlaceResource)
            place!(0x4E8_B2AF, [0x0C, 0xC3, 0x26, 0x00], PlaceFamily::PostFixup),
            place!(0x582_EABB, [0x00, 0x8B, 0x8C, 0xFF], PlaceFamily::Commit),
            place!(0x583_ED40, [0x7B, 0x88, 0x8B, 0xFF], PlaceFamily::Other),
            place!(0x58C_1B00, [0xBB, 0x5A, 0x83, 0xFF], PlaceFamily::Other),
            place!(0x591_AD00, [0xBB, 0xC8, 0x7D, 0xFF], PlaceFamily::Other),
            place!(0x596_6DC0, [0xFB, 0x07, 0x79, 0xFF], PlaceFamily::Other),
            place!(0x5AD_030A, [0xB1, 0x72, 0x62, 0xFF], PlaceFamily::Other),
            place!(0x5AE_B5AD, [0x0E, 0xC0, 0x60, 0xFF], PlaceFamily::Other),
        ],
        // The drawable dictionary (sub_1450ea770).
        nv05_caller: PlaceFamily::Commit,
        post_fixup_calls: [
            CallSite {
                rva: 0x46_5A47,
                bytes: &[0xE8, 0x64, 0x93, 0x93, 0x04],
            },
            CallSite {
                rva: 0x4E8_B340,
                bytes: &[0xE8, 0x6B, 0x3A, 0xF1, 0xFF],
            },
            CallSite {
                rva: 0x222_1654,
                bytes: &[0xE8, 0x57, 0xD7, 0xB7, 0x02],
            },
        ],
        external_maps: ExternalMaps {
            branch: 0x4EF_C836,
            code: &[
                0x8B, 0x54, 0x24, 0x2C, 0x48, 0x8D, 0x0D, 0xDF, 0xE0, 0x74, 0x02, 0xE8, 0x8A, 0x74, 0x08, 0xFC,
                0x80, 0x78, 0x10, 0x01, 0x74, 0x17, 0xB9, 0x00, 0x00, 0x00, 0x60, 0xC6, 0x46, 0x09, 0x01, 0x48,
                0x89, 0x4E, 0x18, 0x48, 0x8B, 0x40, 0x08, 0x48, 0x89, 0x46, 0x28, 0xEB, 0xC8, 0x41, 0xC6, 0x06,
                0x01, 0xB9, 0x00, 0x00, 0x00, 0x50, 0xEB, 0xE7,
            ],
            allocator: 0x501_41E0,
            allocator_head: &[
                0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28,
                0x40, 0x8A, 0x2A, 0x8A, 0x42, 0x01, 0x48, 0x89, 0xD6, 0x40, 0x08, 0xE8, 0x0F, 0x84, 0x01, 0x01,
                0x00, 0x00, 0x48, 0x89, 0xCF, 0x48, 0x89, 0xF1, 0x4C, 0x89, 0xC3, 0xE8, 0xC0, 0x39, 0x0E, 0xFB,
                0x4C, 0x8D, 0x7E, 0x10, 0x84, 0xC0, 0x0F, 0x84, 0x9F, 0x00, 0x00, 0x00, 0x48, 0x8D, 0x87, 0xF8,
                0xBB, 0x00, 0x00, 0x41, 0xB5, 0x01, 0x45, 0x31, 0xE4, 0x48, 0x89, 0x44, 0x24, 0x20, 0x41, 0x8D,
                0x45, 0xFF, 0x0F, 0xB6, 0xC8, 0x4C, 0x8D, 0x34, 0x49, 0x4B, 0x8B, 0x4C, 0xF7, 0x10, 0x48, 0x81,
                0xF9, 0x01, 0x08, 0x00, 0x00, 0x72, 0x37, 0x40, 0x38, 0xE8, 0x0F, 0x93, 0xC2, 0xE8, 0xDE, 0x00,
                0x00, 0x00, 0x4B, 0x8D, 0x0C, 0xF7, 0x48, 0x85, 0xC0, 0x48, 0x89, 0x41, 0x08, 0x0F, 0x94, 0xC0,
                0x41, 0x0F, 0xB6, 0xCD, 0x41, 0xFE, 0xC5, 0x41, 0x08, 0xC4, 0x0F, 0xB6, 0x2E, 0x0F, 0xB6, 0x46,
                0x01, 0x01, 0xE8, 0x66, 0x39, 0xC8, 0x0F, 0x86, 0x81, 0x00, 0x00, 0x00, 0xEB, 0xB0, 0x8D, 0x91,
                0xFF, 0x00, 0x00, 0x00, 0x83, 0xC1, 0x0F, 0x81, 0xE2, 0x00, 0x1F, 0x00, 0x00, 0x81, 0xE1, 0xF0,
                0x1F, 0x00, 0x00, 0x40, 0x38, 0xE8, 0x48, 0x0F, 0x43, 0xCA, 0x0F, 0x93, 0x87, 0x28, 0xBC, 0x00,
                0x00, 0x45, 0x31, 0xC0, 0x48, 0x89, 0xCA, 0x48, 0x8B, 0x4C, 0x24, 0x20,
            ],
            allocator_tail: &[
                0x8A, 0x8F, 0x29, 0xBC, 0x00, 0x00, 0x08, 0x0B, 0xEB, 0x97, 0xB3, 0x01, 0x45, 0x31, 0xE4, 0x8D,
                0x43, 0xFF, 0x0F, 0xB6, 0xC0, 0x4C, 0x8D, 0x34, 0x40, 0x40, 0x38, 0xE8, 0x4B, 0x8B, 0x4C, 0xF7,
                0x10, 0x0F, 0x93, 0xC2, 0xE8, 0x56, 0x00, 0x00, 0x00, 0x48, 0x85, 0xC0, 0x4B, 0x89, 0x44, 0xF7,
                0x08, 0x0F, 0xB6, 0xCB, 0x0F, 0x94, 0xC0, 0x0F, 0xB6, 0x2E, 0x89, 0xCB, 0x41, 0x08, 0xC4, 0x0F,
                0xB6, 0x46, 0x01, 0xFE, 0xC3, 0x01, 0xE8, 0x66, 0x39, 0xC8, 0x77, 0xC3, 0x41, 0xF6, 0xC4, 0x01,
                0x75, 0x1B, 0x48, 0x8B, 0x46, 0x18, 0x48, 0x89, 0x46, 0x08, 0xB0, 0x01, 0x48, 0x83, 0xC4, 0x28,
                0x5B, 0x5D, 0x5F, 0x5E, 0x41, 0x5C, 0x41, 0x5D, 0x41, 0x5E, 0x41, 0x5F, 0xC3, 0x48, 0x89, 0xF9,
                0x48, 0x89, 0xF2, 0xE8, 0x17, 0xA7, 0xF7, 0xFF, 0x31, 0xC0, 0xEB, 0xE0,
            ],
            request_call: 0x259_12F5,
            request_call_code: &[
                0x4D, 0x8B, 0x26, 0x45, 0x0F, 0xB6, 0xAC, 0x24, 0x8B, 0x00, 0x00, 0x00, 0x4D, 0x01, 0x6C, 0x24,
                0x28, 0xC6, 0x44, 0x24, 0x2F, 0x00, 0x48, 0x8B, 0x0D, 0x7E, 0x4A, 0x63, 0x05, 0x48, 0x85, 0xC9,
                0x74, 0x5B, 0x49, 0x8D, 0x54, 0x24, 0x08, 0x49, 0x89, 0xF8, 0xE8, 0xBC, 0x2E, 0xA8, 0x02,
            ],
            chunk_alloc: 0x501_4330,
            chunk_alloc_code: &[
                0x56, 0x48, 0x81, 0xEC, 0x90, 0x00, 0x00, 0x00, 0x41, 0x89, 0xD0, 0x31, 0xF6, 0x48, 0x8D, 0x44,
                0x24, 0x20, 0x41, 0x80, 0xF0, 0x01, 0x48, 0x89, 0x30, 0x44, 0x88, 0x00, 0x88, 0x50, 0x01, 0x48,
                0x89, 0x48, 0x20, 0x48, 0x89, 0xC1, 0xE8, 0x15, 0x00, 0x00, 0x00,
            ],
        },
        txd_store: TxdStore {
            init: 0x5BC_3FC9,
            init_code: &[
                0x48, 0x8D, 0x05, 0xF0, 0xB7, 0x60, 0x00, // lea rax, [rip + 0x60b7f0]  (vtable 0x1461cf7c0)
                0xC5, 0xF8, 0x57, 0xC0, // vxorps xmm0, xmm0, xmm0
                0x48, 0x89, 0x05, 0xAD, 0xEE, 0xF7, 0x04, // mov [rip + 0x4f7eead], rax  (store 0x14ab42e88)
            ],
            place_slot: &0x1_423C_5540u64.to_le_bytes(),
        },
    }),
    title_writes: Some(TitleWrites {
        // The whole function. The site is its first instruction; the loop's branch lands at +0x10.
        explicit_writeback: WriteSite {
            rva: 0x4E4_B670,
            code: &[
                0x48, 0x8D, 0x44, 0x0A, 0xFF, // lea rax, [rdx + rcx - 1]   <- site (5)
                0x48, 0x83, 0xE1, 0xC0, // and rcx, -0x40
                0x0F, 0x1F, 0x80, 0x00, 0x00, 0x00, 0x00, // nop dword [rax]
                0x66, 0x0F, 0xAE, 0x31, // clwb [rcx]             (+0x10, the loop)
                0x48, 0x83, 0xC1, 0x40, // add rcx, 0x40
                0x48, 0x39, 0xC1, // cmp rcx, rax
                0x76, 0xF3, // jbe +0x10
                0xC3, // ret
            ],
            at: 0,
            len: 5,
            before: 0,
            span: Span::RcxCount,
            resume: Resume::Behind,
        },
        // From the record's address to the tail jump to fwEntityBatch_MarkInstanceBoundsDirty.
        // The function's early outs land at +0x27 (0x144fbbf09), behind this run.
        entity_transform: WriteSite {
            rva: 0x4FB_BEE2,
            code: &[
                0x89, 0xD1, // mov ecx, edx
                0x89, 0xD7, // mov edi, edx
                0x4C, 0x89, 0xC2, // mov rdx, r8
                0x48, 0xC1, 0xE1, 0x06, // shl rcx, 6
                0x48, 0x03, 0x88, 0x90, 0x00, 0x00, 0x00, // add rcx, [rax + 0x90]
                0xE8, 0x37, 0x89, 0xF5, 0xFF, // call Matrix34_PackTranslationInW (+0x4f14830)
                0x48, 0x89, 0xF1, // mov rcx, rsi            <- site (5)
                0x89, 0xFA, // mov edx, edi
                0x48, 0x83, 0xC4, 0x28, // add rsp, 0x28
                0x5F, // pop rdi
                0x5E, // pop rsi
                0xE9, 0x87, 0xFB, 0x00, 0x00, // jmp MarkInstanceBoundsDirty (+0x4fcba90)
            ],
            at: 23,
            len: 5,
            before: 0,
            span: Span::Rcx { offset: 0, len: 0x30 },
            resume: Resume::Behind,
        },
        // From the record's address to the function's ret; the loop's branch lands at +0xe.
        entity_z: WriteSite {
            rva: 0xA1_254E,
            code: &[
                0x48, 0xC1, 0xE1, 0x06, // shl rcx, 6
                0x48, 0x8D, 0x4C, 0x08, 0x20, // lea rcx, [rax + rcx + 0x20]
                0xC5, 0xF9, 0x6E, 0x49, 0x0C, // vmovd xmm1, [rcx + 0xc]
                0xC5, 0xF9, 0x7E, 0xC8, // vmovd eax, xmm1          (+0xe, the loop)
                0xC5, 0xF2, 0x58, 0xC8, // vaddss xmm1, xmm1, xmm0
                0xC5, 0xF9, 0x7E, 0xCA, // vmovd edx, xmm1
                0xF0, 0x0F, 0xB1, 0x51, 0x0C, // lock cmpxchg [rcx + 0xc], edx   <- site (5)
                0xC5, 0xF9, 0x6E, 0xC8, // vmovd xmm1, eax
                0x75, 0xE9, // jne +0xe
                0xC3, // ret
            ],
            at: 26,
            len: 5,
            before: 5,
            span: Span::RcxIfStored { offset: 0xC, len: 4 },
            resume: Resume::Behind,
        },
        // From the records' base to the jump to the function's ret (0x1455c76f9).
        entity_distance: WriteSite {
            rva: 0x55C_7725,
            code: &[
                0x48, 0x8B, 0x92, 0x90, 0x00, 0x00, 0x00, // mov rdx, [rdx + 0x90]
                0x89, 0xC0, // mov eax, eax
                0x48, 0xC1, 0xE0, 0x06, // shl rax, 6
                0xC5, 0xFA, 0x2A, 0xC1, // vcvtsi2ss xmm0, xmm0, ecx
                0xC4, 0xE3, 0x79, 0x1D, 0xC0, 0x03, // vcvtps2ph xmm0, xmm0, 3
                0xC4, 0xE3, 0x79, 0x15, 0x44, 0x02, 0x3C, 0x00, // vpextrw [rdx + rax + 0x3c], xmm0, 0   <- site (8)
                0xEB, 0xB3, // jmp ret (+0x55c76f9)
            ],
            at: 23,
            len: 8,
            before: 8,
            span: Span::RdxRax { offset: 0x3C, len: 2 },
            resume: Resume::Behind,
        },
        // From the vertex loop's exit test to the instruction behind the hand-over (Hufflez's
        // `graphics.vehicle_glass_vb_initial` pattern). The loop's branch goes back to
        // 0x140f834ea; the early out at 0x140f834c5 (no vertices) lands on the site's first byte.
        glass_initial: WriteSite {
            rva: 0xF8_38B5,
            code: &[
                0x48, 0x39, 0xC1, // cmp rcx, rax
                0x0F, 0x82, 0x2C, 0xFC, 0xFF, 0xFF, // jb 0x140f834ea (the vertex loop)
                0x49, 0x8B, 0x47, 0x28, // mov rax, [r15 + 0x28]       <- site (8)
                0x49, 0x89, 0x47, 0x20, // mov [r15 + 0x20], rax
                0x49, 0xC7, 0x47, 0x28, 0x00, 0x00, 0x00, 0x00, // mov qword [r15 + 0x28], 0
                0x80, 0x7C, 0x24, 0x76, 0x00, // cmp byte [rsp + 0x76], 0
            ],
            at: 9,
            len: 8,
            before: 4,
            span: Span::GlassVertices(Wrapper::Rax),
            resume: Resume::Behind,
        },
        // From the last vertex call of the loop to its success epilogue (Hufflez's
        // `graphics.vehicle_glass_vb_rebuild` pattern). The loop's end (0x1409b1d6c) and its
        // no-vertex out (0x1409b1d34) jump to the epilogue's first byte.
        glass_rebuild: WriteSite {
            rva: 0x9B_2370,
            code: &[
                0xE8, 0x4B, 0x00, 0x00, 0x00, // call 0x1409b23c0 (grcVertexBuffer_WritePackedVertex)
                0x80, 0xA6, 0xEC, 0x00, 0x00, 0x00, 0x7F, // and byte [rsi + 0xec], 0x7f
                0x41, 0x83, 0xC7, 0x03, // add r15d, 3
                0xE9, 0xDB, 0xF9, 0xFF, 0xFF, // jmp 0x1409b1d60 (the loop)
                0x48, 0x81, 0xC4, 0x38, 0x01, 0x00, 0x00, // add rsp, 0x138   <- site (20)
                0x5B, // pop rbx
                0x5D, // pop rbp
                0x5F, // pop rdi
                0x5E, // pop rsi
                0x41, 0x5C, // pop r12
                0x41, 0x5D, // pop r13
                0x41, 0x5E, // pop r14
                0x41, 0x5F, // pop r15
                0xC3, // ret
            ],
            at: 21,
            len: 20,
            before: 0,
            span: Span::GlassVertices(Wrapper::ComponentOnStack(0x70)),
            resume: Resume::Returns,
        },
        // From the failed build's clear of the wrapper to the function's ret (Hufflez's
        // `graphics.vehicle_glass_vb_tracked` pattern): the jump over the success flag, then
        // xmm6-15 restored, then the epilogue.
        glass_tracked: WriteSite {
            rva: 0x336_1CC4,
            code: &[
                0x48, 0xC7, 0x46, 0x20, 0x00, 0x00, 0x00, 0x00, // mov qword [rsi + 0x20], 0
                0xEB, 0x07, // jmp 0x143361cd5
                0x80, 0x8E, 0xEC, 0x00, 0x00, 0x00, 0x80, // or byte [rsi + 0xec], 0x80
                0xC5, 0xF8, 0x28, 0xB4, 0x24, 0xE0, 0x00, 0x00, 0x00, // vmovaps xmm6, [rsp + 0xe0]  (0x143361cd5)
                0xC5, 0xF8, 0x28, 0xBC, 0x24, 0xF0, 0x00, 0x00, 0x00, // vmovaps xmm7, [rsp + 0xf0]
                0xC5, 0x78, 0x28, 0x84, 0x24, 0x00, 0x01, 0x00, 0x00, // vmovaps xmm8, [rsp + 0x100]
                0xC5, 0x78, 0x28, 0x8C, 0x24, 0x10, 0x01, 0x00, 0x00, // vmovaps xmm9, [rsp + 0x110]
                0xC5, 0x78, 0x28, 0x94, 0x24, 0x20, 0x01, 0x00, 0x00, // vmovaps xmm10, [rsp + 0x120]
                0xC5, 0x78, 0x28, 0x9C, 0x24, 0x30, 0x01, 0x00, 0x00, // vmovaps xmm11, [rsp + 0x130]
                0xC5, 0x78, 0x28, 0xA4, 0x24, 0x40, 0x01, 0x00, 0x00, // vmovaps xmm12, [rsp + 0x140]
                0xC5, 0x78, 0x28, 0xAC, 0x24, 0x50, 0x01, 0x00, 0x00, // vmovaps xmm13, [rsp + 0x150]
                0xC5, 0x78, 0x28, 0xB4, 0x24, 0x60, 0x01, 0x00, 0x00, // vmovaps xmm14, [rsp + 0x160]
                0xC5, 0x78, 0x28, 0xBC, 0x24, 0x70, 0x01, 0x00, 0x00, // vmovaps xmm15, [rsp + 0x170]
                0x48, 0x81, 0xC4, 0x88, 0x01, 0x00, 0x00, // add rsp, 0x188   <- site (20)
                0x5B, // pop rbx
                0x5D, // pop rbp
                0x5F, // pop rdi
                0x5E, // pop rsi
                0x41, 0x5C, // pop r12
                0x41, 0x5D, // pop r13
                0x41, 0x5E, // pop r14
                0x41, 0x5F, // pop r15
                0xC3, // ret
            ],
            at: 107,
            len: 20,
            before: 0,
            span: Span::GlassVertices(Wrapper::ComponentInRsi),
            resume: Resume::Returns,
        },
        // From the entry to the record's format test (Hufflez's `stream.cpu_map_unmap` pattern).
        // The null resource's early `ret` and its branch lie behind the site.
        cpu_unmap: WriteSite {
            rva: 0x4E8_ABE0,
            code: &[
                0x49, 0x89, 0xC8, // mov r8, rcx                <- site (7)
                0x48, 0x8B, 0x49, 0x10, // mov rcx, [rcx + 0x10]   (the device resource)
                0x48, 0x85, 0xC9, // test rcx, rcx
                0x75, 0x01, // jne 0x144e8abed
                0xC3, // ret
                0x49, 0x8B, 0x50, 0x30, // mov rdx, [r8 + 0x30]
                0x0F, 0xB7, 0x42, 0x10, // movzx eax, word [rdx + 0x10]
                0x41, 0x89, 0xC1, // mov r9d, eax
                0x41, 0x81, 0xE1, 0x80, 0x1F, 0x00, 0x00, // and r9d, 0x1f80
                0x66, 0x41, 0x81, 0xF9, 0x80, 0x09, // cmp r9w, 0x980
            ],
            at: 0,
            len: 7,
            before: 0,
            span: Span::CpuUnmap {
                bink_returns: [0x442_F802, 0x442_F869, 0x442_F8D0, 0x442_F937, 0x442_F99E],
            },
            resume: Resume::Behind,
        },
        // From the multi-chunk path's call of the stream's vtable +0x3f8 to its tail call
        // (Hufflez's `stream.sw_decode_multi` pattern). The single-chunk branch (0x141330a90)
        // lands behind the run.
        decode_multi: WriteSite {
            rva: 0x133_0A92,
            code: &[
                0x48, 0x89, 0xFA, // mov rdx, rdi
                0x41, 0xFF, 0x91, 0xF8, 0x03, 0x00, 0x00, // call [r9 + 0x3f8]
                0x48, 0x89, 0xC1, // mov rcx, rax                <- site (17)
                0x48, 0x89, 0xF2, // mov rdx, rsi
                0x48, 0x83, 0xC4, 0x28, // add rsp, 0x28
                0x5F, // pop rdi
                0x5E, // pop rsi
                0xE9, 0x23, 0x02, 0x00, 0x00, // jmp 0x141330cd0 (the multi-chunk decoder)
            ],
            at: 10,
            len: 17,
            before: 6,
            span: Span::DecodeAdvance { cursor: DECODE_CURSOR },
            resume: Resume::TailCall,
        },
        // From the single-chunk path's call of the stream's vtable +0x2f8 to the shared failure
        // exit's ret (Hufflez's `stream.sw_decode_single` pattern), which the null-stream branches
        // (0x141330a60, 0x141330a6b) land on.
        decode_single: WriteSite {
            rva: 0x133_0AAD,
            code: &[
                0x44, 0x89, 0xC2, // mov edx, r8d
                0x41, 0xFF, 0x91, 0xF8, 0x02, 0x00, 0x00, // call [r9 + 0x2f8]
                0x89, 0xC1, // mov ecx, eax                  <- site (16)
                0x48, 0x89, 0xF2, // mov rdx, rsi
                0x48, 0x83, 0xC4, 0x28, // add rsp, 0x28
                0x5F, // pop rdi
                0x5E, // pop rsi
                0xE9, 0xB9, 0x08, 0x00, 0x00, // jmp 0x141331380 (the single-chunk decoder)
                0x31, 0xC0, // xor eax, eax              (0x141330ac7)
                0x48, 0x83, 0xC4, 0x28, // add rsp, 0x28
                0x5F, // pop rdi
                0x5E, // pop rsi
                0xC3, // ret
            ],
            at: 10,
            len: 16,
            before: 5,
            span: Span::DecodeAdvance { cursor: DECODE_CURSOR },
            resume: Resume::TailCall,
        },
        // Bink_RegisterTexturePlanes's unmap calls, one per plane (Hufflez's
        // `Bink_RegisterTexturePlanes{,_end}` range, 0x14442f760..=0x14442f9d8, holds these five
        // and no other call of the unmap or its jmp at 0x144e8abd0).
        bink_plane_unmaps: [
            CallSite { rva: 0x442_F7FD, bytes: &[0xE8, 0xDE, 0xB3, 0xA5, 0x00] },
            CallSite { rva: 0x442_F864, bytes: &[0xE8, 0x77, 0xB3, 0xA5, 0x00] },
            CallSite { rva: 0x442_F8CB, bytes: &[0xE8, 0x10, 0xB3, 0xA5, 0x00] },
            CallSite { rva: 0x442_F932, bytes: &[0xE8, 0xA9, 0xB2, 0xA5, 0x00] },
            CallSite { rva: 0x442_F999, bytes: &[0xE8, 0x42, 0xB2, 0xA5, 0x00] },
        ],
    }),
    frame_trace: Some(FrameTrace {
        mark: Function {
            rva: 0xA1_C290,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30],
            rip_relative: &[],
        },
    }),
    // Retail render-phase table and invoke prologue ported from gamingwithhomie/larp.
    render_phases: Some(RenderPhases {
        // `mov edx, [rcx+18h]; mov rax, [rcx+8]`.
        invoke: Function {
            rva: 0x43C_3890,
            entry: &[0x8B, 0x51, 0x18, 0x48, 0x8B, 0x41, 0x08],
            rip_relative: &[],
        },
        id: 0x1C,
        names: &[
            (1, "lighting"),
            (2, "radar"),
            (6, "video"),
            (7, "script"),
            (9, "trees"),
            (10, "scene"),
            (11, "scene, water"),
            (15, "scene, post effects"),
            (17, "water surface"),
            (18, "reflection map"),
            (19, "indirect lighting"),
            (21, "paraboloid shadows"),
            (22, "cascade shadows"),
            (23, "cascade shadows 0"),
            (24, "cascade shadows 1"),
            (25, "cascade shadows 2"),
            (26, "cascade shadows 3"),
            (29, "phone"),
            (30, "hud"),
            (31, "front end"),
            (32, "preamble"),
            (33, "terrain virtual texture"),
            (34, "height map"),
            (35, "g-buffer"),
            (36, "sky and environment prepass"),
            (38, "ped damage"),
            (40, "rain update"),
            (41, "rain collision map"),
            (43, "mirror reflection"),
            (44, "trail map"),
            (45, "meshlet flush"),
            (46, "ray-traced local shadows"),
            (47, "ray-traced directional shadows"),
            (48, "hair cascade shadows"),
            (59, "lens distortion"),
            (62, "begin of the frame's draws"),
            (64, "end of the frame's draws"),
            (65, "g-buffer, depth prepass"),
            (66, "g-buffer, first"),
            (67, "g-buffer, opaque"),
            (69, "g-buffer, batch lod"),
            (70, "g-buffer, lod"),
            (73, "g-buffer, cutout"),
            (74, "g-buffer, decals"),
            (76, "g-buffer, trees"),
            (77, "g-buffer, grass"),
            (78, "g-buffer, ray-tracing structures"),
            (79, "g-buffer, hair"),
            (82, "g-buffer, last"),
        ],
    }),
}];
