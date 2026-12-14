use std::sync::OnceLock;

pub(crate) enum Destination {
    Title,
    Buffer(Box<dyn Held>),
    Refused,
}

pub(crate) trait ReadBuffers: Sync {
    /// Called on the title's thread at enqueue, with no queue lock held.
    fn destination(&self, at: usize, len: usize) -> Destination;
}

/// Dropped without [`Held::landed`]: the request never ran and wrote nothing.
///
/// # Safety
/// [`Held::memory`] is the same for the hold's life, and its bytes are memory of the consumer's
/// that stays writable, and that nothing else writes, until the hold is landed or dropped.
pub(crate) unsafe trait Held: Send {
    fn memory(&self) -> (*mut u8, usize);
    /// Called on a worker, with no queue lock held, before the status entry is written.
    fn landed(self: Box<Self>, ok: bool);
}

static READ_BUFFERS: OnceLock<&'static dyn ReadBuffers> = OnceLock::new();

#[cfg(test)]
pub(crate) fn register(buffers: &'static dyn ReadBuffers) -> bool {
    READ_BUFFERS.set(buffers).is_ok()
}

pub(crate) fn destination(at: usize, len: usize) -> Destination {
    if at == 0 {
        return Destination::Title;
    }
    if pengvin_gpu::streamed::started() {
        return routed(pengvin_gpu::streamed::destination(at, len));
    }
    match READ_BUFFERS.get() {
        Some(buffers) => buffers.destination(at, len),
        None => Destination::Title,
    }
}

fn routed(into: pengvin_gpu::streamed::Destination) -> Destination {
    use pengvin_gpu::streamed::Destination as Streamed;
    match into {
        Streamed::Buffer(hold) => Destination::Buffer(Box::new(StreamedHold(Some(hold)))),
        Streamed::Refused => Destination::Refused,
        Streamed::Title => Destination::Title,
    }
}

struct StreamedHold(Option<pengvin_gpu::streamed::Hold>);

// SAFETY: the hold's memory is the facade's buffer, which it keeps from the request's enqueue to
// its landing or drop, writable, and written by this request alone in the hold's range.
unsafe impl Held for StreamedHold {
    fn memory(&self) -> (*mut u8, usize) {
        self.0
            .as_ref()
            .map_or((std::ptr::null_mut(), 0), |h| (h.at(), h.len()))
    }

    fn landed(mut self: Box<Self>, ok: bool) {
        if let Some(hold) = self.0.take() {
            pengvin_gpu::streamed::landed(pengvin_gpu::streamed::Destination::Buffer(hold), ok);
        }
    }
}
