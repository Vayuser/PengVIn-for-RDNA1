use std::collections::HashMap;

use crate::format::{Decoded, Reader};
use crate::schema::{self, ENTITY_HEAD, FACT_KINDS, LIST_COUNT, LIST_FIELD, NAMED_HEAD};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Id(String),
    At,
    Raw,
    Took,
    Nanos,
    Ticks,
    Bytes,
    Count,
    Hash,
    Handle,
    Number,
    Enum(Vec<String>),
}

#[derive(Clone, Debug)]
pub struct FieldDef {
    pub name: String,
    pub kind: Kind,
}

#[derive(Clone, Debug)]
pub struct FactDef {
    pub code: u16,
    pub table: String,
    pub about: String,
    pub entity: bool,
    pub named: bool,
    pub fields: Vec<FieldDef>,
    pub list: Option<FieldDef>,
}

impl FactDef {
    pub fn field(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|field| field.name == name)
    }
}

fn kind(code: u8, detail: &str) -> Option<Kind> {
    Some(match code {
        b'i' => Kind::Id(detail.to_owned()),
        b'a' => Kind::At,
        b'r' => Kind::Raw,
        b't' => Kind::Took,
        b'N' => Kind::Nanos,
        b'g' => Kind::Ticks,
        b'b' => Kind::Bytes,
        b'c' => Kind::Count,
        b'h' => Kind::Hash,
        b'p' => Kind::Handle,
        b'n' => Kind::Number,
        b'e' => Kind::Enum(detail.split('|').map(str::to_owned).collect()),
        _ => return None,
    })
}

pub fn described(reader: &Reader) -> HashMap<String, FactDef> {
    let mut by_code: HashMap<u16, FactDef> = HashMap::new();
    for (_, rows) in reader.tables(schema::FACT_SCHEMA.kind) {
        let (codes, indexes, kinds, names, details) =
            (rows.numbers("code"), rows.numbers("index"), rows.bytes("kind"), rows.texts("name"), rows.texts("detail"));
        for i in 0..rows.count {
            let code = codes[i] as u16;
            if indexes[i] == 0 {
                by_code.insert(
                    code,
                    FactDef {
                        code,
                        table: names[i].clone(),
                        about: details[i].clone(),
                        entity: kinds[i] == ENTITY_HEAD || kinds[i] == NAMED_HEAD,
                        named: kinds[i] == NAMED_HEAD,
                        fields: Vec::new(),
                        list: None,
                    },
                );
                continue;
            }
            let Some(def) = by_code.get_mut(&code) else {
                continue;
            };
            let Some(kind) = kind(kinds[i] & !LIST_FIELD, &details[i]) else {
                continue;
            };
            let field = FieldDef { name: names[i].clone(), kind };
            if kinds[i] & LIST_FIELD != 0 {
                def.list = Some(field);
            } else {
                def.fields.push(field);
            }
        }
    }
    by_code.into_values().map(|def| (def.table.clone(), def)).collect()
}

#[derive(Default, Clone)]
pub struct Rows {
    pub t: Vec<u64>,
    pub stream: Vec<u32>,
    pub columns: Vec<Vec<u64>>,
    pub starts: Vec<usize>,
    pub items: Vec<u64>,
}

impl Rows {
    pub fn len(&self) -> usize {
        self.t.len()
    }

    pub fn is_empty(&self) -> bool {
        self.t.is_empty()
    }

    pub fn list(&self, row: usize) -> &[u64] {
        let from = self.starts.get(row).copied().unwrap_or(0);
        let to = self.starts.get(row + 1).copied().unwrap_or(self.items.len());
        &self.items[from.min(to)..to]
    }

    pub(crate) fn take(&mut self, def: &FactDef, rows: &Decoded, from: u64, to: u64) {
        let numbers = |name: &str| -> Vec<u64> {
            let found = rows.numbers(name);
            if found.is_empty() { rows.bytes(name).iter().map(|&byte| u64::from(byte)).collect() } else { found.to_vec() }
        };
        let (times, streams) = (rows.numbers("t"), rows.numbers("stream"));
        let columns: Vec<Vec<u64>> = def.fields.iter().map(|field| numbers(&field.name)).collect();
        if self.columns.len() < columns.len() {
            self.columns.resize(columns.len(), Vec::new());
        }
        let (counts, items) = match &def.list {
            Some(list) => (rows.numbers(LIST_COUNT).to_vec(), numbers(&list.name)),
            None => (Vec::new(), Vec::new()),
        };
        let mut next = 0usize;
        for i in 0..rows.count {
            let n = counts.get(i).copied().unwrap_or(0) as usize;
            let (start, end) = (next, (next + n).min(items.len()));
            next += n;
            let t = times.get(i).copied().unwrap_or(0);
            if t < from || t > to {
                continue;
            }
            self.t.push(t);
            self.stream.push(streams.get(i).copied().unwrap_or(0) as u32);
            for (at, column) in columns.iter().enumerate() {
                self.columns[at].push(column.get(i).copied().unwrap_or(0));
            }
            if def.list.is_some() {
                self.starts.push(self.items.len());
                self.items.extend_from_slice(&items[start.min(end)..end]);
            }
        }
    }

    pub(crate) fn append(&mut self, mut other: Rows) {
        if self.columns.len() < other.columns.len() {
            self.columns.resize(other.columns.len(), Vec::new());
        }
        let shift = self.items.len();
        self.t.append(&mut other.t);
        self.stream.append(&mut other.stream);
        for (into, from) in self.columns.iter_mut().zip(&mut other.columns) {
            into.append(from);
        }
        self.starts.extend(other.starts.iter().map(|start| start + shift));
        self.items.append(&mut other.items);
    }

    pub fn sort(&mut self) {
        let mut order: Vec<usize> = (0..self.len()).collect();
        order.sort_by_key(|&i| self.t[i]);
        if order.windows(2).all(|pair| pair[0] < pair[1]) {
            return;
        }
        let lists = !self.starts.is_empty();
        let mut sorted = Rows { columns: vec![Vec::with_capacity(self.len()); self.columns.len()], ..Rows::default() };
        for &i in &order {
            sorted.t.push(self.t[i]);
            sorted.stream.push(self.stream[i]);
            for (at, column) in self.columns.iter().enumerate() {
                sorted.columns[at].push(column[i]);
            }
            if lists {
                sorted.starts.push(sorted.items.len());
                sorted.items.extend_from_slice(self.list(i));
            }
        }
        *self = sorted;
    }
}

pub fn read(reader: &Reader, def: &FactDef, from: u64, to: u64) -> Rows {
    let mut out = read_unsorted(reader, def, from, to);
    out.sort();
    out
}

pub fn read_unsorted(reader: &Reader, def: &FactDef, from: u64, to: u64) -> Rows {
    let mut out = Rows { columns: vec![Vec::new(); def.fields.len()], ..Rows::default() };
    for entry in reader.blocks(FACT_KINDS + def.code) {
        if entry.t1 < from || entry.t0 > to {
            continue;
        }
        if let Some(rows) = reader.decode(entry) {
            out.take(def, &rows, from, to);
        }
    }
    out
}
