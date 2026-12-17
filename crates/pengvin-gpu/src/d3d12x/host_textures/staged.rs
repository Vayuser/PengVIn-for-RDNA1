use std::sync::Arc;

use pengvin_formats::texture::Layout;

use super::pieces::{self, Run};
use super::staging::{ALIGN, Range};
use super::{
    HostTexture, HostTextures, Model, STAGED_BYTES, STAGED_LIVE, STAGED_LIVE_BYTES, UNSTAGED,
    UPLOADS_STAGED,
};
use crate::d3d12x::streamed_textures::{Landed, Premise};
use crate::vk::context::VkBufferAlloc;
use crate::vk::retile::{make_retile_views, writes_directly};

pub struct Staged {
    owner: Arc<HostTextures>,
    buffer: Option<Range<VkBufferAlloc>>,
    /// The card's address of byte 0 of the range's image, as if the whole image were there: the
    /// buffer's bytes lie at their offsets from it.
    pub(super) image_at: u64,
    pub(super) layout: Arc<Layout>,
    pub(super) shift: u32,
    pub(super) runs: Vec<Run>,
}

impl HostTexture {
    pub fn make_retile_views(&self, upload: &Staged) {
        let Some(image) = self.image().filter(|image| writes_directly(image)) else {
            return;
        };
        for run in &upload.runs {
            if let Some(mip) = run.level.checked_sub(self.first()) {
                let _ = make_retile_views(image, mip, run.slice, run.count);
            }
        }
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(buffer) = self.buffer.take() {
            let size = buffer.size;
            self.owner.staging.give(buffer);
            self.owner.uncount(STAGED_LIVE, 1);
            self.owner.uncount(STAGED_LIVE_BYTES, size);
        }
    }
}

impl HostTextures {
    pub fn stage(
        self: &Arc<Self>,
        model: &Model,
        landed: Landed<HostTexture>,
        layout: &Arc<Layout>,
        shift: u32,
    ) {
        if landed.texture.image().is_none() {
            return model.unstaged(landed);
        }
        let bytes = landed.bytes();
        let len = bytes.len() as u64;
        let mut held = pieces::held(layout, shift, landed.new, landed.offset, len);
        let first = landed.texture.first();
        let before = held.pieces.len();
        held.pieces.retain(|&(level, _)| level >= first);
        if held.misplaced || held.pieces.len() != before {
            let (handle, offset, new) = (landed.handle, landed.offset, landed.new);
            model.premise(Premise::Place, || {
                format!(
                    "handle {handle:#x}: a read of {len:#x} bytes at {offset:#x} holds levels {}..{} \
                     of its change in part, or levels before its texture's first ({first})",
                    new.0, new.1
                )
            });
        }
        if held.pieces.is_empty() {
            return model.detiled(landed, std::iter::empty(), None);
        }
        match self.staged(bytes, landed.offset, layout, shift, &held.pieces) {
            Some(staged) => {
                landed.texture.make_retile_views(&staged);
                model.detiled(landed, held.pieces, Some(staged))
            }
            None => model.unstaged(landed),
        }
    }

    pub fn stage_bytes(
        self: &Arc<Self>,
        bytes: &[u8],
        layout: &Arc<Layout>,
        shift: u32,
        pieces: &[(u32, u32)],
    ) -> Option<Staged> {
        self.staged(bytes, 0, layout, shift, pieces)
    }

    fn staged(
        self: &Arc<Self>,
        bytes: &[u8],
        offset: u64,
        layout: &Arc<Layout>,
        shift: u32,
        pieces: &[(u32, u32)],
    ) -> Option<Staged> {
        // The range's start keeps the alignment the image's address of byte `offset` has, so the
        // retiler's reads keep the alignment they have at a title address.
        let pad = offset % ALIGN;
        let size = pad + bytes.len() as u64;
        let Some(buffer) = self.staging.take(size) else {
            self.count(UNSTAGED, 1);
            return None;
        };
        // SAFETY: the buffer is mapped, `size` bytes, and no submission names it yet.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                buffer.mapped.add(pad as usize),
                bytes.len(),
            )
        };
        self.count(STAGED_LIVE, 1);
        self.count(STAGED_LIVE_BYTES, buffer.size);
        self.count(UPLOADS_STAGED, 1);
        self.count(STAGED_BYTES, bytes.len() as u64);
        Some(Staged {
            owner: self.clone(),
            image_at: (buffer.address + pad).wrapping_sub(offset),
            buffer: Some(buffer),
            layout: layout.clone(),
            shift,
            runs: pieces::runs(pieces),
        })
    }
}
