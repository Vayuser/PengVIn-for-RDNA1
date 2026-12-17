use super::{
    App, FrameBand, LogItem, Page, RunFact, RunStat, benchmark, details, post, s, short, view,
};
use crate::light::{self, Capture};
use std::{path::PathBuf, sync::Arc};

impl App {
    pub(super) fn fill_captures(&self, offscreen: bool) {
        let app = self.app();
        let paths = light::list();
        let items = paths
            .iter()
            .map(|path| {
                let automatic = path.to_string_lossy().ends_with("-0.pvlight");
                let when = path
                    .metadata()
                    .and_then(|m| m.modified())
                    .map(benchmark::when)
                    .unwrap_or_default();
                LogItem {
                    name: s(if automatic {
                        "Last minute"
                    } else {
                        "Manual capture"
                    }),
                    path: s(path.to_string_lossy()),
                    when: s(when),
                    live: false,
                }
            })
            .collect();
        app.set_captures(view::model(items));
        if let Some(first) = paths.into_iter().next() {
            self.read_capture(first, offscreen);
        } else {
            app.set_capture_path(s(""));
            self.capture_message(
                "No captures yet",
                "Open a .pvlight file or record one during play.",
            );
        }
    }

    fn capture_message(&self, title: &str, evidence: &str) {
        let app = self.app();
        self.capture.borrow_mut().take();
        app.set_capture_title(s(title));
        app.set_capture_evidence(s(evidence));
        app.set_capture_confidence(s(""));
        app.set_capture_stats(Default::default());
        app.set_capture_bands(Default::default());
        app.set_capture_facts(Default::default());
        app.set_capture_settings(Default::default());
    }

    pub(super) fn read_capture(&self, path: PathBuf, offscreen: bool) {
        self.app().set_capture_path(s(path.to_string_lossy()));
        self.capture_message("Opening capture…", "");
        if offscreen {
            self.show_capture(Capture::open(&path));
        } else {
            std::thread::spawn(move || {
                let result = Capture::open(&path);
                post(move |app| {
                    if app.app().get_page() == Page::Captures
                        && app.app().get_capture_path().as_str() == path.to_string_lossy()
                    {
                        app.show_capture(result);
                    }
                });
            });
        }
    }

    fn show_capture(&self, result: anyhow::Result<Capture>) {
        let clip = match result {
            Ok(clip) => clip,
            Err(error) => return self.capture_message("Couldn’t open capture", &error.to_string()),
        };
        let app = self.app();
        let report = clip.report();
        app.set_capture_title(s(report.headline));
        app.set_capture_evidence(s(report.evidence));
        if !report.confidence.is_empty() {
            app.set_capture_confidence(s(format!("{} confidence", report.confidence)));
        }
        if let Some(fps) = report.fps {
            let stat = |label: &str, value: String, hero| RunStat {
                label: s(label),
                value: s(value),
                hero,
            };
            let millis = |v: f64| format!("{v:.1} ms");
            let peak = report.max_ms.unwrap_or_default();
            app.set_capture_stats(view::model(vec![
                stat("Native FPS", format!("{fps:.1}"), true),
                stat(
                    "P99 frame time",
                    report.p99_ms.map_or_else(|| "N/A".into(), millis),
                    false,
                ),
                stat("Worst frame", millis(peak), false),
                stat("Hitches", report.hitches.to_string(), false),
            ]));
            let facts = |rows: Vec<(&str, String)>| {
                view::model(
                    rows.into_iter()
                        .map(|(label, value)| RunFact {
                            label: s(label),
                            value: s(value),
                        })
                        .collect(),
                )
            };
            app.set_capture_facts(facts(report.facts));
            app.set_capture_settings(facts(report.settings));
            let graph = details::capture_graph(clip.intervals(), peak, report.p99_ms);
            let duration = graph.duration_s.unwrap_or_default();
            let mut note = format!("{duration:.1} s");
            let mut trigger = -1.;
            if let Some(lead) = clip.lead_seconds().filter(|v| *v > 0.1 && *v < duration) {
                note = format!("Triggered at {lead:.1} s of {duration:.1} s");
                trigger = (lead / duration) as f32;
            }
            app.set_capture_trigger(trigger);
            app.set_capture_duration(s(note));
            app.set_capture_max(s(millis(graph.max_ms)));
            app.set_capture_peak(s(millis(peak)));
            app.set_capture_bands(view::model(
                graph
                    .bands
                    .into_iter()
                    .map(|b| FrameBand {
                        x: b.x as f32,
                        mean: b.mean as f32,
                        low: b.low as f32,
                        high: b.high as f32,
                        peak: b.peak as f32,
                    })
                    .collect(),
            ));
        }
        *self.capture.borrow_mut() = Some(Arc::new(clip));
    }

    pub(super) fn export_capture(&self) {
        let Some(clip) = self.capture.borrow().clone() else {
            return;
        };
        let Some(path) =
            pengvin_gui::pick_save_file("Export performance capture", "performance.pvlight")
        else {
            return;
        };
        std::thread::spawn(move || {
            let result = clip.export(&path);
            post(move |app| match result {
                Ok(()) => app.success(format!("Capture saved to {}", short(&path))),
                Err(error) => app
                    .app()
                    .set_message(s(format!("Couldn’t export capture: {error}"))),
            });
        });
    }
}
