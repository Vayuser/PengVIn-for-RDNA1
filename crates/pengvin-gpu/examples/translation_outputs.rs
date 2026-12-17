use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::time::Duration;

#[derive(Debug, PartialEq, Eq)]
struct Args {
    game: OsString,
    target: Option<pengvin_shader::Target>,
    by_stage: bool,
}

fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<Args, ()> {
    let mut args = args.into_iter();
    let game = args.next().ok_or(())?;
    let mut target: Option<pengvin_shader::Target> = None;
    let mut by_stage = false;
    while let Some(arg) = args.next() {
        if arg == "--target" {
            if target.is_some() {
                return Err(());
            }
            let named = args
                .next()
                .and_then(|n| n.to_str().and_then(pengvin_gpu::d3d12x::precompile::named_target))
                .ok_or(())?;
            target = Some(named);
        } else if arg == "--by-stage" {
            by_stage = true;
        } else {
            return Err(());
        }
    }
    Ok(Args { game, target, by_stage })
}

fn main() {
    let parsed = match parse_args(std::env::args_os().skip(1)) {
        Ok(args) => args,
        Err(()) => {
            eprintln!("usage: translation_outputs GAME_DIR [--target native|nvidia] [--by-stage]");
            std::process::exit(2);
        }
    };
    if let Some(target) = parsed.target {
        pengvin_gpu::d3d12x::precompile::translate_for(target);
    }
    let started = std::time::Instant::now();
    let mut outputs: BTreeMap<[u8; 32], Option<blake3::Hash>> = BTreeMap::new();
    let mut per_stage: BTreeMap<String, ([u8; 32], Option<blake3::Hash>)> = BTreeMap::new();
    let mut requests = 0usize;
    let mut translate_time = Duration::ZERO;
    let jobs = pengvin_gpu::d3d12x::precompile::translation_requests_named(
        parsed.game.as_ref(),
        false,
        |_, named, key, translate| {
            requests += 1;
            let spirv = *outputs.entry(key).or_insert_with(|| {
                let (took, words) = translate();
                translate_time += took;
                (!words.is_empty()).then(|| {
                    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                    blake3::hash(&bytes)
                })
            });
            if parsed.by_stage {
                let stage_id = format!("{}#{}", named.stable_id, named.stage);
                if let Some(previous) = per_stage.insert(stage_id.clone(), (key, spirv))
                    && previous != (key, spirv)
                {
                    eprintln!("{stage_id}: conflicting translations for one stage");
                    std::process::exit(1);
                }
            }
        },
    );
    let jobs = match jobs {
        Ok(jobs) => jobs,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let mut refused = 0usize;
    let mut distinct_outputs: HashSet<blake3::Hash> = HashSet::new();
    for spirv in outputs.values() {
        match spirv {
            Some(h) => {
                distinct_outputs.insert(*h);
            }
            None => refused += 1,
        }
    }
    if parsed.by_stage {
        for (stage_id, (key, spirv)) in &per_stage {
            match spirv {
                Some(h) => println!("{stage_id}\t{}\t{}", hex(key), h.to_hex()),
                None => println!("{stage_id}\t{}\t-", hex(key)),
            }
        }
    } else {
        for (key, spirv) in &outputs {
            match spirv {
                Some(h) => println!("{} {}", hex(key), h.to_hex()),
                None => println!("{} -", hex(key)),
            }
        }
    }
    eprintln!(
        "{jobs} jobs, {requests} stage requests, {} distinct keys, {} distinct SPIR-V outputs (upper bound on store reuse), {refused} refused ({:.1} s translating on one thread, {:.1} s wall)",
        outputs.len(),
        distinct_outputs.len(),
        translate_time.as_secs_f64(),
        started.elapsed().as_secs_f64()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parse_args_rejects_duplicate_target_and_accepts_valid_flags() {
        assert!(parse_args(os(&["game", "--target", "native", "--target", "nvidia"])).is_err());
        assert!(parse_args(os(&["game", "--target", "nvidia", "--target", "nvidia"])).is_err());
        assert!(parse_args(os(&["game", "--target", "unknown"])).is_err());
        assert!(parse_args(os(&["game", "--target"])).is_err());
        assert!(parse_args(os(&["game", "--bogus"])).is_err());
        assert!(parse_args(os(&[])).is_err());

        let parsed = parse_args(os(&["game", "--by-stage", "--target", "nvidia"])).unwrap();
        assert_eq!(parsed.game, OsString::from("game"));
        assert!(parsed.by_stage);
        assert_eq!(
            parsed.target,
            pengvin_gpu::d3d12x::precompile::named_target("nvidia")
        );
    }
}
