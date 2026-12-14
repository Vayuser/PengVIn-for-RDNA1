use std::collections::HashMap;

use crate::format::Rows;
use crate::schema;

const FLUSH_ROWS: u32 = 32768;

struct Pending {
    rows: Rows,
    t0: u64,
    t1: u64,
}

#[derive(Default)]
pub struct Sink {
    pending: HashMap<u16, Pending>,
    pub rows: u64,
}

pub struct Full(pub u16);

impl Sink {
    pub fn add(&mut self, code: u16, t: u64, stream: u32, fields: &[u64], list: Option<&[u64]>) -> Option<Full> {
        let table = schema::fact_table(code)?;
        let pending = self.pending.entry(code).or_insert_with(|| Pending { rows: Rows::new(table), t0: u64::MAX, t1: 0 });
        let rows = &mut pending.rows;
        rows.push(0, t);
        rows.push(1, u64::from(stream));
        for (at, &value) in fields.iter().enumerate() {
            rows.push(2 + at, value);
        }
        if let Some(list) = list {
            rows.list(2 + fields.len(), list);
        }
        rows.count += 1;
        pending.t0 = pending.t0.min(t);
        pending.t1 = pending.t1.max(t);
        self.rows += 1;
        (rows.count >= FLUSH_ROWS).then_some(Full(code))
    }

    pub fn take(&mut self, code: u16) -> Option<(Rows, u64, u64)> {
        let pending = self.pending.remove(&code)?;
        Some((pending.rows, pending.t0, pending.t1))
    }

    pub fn drain(&mut self) -> Vec<(Rows, u64, u64)> {
        self.pending.drain().filter(|(_, pending)| !pending.rows.is_empty()).map(|(_, pending)| (pending.rows, pending.t0, pending.t1)).collect()
    }
}
