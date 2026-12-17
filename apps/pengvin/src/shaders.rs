use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use pengvin_gpu::d3d12x::precompile;

use crate::run::channel::{Channel, Message, Progress};
use crate::run::precompile::{StepHandoff, Work};

pub fn rank(game: &Path, translate: Option<&str>) -> Result<()> {
    if let Some(name) = translate
        && precompile::named_target(name).is_none()
    {
        return Err(anyhow!("--translate {name}: expected native or nvidia"));
    }
    let (rows, translated) = if let Some(target) = translate {
        let ranked = precompile::rank_translated(game, target, |n| eprintln!("{n}")).map_err(|why| anyhow!(why))?;
        let totals = precompile::rank_translated_totals(&ranked);
        (ranked.rows, totals)
    } else {
        (precompile::rank(game).map_err(|why| anyhow!(why))?, Vec::new())
    };
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    if translate.is_some() {
        writeln!(out, "{}\t{}", precompile::RANK_HEADER, precompile::RANK_TRANSLATED_COLUMNS)?;
    } else {
        writeln!(out, "{}", precompile::RANK_HEADER)?;
    }
    for row in &rows {
        writeln!(out, "{}", precompile::rank_line(row))?;
    }
    out.flush()?;
    for line in precompile::rank_totals(&rows).into_iter().chain(translated) {
        eprintln!("{line}");
    }
    Ok(())
}

fn progress(p: &precompile::Progress) -> Progress {
    let wide = |n: usize| n as u64;
    Progress {
        done: wide(p.done),
        total: wide(p.total),
        compiled: wide(p.compiled),
        cached: wide(p.cached),
        failed: wide(p.failed),
        seconds: p.elapsed.as_secs(),
    }
}

pub fn step(handoff: StepHandoff, channel: &Channel) -> ExitCode {
    let game = handoff.game.path();
    let said = match handoff.work {
        Work::Alone { which, spirv } => which
            .parse::<precompile::Alone>()
            .and_then(|which| precompile::alone(game, which, spirv.as_deref(), |n| println!("shaders: {n}")))
            .map_or_else(|why| Message::Failed { why }, |()| Message::Finished),
        Work::Pass { first_uses, died } => {
            let mut shown: Option<Instant> = None;
            let died = died.map(|code| precompile::Died { code });
            let result = precompile::run(
                game,
                handoff.stamp.inputs(game),
                died.as_ref(),
                Some(handoff.memory_mib << 20),
                first_uses,
                |n| println!("shaders: {n}"),
                |p| {
                    if p.done == p.total || shown.is_none_or(|at| at.elapsed() >= Duration::from_millis(250)) {
                        shown = Some(Instant::now());
                        channel.send(&Message::Progress(progress(p)));
                    }
                },
            );
            match result {
                Err(why) => Message::Failed { why },
                Ok(report) if report.checkpoint => {
                    println!(
                        "shaders: checkpoint after {}/{} ({} compiled, {} cached) in {:.1}s; continuing in a fresh process",
                        report.done,
                        report.total,
                        report.compiled,
                        report.cached,
                        report.wall.as_secs_f64()
                    );
                    Message::Checkpoint
                }
                Ok(report) if report.first_uses_unchanged => {
                    println!("shaders: no first use was journaled since the last precompile under this stamp: nothing to build");
                    Message::Finished
                }
                Ok(report) => {
                    summary(&report);
                    Message::Finished
                }
            }
        }
    };
    let failed = matches!(said, Message::Failed { .. });
    channel.send(&said);
    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

fn summary(r: &precompile::Report) {
    if r.pipelines + r.refused + r.unknown_targets + r.other_stages + r.same_pipeline + r.skipped_poisoned > 0 {
        println!(
            "shaders: {} pipelines from {} shipped ({} graphics, {} compute) in {:.1}s, read {:.1}s; {} identical, {} refused, {} unknown targets, {} other stages, {} compute without a known root signature (built with guessed flags, {} guesses refused)",
            r.pipelines,
            r.distinct_entries,
            r.graphics_entries,
            r.compute_entries,
            r.wall.as_secs_f64(),
            r.read.as_secs_f64(),
            r.same_pipeline,
            r.refused,
            r.unknown_targets,
            r.other_stages,
            r.unknown_roots,
            r.wrong_guesses
        );
        if r.carried > 0 {
            println!(
                "shaders: {} finished by an earlier launch of this step: {} still in the driver's cache, {} rebuilt, {} failed on recheck",
                r.carried,
                r.carried_cached,
                r.carried_rebuilt,
                r.carried - r.carried_cached - r.carried_rebuilt
            );
        }
        let [g, c, k] = r.first_uses_by_kind;
        println!(
            "shaders: first uses known {}, precompiled {} (graphics {}/{}, compute {}/{}, counted {}/{}), {} re-derived from an older key, {} folded into an entry with the same pipeline, {} dropped (nothing to rebuild them from), {} ordered first",
            r.first_uses,
            r.first_uses_covered,
            g.1,
            g.0,
            c.1,
            c.0,
            k.1,
            k.0,
            r.first_uses_rekeyed,
            r.first_uses_folded,
            r.first_uses_dropped,
            r.ordered_by_first_use
        );
        match r.first_uses_new {
            Some(n) => println!("shaders: {n} of the first uses precompiled the previous precompile had not built"),
            None => println!("shaders: the previous precompile kept no list of the first uses it built, so none is counted new"),
        }
    }
    if r.slowest.first().is_some_and(|(took, _)| took.as_secs() >= 5) {
        let list: Vec<String> = r
            .slowest
            .iter()
            .map(|(took, what)| format!("{:.0}s {what}", took.as_secs_f64()))
            .collect();
        println!("shaders: the slowest to compile: {}", list.join("; "));
    }
    for p in &r.poisoned {
        println!("{}", precompile::line(p));
    }
    println!("{}", precompile::failed_count(r));
    if let Some(store) = &r.object_store {
        println!("shaders: shader object store: {store}");
    }
}
