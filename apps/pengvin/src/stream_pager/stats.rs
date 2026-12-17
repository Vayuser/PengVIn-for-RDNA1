//! The `stats: pager` line (NV05): every 5 s while the replacement owns the title's pager, what it
//! holds, what it did in the window, its kept backing, and the two process limits backing can reach
//! (open descriptors: a pool of the arena is a memfd; map count: every view is mappings).
//!
//! Hand-outs, now: `handouts` (live, `handout_mib` committed), how many are the GPU's (`gpu`) and
//! direct tiny ones (`tiny`), returns waiting on writers (`retiring`) and blocks waiting for a
//! decommit (`resting`), the allocator's own count (`counted_mib`), the free arena (`free_mib`),
//! the title's counters (`used_mib`, `budget_mib`, `peak_mib`), extents committed now
//! (`extents`). Kept backing, now: blocks made and shown for good (`backed_blocks`,
//! `backed_mib`, of which `backed_gpu_mib` were first made for GPU chunks), its cap (`cap_mib`),
//! blocks kept for good and passed over by hand-outs (`stuck`: their views would not go, or the
//! driver refused to bind card memory under them or to take it back) and whether a failed rollback
//! sealed commitment
//! (`sealed`). Window counts start at zero each line: chunks handed out (`handed`) and given back
//! (`freed`), commits and decommits, blocks that rested, refusals for the budget, for room and of
//! whole maps; commits served from kept backing with no call (`kept_commits`) and commits that
//! made blocks (`growing_commits`); the backing's provider calls (`backing_calls`: pools made and
//! freed, shows and hides; 0 once the footprint stops growing), pools made, given back and refused,
//! views the provider refused to show or hide (`view_refusals`); commits that met the cap
//! (`cap_hits`), blocks given back for it (`evicted`) and commits that went past it (`past_cap`:
//! the cap is soft);
//! DirectStorage address leases inside window A held (`leases`) and refused (`leases_refused`:
//! such a request fails), and tiny-slab page marks skipped for the owner's chunks
//! (`marks_skipped`). `slab_frees_caught` (a total, 0 when all is well) counts the owner's chunks
//! the tiny slab's free was given by a path that is not hooked; `releases_refused` and
//! `chunks_left` (totals, 0 when all is well) the resource releases with chunks the owner did not
//! hold as given and those chunks, left with it; `null_chunks` (a total) the null chunks releases
//! named, skipped. `twin_landings` and `twin_returns` (window) are DirectStorage's notices told at
//! window B too, and `b_destinations` (window) the destinations given in window B that were
//! written at window A. `partial` hand-outs are partly given back (`part_mib` of them held until the
//! rest goes); `ranges` are live hand-outs of the title's GPU sub-allocator, with totals made,
//! refused and given back (`ranges_made`, `ranges_refused`, `ranges_back`; `ranges_back_window`
//! the window's returns); `range_mib` their
//! live bytes and `pool_mib` the used count and the ranges together (what the stock pager's one
//! physical pool would hold); `stock_mib`/`stock_waste_mib` the stock block allocator's totals
//! kept as it kept them; `busy_asked` (window)
//! counts the title's in-flight questions about window ranges and `busy_yes` those where a hold
//! was out (all answered "not busy", as the stock pager would without page lists). `breaches` is the
//! allocator's total of broken invariants. Last the process: `fds`
//! of `fd_limit` (the soft limit) and `maps` (lines of `/proc/self/maps`) of `max_map_count`, and
//! of those the lines starting in window A (`maps_a`) and in window B (`maps_b`); last, the three
//! names (path, or `anon`) with the most lines (`maps_top`, `name:lines`), after `held`: for
//! each holder of the pager's locks in the window (a hook, or the trimmer, pool maker or this
//! line's thread), `name:calls:title_wait_ms:owner_wait_ms:held_ms:longest_ms`; last
//! `mapping_parts`, the recorded mappings' pages and ms by what each cost (`block`: through blocks
//! shown already, `kept`: a kept page pool handed again, `made`: through blocks shown or made for
//! them, `go`: let go, `pool`: a 64 KiB pool from the stock for a sparse page); `footprint_mib`, what is backed now by what it holds (`unused`: blocks
//! grown ahead and never used, `idle`: blocks idle after use, `handouts`: blocks with live hand-outs
//! only, `reserved`: blocks with mapped reserved pages, `pools`: 64 KiB page pools); and
//! `reserved_blocks`, those last blocks by how many reserved pages are mapped in each (1, 2-3,
//! 4-7, 8-15, 16-31, 32) as `pages:blocks:mib:shared` (`shared`: also holding other live pages).

use super::{Census, backing::BackingCounts};
use std::io::Read;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Sample {
    pub census: Census,
    pub backing: BackingCounts,
    /// DirectStorage address leases inside window A: held, refused.
    pub leases: [u64; 2],
    /// Tiny-slab page marks skipped for the owner's chunks.
    pub marks_skipped: u64,
    /// Frees of the owner's chunks the slab's free tripwire caught.
    pub slab_frees_caught: u64,
    /// Releases with a chunk left with the owner, chunks left, null chunks skipped (totals).
    pub releases_refused: [u64; 3],
    /// DirectStorage notices told at window B too: landings, returns.
    pub twin_notices: [u64; 2],
    /// DirectStorage destinations given in window B, written at window A (total).
    pub b_destinations: u64,
    /// Ranges handed to the title's GPU sub-allocator, refused, given back (totals).
    pub ranges: [u64; 3],
    /// In-flight questions about window ranges (`range_busy`), total.
    pub busy_asked: u64,
    /// Of those, the ones where a hold was out (answered "not busy" all the same), total.
    pub busy_yes: u64,
    /// Pages of reserved ranges mapped and unmapped through the title's recorded mappings.
    pub mapping_ops: [u64; 2],
    /// Live bytes of the GPU sub-allocator's ranges, and the stock block allocator's totals.
    pub range_bytes: u64,
    pub stock_totals: [u64; 2],
    /// Ready pools in the stock (64 KiB, block), and pools taken from it and made on the spot.
    pub stock: ([usize; 2], [u64; 2]),
    /// The title's `g_mem_stream_pool_used`, budget and peak.
    pub used: u64,
    pub budget: u64,
    pub peak: u64,
    pub fds: Option<u64>,
    pub maps: Option<u64>,
    /// Windows A and B, `(start, end)`, and the lines of `/proc/self/maps` starting in each.
    pub windows: [(usize, usize); 2],
    pub maps_in: [u64; 2],
    /// The locks' waits and holds by holder ([`super::held::read`]).
    pub held: [[u64; 5]; super::held::HOLDERS],
    /// Pages and ns of recorded mappings: through blocks shown already, kept page pools, through
    /// blocks shown or made for them, let go (totals).
    pub map_times: [[u64; 2]; 5],
}

/// Limits read once.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Limits {
    pub fds: Option<u64>,
    pub maps: Option<u64>,
}

impl Limits {
    fn read() -> Limits {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit writes the one struct it is given.
        let fds = (unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0)
            .then_some(limit.rlim_cur);
        let maps = std::fs::read_to_string("/proc/sys/vm/max_map_count")
            .ok()
            .and_then(|text| text.trim().parse().ok());
        Limits { fds, maps }
    }
}

fn mib(bytes: u64) -> u64 {
    bytes >> 20
}

fn or_unread(n: Option<u64>) -> String {
    n.map_or_else(|| "unread".to_owned(), |n| n.to_string())
}

/// The line for the window from `before` to `now`.
pub(super) fn line(now: &Sample, before: &Sample, limits: &Limits, window_ms: u64) -> String {
    let (t, b) = (&now.census.tally, &before.census.tally);
    let d = |now: u64, before: u64| now.saturating_sub(before);
    let handed = d(
        t.blocks_cpu + t.blocks_gpu + t.slots_cpu + t.slots_gpu,
        b.blocks_cpu + b.blocks_gpu + b.slots_cpu + b.slots_gpu,
    );
    let freed = d(
        t.freed_cpu + t.freed_gpu + t.freed_slots_cpu + t.freed_slots_gpu,
        b.freed_cpu + b.freed_gpu + b.freed_slots_cpu + b.freed_slots_gpu,
    );
    let (c, p) = (&now.census, &now.backing);
    let (pb, lb) = (&before.backing, &before.leases);
    format!(
        "stats: pager handouts={} handout_mib={} gpu={} tiny={} retiring={} resting={} counted_mib={} \
         free_mib={} used_mib={} budget_mib={} peak_mib={} extents={} backed_blocks={} backed_mib={} \
         backed_gpu_mib={} cap_mib={} stuck={} sealed={} handed={handed} freed={freed} commits={} \
         decommits={} rested={} refused_budget={} refused_room={} refused_maps={} kept_commits={} \
         growing_commits={} backing_calls={} pools_made={} pools_gone={} pools_refused={} \
         view_refusals={} cap_hits={} evicted={} past_cap={} leases={} leases_refused={} \
         marks_skipped={} slab_frees_caught={} releases_refused={} chunks_left={} null_chunks={} \
         twin_landings={} twin_returns={} b_destinations={} partial={} part_mib={} ranges={} range_mib={} pool_mib={} stock_mib={} stock_waste_mib={} ranges_made={} ranges_refused={} ranges_back={} ranges_back_window={} busy_asked={} busy_yes={} reserved={} reserved_mapped_mib={} page_pools={} pregrown={} stock_pages={} stock_blocks={} pools_from_stock={} pools_on_the_spot={} pages_mapped={} pages_unmapped={} breaches={} fds={} fd_limit={} maps={} max_map_count={} \
         maps_a={} maps_b={} window_ms={window_ms} held={} mapping_parts={} footprint_mib={} \
         reserved_blocks={}",
        c.handouts,
        mib(c.handout_bytes),
        c.gpu,
        c.tiny,
        c.retiring,
        c.resting,
        mib(c.counted),
        mib(c.free),
        mib(now.used),
        mib(now.budget),
        mib(now.peak),
        p.live,
        p.backed_blocks,
        mib(p.backed_bytes),
        mib(p.backed_gpu_bytes),
        mib(p.cap),
        p.stuck,
        u8::from(p.sealed),
        d(t.commits, b.commits),
        d(t.decommits, b.decommits),
        d(t.rested, b.rested),
        d(t.refused_budget, b.refused_budget),
        d(t.refused_room, b.refused_room),
        d(t.refused_maps, b.refused_maps),
        d(p.kept_commits, pb.kept_commits),
        d(p.growing_commits, pb.growing_commits),
        d(p.calls, pb.calls),
        d(p.made, pb.made),
        d(p.gone, pb.gone),
        d(p.refused_pools, pb.refused_pools),
        d(
            p.refused_shows + p.refused_hides,
            pb.refused_shows + pb.refused_hides
        ),
        d(p.cap_hits, pb.cap_hits),
        d(p.evicted, pb.evicted),
        d(p.cap_refused, pb.cap_refused),
        d(now.leases[0], lb[0]),
        d(now.leases[1], lb[1]),
        d(now.marks_skipped, before.marks_skipped),
        now.slab_frees_caught,
        now.releases_refused[0],
        now.releases_refused[1],
        now.releases_refused[2],
        d(now.twin_notices[0], before.twin_notices[0]),
        d(now.twin_notices[1], before.twin_notices[1]),
        d(now.b_destinations, before.b_destinations),
        c.partial,
        mib(c.part_bytes),
        c.ranges,
        mib(now.range_bytes),
        mib(now.used + now.range_bytes),
        mib(now.stock_totals[0]),
        mib(now.stock_totals[1]),
        now.ranges[0],
        now.ranges[1],
        now.ranges[2],
        d(now.ranges[2], before.ranges[2]),
        d(now.busy_asked, before.busy_asked),
        d(now.busy_yes, before.busy_yes),
        p.reserved_commits,
        mib(p.reserved_mapped_pages * super::PAGE as u64),
        p.page_pools,
        p.pregrown,
        now.stock.0[0],
        now.stock.0[1],
        d(now.stock.1[0], before.stock.1[0]),
        d(now.stock.1[1], before.stock.1[1]),
        d(now.mapping_ops[0], before.mapping_ops[0]),
        d(now.mapping_ops[1], before.mapping_ops[1]),
        c.breaches,
        or_unread(now.fds),
        or_unread(limits.fds),
        or_unread(now.maps),
        or_unread(limits.maps),
        now.maps_in[0],
        now.maps_in[1],
        super::held::field(&now.held, &before.held),
        map_parts(&now.map_times, &before.map_times),
        footprint(&p.footprint),
        reserved_blocks(&p.reserved_blocks),
    )
}

/// `unused:..,idle:..,handouts:..,reserved:..,pools:..` (MiB): what the backing holds now.
fn footprint(f: &[u64; 5]) -> String {
    format!(
        "unused:{},idle:{},handouts:{},reserved:{},pools:{}",
        mib(f[0]),
        mib(f[1]),
        mib(f[2]),
        mib(f[3]),
        mib(f[4])
    )
}

/// `pages:blocks:mib:shared` for blocks with mapped reserved pages, by how many pages
/// (1, 2-3, 4-7, 8-15, 16-31, 32); `shared` hold other live pages too.
fn reserved_blocks(r: &[[u64; 3]; 6]) -> String {
    ["1", "2-3", "4-7", "8-15", "16-31", "32"]
        .iter()
        .zip(r)
        .map(|(name, b)| format!("{name}:{}:{}:{}", b[0], b[0] * 2, b[2]))
        .collect::<Vec<_>>()
        .join(",")
}

/// `part:pages:ms` for the window's recorded mappings: through blocks shown already (`block`),
/// kept page pools (`kept`), through blocks shown or made for them (`made`), let go (`go`), and
/// 64 KiB pools from the stock for sparse pages (`pool`).
fn map_parts(now: &[[u64; 2]; 5], before: &[[u64; 2]; 5]) -> String {
    ["block", "kept", "made", "go", "pool"]
        .iter()
        .enumerate()
        .map(|(i, name)| {
            format!(
                "{name}:{}:{:.1}",
                now[i][0].saturating_sub(before[i][0]),
                now[i][1].saturating_sub(before[i][1]) as f64 / 1e6
            )
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Open descriptors of this process, the one `read_dir` holds not counted.
fn open_fds() -> Option<u64> {
    let entries = std::fs::read_dir("/proc/self/fd").ok()?;
    Some((entries.count() as u64).saturating_sub(1))
}

/// Lines of `/proc/self/maps`, counted in a fixed buffer.
fn map_count() -> Option<u64> {
    let mut file = std::fs::File::open("/proc/self/maps").ok()?;
    newlines(&mut file)
}

/// Lines of `/proc/self/maps` in all, and those starting in each of `windows`.
fn map_census(windows: &[(usize, usize); 2]) -> Option<(u64, [u64; 2], String)> {
    let text = std::fs::read_to_string("/proc/self/maps").ok()?;
    Some(census_of(&text, windows))
}

fn census_of(text: &str, windows: &[(usize, usize); 2]) -> (u64, [u64; 2], String) {
    let mut inside = [0u64; 2];
    let mut lines = 0u64;
    let mut by_name: std::collections::HashMap<&str, u64> = std::collections::HashMap::new();
    for line in text.lines() {
        lines += 1;
        let mut fields = line.splitn(6, ' ');
        let start = fields
            .next()
            .and_then(|range| range.split('-').next())
            .and_then(|hex| usize::from_str_radix(hex, 16).ok());
        let name = fields.nth(4).map_or("", str::trim);
        *by_name
            .entry(if name.is_empty() { "anon" } else { name })
            .or_default() += 1;
        let Some(start) = start else {
            continue;
        };
        for (n, &(from, to)) in inside.iter_mut().zip(windows) {
            *n += u64::from(from <= start && start < to);
        }
    }
    let mut top: Vec<_> = by_name.into_iter().collect();
    top.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let top = top
        .iter()
        .take(3)
        .map(|(name, n)| format!("{}:{n}", name.replace(' ', "_")))
        .collect::<Vec<_>>()
        .join(",");
    (lines, inside, top)
}

fn newlines(from: &mut impl Read) -> Option<u64> {
    let mut buffer = [0u8; 64 << 10];
    let mut lines = 0u64;
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return Some(lines),
            Ok(n) => lines += buffer[..n].iter().filter(|&&b| b == b'\n').count() as u64,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

/// Starts the line's thread; `sample` is called every 5 s and returns `None` once there is
/// nothing to count.
pub(super) fn start(sample: fn() -> Option<Sample>) {
    let spawned = std::thread::Builder::new()
        .name("pengvin-pager-stats".into())
        .spawn(move || {
            let limits = Limits::read();
            let mut before = Sample::default();
            let mut since = Instant::now();
            loop {
                std::thread::sleep(WINDOW);
                let Some(mut now) = sample() else {
                    return;
                };
                now.fds = open_fds();
                let mut maps_top = String::new();
                match map_census(&now.windows) {
                    Some((lines, inside, top)) => {
                        now.maps = Some(lines);
                        now.maps_in = inside;
                        maps_top = top;
                    }
                    None => now.maps = map_count(),
                }
                let window_ms = since.elapsed().as_millis() as u64;
                since = Instant::now();
                tracing::info!(
                    "{} maps_top={maps_top}",
                    line(&now, &before, &limits, window_ms)
                );
                before = now;
            }
        });
    if let Err(why) = spawned {
        tracing::warn!(%why, "NV05: the stats: pager line's thread could not start");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pager_line_gives_state_now_and_counts_for_the_window() {
        let mut before = Sample::default();
        before.census.tally.blocks_gpu = 3;
        before.census.tally.commits = 4;
        before.backing.made = 4;
        before.leases = [10, 1];
        let mut now = before;
        now.census.handouts = 2;
        now.census.handout_bytes = 3 << 20;
        now.census.tally.blocks_gpu = 5;
        now.census.tally.slots_cpu = 1;
        now.census.tally.commits = 7;
        now.backing.made = 7;
        now.backing.gone = 1;
        now.backing.live = 6;
        now.backing.refused_hides = 2;
        now.backing.backed_blocks = 3;
        now.backing.backed_bytes = 6 << 20;
        now.backing.cap = 8 << 20;
        now.backing.calls = 9;
        now.backing.kept_commits = 2;
        now.leases = [15, 4];
        now.fds = Some(40);
        let limits = Limits {
            fds: Some(1024),
            maps: None,
        };
        let line = line(&now, &before, &limits, 5003);
        for field in [
            "handouts=2", "handout_mib=3", "extents=6", "backed_blocks=3", "backed_mib=6",
            "cap_mib=8", "kept_commits=2", "backing_calls=9", "handed=3", "commits=3",
            "pools_made=3", "pools_gone=1", "view_refusals=2", "leases=5", "leases_refused=3",
            "fds=40", "fd_limit=1024", "maps=unread", "max_map_count=unread", "window_ms=5003",
        ] {
            assert!(line.split_whitespace().any(|f| f == field), "missing {field} in {line}");
        }
    }

    #[test]
    fn map_lines_are_counted_across_reads() {
        let text = "a\n".repeat(70_000);
        assert_eq!(newlines(&mut text.as_bytes()), Some(70_000));
        let text = "180400000-180600000 rw-s 0 0:1 2 /x\n780400000-780410000 ---p 0 0:0 0\n7f00-7f10 r-xp\n";
        let windows = [
            (0x1_8040_0000, 0x7_8040_0000),
            (0x7_8040_0000, 0xd_8040_0000),
        ];
        let (lines, inside, top) = census_of(text, &windows);
        assert_eq!((lines, inside), (3, [1, 1]));
        assert_eq!(top, "anon:2,/x:1");
    }
}
