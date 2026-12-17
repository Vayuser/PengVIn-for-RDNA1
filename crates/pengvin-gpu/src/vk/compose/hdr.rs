
use super::{Spirv, op};

pub(super) struct HdrTransfer {
    glsl: u32,
    float: u32,
    vec3: u32,
    pq_min: u32,
    pq_max: u32,
    luminance_max: u32,
    pq_c1: u32,
    pq_c2: u32,
    pq_c3: u32,
    pq_decode_inner_exp: u32,
    pq_decode_outer_exp: u32,
    pq_encode_inner_exp: u32,
    pq_encode_outer_exp: u32,
    pq_scale: u32,
    pq_normalize_scale: u32,
    scene_scale: u32,
    sdr_scale: u32,
    sdr_unscale: u32,
    bt709_to_2020: [u32; 3],
    bt2020_to_709: [u32; 3],
}

impl HdrTransfer {
    pub(super) fn new(s: &mut Spirv, glsl: u32, float: u32, vec3: u32) -> Self {
        let settings = super::super::hdr_settings::settings();
        let scalar = |s: &mut Spirv, value| s.float(float, value);
        let vector = |s: &mut Spirv, values: [f32; 3]| {
            let components = values.map(|value| scalar(s, value));
            s.val(op::CONSTANT_COMPOSITE, vec3, &components)
        };

        let m1 = 2610.0 / 16384.0;
        let m2 = 2523.0 / 32.0;
        Self {
            glsl,
            float,
            vec3,
            pq_min: vector(s, [0.0; 3]),
            pq_max: vector(s, [1.0; 3]),
            luminance_max: vector(s, [100.0; 3]),
            pq_c1: vector(s, [3424.0 / 4096.0; 3]),
            pq_c2: vector(s, [2413.0 / 128.0; 3]),
            pq_c3: vector(s, [2392.0 / 128.0; 3]),
            pq_decode_inner_exp: vector(s, [1.0 / m2; 3]),
            pq_decode_outer_exp: vector(s, [1.0 / m1; 3]),
            pq_encode_inner_exp: vector(s, [m1; 3]),
            pq_encode_outer_exp: vector(s, [m2; 3]),
            pq_scale: scalar(s, 100.0),
            pq_normalize_scale: scalar(s, 1.0 / 100.0),
            scene_scale: scalar(s, settings.scene_scale()),
            sdr_scale: scalar(s, settings.ui_white / 100.0),
            sdr_unscale: scalar(s, 100.0 / settings.ui_white),
            bt709_to_2020: [
                vector(s, [0.6274, 0.3293, 0.0433]),
                vector(s, [0.0691, 0.9195, 0.0114]),
                vector(s, [0.0164, 0.0880, 0.8956]),
            ],
            bt2020_to_709: [
                vector(s, [1.6605, -0.5876, -0.0728]),
                vector(s, [-0.1246, 1.1329, -0.0083]),
                vector(s, [-0.0182, -0.1006, 1.1187]),
            ],
        }
    }

    pub(super) fn decode_pq(&self, s: &mut Spirv, rgb: u32) -> u32 {
        let code = s.val(
            op::EXT_INST,
            self.vec3,
            &[self.glsl, super::spv::FCLAMP, rgb, self.pq_min, self.pq_max],
        );
        let powered = s.val(
            op::EXT_INST,
            self.vec3,
            &[self.glsl, super::spv::POW, code, self.pq_decode_inner_exp],
        );
        let below = s.val(op::F_SUB, self.vec3, &[powered, self.pq_c1]);
        let numerator = s.val(
            op::EXT_INST,
            self.vec3,
            &[self.glsl, super::spv::FMAX, below, self.pq_min],
        );
        let c3_powered = s.val(op::F_MUL, self.vec3, &[self.pq_c3, powered]);
        let denominator = s.val(op::F_SUB, self.vec3, &[self.pq_c2, c3_powered]);
        let ratio = s.val(op::F_DIV, self.vec3, &[numerator, denominator]);
        let normalized = s.val(
            op::EXT_INST,
            self.vec3,
            &[self.glsl, super::spv::POW, ratio, self.pq_decode_outer_exp],
        );
        let nits = s.val(
            op::VECTOR_TIMES_SCALAR,
            self.vec3,
            &[normalized, self.pq_scale],
        );
        s.val(
            op::VECTOR_TIMES_SCALAR,
            self.vec3,
            &[nits, self.scene_scale],
        )
    }

    pub(super) fn encode_pq(&self, s: &mut Spirv, rgb: u32) -> u32 {
        let clamped = s.val(
            op::EXT_INST,
            self.vec3,
            &[
                self.glsl,
                super::spv::FCLAMP,
                rgb,
                self.pq_min,
                self.luminance_max,
            ],
        );
        let normalized = s.val(
            op::VECTOR_TIMES_SCALAR,
            self.vec3,
            &[clamped, self.pq_normalize_scale],
        );
        let powered = s.val(
            op::EXT_INST,
            self.vec3,
            &[
                self.glsl,
                super::spv::POW,
                normalized,
                self.pq_encode_inner_exp,
            ],
        );
        let c2_powered = s.val(op::F_MUL, self.vec3, &[self.pq_c2, powered]);
        let numerator = s.val(op::F_ADD, self.vec3, &[self.pq_c1, c2_powered]);
        let c3_powered = s.val(op::F_MUL, self.vec3, &[self.pq_c3, powered]);
        let denominator = s.val(op::F_ADD, self.vec3, &[self.pq_max, c3_powered]);
        let ratio = s.val(op::F_DIV, self.vec3, &[numerator, denominator]);
        s.val(
            op::EXT_INST,
            self.vec3,
            &[self.glsl, super::spv::POW, ratio, self.pq_encode_outer_exp],
        )
    }

    /// Linear BT.2020 light (as `decode_pq` and `sdr_to_linear` give it) as the linear BT.709 an SDR plane holds:
    /// SDR white at `ui_white`, brighter clipped.
    pub(super) fn linear_to_sdr(&self, s: &mut Spirv, rgb: u32) -> u32 {
        let converted = self
            .bt2020_to_709
            .map(|row| s.val(op::DOT, self.float, &[row, rgb]));
        let linear_709 = s.val(op::COMPOSITE_CONSTRUCT, self.vec3, &converted);
        let sdr = s.val(
            op::VECTOR_TIMES_SCALAR,
            self.vec3,
            &[linear_709, self.sdr_unscale],
        );
        s.val(
            op::EXT_INST,
            self.vec3,
            &[self.glsl, super::spv::FCLAMP, sdr, self.pq_min, self.pq_max],
        )
    }

    pub(super) fn sdr_to_linear(&self, s: &mut Spirv, rgb: u32) -> u32 {
        let converted = self
            .bt709_to_2020
            .map(|row| s.val(op::DOT, self.float, &[row, rgb]));
        let linear_2020 = s.val(op::COMPOSITE_CONSTRUCT, self.vec3, &converted);
        s.val(
            op::VECTOR_TIMES_SCALAR,
            self.vec3,
            &[linear_2020, self.sdr_scale],
        )
    }
}
