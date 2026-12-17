use crate::cpu_only::Registry;

static REGISTRY: Registry = Registry::new();

pub fn register(at: usize, len: usize) -> bool {
    let added = REGISTRY.add(at, len);
    if added {
        tracing::info!(at = format_args!("{at:#x}"), len, "GPU-only twin reservation");
    }
    added
}

pub fn contains(at: usize, len: usize) -> bool {
    REGISTRY.holds(at, len)
}

pub fn touches(at: usize, len: usize) -> bool {
    REGISTRY.touches(at, len)
}

pub fn release(at: usize, len: usize) {
    REGISTRY.carve(at, len);
}
