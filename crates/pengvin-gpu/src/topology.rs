use std::sync::OnceLock;

use pengvin_linux::cpu::{Placement, Why};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct L3Domain {
    pub group: u16,
    pub mask: usize,
    pub cache_size: u32,
}

pub const MIN_CCD_LOGICAL_CPUS: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostTopology {
    pub process_mask: usize,
    pub l3_domains: usize,
    /// The title side of an L3-domain partition, which its affinity calls are mapped onto.
    /// `None` on a hybrid part, where the title's masks are left out.
    pub primary_ccd_mask: Option<usize>,
    pub secondary_ccd_mask: Option<usize>,
}

pub fn select_ccd_mask(domains: &[L3Domain], process_mask: usize) -> Option<usize> {
    let mut distinct: Vec<(usize, u32)> = Vec::new();
    for d in domains {
        if d.group != 0 {
            continue;
        }
        let effective = d.mask & process_mask;
        if effective == 0 {
            continue;
        }
        if let Some(existing) = distinct.iter_mut().find(|(m, _)| *m == effective) {
            existing.1 = existing.1.max(d.cache_size);
        } else {
            distinct.push((effective, d.cache_size));
        }
    }
    if distinct.len() < 2 {
        return None;
    }
    distinct
        .into_iter()
        .filter(|&(mask, _)| mask.count_ones() >= MIN_CCD_LOGICAL_CPUS)
        .max_by_key(|&(mask, cache_size)| {
            (
                cache_size,
                mask.count_ones(),
                std::cmp::Reverse(mask.trailing_zeros()),
            )
        })
        .map(|(mask, _)| mask)
}

pub fn select_secondary_ccd_mask(primary_ccd_mask: Option<usize>, process_mask: usize) -> Option<usize> {
    let primary = primary_ccd_mask?;
    let secondary = process_mask & !primary;
    (secondary != 0).then_some(secondary)
}

pub fn parse_l3_domains(bytes: &[u8]) -> Vec<L3Domain> {
    #[repr(C)]
    struct RawGroupAffinity {
        _mask: usize,
        _group: u16,
        _reserved: [u16; 3],
    }

    const RELATION_CACHE: u32 = 2;
    const CACHE_UNIFIED: u32 = 0;
    const CACHE_DATA: u32 = 2;
    const GROUP_MASK_OFFSET: usize = 40;
    const GROUP_AFFINITY_SIZE: usize = std::mem::size_of::<RawGroupAffinity>();
    const MIN_RECORD_SIZE: usize = GROUP_MASK_OFFSET + GROUP_AFFINITY_SIZE;

    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset + 8 <= bytes.len() {
        let relationship = u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        if size < 8 || offset.saturating_add(size) > bytes.len() {
            break;
        }
        if relationship == RELATION_CACHE && size >= MIN_RECORD_SIZE {
            let level = bytes[offset + 8];
            let cache_size =
                u32::from_le_bytes(bytes[offset + 12..offset + 16].try_into().unwrap());
            let cache_type =
                u32::from_le_bytes(bytes[offset + 16..offset + 20].try_into().unwrap());
            let raw_group_count =
                u16::from_le_bytes(bytes[offset + 38..offset + 40].try_into().unwrap());
            let group_count = usize::from(raw_group_count.max(1));
            if level == 3 && (cache_type == CACHE_UNIFIED || cache_type == CACHE_DATA) {
                for g in 0..group_count {
                    let g_off = offset + GROUP_MASK_OFFSET + g * GROUP_AFFINITY_SIZE;
                    if g_off + GROUP_AFFINITY_SIZE > offset + size {
                        break;
                    }
                    let mask = usize::from_le_bytes(
                        bytes[g_off..g_off + std::mem::size_of::<usize>()]
                            .try_into()
                            .unwrap(),
                    );
                    let group = u16::from_le_bytes(
                        bytes[g_off + std::mem::size_of::<usize>()
                            ..g_off + std::mem::size_of::<usize>() + 2]
                            .try_into()
                            .unwrap(),
                    );
                    if mask != 0 {
                        out.push(L3Domain {
                            group,
                            mask,
                            cache_size,
                        });
                    }
                }
            }
        }
        offset += size;
    }
    out
}

/// The masks are one bit per CPU below 64; a CPU above that is in the placement but not in a mask.
pub fn host_topology() -> HostTopology {
    static TOPOLOGY: OnceLock<HostTopology> = OnceLock::new();
    *TOPOLOGY.get_or_init(|| {
        let (topology, placement) = host::placement();
        let partitioned = placement.partitioned();
        HostTopology {
            process_mask: host::mask(&pengvin_linux::cpu::allowed()),
            l3_domains: topology.l3.len(),
            // A side with no CPU below 64 has no mask: `None`, never a mask of 0.
            primary_ccd_mask: title_side(placement)
                .map(host::mask)
                .filter(|&m| m != 0),
            secondary_ccd_mask: partitioned
                .then(|| host::mask(&placement.workers))
                .filter(|&m| m != 0),
        }
    })
}

/// `None` on a hybrid part: the title keeps every usable CPU and its masks are left out.
fn title_side(placement: &Placement) -> Option<&pengvin_linux::cpu::CpuSet> {
    matches!(placement.why, Why::Domain(_)).then_some(&placement.title)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Affinity {
    #[default]
    Ccd,
    Title,
    All,
}

pengvin_core::choices!(Affinity {
    Affinity::Ccd => "CCD",
    Affinity::Title => "Title affinity",
    Affinity::All => "All cores",
});

pub fn host_worker_mask_from(affinity: Affinity, secondary_ccd_mask: Option<usize>) -> Option<usize> {
    secondary_ccd_mask.filter(|_| affinity == Affinity::Ccd)
}

pub fn host_worker_mask() -> Option<usize> {
    static MASK: OnceLock<Option<usize>> = OnceLock::new();
    *MASK.get_or_init(|| {
        let topo = host_topology();
        host_worker_mask_from(crate::settings::settings().affinity, topo.secondary_ccd_mask)
    })
}

pub fn pin_background_worker() {
    if host_worker_mask().is_some() {
        host::pin_current_to(&host::placement().1.workers);
    }
}

mod host {
    use pengvin_linux::cpu::{self, CpuSet, Placement, Topology};

    pub(super) fn placement() -> &'static (Topology, Placement) {
        cpu::host()
    }

    pub(super) fn mask(cpus: &CpuSet) -> usize {
        cpus.iter().filter(|&c| c < usize::BITS as usize).fold(0, |m, c| m | 1 << c)
    }

    pub(super) fn pin_current_to(cpus: &CpuSet) {
        if let Err(e) = cpu::pin_current(cpus) {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(error = %e, "a worker thread could not be pinned to the workers' CPUs"));
        }
    }
}
