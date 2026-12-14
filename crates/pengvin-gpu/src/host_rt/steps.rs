use super::types::{MESHLET_FLIP_WINDING_BIT, OwnedBuild, OwnedGeometry, ROCKSTAR_MESHLET_IFMT, ROCKSTAR_QUANT24_VFMT};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Placed {
    pub at: u64,
    pub size: u64,
    pub in_place: bool,
}

/// A meshlet index buffer states its length in memory the card may not see, so only its header is named.
pub(super) fn title_ranges(
    build: &OwnedBuild,
    dst: Placed,
    update_of: Option<Placed>,
    scratch: (u64, u64),
    mut each: impl FnMut(&'static str, u64, u64),
) {
    if dst.in_place {
        each("a structure built in place", dst.at, dst.size);
    }
    if let Some(src) = update_of.filter(|src| src.in_place && src.at != dst.at) {
        each("the structure an update starts from", src.at, src.size);
    }
    if scratch.0 != 0 && scratch.0 == build.scratch_va {
        each("a structure build's scratch", scratch.0, scratch.1);
    }
    input_ranges(build, each);
}

pub(super) fn input_ranges(build: &OwnedBuild, mut each: impl FnMut(&'static str, u64, u64)) {
    if build.is_tlas {
        if build.instance_descs_va != 0 && build.num_descs != 0 {
            each("a TLAS build's instances", build.instance_descs_va, u64::from(build.num_descs) * 64);
        }
        return;
    }
    for geometry in &build.geometries {
        match *geometry {
            OwnedGeometry::Triangles {
                transform3x4,
                index_format,
                vertex_format,
                index_count,
                vertex_count,
                index_buffer,
                vertex_buffer,
                vertex_stride,
                ..
            } => {
                if vertex_buffer != 0 && vertex_count != 0 {
                    let stride = if index_format == ROCKSTAR_MESHLET_IFMT { vertex_stride & !MESHLET_FLIP_WINDING_BIT } else { vertex_stride };
                    let bytes = u64::from(vertex_count) * stride;
                    if vertex_format == ROCKSTAR_QUANT24_VFMT {
                        each("a BLAS build's vertices", vertex_buffer.saturating_sub(0x20), bytes + 0x20);
                    } else {
                        each("a BLAS build's vertices", vertex_buffer, bytes);
                    }
                }
                if index_buffer != 0 && index_count != 0 {
                    let bytes = match index_format {
                        ROCKSTAR_MESHLET_IFMT => 12,
                        57 => u64::from(index_count) * 2,
                        _ => u64::from(index_count) * 4,
                    };
                    each("a BLAS build's indices", index_buffer, bytes);
                }
                if transform3x4 != 0 {
                    each("a BLAS build's transform", transform3x4, 48);
                }
            }
            OwnedGeometry::Aabbs { count, start_address, stride, .. } => {
                if start_address != 0 && count != 0 {
                    each("a BLAS build's boxes", start_address, count * stride);
                }
            }
        }
    }
}

pub(super) fn reach(build: &OwnedBuild, dst: Placed, update_of: Option<Placed>, scratch: (u64, u64)) -> bool {
    let mut shown = true;
    title_ranges(build, dst, update_of, scratch, |what, at, len| shown &= crate::um::reach(what, at, len));
    shown
}

pub(super) fn copy_ranges(src: Placed, dst: Placed, mut each: impl FnMut(&'static str, u64, u64)) {
    if src.in_place {
        each("the structure a copy reads", src.at, src.size);
    }
    if dst.in_place {
        each("a structure copied in place", dst.at, dst.size);
    }
}

pub(super) fn reach_copy(src: Placed, dst: Placed) -> bool {
    let mut shown = true;
    copy_ranges(src, dst, |what, at, len| shown &= crate::um::reach(what, at, len));
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(dest_va: u64, geometries: Vec<OwnedGeometry>) -> OwnedBuild {
        OwnedBuild {
            dest_va,
            source_va: 0,
            scratch_va: 0x1041_7cbe00,
            is_tlas: false,
            is_rehydrate: false,
            flags: 0x2b,
            num_descs: geometries.len() as u32,
            instance_descs_va: 0,
            geometries,
            postbuild: Vec::new(),
        }
    }

    fn ranges(build: &OwnedBuild, dst: Placed, update_of: Option<Placed>, scratch: (u64, u64)) -> Vec<(&'static str, u64, u64)> {
        let mut all = Vec::new();
        title_ranges(build, dst, update_of, scratch, |what, at, len| all.push((what, at, len)));
        all
    }

    #[test]
    fn a_blas_built_in_place_gives_the_card_its_own_memory_its_scratch_and_what_the_request_points_at() {
        let meshlets = OwnedGeometry::Triangles {
            flags: 0,
            transform3x4: 0xc_1000_0040,
            index_format: 53,
            vertex_format: 16,
            index_count: 450,
            vertex_count: 138,
            index_buffer: 0x7_5dfb_cde0,
            vertex_buffer: 0x10_4782_0bb4,
            vertex_stride: 0x8008,
        };
        let plain = OwnedGeometry::Triangles {
            flags: 0,
            transform3x4: 0,
            index_format: 57,
            vertex_format: 6,
            index_count: 30,
            vertex_count: 10,
            index_buffer: 0xc_2000_0000,
            vertex_buffer: 0xc_3000_0000,
            vertex_stride: 12,
        };
        let unindexed = OwnedGeometry::Triangles {
            flags: 0,
            transform3x4: 0,
            index_format: 0,
            vertex_format: 6,
            index_count: 0,
            vertex_count: 9,
            index_buffer: 0,
            vertex_buffer: 0xc_4000_0000,
            vertex_stride: 16,
        };
        let boxes = OwnedGeometry::Aabbs { flags: 0, count: 4, start_address: 0xc_0000_1000, stride: 24 };
        let request = build(0xd_b624_1400, vec![meshlets, plain, unindexed, boxes]);
        let dst = Placed { at: 0xd_b624_1400, size: 0x4000, in_place: true };
        assert_eq!(
            ranges(&request, dst, None, (0x10_417c_be00, 0x2000)),
            [
                ("a structure built in place", 0xd_b624_1400, 0x4000),
                ("a structure build's scratch", 0x10_417c_be00, 0x2000),
                // Quantized vertices keep a 32-byte header before them; the stride's bit 15 is the winding.
                ("a BLAS build's vertices", 0x10_4782_0bb4 - 0x20, 138 * 8 + 0x20),
                ("a BLAS build's indices", 0x7_5dfb_cde0, 12),
                ("a BLAS build's transform", 0xc_1000_0040, 48),
                ("a BLAS build's vertices", 0xc_3000_0000, 120),
                ("a BLAS build's indices", 0xc_2000_0000, 60),
                ("a BLAS build's vertices", 0xc_4000_0000, 144),
                ("a BLAS build's boxes", 0xc_0000_1000, 96),
            ]
        );
    }

    #[test]
    fn a_tlas_gives_the_card_its_instances_and_no_geometry() {
        let mut request = build(0xd_a15b_7600, Vec::new());
        request.is_tlas = true;
        request.num_descs = 1224;
        request.instance_descs_va = 0xd_9000_0000;
        let dst = Placed { at: 0xd_a15b_7600, size: 0x6_3a00, in_place: true };
        assert_eq!(
            ranges(&request, dst, None, (0xffff_8003_0000_0000, 0x2000)),
            [("a structure built in place", 0xd_a15b_7600, 0x6_3a00), ("a TLAS build's instances", 0xd_9000_0000, 1224 * 64)]
        );
        request.num_descs = 0;
        assert_eq!(ranges(&request, dst, None, (0, 0)), [("a structure built in place", 0xd_a15b_7600, 0x6_3a00)]);
    }
}
