use super::{Check, Checks, Function};

#[derive(Debug, Clone, Copy)]
pub struct StreamedChunks {
    /// `xmem_pager_writeback_ranges_if_unaliased_q(map)`: ends every store's place function; map +0 virtual count, +1 physical count, 24-byte `{source, destination, size}` chunks from +16.
    pub place: Function,
    pub release: Function,
    /// `xmem_resource_map_release_q(manager, map)`: chunks under 0x801 bytes and maps with a page count at +2 bypass `release`.
    pub release_map: Function,
    /// Window A is the CPU's, window B the GPU's.
    pub window_a: usize,
    pub window_size: usize,
    pub window_b: usize,
    /// Vertex-copy fills; the copy is at owner +32 and its memory at copy +24, final on return.
    pub vertex_copy_fills: [Function; 3],
}

#[derive(Debug, Clone, Copy)]
pub struct StreamPager {
    pub init: Function,
    pub alloc_map: Function,
    pub free_map: Function,
    pub span_encode: Function,
    pub readback_dest: Function,
    pub readback_calls: ReadbackCalls,
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
    pub used: usize,
    pub budget: usize,
    pub starved: usize,
    pub peak: usize,
    pub categories: usize,
    /// Boot-reserved window A and size; the size overrides the init's argument.
    pub prereserved: usize,
    pub prereserved_size: usize,
    pub window_a: usize,
    pub window_size: usize,
    pub window_b: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct ReadbackCalls {
    pub substitute: usize,
    pub blocks: usize,
    pub bits: usize,
    pub getter: usize,
    pub set_getter: usize,
    pub copy_wanted: usize,
    pub new16: usize,
    pub plain_size: usize,
}

impl Checks for StreamedChunks {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        let Self {
            place,
            release,
            release_map,
            window_a: _,
            window_size: _,
            window_b: _,
            vertex_copy_fills,
        } = self;
        place.push(group, "place", out);
        release.push(group, "release", out);
        release_map.push(group, "release_map", out);
        for (i, f) in vertex_copy_fills.iter().enumerate() {
            f.push(group, &format!("vertex_copy_fills[{i}]"), out);
        }
    }
}

impl Checks for StreamPager {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        let Self {
            init,
            alloc_map,
            free_map,
            span_encode,
            readback_dest,
            readback_calls: _,
            lock: _,
            lock_fn: _,
            unlock_fn: _,
            used: _,
            budget: _,
            starved: _,
            peak: _,
            categories: _,
            prereserved: _,
            prereserved_size: _,
            window_a: _,
            window_size: _,
            window_b: _,
        } = self;
        init.push(group, "init", out);
        alloc_map.push(group, "alloc_map", out);
        free_map.push(group, "free_map", out);
        span_encode.push(group, "span_encode", out);
        readback_dest.push(group, "readback_dest", out);
    }
}
