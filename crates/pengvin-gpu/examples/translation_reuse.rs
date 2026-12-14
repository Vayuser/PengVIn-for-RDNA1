use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(game) = args.next() else {
        eprintln!("usage: translation_reuse GAME_DIR [--first-uses-only] [--time]");
        std::process::exit(2);
    };
    let rest: Vec<String> = args.collect();
    let first_uses_only = rest.iter().any(|a| a == "--first-uses-only");
    let time = rest.iter().any(|a| a == "--time");

    let mut ids: HashMap<[u8; 32], u32> = HashMap::new();
    let mut requests: Vec<u32> = Vec::new();
    let mut costs: Vec<(Duration, usize)> = Vec::new();
    let mut jobs_with_stages = HashSet::new();
    let started = std::time::Instant::now();
    let jobs = pengvin_gpu::d3d12x::precompile::translation_requests(
        game.as_ref(),
        first_uses_only,
        |place, key, translate| {
            jobs_with_stages.insert(place);
            let next = ids.len() as u32;
            let id = *ids.entry(key).or_insert_with(|| {
                costs.push(if time {
                    let (took, words) = translate();
                    (took, words.len() * 4)
                } else {
                    (Duration::ZERO, 0)
                });
                next
            });
            requests.push(id);
        },
    );
    let jobs = match jobs {
        Ok(n) => n,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    println!(
        "{jobs} jobs queued, {} with stages to translate: {} requests for {} distinct stages ({:.1} s)",
        jobs_with_stages.len(),
        requests.len(),
        ids.len(),
        started.elapsed().as_secs_f64()
    );
    if time {
        let total: Duration = costs.iter().map(|c| c.0).sum();
        let mut sizes: Vec<usize> = costs.iter().map(|c| c.1).collect();
        sizes.sort_unstable();
        let mean = sizes.iter().sum::<usize>() as f64 / sizes.len().max(1) as f64;
        println!(
            "translating each distinct stage once: {:.1} s on one thread; SPIR-V {:.1} KiB mean, {:.1} KiB median, {:.1} KiB largest",
            total.as_secs_f64(),
            mean / 1024.0,
            sizes.get(sizes.len() / 2).copied().unwrap_or(0) as f64 / 1024.0,
            sizes.last().copied().unwrap_or(0) as f64 / 1024.0
        );
        for capacity in [256usize, 1024, 4096] {
            let largest: usize = sizes.iter().rev().take(capacity).sum();
            println!(
                "  {capacity} entries hold about {:.1} MiB at the mean size, at most {:.1} MiB",
                mean * capacity as f64 / 1048576.0,
                largest as f64 / 1048576.0
            );
        }
    }

    let price = |misses: &[u32]| -> f64 {
        misses
            .iter()
            .map(|&id| costs[id as usize].0.as_secs_f64())
            .sum()
    };
    let report = |name: &str, misses: Vec<u32>| {
        let repeats = misses.len() - ids.len();
        if time {
            println!(
                "  {name}: {} misses ({repeats} repeat translations), {:.1} s translating",
                misses.len(),
                price(&misses)
            );
        } else {
            println!(
                "  {name}: {} misses ({repeats} repeat translations)",
                misses.len()
            );
        }
    };
    for capacity in [256usize, 1024, 4096] {
        println!("capacity {capacity}:");
        report("cleared whole when full", clear_all(&requests, capacity));
        report("least recently used", lru(&requests, capacity));
    }
    report("unbounded", lru(&requests, usize::MAX));
}

fn clear_all(requests: &[u32], capacity: usize) -> Vec<u32> {
    let mut held = HashSet::new();
    let mut misses = Vec::new();
    for &id in requests {
        if held.contains(&id) {
            continue;
        }
        misses.push(id);
        if held.len() >= capacity {
            held.clear();
        }
        held.insert(id);
    }
    misses
}

fn lru(requests: &[u32], capacity: usize) -> Vec<u32> {
    let mut last: HashMap<u32, usize> = HashMap::new();
    let mut by_age: BTreeMap<usize, u32> = BTreeMap::new();
    let mut misses = Vec::new();
    for (now, &id) in requests.iter().enumerate() {
        if let Some(then) = last.insert(id, now) {
            by_age.remove(&then);
        } else {
            misses.push(id);
            if by_age.len() >= capacity
                && let Some((_, old)) = by_age.pop_first()
            {
                last.remove(&old);
            }
        }
        by_age.insert(now, id);
    }
    misses
}
