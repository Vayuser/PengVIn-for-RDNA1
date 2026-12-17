use std::collections::BTreeMap;
use std::fmt::Write;

use serde_json::{Value, json};

use crate::read::{Quick, Recording, stretch::Stretch, text::ms};

#[derive(Default)]
struct Batch {
    queue: u64,
    frame: u64,
    start: u64,
    end: u64,
    submitted: u64,
}

pub fn report(
    recording: &Recording,
    range: &Stretch,
    spans: &Quick<u64, (u64, u64)>,
    limit: usize,
    out: &mut String,
) -> Value {
    let Some(edges) = recording.table_unsorted("semaphores").filter(|rows| !rows.is_empty()) else {
        return Value::Null;
    };
    let batches = recording.rows_between("submits", 0, u64::MAX);
    let [ids, queues, frames] = ["id", "queue", "frame"].map(|key| recording.column("submits", &batches, key));
    let mut nodes = Quick::default();
    for (i, &id) in ids.iter().enumerate() {
        let batch = nodes.entry(id).or_insert_with(|| Batch {
            queue: queues[i],
            frame: frames[i],
            submitted: batches.t[i],
            ..Batch::default()
        });
        for list in batches.list(i) {
            if let Some(&(start, end)) = spans.get(list) {
                if batch.start == 0 || start < batch.start {
                    batch.start = start;
                }
                batch.end = batch.end.max(end);
            }
        }
    }
    let [submit, handle, values, stages, signal] =
        ["submit", "semaphore", "value", "stages", "signal"].map(|key| recording.column("semaphores", &edges, key));
    let mut signals = Quick::default();
    for i in 0..edges.len() {
        if signal[i] != 0 && values[i] != 0 {
            signals
                .entry((handle[i], values[i]))
                .and_modify(|id| *id = None)
                .or_insert(Some(submit[i]));
        }
    }
    let mut resolved = 0;
    let mut binary = 0;
    let mut missing = 0;
    let mut by_queue = BTreeMap::new();
    let mut timed = Vec::new();
    let mut dependencies = Vec::new();
    let mut concurrent = 0;
    let name = |queue| recording.card().queues.get(&queue).map_or("?", String::as_str);
    for i in 0..edges.len() {
        if signal[i] != 0 {
            continue;
        }
        let Some(to) = nodes.get(&submit[i]) else {
            missing += 1;
            continue;
        };
        if !(range.first..=range.last).contains(&to.frame) {
            continue;
        }
        if values[i] == 0 {
            binary += 1;
            continue;
        }
        let Some(&Some(source)) = signals.get(&(handle[i], values[i])) else {
            missing += 1;
            continue;
        };
        let Some(from) = nodes.get(&source) else {
            missing += 1;
            continue;
        };
        resolved += 1;
        *by_queue.entry((from.queue, to.queue)).or_insert(0usize) += 1;
        if from.end > from.start && to.end > to.start {
            if from.end > to.start {
                concurrent += 1;
                continue;
            }
            if from.queue != to.queue {
                timed.push((to.start - from.end, i, source));
            }
            if from.frame == to.frame {
                dependencies.push((to.start, submit[i], source, i));
            }
        }
    }
    timed.sort_unstable_by_key(|&(gap, i, _)| (std::cmp::Reverse(gap), i));
    let _ = writeln!(
        out,
        "timeline waits · {resolved} exact signal matches · {missing} unresolved · {binary} zero-valued · {} measured across queues",
        timed.len()
    );
    let links: Vec<_> = by_queue
        .into_iter()
        .map(|((a, b), count)| json!({"from":name(a),"to":name(b),"count":count}))
        .collect();
    let top: Vec<_> = timed.iter().take(limit).map(|&(gap,i,source)| {
        let (a,b) = (&nodes[&source], &nodes[&submit[i]]);
        let _ = writeln!(out,"  frame {} · {} → {} · {} ms between list envelopes",b.frame,name(a.queue),name(b.queue),ms(gap));
        json!({"producer":source,"consumer":submit[i],"semaphore":handle[i],"value":values[i],"stage_mask":stages[i],"frame":b.frame,
            "producer_end_ns":a.end,"consumer_start_ns":b.start,"gap_ns":gap,"consumer_enqueued_by_ns":b.submitted,"from":name(a.queue),"to":name(b.queue)})
    }).collect();
    dependencies.sort_unstable();
    let mut best = Quick::default();
    let mut tails = BTreeMap::new();
    for &(_, consumer, producer, edge) in &dependencies {
        let (a, b) = (&nodes[&producer], &nodes[&consumer]);
        let previous = best.get(&producer).map_or(a.end - a.start, |&(cost, _, _)| cost);
        let cost = previous + (b.end - b.start);
        let into = best.entry(consumer).or_insert((0, producer, edge));
        if cost > into.0 {
            *into = (cost, producer, edge);
        }
        let tail = tails.entry(b.frame).or_insert((0, consumer));
        if cost > tail.0 {
            *tail = (cost, consumer);
        }
    }
    let mut ends: Vec<_> = tails.into_iter().collect();
    ends.sort_unstable_by_key(|&(frame, (cost, _))| (std::cmp::Reverse(cost), frame));
    if !ends.is_empty() {
        let _ = writeln!(
            out,
            "longest measured semaphore chains · {} frames with timed edges · non-overlapping batch envelopes, excluding gaps",
            ends.len()
        );
    }
    let chains: Vec<_> = ends.iter().take(limit).map(|&(frame,(cost,mut id))| {
        let mut steps = Vec::new();
        let mut queues = Vec::new();
        let last = nodes[&id].end;
        loop {
            let batch = &nodes[&id];
            let previous = best.get(&id);
            let mut step = json!({"submit":id,"queue":name(batch.queue),"start_ns":batch.start,"end_ns":batch.end});
            if let Some(&(_,parent,i))=previous {
                step["wait"] = json!({"semaphore":handle[i],"value":values[i],"stage_mask":stages[i],"gap_ns":batch.start-nodes[&parent].end});
                id=parent;
            }
            steps.push(step);
            queues.push(name(batch.queue));
            if previous.is_none() {break;}
        }
        steps.reverse();
        queues.reverse();
        queues.dedup();
        let _ = writeln!(out,"  frame {frame} · {} ms · {} submits · {}",ms(cost),steps.len(),queues.join(" → "));
        json!({"frame":frame,"envelopes_ns":cost,"elapsed_ns":last-nodes[&id].start,"steps":steps})
    }).collect();
    json!({"timed_in_frame_edges":dependencies.len(),"overlapping_or_reversed":concurrent,"frames_with_chains":ends.len(),"chains":chains,"exact_matches":resolved,"unresolved":missing,"zero_valued":binary,"measured_cross_queue":timed.len(),"links":links,"longest_gaps":top})
}
