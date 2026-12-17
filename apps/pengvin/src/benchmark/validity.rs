//! The one evaluator behind the CLI, the UI and the export: the contract's verdict.

use super::{
    Error, EventKind, Evidence, FlushOutcome, Gtt, PresentOutcome, Reason, RouteHash,
    RouteQualification, RunOutcome, Verdict, stats,
};

pub(crate) fn check_live_flight(
    evidence: &Evidence,
    route_hash: &RouteHash,
    title_build_id: &str,
) -> Result<(), String> {
    if evidence.provenance.title_build_id.as_deref() != Some(title_build_id) {
        return Err("the export belongs to a different or unknown title build".into());
    }
    if evidence.route_hash.as_ref() != Some(route_hash)
        || evidence.requirements.route_hash != *route_hash
    {
        return Err("the export does not identify the embedded route".into());
    }
    if !matches!(
        evidence.requirements.qualification,
        RouteQualification::Uncertified | RouteQualification::OfflineCertified { .. }
    ) {
        return Err("the export is ineligible for route certification".into());
    }
    let mut reasons = Vec::new();
    stream(evidence, &mut reasons);
    route_events(evidence, &mut reasons);
    let finished = stats::windows(evidence).is_some_and(|windows| {
        let Some((flush, events)) = evidence.events.split_last() else {
            return false;
        };
        let Some(end) = events.iter().find(|event| {
            matches!(
                event.kind,
                EventKind::RunEnded {
                    outcome: RunOutcome::Completed
                }
            )
        }) else {
            return false;
        };
        windows.cooldown.1 <= end.at_ns
            && end.at_ns <= flush.at_ns
            && events.iter().any(|event| {
                event.seq < end.seq
                    && matches!(
                        event.kind,
                        EventKind::SegmentEnded {
                            segment: super::Segment::Cooldown
                        }
                    )
            })
    });
    if !finished {
        reasons.push(Reason::InvalidSegments);
    }
    card_faults(evidence, &mut reasons);
    if reasons.is_empty() {
        Ok(())
    } else {
        Err(format!("invalid live flight evidence: {reasons:?}"))
    }
}
pub(crate) fn evaluate(evidence: &Evidence) -> Result<Verdict, Error> {
    let mut reasons = Vec::new();
    stream(evidence, &mut reasons);
    provenance(evidence, &mut reasons);
    route(evidence, &mut reasons);
    let windows = stats::windows(evidence);
    if windows.is_none() {
        reasons.push(Reason::InvalidSegments);
    }
    let measured = windows
        .map(|windows| windows.measured)
        .or_else(|| stats::measured_window(evidence));
    presents(evidence, measured, &mut reasons);
    if evidence.hud_run().is_some_and(|(levels, _)| levels.len() > 1) {
        reasons.push(Reason::HudChanged);
    }
    if lost_focus(evidence, measured) {
        reasons.push(Reason::FocusLost);
    }
    if measured.is_some() && !super::export::hud_timing(evidence).complete() {
        reasons.push(Reason::MissingHudTiming);
    }
    checks(evidence, &mut reasons);
    reasons.sort_by_key(|reason| *reason as u8);
    reasons.dedup();
    Ok(if reasons.is_empty() {
        Verdict::Yes
    } else {
        Verdict::No { reasons }
    })
}

fn lost_focus(evidence: &Evidence, window: Option<stats::Window>) -> bool {
    window.is_some_and(|window| {
        evidence.events.iter().any(|event| {
            matches!(&event.kind, EventKind::FocusRun { losses }
                if losses.iter().any(|loss| loss.clip(window).is_some()))
        })
    })
}

fn checks(evidence: &Evidence, reasons: &mut Vec<Reason>) {
    if !evidence
        .launch_snapshot
        .as_ref()
        .is_some_and(|snapshot| snapshot.belongs_to(&evidence.run_id) && snapshot.is_shareable())
    {
        reasons.push(Reason::MissingLaunchSnapshot);
    }
    if evidence.launch_snapshot.as_ref().is_some_and(|snapshot| snapshot.without_depth_of_field()) {
        reasons.push(Reason::SettingsMismatch);
    }
    let checks = evidence.checks.observed();
    match checks.instruments_off {
        Some(true) => {}
        Some(false) => reasons.push(Reason::InstrumentsOn),
        None => reasons.push(Reason::MissingInstruments),
    }
    match checks.display_changed {
        Some(false) => {}
        Some(true) => reasons.push(Reason::DisplayChanged),
        None => reasons.push(Reason::MissingDisplayCheck),
    }
    card_faults(evidence, reasons);
    fn limit(
        reasons: &mut Vec<Reason>,
        measurement: Option<f64>,
        max: f64,
        exceeded: Reason,
        missing: Reason,
    ) {
        match measurement {
            Some(value) if value > max => reasons.push(exceeded),
            Some(_) => {}
            None => reasons.push(missing),
        }
    }
    limit(
        reasons,
        checks.peak_psi_some_avg10,
        5.0,
        Reason::MemoryPressure,
        Reason::MissingMemoryPressure,
    );
    limit(
        reasons,
        checks.peak_vram_percent,
        98.0,
        Reason::VramNearLimit,
        Reason::MissingVram,
    );
    if checks.peak_gtt != Some(Gtt::NotApplicable) {
        let percent = match checks.peak_gtt {
            Some(Gtt::Measured { percent }) => Some(percent),
            _ => None,
        };
        limit(
            reasons,
            percent,
            90.0,
            Reason::GttNearLimit,
            Reason::MissingGtt,
        );
    }
}

fn card_faults(evidence: &Evidence, reasons: &mut Vec<Reason>) {
    match evidence.checks.card_faults {
        Some(0) => {}
        Some(_) => reasons.push(Reason::CardFault),
        None => reasons.push(Reason::MissingCardFaults),
    }
}

fn stream(evidence: &Evidence, reasons: &mut Vec<Reason>) {
    for (index, event) in evidence.events.iter().enumerate() {
        if event.seq != index as u64 + 1 {
            reasons.push(Reason::EventLoss);
        }
    }
    let mut ended = None;
    for event in &evidence.events {
        match event.kind {
            EventKind::RunEnded { outcome } => {
                if ended.replace(outcome).is_some() {
                    reasons.push(Reason::IncompleteFlush);
                }
            }
            EventKind::Flush {
                outcome,
                lost_events,
            } => {
                if lost_events != 0 {
                    reasons.push(Reason::EventLoss);
                }
                if outcome == FlushOutcome::Incomplete
                    || evidence.events.last().map(|last| last.seq) != Some(event.seq)
                {
                    reasons.push(Reason::IncompleteFlush);
                }
            }
            _ => {}
        }
    }
    match ended {
        None => reasons.push(Reason::MissingRunEnd),
        Some(RunOutcome::Completed) => {}
        Some(RunOutcome::Interrupted) => reasons.push(Reason::Interrupted),
        Some(RunOutcome::TitleFailed) => reasons.push(Reason::TitleFailed),
        Some(RunOutcome::DeviceLost) => reasons.push(Reason::DeviceLost),
    }
    let flushed = matches!(
        evidence.events.last(),
        Some(super::Event {
            kind: EventKind::Flush {
                outcome: FlushOutcome::Complete,
                ..
            },
            ..
        })
    );
    if !flushed || !ends_before_flush(evidence) {
        reasons.push(Reason::IncompleteFlush);
    }
}

fn ends_before_flush(evidence: &Evidence) -> bool {
    let ended = evidence
        .events
        .iter()
        .rposition(|event| matches!(event.kind, EventKind::RunEnded { .. }));
    let flushed = evidence
        .events
        .iter()
        .rposition(|event| matches!(event.kind, EventKind::Flush { .. }));
    match (ended, flushed) {
        (None, _) | (Some(_), None) => true,
        (Some(ended), Some(flushed)) => ended < flushed,
    }
}

fn provenance(evidence: &Evidence, reasons: &mut Vec<Reason>) {
    let p = &evidence.provenance;
    // The contract asks for the dirty state "where the build embeds a source revision": a build
    // made without git has none to embed, and its unknown dirty state is not a missing identity.
    let embeds_revision = p
        .pengvin_revision
        .as_deref()
        .is_some_and(|revision| revision != "unknown");
    let complete = p.pengvin_revision.is_some()
        && (!embeds_revision || p.pengvin_dirty.is_some())
        && p.title_build_id.is_some()
        && p.cpu.is_some()
        && p.gpu.is_some()
        && p.driver.is_some()
        && p.kernel_release.is_some()
        && p.cache.is_some()
        && p.render_extent_px.is_some()
        && p.output_extent_px.is_some()
        && p.upscaler.is_some()
        && p.frame_generation.is_some();
    if !complete {
        reasons.push(Reason::MissingProvenance);
    }
    if p.frame_generation == Some(true) {
        reasons.push(Reason::SettingsMismatch);
    }
}

fn route(evidence: &Evidence, reasons: &mut Vec<Reason>) {
    match &evidence.route_hash {
        None => reasons.push(Reason::MissingProvenance),
        Some(observed) if *observed != evidence.requirements.route_hash => {
            reasons.push(Reason::RouteMismatch);
        }
        Some(_) => {}
    }
    match &evidence.requirements.qualification {
        RouteQualification::OfflineCertified {
            offline_report_digest,
        } if *offline_report_digest == crate::run::session::offline_report_digest()
            && evidence.requirements.route_hash.0
                == pengvin_loader::script_hook::builtin_benchmark_route_hash() => {}
        RouteQualification::OfflineCertified { .. }
        | RouteQualification::Uncertified
        | RouteQualification::Passed { .. } => reasons.push(Reason::Uncertified),
        RouteQualification::Manual | RouteQualification::Failed { .. } => {
            reasons.push(Reason::RouteUnqualified)
        }
        RouteQualification::NotShown => reasons.push(Reason::MissingProvenance),
    }
    route_events(evidence, reasons);
}

fn route_events(evidence: &Evidence, reasons: &mut Vec<Reason>) {
    for event in &evidence.events {
        match event.kind {
            EventKind::RouteAborted => reasons.push(Reason::RouteAborted),
            EventKind::CameraRetaken => reasons.push(Reason::CameraRetaken),
            _ => {}
        }
    }
}

fn presents(
    evidence: &Evidence,
    measured: Option<(super::MonotonicNs, super::MonotonicNs)>,
    reasons: &mut Vec<Reason>,
) {
    let mut next = 1;
    let mut slot = None;
    let mut accepted = 0u64;
    let mut measured_has_work = false;
    for event in &evidence.events {
        let EventKind::Present {
            present_id,
            outcome,
            work,
            ..
        } = event.kind
        else {
            continue;
        };
        if present_id.0 != next {
            reasons.push(Reason::InvalidPresentSequence);
        }
        next = present_id.0.saturating_add(1);
        let Some((start, end)) = measured else {
            continue;
        };
        let at = event.at_ns.0;
        if at < start.0 || at >= end.0 {
            continue;
        }
        if slot.is_some_and(|last| at <= last) {
            reasons.push(Reason::InvalidPresentSequence);
        }
        slot = Some(at);
        match work {
            Some(work) => {
                measured_has_work = true;
                if work.urgent_compiles > 0 {
                    reasons.push(Reason::UrgentCompile);
                }
            }
            None => reasons.push(Reason::MissingUrgentCompiles),
        }
        if outcome == PresentOutcome::Accepted {
            accepted += 1;
        } else {
            reasons.push(Reason::PresentRejected);
        }
    }
    if measured.is_some() && accepted < 2 {
        reasons.push(Reason::MissingSamples);
    }
    if !measured_has_work {
        reasons.push(Reason::MissingUrgentCompiles);
    }
}

#[cfg(test)]
mod tests {
    use super::super::stats::test_fixture::{MEASURED_START, complete_run, wall_ms};
    use super::super::{
        Event, EventKind, Evidence, FocusLoss, Gtt, MonotonicNs, PresentId, PresentOutcome, Reason,
        RouteHash, RouteQualification, RunOutcome, Verdict,
    };
    use super::evaluate;

    fn verdict(evidence: &Evidence) -> Verdict {
        evaluate(evidence).expect("evaluation is infallible")
    }

    #[test]
    fn a_complete_run_with_full_route_meets_the_contract() {
        assert_eq!(verdict(&complete_run(&wall_ms(4))), Verdict::Yes);
    }

    #[test]
    fn invalid_runs_retain_both_disqualifiers_and_evidence_gaps() {
        type Change = fn(&mut Evidence);
        let cases: [(Change, Reason); 6] = [
            (
                |e| e.checks.instruments_off = Some(false),
                Reason::InstrumentsOn,
            ),
            (|e| e.checks.card_faults = Some(1), Reason::CardFault),
            (|e| mark_compile(e, PresentId(2)), Reason::UrgentCompile),
            (
                |e| e.checks.peak_psi_some_avg10 = Some(5.01),
                Reason::MemoryPressure,
            ),
            (
                |e| e.checks.peak_vram_percent = Some(98.01),
                Reason::VramNearLimit,
            ),
            (
                |e| e.checks.peak_gtt = Some(Gtt::Measured { percent: 90.01 }),
                Reason::GttNearLimit,
            ),
        ];
        for (change, reason) in cases {
            let mut evidence = complete_run(&wall_ms(4));
            evidence.provenance.cpu = None;
            change(&mut evidence);
            assert_eq!(
                verdict(&evidence),
                Verdict::No {
                    reasons: vec![reason, Reason::MissingProvenance]
                }
            );
        }
    }

    #[test]
    fn absent_checks_are_unknown_and_non_applicable_gtt_is_complete() {
        type Change = fn(&mut Evidence);
        let cases: [(Change, Reason); 8] = [
            (|e| e.launch_snapshot = None, Reason::MissingLaunchSnapshot),
            (
                |e| e.checks.instruments_off = None,
                Reason::MissingInstruments,
            ),
            (|e| e.checks.card_faults = None, Reason::MissingCardFaults),
            (
                |e| {
                    if let EventKind::Present { work, .. } = &mut e.events[5].kind {
                        *work = None;
                    }
                },
                Reason::MissingUrgentCompiles,
            ),
            (
                |e| e.checks.peak_psi_some_avg10 = Some(f64::NAN),
                Reason::MissingMemoryPressure,
            ),
            (|e| e.checks.peak_vram_percent = None, Reason::MissingVram),
            (|e| e.checks.peak_gtt = None, Reason::MissingGtt),
            (
                |e| e.checks.peak_gtt = Some(Gtt::Measured { percent: -1.0 }),
                Reason::MissingGtt,
            ),
        ];
        for (change, reason) in cases {
            let mut evidence = complete_run(&wall_ms(4));
            change(&mut evidence);
            assert_eq!(
                verdict(&evidence),
                Verdict::No {
                    reasons: vec![reason]
                }
            );
        }
        let mut evidence = complete_run(&wall_ms(4));
        evidence.checks.peak_gtt = Some(Gtt::NotApplicable);
        assert_eq!(verdict(&evidence), Verdict::Yes);
    }

    #[test]
    fn compile_attribution_uses_the_present_window_with_or_without_cooldown() {
        let mut warmup = complete_run(&wall_ms(4));
        mark_compile(&mut warmup, PresentId(1));
        assert_eq!(verdict(&warmup), Verdict::Yes);

        let mut measured = complete_run(&wall_ms(4));
        mark_compile(&mut measured, PresentId(2));
        measured.events.retain(|event| {
            !matches!(
                event.kind,
                EventKind::SegmentEnded {
                    segment: super::super::Segment::Cooldown
                }
            )
        });
        resequence(&mut measured);
        assert_eq!(
            verdict(&measured),
            Verdict::No {
                reasons: vec![Reason::UrgentCompile, Reason::InvalidSegments],
            }
        );
    }

    fn mark_compile(evidence: &mut Evidence, wanted: PresentId) {
        for event in &mut evidence.events {
            if let EventKind::Present {
                present_id,
                work: Some(work),
                ..
            } = &mut event.kind
                && *present_id == wanted
            {
                work.urgent_compiles = 1;
            }
        }
    }

    #[test]
    fn missing_evidence_invalidates_the_run() {
        type Change = fn(&mut Evidence);
        let cases: [(&str, Reason, Change); 8] = [
            ("no run end", Reason::MissingRunEnd, no_run_end),
            ("no flush", Reason::IncompleteFlush, no_flush),
            ("no observed route", Reason::MissingProvenance, no_observed_route),
            ("unchecked route", Reason::MissingProvenance, unchecked_route),
            ("one sample", Reason::MissingSamples, |e| drop_measured_presents(e, 1)),
            ("no dirty state", Reason::MissingProvenance, |e| e.provenance.pengvin_dirty = None),
            ("no card", Reason::MissingProvenance, |e| e.provenance.gpu = None),
            ("unavailable HUD query", Reason::MissingHudTiming, |e| {
                let timing = e.events.iter_mut().find_map(|event| match &mut event.kind {
                    EventKind::Present { outcome: PresentOutcome::Accepted, timing, .. } => Some(timing),
                    _ => None,
                }).unwrap();
                timing.hud_gpu_compose_ns = None;
            }),
        ];
        for (name, reason, change) in cases {
            let mut evidence = complete_run(&wall_ms(4));
            change(&mut evidence);
            assert_eq!(verdict(&evidence), Verdict::No { reasons: vec![reason] }, "{name}");
        }
    }

    #[test]
    fn only_a_build_that_embeds_a_revision_must_know_its_dirty_state() {
        // A build made without git embeds no revision and cannot know the tree; that is not a
        // missing identity. A build with a revision must say whether the tree was clean.
        let mut evidence = complete_run(&wall_ms(4));
        evidence.provenance.pengvin_revision = Some("unknown".into());
        evidence.provenance.pengvin_dirty = None;
        assert_eq!(verdict(&evidence), Verdict::Yes);

        evidence.provenance.pengvin_revision = Some("0123456789abcdef".into());
        assert_eq!(
            verdict(&evidence),
            Verdict::No {
                reasons: vec![Reason::MissingProvenance]
            }
        );
    }

    #[test]
    fn a_known_disqualifier_is_no() {
        type Change = fn(&mut Evidence);
        let cases: [(Reason, Change); 11] = [
            (Reason::CameraRetaken, |e| push_event(e, EventKind::CameraRetaken)),
            (Reason::RouteAborted, |e| push_event(e, EventKind::RouteAborted)),
            (Reason::Interrupted, |e| set_outcome(e, RunOutcome::Interrupted)),
            (Reason::TitleFailed, |e| set_outcome(e, RunOutcome::TitleFailed)),
            (Reason::DeviceLost, |e| set_outcome(e, RunOutcome::DeviceLost)),
            (Reason::SettingsMismatch, |e| e.provenance.frame_generation = Some(true)),
            (Reason::RouteUnqualified, failed_route),
            (Reason::RouteMismatch, another_route),
            (Reason::DisplayChanged, |e| e.checks.display_changed = Some(true)),
            (Reason::Uncertified, |e| {
                e.requirements.qualification = RouteQualification::Passed {
                    geometry_hash: "ab".repeat(32),
                };
            }),
            (Reason::FocusLost, |e| {
                push_event(
                    e,
                    EventKind::FocusRun {
                        losses: vec![FocusLoss {
                            start_ns: MonotonicNs(MEASURED_START + 1),
                            end_ns: MonotonicNs(MEASURED_START + 2),
                        }],
                    },
                )
            }),
        ];
        for (reason, change) in cases {
            let mut evidence = complete_run(&wall_ms(4));
            change(&mut evidence);
            assert_eq!(verdict(&evidence), Verdict::No { reasons: vec![reason] });
        }
    }

    #[test]
    fn a_rejected_measured_present_is_no_and_a_rejected_warmup_present_is_not() {
        let mut warmup = complete_run(&wall_ms(4));
        reject_present(&mut warmup, 1, false);
        assert_eq!(verdict(&warmup), Verdict::Yes);

        let mut measured = complete_run(&wall_ms(4));
        reject_present(&mut measured, 2, true);
        assert_eq!(
            verdict(&measured),
            Verdict::No {
                reasons: vec![Reason::PresentRejected]
            }
        );
    }

    #[test]
    fn reasons_are_listed_once_in_contract_order() {
        let mut evidence = complete_run(&wall_ms(4));
        push_event(&mut evidence, EventKind::CameraRetaken);
        push_event(&mut evidence, EventKind::CameraRetaken);
        evidence.requirements.qualification = RouteQualification::NotShown;
        evidence.provenance.cpu = None;
        assert_eq!(
            verdict(&evidence),
            Verdict::No {
                reasons: vec![Reason::CameraRetaken, Reason::MissingProvenance]
            }
        );
    }

    #[test]
    fn a_malformed_present_sequence_is_an_evidence_gap() {
        let mut gap = complete_run(&wall_ms(4));
        let present = gap
            .events
            .iter_mut()
            .find(|event| matches!(event.kind, EventKind::Present { .. }))
            .expect("a present");
        present.kind = EventKind::Present {
            present_id: PresentId(7),
            outcome: PresentOutcome::Accepted,
            work: None,
            timing: Default::default(),
        };
        assert_eq!(
            verdict(&gap),
            Verdict::No {
                reasons: vec![Reason::InvalidPresentSequence]
            }
        );

        let mut early = complete_run(&wall_ms(4));
        let mut presents: Vec<&mut Event> = early
            .events
            .iter_mut()
            .filter(|event| matches!(event.kind, EventKind::Present { .. }))
            .collect();
        presents[2].at_ns.0 = presents[1].at_ns.0;
        assert_eq!(
            verdict(&early),
            Verdict::No {
                reasons: vec![Reason::InvalidPresentSequence]
            }
        );
    }

    #[test]
    fn a_stream_gap_or_lost_events_invalidates_the_run() {
        let mut gap = complete_run(&wall_ms(4));
        gap.events[3].seq += 1;
        assert_eq!(
            verdict(&gap),
            Verdict::No {
                reasons: vec![Reason::EventLoss]
            }
        );

        let mut lost = complete_run(&wall_ms(4));
        if let Some(Event {
            kind: EventKind::Flush { lost_events, .. },
            ..
        }) = lost.events.last_mut()
        {
            *lost_events = 2;
        }
        assert_eq!(
            verdict(&lost),
            Verdict::No {
                reasons: vec![Reason::EventLoss]
            }
        );
    }

    fn no_run_end(evidence: &mut Evidence) {
        evidence
            .events
            .retain(|event| !matches!(event.kind, EventKind::RunEnded { .. }));
        resequence(evidence);
    }

    fn no_flush(evidence: &mut Evidence) {
        evidence
            .events
            .retain(|event| !matches!(event.kind, EventKind::Flush { .. }));
        resequence(evidence);
    }

    fn no_observed_route(evidence: &mut Evidence) {
        evidence.route_hash = None;
    }

    fn unchecked_route(evidence: &mut Evidence) {
        evidence.requirements.qualification = RouteQualification::NotShown;
    }

    fn failed_route(evidence: &mut Evidence) {
        evidence.requirements.qualification = RouteQualification::Failed {
            geometry_hash: None,
        };
    }

    fn another_route(evidence: &mut Evidence) {
        evidence.route_hash = Some(RouteHash("0".repeat(64)));
    }

    fn push_event(evidence: &mut Evidence, kind: EventKind) {
        let at_ns = evidence
            .events
            .iter()
            .rev()
            .nth(1)
            .expect("a run end")
            .at_ns;
        let at = evidence.events.len() - 2;
        evidence.events.insert(
            at,
            Event {
                seq: 0,
                at_ns,
                kind,
            },
        );
        resequence(evidence);
    }

    fn set_outcome(evidence: &mut Evidence, outcome: RunOutcome) {
        for event in &mut evidence.events {
            if let EventKind::RunEnded { outcome: seen } = &mut event.kind {
                *seen = outcome;
            }
        }
    }

    fn drop_measured_presents(evidence: &mut Evidence, keep: usize) {
        let mut seen = 0;
        evidence.events.retain(|event| match event.kind {
            EventKind::Present { .. } if event.at_ns.0 >= MEASURED_START => {
                seen += 1;
                seen <= keep
            }
            _ => true,
        });
        resequence(evidence);
    }

    fn reject_present(evidence: &mut Evidence, id: u64, measured: bool) {
        for event in &mut evidence.events {
            if let EventKind::Present {
                present_id,
                outcome,
                ..
            } = &mut event.kind
                && present_id.0 == id
                && (event.at_ns.0 >= MEASURED_START) == measured
            {
                *outcome = PresentOutcome::Rejected;
            }
        }
    }

    fn resequence(evidence: &mut Evidence) {
        for (index, event) in evidence.events.iter_mut().enumerate() {
            event.seq = index as u64 + 1;
        }
    }
    #[test]
    fn returning_to_the_previous_hud_level_inside_the_window_is_disqualifying() {
        use pengvin_core::hud::Level;
        use crate::benchmark::{measured_hud_levels, stats};

        let mut evidence = complete_run(&[16, 20]);
        let changes = [(0, Level::Ultra), (20, Level::Full)];
        let (start, end) = stats::measured_window(&evidence).unwrap();
        let set_levels = |evidence: &mut Evidence, changes: &[(u64, Level)]| {
            for event in &mut evidence.events {
                if let EventKind::HudRun { levels, .. } = &mut event.kind {
                    *levels = measured_hud_levels(changes, start.0, end.0);
                }
            }
        };
        set_levels(&mut evidence, &changes);
        assert_eq!(verdict(&evidence), Verdict::Yes);

        set_levels(&mut evidence, &[changes[0], changes[1], (start.0 + 1, Level::Ultra), (start.0 + 2, Level::Full)]);
        assert_eq!(verdict(&evidence), Verdict::No { reasons: vec![Reason::HudChanged] });
    }
}
