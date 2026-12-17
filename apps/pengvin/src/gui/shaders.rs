use std::collections::VecDeque;

use pengvin_gui::App;

use super::view::s;
use crate::run::channel::Progress;

#[derive(Default)]
pub(super) struct Preparation {
    total: u64,
    done: u64,
    failed: u64,
    samples: VecDeque<(u64, u64)>,
}

fn count(value: u64) -> String {
    if value < 1000 {
        value.to_string()
    } else {
        format!("{},{:03}", count(value / 1000), value % 1000)
    }
}

impl Preparation {
    pub fn reset(&mut self, app: &App<'_>, starting: bool) {
        *self = Self::default();
        app.set_shader_stage(s(if starting { "Checking shader cache…" } else { "" }));
        app.set_shader_count(s(""));
        app.set_shader_time(s(""));
        app.set_shader_percent(s(""));
    }

    fn remaining(&mut self, seconds: u64, done: u64) -> Option<u64> {
        if let Some(&(last, _)) = self.samples.back() && seconds < last {
            self.samples.clear();
        }
        if self.samples.back().is_none_or(|&(last, _)| seconds > last) {
            self.samples.push_back((seconds, done));
        }
        while self.samples.front().is_some_and(|&(at, _)| seconds - at > 12) {
            self.samples.pop_front();
        }
        let &(start, first) = self.samples.front()?;
        let span = seconds - start;
        let advanced = done.saturating_sub(first);
        if span < 5 || advanced < 16 || self.samples.iter().any(|&(at, n)| seconds - at >= 3 && n == done) {
            return None;
        }
        Some(((self.total - done) * span).div_ceil(advanced))
    }

    pub fn finish(&self, app: &App<'_>, incomplete: bool) {
        if incomplete {
            app.set_message(s("Shader preparation stopped early. See Diagnostics for details."));
        } else if self.failed > 0 {
            let what = if self.failed == 1 { "shader" } else { "shaders" };
            app.set_message(s(format!("{} {what} unavailable. See Diagnostics for details.", count(self.failed))));
        }
    }

    pub fn show(&mut self, app: &App<'_>, p: Progress) {
        if p.total == 0 {
            return;
        }
        if self.total != p.total {
            *self = Self { total: p.total, ..Self::default() };
        }
        let done = p.done.min(self.total);
        let resuming = done < self.done;
        self.done = self.done.max(done);
        if !resuming { self.failed = p.failed; }
        let ready = self.done.saturating_sub(self.failed);
        let stage = if resuming {
            self.samples.clear();
            "Resuming shader compilation…"
        } else if done == self.total {
            "Finishing shaders…"
        } else {
            "Compiling shaders…"
        };
        let time = if resuming || done == self.total {
            String::new()
        } else {
            match self.remaining(p.seconds, done) {
                Some(1..=9) => "Less than 10s left".to_owned(),
                Some(left @ 10..=59) => format!("About {}s left", left.div_ceil(5) * 5),
                Some(left) => format!("About {} min left", ((left + 30) / 60).max(1)),
                None => format!("{}:{:02} elapsed", p.seconds / 60, p.seconds % 60),
            }
        };
        app.set_job(s(stage));
        app.set_shader_stage(s(stage));
        let summary = if self.failed == 0 {
            format!("{} of {}", count(ready), count(self.total))
        } else {
            format!("{} ready, {} unavailable", count(ready), count(self.failed))
        };
        app.set_shader_count(s(summary));
        app.set_shader_time(s(time));
        app.set_shader_percent(s(format!("{}%", ready * 100 / self.total)));
        app.set_job_progress(ready as f32 / self.total as f32);
    }
}
