use super::{Check, Checks, Function};

#[derive(Debug, Clone, Copy)]
pub struct Pieces {
    pub create: Function,
    pub lock: Function,
    pub graphics_root_view: Function,
    pub compute_root_view: Function,
    pub bvh_geometry: Function,
    pub uav_alias: Function,
    pub calls: PiecesCalls,
    pub globals: PiecesGlobals,
    /// Root view fields in the graphics context (dirty bit 0x10) and the compute context.
    pub graphics_address_at: usize,
    pub graphics_size_at: usize,
    pub graphics_dirty_at: usize,
    pub graphics_page_at: usize,
    pub compute_address_at: usize,
    pub compute_size_at: usize,
    pub compute_dirty_at: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct PiecesCalls {
    pub alloc_gpu_memory: usize,
    pub free_gpu_memory: usize,
    pub wants_d3d_resource: usize,
    pub check_hresult: usize,
    pub view_pool_alloc: usize,
    pub transient_page_release: usize,
    pub plane_layout: usize,
    pub bits_per_element: usize,
    pub new_rw: usize,
    pub alias_make_views: usize,
    pub alias_views_release: usize,
    pub buffer_release: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct PiecesGlobals {
    pub device: usize,
    pub device_main: usize,
    /// Resource interface id and `qword_14615C080` (format, sample count, quality, layout).
    pub resource_iid: usize,
    pub buffer_desc: usize,
    pub window_a: usize,
    pub window_size: usize,
    pub window_b: usize,
    /// Buffer-object vtables: placed in a streamed resource, and vertex buffer.
    pub placed_vtable: usize,
    pub vertex_vtable: usize,
}

impl Checks for Pieces {
    fn checks(&self, group: &'static str, out: &mut Vec<Check>) {
        let Self {
            create,
            lock,
            graphics_root_view,
            compute_root_view,
            bvh_geometry,
            uav_alias,
            calls: _,
            globals: _,
            graphics_address_at: _,
            graphics_size_at: _,
            graphics_dirty_at: _,
            graphics_page_at: _,
            compute_address_at: _,
            compute_size_at: _,
            compute_dirty_at: _,
        } = self;
        create.push(group, "create", out);
        lock.push(group, "lock", out);
        graphics_root_view.push(group, "graphics_root_view", out);
        compute_root_view.push(group, "compute_root_view", out);
        bvh_geometry.push(group, "bvh_geometry", out);
        uav_alias.push(group, "uav_alias", out);
    }
}
