use super::*;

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
        readback_dest: Function {
            rva: 0x97_99E0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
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
        lock: 0x71B_FAD8,
        lock_fn: 0x4B40,
        unlock_fn: 0x4D9_DAB0,
        used: 0x98D_26D8,
        budget: 0x9C3_E060,
        starved: 0x98D_26D0,
        peak: 0x75D_DB98,
        categories: 0x98D_26E0,
        prereserved: 0x71B_F970,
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
}];
