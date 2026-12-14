use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};

use crate::format::Rows;
use crate::schema;

#[derive(Default)]
pub struct Totals {
    pub ran: AtomicBool,
    pub cpu: AtomicU64,
    pub switches: AtomicU64,
    pub preempted: AtomicU64,
    pub faults: AtomicU64,
    pub events: AtomicU64,
    pub lost: AtomicU64,
    pub samples: AtomicU64,
}

pub struct Streams {
    pid: i32,
    by_tid: HashMap<u32, u32>,
    pub totals: Vec<Arc<Totals>>,
    named: Vec<String>,
    pub rows: Rows,
}

impl Streams {
    pub fn new(pid: i32) -> Self {
        Self { pid, by_tid: HashMap::new(), totals: Vec::new(), named: Vec::new(), rows: Rows::new(&schema::THREADS) }
    }

    fn comm(&self, tid: u32) -> String {
        std::fs::read_to_string(format!("/proc/{}/task/{tid}/comm", self.pid))
            .map(|name| name.trim_end().to_owned())
            .unwrap_or_default()
    }

    pub fn of(&mut self, tid: u32, name: Option<(&str, u8)>, at: u64) -> (u32, Arc<Totals>) {
        let stream = match self.by_tid.get(&tid) {
            Some(&stream) => stream,
            None => {
                let stream = self.totals.len() as u32;
                self.by_tid.insert(tid, stream);
                self.totals.push(Arc::default());
                self.named.push(String::new());
                if name.is_none() {
                    let comm = self.comm(tid);
                    self.rows.row(&[u64::from(stream), u64::from(tid), at], &[&comm]);
                }
                stream
            }
        };
        if let Some((name, _)) = name.filter(|(name, _)| !name.is_empty() && !self.named[stream as usize].starts_with(name)) {
            self.named[stream as usize] = name.to_owned();
            self.rows.row(&[u64::from(stream), u64::from(tid), at], &[name]);
        }
        (stream, self.totals[stream as usize].clone())
    }

    pub fn totals(&self) -> Rows {
        use std::sync::atomic::Ordering::Relaxed;
        let mut rows = Rows::new(&schema::THREAD_TOTALS);
        for (stream, totals) in self.totals.iter().enumerate() {
            rows.row(
                &[
                    stream as u64,
                    totals.cpu.load(Relaxed),
                    totals.switches.load(Relaxed),
                    totals.preempted.load(Relaxed),
                    totals.faults.load(Relaxed),
                    totals.events.load(Relaxed),
                    totals.lost.load(Relaxed),
                    totals.samples.load(Relaxed),
                ],
                &[],
            );
        }
        rows
    }
}
