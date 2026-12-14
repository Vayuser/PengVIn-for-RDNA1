use super::{Check, Checks, Function};

#[derive(Debug, Clone, Copy)]
pub struct Mips {
    pub residency_update: Function,
    pub release_levels: Function,
    pub release_ready: Function,
    pub drop_ready: Function,
    pub swap_in: Function,
    pub slot_free_memory: Function,
    pub gpu_address: Function,
    pub write_view: Function,
    pub rewrite_view: Function,
    pub readback_once: Function,
    pub init_loaded: Function,
    pub release: Function,
    pub fills: [ViewFill; 8],
    pub bc_level0: Function,
    pub wind_levels: Function,
    /// `tex_rows_u32_read_from_memory_q(object)`: the rows of dwords an
    /// archetype extension object keeps, read from a texture's memory.
    pub rows_from_memory: Function,
    /// The two calls inside `tex_colour_ramp_sample_cpu_q` that name texture
    /// memory, made to call ours (the function itself stands): of
    /// `tex_cpu_address_of_q(memory, resource)` and of
    /// `tex_xg_layout_create_q(description block)`.
    pub ramp_address: CallSite,
    pub ramp_layout: CallSite,
    pub calls: MipsCalls,
    pub globals: MipsGlobals,
}

#[derive(Debug, Clone, Copy)]
pub struct CallSite {
    pub rva: usize,
    pub bytes: &'static [u8; 5],
}

impl CallSite {
    pub fn target(&self) -> usize {
        let displacement =
            i32::from_le_bytes([self.bytes[1], self.bytes[2], self.bytes[3], self.bytes[4]]);
        (self.rva + self.bytes.len()).wrapping_add_signed(displacement as isize)
    }

    pub(crate) fn push(&self, group: &'static str, entry: &str, out: &mut Vec<Check>) {
        out.push(Check {
            group,
            entry: entry.to_owned(),
            rva: self.rva,
            expect: self.bytes,
        });
    }
}

/// A CPU sampler view's fill: the function, the view it fills (by offset in
/// the image: +8 the texels' address, +16 width | height << 32, +24 the
/// layout object), where it finds its texture, and which entry of
/// `g_tex_cpu_view_layouts_q` it gives the view.
#[derive(Debug, Clone, Copy)]
pub struct ViewFill {
    pub function: Function,
    pub view: usize,
    pub texture: ViewTexture,
    pub layout: ViewLayout,
}

#[derive(Debug, Clone, Copy)]
pub enum ViewTexture {
    Global(usize),
    /// A getter of no argument; `thrice`: called to test, then for the
    /// texture, then for the texture whose swizzle picks the layout.
    Getter { call: usize, thrice: bool },
}

/// The fill's entry of `g_tex_cpu_view_layouts_q` (10 more for a texture of
/// swizzle mode 9).
#[derive(Debug, Clone, Copy)]
pub enum ViewLayout {
    Fixed(usize),
    /// Entry `at` for a texture `height` rows high (the view's height then
    /// the constant), else `otherwise`.
    ByHeight {
        height: u16,
        at: usize,
        otherwise: usize,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct MipsCalls {
    /// `xmem_stream_pool_release(bytes)`: `g_mem_stream_pool_used -= bytes`
    /// under the pager's lock (a break when it would go negative).
    pub pool_release: usize,
    pub round_size: usize,
    pub file_offset: usize,
    pub file_object: usize,
    pub read: usize,
    pub issued_seq: usize,
    pub create_texture: usize,
    pub name_hash: usize,
    pub take_storage: usize,
    pub release_ref: usize,
    pub set_min_mip: usize,
    pub slot_set_min_mip: usize,
    pub level_bytes: usize,
    pub requested_bytes: usize,
    pub push_free: usize,
    /// `tex_desc_to_d3d_desc_thunk(out, rage_tex_desc, bind, allow swizzle)`:
    /// the console's 56-byte resource description.
    pub d3d_desc: usize,
    pub view_alloc: usize,
    pub create_srv: usize,
    /// `sub_144ECC890(out, view desc)`: the view description (40 bytes) as
    /// the console's 16 dwords of device method 0x230.
    pub view_desc: usize,
    /// `desc_create_placed_srv(resource desc, view desc, slot)`: device
    /// method 0x230, then `desc_publish_record(slot, 0)`.
    pub create_placed_srv: usize,
    pub publish_record: usize,
    pub dict_ready: usize,
    pub texture_by_hash: usize,
    pub readback_item: usize,
    /// `sub_141F79130(item)`: frees the item's copy destination (+0x50).
    pub item_free_dest: usize,
    pub item_free: usize,
    pub bits_per_element: usize,
    /// `tex_xg_layout_linear_offset_vfn_q`: the layout object's vt+24 that
    /// a readback item's plain-image mode reads rows with.
    pub linear_offset: usize,
    /// `sub_1455DB994()`: the calling thread's static TLS block made, where
    /// its byte +8 is 0 (the title tests it before it uses a readback item).
    pub tls_init: usize,
    pub place_base: usize,
    pub needs_state_track: usize,
    pub alloc_state_track: usize,
    pub plain_size: usize,
    pub create_resource: usize,
    pub view_init: usize,
    pub view_params_clamp: usize,
    pub cpu_address_of: usize,
    pub release_parts: usize,
    pub readback_sync_level: usize,
    pub new16: usize,
    /// `tex_readback_item_free_copied_src_q(item)`: frees +0x18 when the
    /// item copied out (+0x49).
    pub item_free_source: usize,
    /// `array_ptr_reserve_q(array, count)`: {+0 capacity, +4 count, +8 items}.
    pub array_reserve: usize,
    pub row_pitch: usize,
    pub slice_pitch: usize,
    pub level_extent: usize,
    pub level_depth: usize,
    /// `archetype_drawable_q(archetype) -> drawable`: by the archetype's
    /// kind (+132) and index (+88), from its store; 0 while not loaded.
    pub archetype_drawable: usize,
    /// The allocator of the calling thread: `sub_144D9C140(alignment,
    /// bytes) -> memory` and `j_j_xmem_free_any_allocator_0(memory)`.
    pub alloc_aligned: usize,
    pub free: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct MipsGlobals {
    /// `g_tex_mip_class_table` (56-byte classes, the array itself) and
    /// `g_tex_mip_slots` (a pointer to the 16-byte slots).
    pub classes: usize,
    pub slots: usize,
    /// `g_tex_mip_jobs_pending`, and `g_tex_mip_jobs_reading` with its tail.
    pub jobs_pending: usize,
    pub jobs_reading: usize,
    pub jobs_reading_tail: usize,
    /// `word_14A943AB8`: a texture is tracked (has a resource object of its
    /// own) when its +0x12 minus 1 is below this u16.
    pub tracked: usize,
    /// The one mip texture the CPU reads: the done flag (byte), the
    /// dictionary (u32), the texture and the item (pointers), the table of
    /// 16-byte texels.
    pub readback_done: usize,
    pub readback_dict: usize,
    pub readback_texture: usize,
    pub readback_item: usize,
    pub readback_table: usize,
    /// The name hash the reader finds its texture by (an immediate in its
    /// code, not an offset), and `TlsIndex`, the title's static TLS slot (u32).
    pub readback_hash: u64,
    pub tls_index: usize,
    /// The loaded texture's vtable (`off_1461E0370`), the view parameters'
    /// 16 bytes that show every level and slice (`xmmword_14615C120`), the
    /// import slot of `VirtualFree`, `g_tex_cpu_view_layouts_q` (20
    /// pointers) and the XG layout object's vtable (`off_1461ECEF0`).
    pub loaded_vtable: usize,
    pub view_params_all: usize,
    pub virtual_free: usize,
    pub view_layouts: usize,
    pub layout_vtable: usize,
    /// `qword_14999E9E0`: the view of the default texture that stands in
    /// where an object's texture is missing.
    pub default_view: usize,
    /// `g_tex_mip_files`: the registered mip files' records (56 bytes; +0
    /// the file's texinfos, 8 bytes each; +36 the hash of the file's path),
    /// an array of pointers indexed by a texinfo's byte +4.
    pub files: usize,
}

impl Checks for Mips {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        let Self {
            residency_update,
            release_levels,
            release_ready,
            drop_ready,
            swap_in,
            slot_free_memory,
            gpu_address,
            write_view,
            rewrite_view,
            readback_once,
            init_loaded,
            release,
            fills,
            bc_level0,
            wind_levels,
            rows_from_memory,
            ramp_address,
            ramp_layout,
            calls: _,
            globals: _,
        } = self;
        residency_update.push(group, "residency_update", out);
        release_levels.push(group, "release_levels", out);
        release_ready.push(group, "release_ready", out);
        drop_ready.push(group, "drop_ready", out);
        swap_in.push(group, "swap_in", out);
        slot_free_memory.push(group, "slot_free_memory", out);
        gpu_address.push(group, "gpu_address", out);
        write_view.push(group, "write_view", out);
        rewrite_view.push(group, "rewrite_view", out);
        readback_once.push(group, "readback_once", out);
        init_loaded.push(group, "init_loaded", out);
        release.push(group, "release", out);
        for (i, f) in fills.iter().enumerate() {
            let ViewFill {
                function,
                view: _,
                texture: _,
                layout: _,
            } = f;
            function.push(group, &format!("fills[{i}]"), out);
        }
        bc_level0.push(group, "bc_level0", out);
        wind_levels.push(group, "wind_levels", out);
        rows_from_memory.push(group, "rows_from_memory", out);
        ramp_address.push(group, "ramp_address", out);
        ramp_layout.push(group, "ramp_layout", out);
    }
}
