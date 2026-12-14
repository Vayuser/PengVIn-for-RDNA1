use super::backend::{self, GraphicsPipelineDesc, VkStencilOpState};
use crate::vk::ffi::VkCommandBuffer;

const FACES: [u32; 2] = [1, 2];
const ATTACHMENTS: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Face {
    fail: u32,
    pass: u32,
    depth_fail: u32,
    compare: u32,
    compare_mask: u32,
    write_mask: u32,
}

impl From<VkStencilOpState> for Face {
    fn from(s: VkStencilOpState) -> Self {
        Self {
            fail: s.fail_op,
            pass: s.pass_op,
            depth_fail: s.depth_fail_op,
            compare: s.compare_op,
            compare_mask: s.compare_mask,
            write_mask: s.write_mask,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Attachment {
    enable: u32,
    equation: [u32; 6],
    write_mask: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DrawState {
    depth_test: u32,
    depth_write: u32,
    depth_compare_op: u32,
    stencil_test: u32,
    stencil: [Face; 2],
    depth_bias: u32,
    polygon_mode: u32,
    depth_clamp: u32,
    /// `VkConservativeRasterizationModeEXT`: disabled 0, overestimate 1.
    conservative: u32,
    alpha_to_coverage: u32,
    logic_op_enable: u32,
    logic_op: u32,
    samples: u32,
    sample_mask: u32,
    attachments: usize,
    blend: [Attachment; ATTACHMENTS],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Changes {
    depth_test: bool,
    depth_write: bool,
    depth_compare_op: bool,
    stencil_test: bool,
    stencil_op: [bool; 2],
    stencil_compare_mask: [bool; 2],
    stencil_write_mask: [bool; 2],
    depth_bias: bool,
    polygon_mode: bool,
    depth_clamp: bool,
    conservative: bool,
    alpha_to_coverage: bool,
    logic_op_enable: bool,
    sample_mask: bool,
    blend: Option<(usize, usize)>,
    samples: bool,
    logic_op: bool,
}

impl DrawState {
    /// What of this state `was` (the state last set on the command buffer) does not set: all of it when nothing is known; an attachment `was` lacked is set whatever came before.
    pub(crate) fn changes(&self, was: Option<&DrawState>) -> Changes {
        let Some(was) = was else {
            return Changes {
                depth_test: true,
                depth_write: true,
                depth_compare_op: true,
                stencil_test: true,
                stencil_op: [true; 2],
                stencil_compare_mask: [true; 2],
                stencil_write_mask: [true; 2],
                depth_bias: true,
                polygon_mode: true,
                depth_clamp: true,
                conservative: true,
                alpha_to_coverage: true,
                logic_op_enable: true,
                sample_mask: true,
                blend: (self.attachments > 0).then_some((0, self.attachments)),
                samples: true,
                logic_op: true,
            };
        };
        let face = |differs: &dyn Fn(&Face, &Face) -> bool| {
            [differs(&was.stencil[0], &self.stencil[0]), differs(&was.stencil[1], &self.stencil[1])]
        };
        let mut differing =
            (0..self.attachments).filter(|&k| was.attachments <= k || was.blend[k] != self.blend[k]);
        let blend = differing.next().map(|first| (first, differing.next_back().unwrap_or(first) - first + 1));
        Changes {
            depth_test: was.depth_test != self.depth_test,
            depth_write: was.depth_write != self.depth_write,
            depth_compare_op: was.depth_compare_op != self.depth_compare_op,
            stencil_test: was.stencil_test != self.stencil_test,
            stencil_op: face(&|o, f| (o.fail, o.pass, o.depth_fail, o.compare) != (f.fail, f.pass, f.depth_fail, f.compare)),
            stencil_compare_mask: face(&|o, f| o.compare_mask != f.compare_mask),
            stencil_write_mask: face(&|o, f| o.write_mask != f.write_mask),
            depth_bias: was.depth_bias != self.depth_bias,
            polygon_mode: was.polygon_mode != self.polygon_mode,
            depth_clamp: was.depth_clamp != self.depth_clamp,
            conservative: was.conservative != self.conservative,
            alpha_to_coverage: was.alpha_to_coverage != self.alpha_to_coverage,
            logic_op_enable: was.logic_op_enable != self.logic_op_enable,
            sample_mask: (was.samples, was.sample_mask) != (self.samples, self.sample_mask),
            blend,
            samples: was.samples != self.samples,
            logic_op: was.logic_op != self.logic_op,
        }
    }

    pub(crate) fn of(desc: &GraphicsPipelineDesc) -> Self {
        let mut blend = [Attachment::default(); ATTACHMENTS];
        let attachments = desc.blend_attachments.len().min(ATTACHMENTS);
        for (slot, a) in blend.iter_mut().zip(&desc.blend_attachments) {
            *slot = Attachment {
                enable: a.blend_enable,
                equation: [
                    a.src_color_blend_factor,
                    a.dst_color_blend_factor,
                    a.color_blend_op,
                    a.src_alpha_blend_factor,
                    a.dst_alpha_blend_factor,
                    a.alpha_blend_op,
                ],
                write_mask: a.color_write_mask,
            };
        }
        Self {
            depth_test: u32::from(desc.depth_test),
            depth_write: u32::from(desc.depth_write),
            depth_compare_op: desc.depth_compare_op,
            stencil_test: u32::from(desc.stencil_test),
            stencil: [desc.stencil_front.into(), desc.stencil_back.into()],
            depth_bias: u32::from(desc.depth_bias),
            polygon_mode: desc.polygon_mode,
            depth_clamp: u32::from(desc.depth_clamp),
            conservative: u32::from(desc.conservative),
            alpha_to_coverage: u32::from(desc.alpha_to_coverage),
            logic_op_enable: u32::from(desc.logic_op_enable),
            logic_op: desc.logic_op,
            samples: desc.samples.max(1),
            sample_mask: desc.sample_mask,
            attachments,
            blend,
        }
    }

    pub(crate) fn apply(&self, cmd: VkCommandBuffer, applied: &mut Option<DrawState>) {
        let Some(vk) = backend::get() else {
            return;
        };
        let objects = &vk.fns.shader_objects;
        let changes = self.changes(applied.as_ref());
        self.set(&vk.fns, cmd, &changes);
        unsafe {
            if changes.samples {
                (objects.cmd_set_rasterization_samples)(cmd, self.samples);
            }
            if changes.logic_op {
                (objects.cmd_set_logic_op)(cmd, self.logic_op);
            }
            // With no pipeline the depth clip is the command buffer's own state, off until set.
            if changes.depth_clamp {
                (vk.fns.cmd_set_depth_clip_enable)(cmd, u32::from(self.depth_clamp == 0));
            }
        }
        *applied = Some(*self);
    }

    fn set(&self, fns: &backend::VkFns, cmd: VkCommandBuffer, changes: &Changes) {
        unsafe {
            if changes.depth_test {
                (fns.cmd_set_depth_test_enable)(cmd, self.depth_test);
            }
            if changes.depth_write {
                (fns.cmd_set_depth_write_enable)(cmd, self.depth_write);
            }
            if changes.depth_compare_op {
                (fns.cmd_set_depth_compare_op)(cmd, self.depth_compare_op);
            }
            if changes.stencil_test {
                (fns.cmd_set_stencil_test_enable)(cmd, self.stencil_test);
            }
            for (face, bit) in FACES.into_iter().enumerate() {
                let f = self.stencil[face];
                if changes.stencil_op[face] {
                    (fns.cmd_set_stencil_op)(cmd, bit, f.fail, f.pass, f.depth_fail, f.compare);
                }
                if changes.stencil_compare_mask[face] {
                    (fns.cmd_set_stencil_compare_mask)(cmd, bit, f.compare_mask);
                }
                if changes.stencil_write_mask[face] {
                    (fns.cmd_set_stencil_write_mask)(cmd, bit, f.write_mask);
                }
            }
            if changes.depth_bias {
                (fns.cmd_set_depth_bias_enable)(cmd, self.depth_bias);
            }
            if changes.polygon_mode {
                (fns.cmd_set_polygon_mode)(cmd, self.polygon_mode);
            }
            if changes.depth_clamp {
                (fns.cmd_set_depth_clamp_enable)(cmd, self.depth_clamp);
            }
            // Without the extension the mode is not state at all, and every draw rasterizes as
            // disabled.
            if changes.conservative
                && let Some(set) = fns.cmd_set_conservative_rasterization_mode
            {
                set(cmd, self.conservative);
            }
            if changes.alpha_to_coverage {
                (fns.cmd_set_alpha_to_coverage_enable)(cmd, self.alpha_to_coverage);
            }
            if changes.logic_op_enable {
                (fns.cmd_set_logic_op_enable)(cmd, self.logic_op_enable);
            }
            if changes.sample_mask {
                (fns.cmd_set_sample_mask)(cmd, self.samples, &self.sample_mask);
            }
            if let Some((first, n)) = changes.blend {
                let mut enables = [0u32; ATTACHMENTS];
                let mut equations = [[0u32; 6]; ATTACHMENTS];
                let mut masks = [0u32; ATTACHMENTS];
                for (i, a) in self.blend[first..first + n].iter().enumerate() {
                    (enables[i], equations[i], masks[i]) = (a.enable, a.equation, a.write_mask);
                }
                (fns.cmd_set_color_blend_enable)(cmd, first as u32, n as u32, enables.as_ptr());
                (fns.cmd_set_color_blend_equation)(cmd, first as u32, n as u32, equations.as_ptr());
                (fns.cmd_set_color_write_mask)(cmd, first as u32, n as u32, masks.as_ptr());
            }
        }
    }
}

/// Sets the state a pipeline holds that is one value for every draw of this port; once after each reset of a command buffer's state is enough.
pub(crate) fn set_fixed_state(cmd: VkCommandBuffer) {
    let Some(vk) = backend::get() else {
        return;
    };
    let objects = &vk.fns.shader_objects;
    unsafe {
        (objects.cmd_set_vertex_input)(cmd, 0, std::ptr::null(), 0, std::ptr::null());
        (vk.fns.cmd_set_rasterizer_discard_enable)(cmd, 0);
        (objects.cmd_set_alpha_to_one_enable)(cmd, 0);
        (vk.fns.cmd_set_line_width)(cmd, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use backend::VkPipelineColorBlendAttachmentState;

    fn desc() -> GraphicsPipelineDesc {
        GraphicsPipelineDesc {
            stages: Vec::new(),
            topology: 3,
            polygon_mode: 0,
            cull_mode: 0,
            front_face: 0,
            depth_clamp: false,
            conservative: false,
            depth_bias: false,
            depth_bias_constant: 0.0,
            depth_bias_clamp: 0.0,
            depth_bias_slope: 0.0,
            depth_test: true,
            depth_write: true,
            depth_compare_op: 3,
            depth_bounds_test: false,
            stencil_test: false,
            stencil_front: VkStencilOpState::default(),
            stencil_back: VkStencilOpState::default(),
            alpha_to_coverage: false,
            logic_op_enable: false,
            logic_op: 3,
            blend_attachments: vec![VkPipelineColorBlendAttachmentState { color_write_mask: 0xf, ..Default::default() }; 2],
            color_formats: vec![37, 37],
            depth_format: 126,
            stencil_format: 0,
            samples: 1,
            sample_mask: !0,
        }
    }

    #[test]
    fn nothing_known_to_be_set_is_all_of_it_and_the_same_state_is_none_of_it() {
        let s = DrawState::of(&desc());
        let all = s.changes(None);
        assert!(all.depth_test && all.depth_write && all.depth_compare_op && all.stencil_test);
        assert_eq!((all.stencil_op, all.stencil_compare_mask, all.stencil_write_mask), ([true; 2], [true; 2], [true; 2]));
        assert!(all.depth_bias && all.polygon_mode && all.depth_clamp && all.conservative && all.alpha_to_coverage);
        assert!(all.logic_op_enable && all.sample_mask && all.samples && all.logic_op);
        assert_eq!(all.blend, Some((0, 2)));
        assert_eq!(s.changes(Some(&s)), Changes::default());

        let mut d = desc();
        d.blend_attachments.clear();
        assert_eq!(DrawState::of(&d).changes(None).blend, None);
    }

    #[test]
    fn only_what_differs_is_set() {
        let was = DrawState::of(&desc());
        let change = |edit: &dyn Fn(&mut GraphicsPipelineDesc)| {
            let mut d = desc();
            edit(&mut d);
            DrawState::of(&d).changes(Some(&was))
        };
        assert_eq!(change(&|d| d.depth_write = false), Changes { depth_write: true, ..Default::default() });
        assert_eq!(change(&|d| d.depth_clamp = true), Changes { depth_clamp: true, ..Default::default() });
        assert_eq!(change(&|d| d.polygon_mode = 1), Changes { polygon_mode: true, ..Default::default() });
        assert_eq!(change(&|d| d.conservative = true), Changes { conservative: true, ..Default::default() });
        assert_eq!(change(&|d| d.logic_op = 5), Changes { logic_op: true, ..Default::default() });
        assert_eq!(change(&|d| d.logic_op_enable = true), Changes { logic_op_enable: true, ..Default::default() });
        assert_eq!(
            change(&|d| d.stencil_back.pass_op = 2),
            Changes { stencil_op: [false, true], ..Default::default() }
        );
        assert_eq!(
            change(&|d| d.stencil_front.compare_mask = 0xf0),
            Changes { stencil_compare_mask: [true, false], ..Default::default() }
        );
        assert_eq!(
            change(&|d| d.stencil_back.write_mask = 0x0f),
            Changes { stencil_write_mask: [false, true], ..Default::default() }
        );
        assert_eq!(change(&|d| d.sample_mask = 1), Changes { sample_mask: true, ..Default::default() });
        assert_eq!(change(&|d| d.samples = 4), Changes { sample_mask: true, samples: true, ..Default::default() });
    }

    fn with_attachments(n: usize) -> GraphicsPipelineDesc {
        let mut d = desc();
        d.blend_attachments = vec![VkPipelineColorBlendAttachmentState { color_write_mask: 0xf, ..Default::default() }; n];
        d
    }

    #[test]
    fn attachments_are_set_from_the_first_to_the_last_that_differs() {
        let was = DrawState::of(&with_attachments(5));
        let mut d = with_attachments(5);
        d.blend_attachments[1].blend_enable = 1;
        d.blend_attachments[3].color_write_mask = 0;
        assert_eq!(DrawState::of(&d).changes(Some(&was)).blend, Some((1, 3)));
        d.blend_attachments[1].blend_enable = 0;
        assert_eq!(DrawState::of(&d).changes(Some(&was)).blend, Some((3, 1)));
        let mut d = with_attachments(5);
        d.blend_attachments[4].alpha_blend_op = 2;
        assert_eq!(DrawState::of(&d).changes(Some(&was)).blend, Some((4, 1)));
    }

    #[test]
    fn attachments_a_state_between_did_not_have_are_set_again() {
        let (three, one) = (DrawState::of(&with_attachments(3)), DrawState::of(&with_attachments(1)));
        assert_eq!(three.changes(None).blend, Some((0, 3)));
        assert_eq!(one.changes(Some(&three)).blend, None);
        assert_eq!(three.changes(Some(&one)).blend, Some((1, 2)));
        let mut d = with_attachments(3);
        d.blend_attachments[0].blend_enable = 1;
        assert_eq!(DrawState::of(&d).changes(Some(&one)).blend, Some((0, 3)));
        assert_eq!(one.changes(Some(&three)), Changes::default());
    }
}
