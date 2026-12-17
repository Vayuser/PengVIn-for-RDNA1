
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use super::pieces::iter_runs;
use super::staged::Staged;
use super::{
    COPIES, HostOp, HostTexture, HostTextures, Model, NOT_RECORDED, REGIONS, RETILES, SHOWS, Shown,
    UNSHOWN, UPLOADS,
};
use crate::d3d12x::slot_map::FastHasher;
use crate::d3d12x::streamed_textures::Op;
use crate::vk::ffi::*;
use crate::vk::image::NativeImage;
use crate::vk::retile::{
    GpuRetiler, MultiBatch, cmd_image_barriers, cmd_transition_image, image_transition,
    writes_directly,
};

pub trait ShowSeam {
    fn shows(
        &mut self,
        handle: u64,
        first: u32,
        texture: &Arc<HostTexture>,
        order: u64,
        pending: bool,
    );
}

pub struct Show {
    pub order: u64,
    pub handle: u64,
    pub first: u32,
    pub texture: Arc<HostTexture>,
}

#[must_use = "the shows are made with Shows::made once their submission is sent or retired"]
pub struct Shows {
    shows: Vec<Show>,
    owner: Arc<HostTextures>,
}

impl Shows {
    pub fn is_empty(&self) -> bool {
        self.shows.is_empty()
    }

    /// The shows `now` takes, then the rest.
    pub fn split(self, now: impl Fn(u64) -> bool) -> (Shows, Shows) {
        let mut taken = self.shows;
        let rest = taken.extract_if(.., |s| !now(s.handle)).collect();
        let owner = self.owner;
        (
            Shows { shows: taken, owner: owner.clone() },
            Shows { shows: rest, owner },
        )
    }

    pub fn made(self, seam: &mut dyn ShowSeam, pending: bool) {
        let owner = &self.owner;
        owner.count(SHOWS, self.shows.len() as u64);
        for show in &self.shows {
            seam.shows(show.handle, show.first, &show.texture, show.order, pending);
        }
        owner.move_shows(
            self.shows.iter().map(|s| &*s.texture),
            Shown::Submitted,
            Shown::Made,
        );
    }
}

#[must_use = "what the ops hold is kept until the card is done with their submission"]
#[derive(Default)]
pub struct Sent {
    _textures: Vec<Arc<HostTexture>>,
    _staged: Vec<Staged>,
    _images: Vec<Arc<NativeImage>>,
}

#[must_use = "the shows are made with Recorded::submitted"]
pub struct Recorded<'m> {
    ops: Vec<HostOp>,
    shows: Vec<Show>,
    textures: Vec<Arc<HostTexture>>,
    inited: Vec<usize>,
    unwritten: Vec<Arc<HostTexture>>,
    images: Vec<Arc<NativeImage>>,
    tally: Tally,
    owner: Arc<HostTextures>,
    model: &'m Model,
}

#[derive(Default)]
struct Tally([u64; 6]);

const TALLIED: [usize; 6] = [UPLOADS, RETILES, COPIES, REGIONS, NOT_RECORDED, UNSHOWN];

impl Tally {
    fn add(&mut self, what: usize, n: u64) {
        let i = TALLIED.iter().position(|&w| w == what).expect("a tallied count");
        self.0[i] += n;
    }
}

#[cfg(debug_assertions)]
thread_local! {
    static HELD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub(crate) fn recorded_held() -> bool {
    #[cfg(debug_assertions)]
    {
        HELD.with(|n| n.get() > 0)
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

impl Recorded<'_> {
    #[cfg(test)]
    pub(crate) fn inited(&self) -> Vec<u64> {
        self.inited.iter().map(|&i| self.textures[i].id()).collect()
    }

    pub fn submitted(mut self) -> (Sent, Shows) {
        let shows = std::mem::take(&mut self.shows);
        let owner = self.owner.clone();
        for (&what, &n) in TALLIED.iter().zip(&std::mem::take(&mut self.tally).0) {
            if n != 0 {
                owner.count(what, n);
            }
        }
        if !shows.is_empty() {
            owner.move_shows(
                shows.iter().map(|s| &*s.texture),
                Shown::Recorded,
                Shown::Submitted,
            );
        }
        self.inited.clear();
        for texture in std::mem::take(&mut self.unwritten) {
            texture.mark_unwritten();
        }
        let staged = std::mem::take(&mut self.ops)
            .into_iter()
            .filter_map(|op| match op {
                Op::Upload { upload, .. } => Some(upload),
                _ => None,
            })
            .collect();
        let sent = Sent {
            _textures: std::mem::take(&mut self.textures),
            _staged: staged,
            _images: std::mem::take(&mut self.images),
        };
        (sent, Shows { shows, owner })
    }
}

impl Drop for Recorded<'_> {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        HELD.with(|n| n.set(n.get() - 1));
        if !self.shows.is_empty() {
            self.owner.move_shows(
                self.shows.iter().map(|s| &*s.texture),
                Shown::Recorded,
                Shown::No,
            );
        }
        for &i in &self.inited {
            self.textures[i].forget_init();
        }
        for texture in &self.unwritten {
            texture.forget_unwritten();
        }
        self.model.requeue(std::mem::take(&mut self.ops));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Init(Vec<usize>),
    Upload(usize),
    Barrier,
    Copy(usize),
    Shows(usize),
}

const SEEN_MAP_THRESHOLD: usize = 96;

pub(super) fn plan<T, U>(
    ops: &[Op<T, U>],
    mut fresh: impl FnMut(&Arc<T>) -> bool,
) -> (Vec<Step>, Vec<Arc<T>>) {
    let mut textures: Vec<Arc<T>> = Vec::new();
    let mut seen: Option<HashMap<usize, usize>> = None;
    let mut init = Vec::new();
    for op in ops {
        let named: &[&Arc<T>] = match op {
            Op::Upload { into, .. } => &[into],
            Op::Copy { from, into, .. } => &[from, into],
            Op::Shows { texture, .. } => &[texture],
        };
        for &t in named {
            let ptr = Arc::as_ptr(t) as usize;
            let (i, new) = if seen.is_some() {
                let map = seen.as_mut().expect("seen map present");
                match map.get(&ptr) {
                    Some(&i) => (i, false),
                    None => {
                        textures.push(t.clone());
                        let i = textures.len() - 1;
                        map.insert(ptr, i);
                        (i, true)
                    }
                }
            } else if let Some(i) = textures.iter().position(|k| Arc::ptr_eq(k, t)) {
                (i, false)
            } else {
                textures.push(t.clone());
                let i = textures.len() - 1;
                if textures.len() >= SEEN_MAP_THRESHOLD {
                    seen = Some(
                        textures
                            .iter()
                            .enumerate()
                            .map(|(idx, k)| (Arc::as_ptr(k) as usize, idx))
                            .collect(),
                    );
                }
                (i, true)
            };
            if new && fresh(t) {
                init.push(i);
            }
            textures.push(t.clone());
            Access::default()
        });
    };
    for op in ops {
        match op {
            Op::Upload { into, .. } => name(into),
            Op::Copy { from, into, .. } => {
                copies += 1;
                name(from);
                name(into);
            }
            Op::Shows { texture, .. } => name(texture),
        }
    }
    fn push_barrier(steps: &mut Vec<Step>) {
        if !matches!(steps.last(), Some(Step::Barrier)) {
            steps.push(Step::Barrier);
        }
    }
    let mut steps = Vec::new();
    if !init.is_empty() {
        steps.push(Step::Init(init));
    }
    for (i, op) in ops.iter().enumerate() {
        if matches!(op, Op::Upload { .. }) {
            steps.push(Step::Upload(i));
        }
    }
    let mut batch = 1;
    let copy_ops = ops.iter().enumerate().filter_map(|(i, op)| match op {
        Op::Copy { from, into, .. } => Some((i, from, into)),
        _ => None,
    });
    for (i, from, into) in copy_ops.take(copies) {
        let from = &access[&Arc::as_ptr(from)];
        let into = &access[&Arc::as_ptr(into)];
        if matches!(steps.last(), Some(Step::Upload(_)))
            || from.written.get() == batch
            || into.written.get() == batch
            || into.read.get() == batch
        {
            steps.push(Step::Barrier);
            batch += 1;
        }
        from.read.set(batch);
        into.written.set(batch);
        steps.push(Step::Copy(i));
    }
    if !uploads.is_empty() || !copies.is_empty() {
        push_barrier(&mut steps);
    }
    steps.extend(
        (0..ops.len())
            .filter(|&i| matches!(ops[i], Op::Shows { .. }))
            .map(Step::Shows),
    );
    (steps, textures)
}

impl HostTextures {
    pub fn record<'m>(
        self: &Arc<Self>,
        model: &'m Model,
        retiler: &GpuRetiler,
        cmd: VkCommandBuffer,
        ops: Vec<HostOp>,
    ) -> Recorded<'m> {
        let ctx = self.ctx;
        let (steps, textures) = plan(&ops, |t| t.take_init());
        let mut inited = Vec::new();
        let mut unwritten: Vec<Arc<HostTexture>> = Vec::new();
        let mut images = Vec::new();
        let mut regions = Vec::new();
        let mut tally = Tally::default();
        let mut last_pipeline = VK_NULL_HANDLE;
        let first_show = steps.partition_point(|step| !matches!(step, Step::Shows(_)));
        let mut shows = Vec::with_capacity(steps.len() - first_show);
        let mut leave_out = |t: &Arc<HostTexture>| {
            if t.take_unwritten() {
                unwritten.push(t.clone());
            }
        };
        for step in steps {
            match step {
                Step::Init(which) => {
                    let mut barriers = Vec::with_capacity(which.len());
                    inited = which;
                    for &i in &inited {
                        let Some(image) = textures[i].image() else {
                            leave_out(&textures[i]);
                            continue;
                        };
                        barriers.push(image_transition(
                            image.image,
                            image.format_info.aspect_mask(),
                            VK_IMAGE_LAYOUT_UNDEFINED,
                            VK_IMAGE_LAYOUT_GENERAL,
                            VK_PIPELINE_STAGE_2_NONE,
                            VK_ACCESS_2_NONE,
                            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                            VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
                        );
                    } else if which.len() > 1 {
                        let barriers: Vec<VkImageMemoryBarrier2> = which
                            .iter()
                            .map(|&i| {
                                let image = textures[i].image();
                                VkImageMemoryBarrier2 {
                                    sType: VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
                                    pNext: std::ptr::null(),
                                    srcStageMask: VK_PIPELINE_STAGE_2_NONE,
                                    srcAccessMask: VK_ACCESS_2_NONE,
                                    dstStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                                    dstAccessMask: VK_ACCESS_2_MEMORY_READ_BIT
                                        | VK_ACCESS_2_MEMORY_WRITE_BIT,
                                    oldLayout: VK_IMAGE_LAYOUT_UNDEFINED,
                                    newLayout: VK_IMAGE_LAYOUT_GENERAL,
                                    srcQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
                                    dstQueueFamilyIndex: VK_QUEUE_FAMILY_IGNORED,
                                    image: image.image,
                                    subresourceRange: VkImageSubresourceRange {
                                        aspectMask: image.format_info.aspect_mask(),
                                        baseMipLevel: 0,
                                        levelCount: VK_REMAINING_MIP_LEVELS,
                                        baseArrayLayer: 0,
                                        layerCount: VK_REMAINING_ARRAY_LAYERS,
                                    },
                                }
                            })
                            .collect();
                        let dep = VkDependencyInfo {
                            sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
                            pNext: std::ptr::null(),
                            dependencyFlags: 0,
                            memoryBarrierCount: 0,
                            pMemoryBarriers: std::ptr::null(),
                            bufferMemoryBarrierCount: 0,
                            pBufferMemoryBarriers: std::ptr::null(),
                            imageMemoryBarrierCount: barriers.len() as u32,
                            pImageMemoryBarriers: barriers.as_ptr(),
                        };
                        // SAFETY: every image lives (the ops hold it), is in
                        // UNDEFINED, and barriers matches cmd_transition_image.
                        unsafe { (ctx.dev.cmd_pipeline_barrier2)(cmd, &dep) };
                    }
                    cmd_image_barriers(ctx, cmd, &barriers);
                }
                Step::Upload(i) => {
                    if let Op::Upload { into, upload } = &ops[i] {
                        let pipeline = &mut last_pipeline;
                        let whole = self.record_upload(
                            retiler,
                            cmd,
                            into,
                            upload,
                            pipeline,
                            &mut images,
                            &mut tally,
                        );
                        if !whole {
                            leave_out(into);
                        }
                    }
                }
                Step::Barrier => memory_barrier(self, cmd),
                Step::Copy(i) => {
                    if let Op::Copy { from, into, pieces } = &ops[i] {
                        let whole =
                            self.record_copy(cmd, from, into, pieces, &mut regions, &mut tally);
                        if !whole || from.left_out() {
                            leave_out(into);
                        }
                    }
                }
                Step::Shows(i) => {
                    if let Op::Shows {
                        handle,
                        first,
                        texture,
                    } = &ops[i]
                    {
                        if texture.left_out() {
                            tally.add(UNSHOWN, 1);
                            tracing::warn!(
                                handle = format_args!("{handle:#x}"),
                                first,
                                texture = texture.id(),
                                "streamed textures: a show left out: a retile or a copy into its \
                                 texture was not recorded"
                            );
                            continue;
                        }
                        shows.push(Show {
                            order: self.next_show.fetch_add(1, Relaxed) + 1,
                            handle: *handle,
                            first: *first,
                            texture: texture.clone(),
                        });
                    }
                }
            }
        }
        if !shows.is_empty() {
            self.move_shows(
                shows.iter().map(|s| &*s.texture),
                Shown::No,
                Shown::Recorded,
            );
        }
        #[cfg(debug_assertions)]
        HELD.with(|n| n.set(n.get() + 1));
        Recorded {
            ops,
            shows,
            textures,
            inited,
            unwritten,
            images,
            tally,
            owner: self.clone(),
            model,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_upload(
        &self,
        retiler: &GpuRetiler,
        cmd: VkCommandBuffer,
        into: &HostTexture,
        upload: &Staged,
        last_pipeline: &mut VkPipeline,
        images: &mut Vec<Arc<NativeImage>>,
        tally: &mut Tally,
    ) -> bool {
        tally.add(UPLOADS, 1);
        let Some(image) = into.image() else {
            tally.add(NOT_RECORDED, 1);
            return false;
        };
        let direct = writes_directly(image);
        let mut batched =
            direct && image.desc.image_type == VK_IMAGE_TYPE_2D && image.desc.array_layers <= 1;
        let mut flips = None;
        let mut whole = true;
        let mut at = 0;
        while at < upload.runs.len() {
            if batched && at + 1 < upload.runs.len() {
                let batch = MultiBatch::gather(
                    &upload.layout,
                    upload.runs[at..].iter().map(|run| {
                        let mip = run.level.checked_sub(upload.shift)?;
                        let dst = run.level.checked_sub(into.first())?;
                        (run.slice == 0 && run.count == 1).then_some((mip, dst))
                    }),
                );
                let levels = batch.levels();
                if levels.len() >= 2 {
                    let done = retiler.record_retile_multi_2d(
                        cmd,
                        upload.image_at,
                        image,
                        levels,
                        &upload.layout,
                        &mut flips,
                        last_pipeline,
                    );
                    match done {
                        Ok(()) => {
                            tally.add(RETILES, levels.len() as u64);
                            at += levels.len();
                            continue;
                        }
                        Err(why) => {
                            batched = false;
                            tracing::debug!(
                                %why,
                                ?levels,
                                "streamed textures: retiles recorded one by one, not batched"
                            );
                        }
                    }
                }
            }
            let run = &upload.runs[at];
            at += 1;
            let (Some(dst), Some(mip)) = (
                run.level.checked_sub(into.first()),
                run.level.checked_sub(upload.shift),
            ) else {
                tally.add(NOT_RECORDED, 1);
                whole = false;
                continue;
            };
            let done = if direct {
                retiler.record_retile_layout(
                    cmd,
                    upload.image_at,
                    image,
                    dst,
                    run.slice,
                    mip,
                    run.slice,
                    run.count,
                    &upload.layout,
                    &mut flips,
                    last_pipeline,
                )
            } else {
                let ctx = self.ctx;
                retiler.record_staged_retile_layout(
                    cmd,
                    upload.image_at,
                    image,
                    dst,
                    run.slice,
                    mip,
                    run.slice,
                    run.count,
                    &upload.layout,
                    &mut flips,
                    last_pipeline,
                    &mut |staging| {
                        cmd_transition_image(
                            ctx,
                            cmd,
                            staging.image,
                            VK_IMAGE_ASPECT_COLOR_BIT,
                            VK_IMAGE_LAYOUT_UNDEFINED,
                            VK_IMAGE_LAYOUT_GENERAL,
                            VK_PIPELINE_STAGE_2_NONE,
                            VK_ACCESS_2_NONE,
                            VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                            VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
                        );
                        images.push(staging);
                    },
                    &mut || memory_barrier(self, cmd),
                )
            };
            match done {
                Ok(()) => tally.add(RETILES, 1),
                Err(why) => {
                    tally.add(NOT_RECORDED, 1);
                    whole = false;
                    tracing::warn!(%why, level = run.level, "streamed textures: a retile not recorded");
                }
            }
        }
        whole
    }

    fn record_copy(
        &self,
        cmd: VkCommandBuffer,
        from: &HostTexture,
        into: &HostTexture,
        pieces: &[(u32, u32)],
        regions: &mut Vec<VkImageCopy2>,
        tally: &mut Tally,
    ) -> bool {
        let (Some(src), Some(dst)) = (from.image(), into.image()) else {
            tally.add(NOT_RECORDED, 1);
            return false;
        };
        let three_d = dst.desc.image_type == VK_IMAGE_TYPE_3D;
        let aspect = dst.format_info.aspect_mask();
        regions.clear();
        let mut whole = true;
        for run in iter_runs(pieces) {
            let (Some(src_level), Some(dst_level)) = (
                run.level.checked_sub(from.first()),
                run.level.checked_sub(into.first()),
            ) else {
                tally.add(NOT_RECORDED, 1);
                whole = false;
                continue;
            };
            if src_level >= src.desc.mip_levels || dst_level >= dst.desc.mip_levels {
                tally.add(NOT_RECORDED, 1);
                whole = false;
                continue;
            }
            let (width, height, depth) = dst.mip_extent(dst_level);
            let layers = |mip_level| VkImageSubresourceLayers {
                aspectMask: aspect,
                mipLevel: mip_level,
                baseArrayLayer: if three_d { 0 } else { run.slice },
                layerCount: if three_d { 1 } else { run.count },
            };
            regions.push(VkImageCopy2 {
                sType: VK_STRUCTURE_TYPE_IMAGE_COPY_2,
                pNext: std::ptr::null(),
                srcSubresource: layers(src_level),
                srcOffset: VkOffset3D::default(),
                dstSubresource: layers(dst_level),
                dstOffset: VkOffset3D::default(),
                extent: VkExtent3D {
                    width,
                    height,
                    depth,
                },
            });
        }
        if regions.is_empty() {
            return whole;
        }
        let info = VkCopyImageInfo2 {
            sType: VK_STRUCTURE_TYPE_COPY_IMAGE_INFO_2,
            pNext: std::ptr::null(),
            srcImage: src.image,
            srcImageLayout: VK_IMAGE_LAYOUT_GENERAL,
            dstImage: dst.image,
            dstImageLayout: VK_IMAGE_LAYOUT_GENERAL,
            regionCount: regions.len() as u32,
            pRegions: regions.as_ptr(),
        };
        // SAFETY: both images live (the ops hold them) and in the general layout.
        unsafe { (self.ctx.dev.cmd_copy_image2)(cmd, &info) };
        tally.add(COPIES, 1);
        tally.add(REGIONS, regions.len() as u64);
        whole
    }
}

fn memory_barrier(owner: &HostTextures, cmd: VkCommandBuffer) {
    let barrier = VkMemoryBarrier2 {
        sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER_2,
        pNext: std::ptr::null(),
        srcStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        srcAccessMask: VK_ACCESS_2_MEMORY_WRITE_BIT,
        dstStageMask: VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        dstAccessMask: VK_ACCESS_2_MEMORY_READ_BIT | VK_ACCESS_2_MEMORY_WRITE_BIT,
    };
    let dep = VkDependencyInfo {
        sType: VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
        pNext: std::ptr::null(),
        dependencyFlags: 0,
        memoryBarrierCount: 1,
        pMemoryBarriers: &barrier,
        bufferMemoryBarrierCount: 0,
        pBufferMemoryBarriers: std::ptr::null(),
        imageMemoryBarrierCount: 0,
        pImageMemoryBarriers: std::ptr::null(),
    };
    // SAFETY: a barrier with no resource in it.
    unsafe { (owner.ctx.dev.cmd_pipeline_barrier2)(cmd, &dep) };
}

#[cfg(test)]
mod tests {
    use super::*;

    type Ops = Vec<Op<u32, ()>>;

    fn t(n: u32) -> Arc<u32> {
        Arc::new(n)
    }

    fn up(into: &Arc<u32>) -> Op<u32, ()> {
        Op::Upload {
            into: into.clone(),
            upload: (),
        }
    }

    fn copy(from: &Arc<u32>, into: &Arc<u32>) -> Op<u32, ()> {
        Op::Copy {
            from: from.clone(),
            into: into.clone(),
            pieces: vec![(4, 0)],
        }
    }

    fn shows(handle: u64, texture: &Arc<u32>) -> Op<u32, ()> {
        Op::Shows {
            handle,
            first: 0,
            texture: texture.clone(),
        }
    }

    fn fresh_all(_: &Arc<u32>) -> bool {
        true
    }

    #[test]
    fn a_growth_uploads_then_copies_the_kept_levels_then_shows() {
        let (old, new) = (t(1), t(2));
        let ops: Ops = vec![up(&new), up(&new), copy(&old, &new), shows(7, &new)];
        let (steps, textures) = plan(&ops, |t| **t == 2);
        assert_eq!(textures.iter().map(|t| **t).collect::<Vec<_>>(), [2, 1]);
        use Step::*;
        assert_eq!(
            steps,
            [
                Init(vec![0]),
                Upload(0),
                Upload(1),
                Barrier,
                Copy(2),
                Barrier,
                Shows(3)
            ]
        );
    }

    #[test]
    fn a_drop_copies_alone_and_a_first_change_uploads_alone() {
        let (a, b) = (t(1), t(2));
        let (steps, _) = plan::<u32, ()>(&[copy(&a, &b), shows(1, &b)], |_| false);
        assert_eq!(steps, [Step::Copy(0), Step::Barrier, Step::Shows(1)]);
        let (steps, _) = plan::<u32, ()>(&[up(&a), shows(1, &a)], fresh_all);
        use Step::*;
        assert_eq!(steps, [Init(vec![0]), Upload(0), Barrier, Shows(1)]);
    }

    #[test]
    fn changes_completing_in_one_take_keep_their_order() {
        let (t1, t2, t3) = (t(1), t(2), t(3));
        let ops: Ops = vec![
            up(&t2),
            up(&t1),
            shows(5, &t1),
            copy(&t1, &t2),
            shows(5, &t2),
            copy(&t2, &t3),
            shows(5, &t3),
        ];
        let (steps, textures) = plan(&ops, fresh_all);
        use Step::*;
        assert_eq!(textures.len(), 3);
        assert_eq!(
            steps,
            [
                Init(vec![0, 1, 2]),
                Upload(0),
                Upload(1),
                Barrier,
                Copy(3),
                Barrier,
                Copy(5),
                Barrier,
                Shows(2),
                Shows(4),
                Shows(6),
            ]
        );
    }

    #[test]
    fn copies_of_other_textures_need_no_barrier_between_them() {
        let (a, b, c, d) = (t(1), t(2), t(3), t(4));
        let ops: Ops = vec![copy(&a, &b), copy(&c, &d), shows(1, &b), shows(2, &d)];
        let (steps, _) = plan(&ops, |_| false);
        use Step::*;
        assert_eq!(steps, [Copy(0), Copy(1), Barrier, Shows(2), Shows(3)]);
        let ops: Ops = vec![copy(&a, &b), copy(&c, &a)];
        let (steps, _) = plan(&ops, |_| false);
        assert_eq!(steps, [Copy(0), Barrier, Copy(1), Barrier]);
    }

    #[test]
    fn a_show_of_a_texture_never_written_still_gives_it_a_layout() {
        let a = t(1);
        let (steps, _) = plan::<u32, ()>(&[shows(1, &a)], fresh_all);
        assert_eq!(steps, [Step::Init(vec![0]), Step::Shows(0)]);
        let (steps, _) = plan::<u32, ()>(&[], fresh_all);
        assert!(steps.is_empty());
    }
}
