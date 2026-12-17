#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    Unsigned,
    Delta,
    Byte,
    Text,
}

impl Type {
    pub fn code(self) -> u8 {
        match self {
            Self::Unsigned => b'u',
            Self::Delta => b'd',
            Self::Byte => b'b',
            Self::Text => b's',
        }
    }

    pub fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            b'u' => Self::Unsigned,
            b'd' => Self::Delta,
            b'b' => Self::Byte,
            b's' => Self::Text,
            _ => return None,
        })
    }
}

pub struct Table {
    pub kind: u16,
    pub name: &'static str,
    pub columns: &'static [(&'static str, Type)],
}

use Type::{Byte, Delta, Text, Unsigned};

pub const SCHEMA: u16 = 0;
pub const META: Table = Table { kind: 1, name: "meta", columns: &[("key", Text), ("value", Text)] };
pub const SITES: Table = Table {
    kind: 2,
    name: "sites",
    columns: &[("id", Unsigned), ("kind", Unsigned), ("name", Text), ("file", Text), ("line", Unsigned)],
};
pub const BOUNDARIES: Table = Table {
    kind: 3,
    name: "boundaries",
    columns: &[("slot", Unsigned), ("kind", Unsigned), ("timed", Unsigned), ("name", Text), ("frame", Unsigned)],
};
pub const THREADS: Table = Table {
    kind: 4,
    name: "threads",
    columns: &[("stream", Unsigned), ("tid", Unsigned), ("name", Text), ("t", Unsigned)],
};
pub const EVENTS: Table = Table {
    kind: 5,
    name: "events",
    columns: &[("kind", Byte), ("site", Unsigned), ("t", Delta), ("argc", Byte), ("args", Unsigned)],
};
pub const TALLIES: Table = Table {
    kind: 6,
    name: "tallies",
    columns: &[("frame", Delta), ("stream", Unsigned), ("slot", Unsigned), ("count", Unsigned), ("sum", Unsigned)],
};
pub const SAMPLES: Table = Table {
    kind: 7,
    name: "samples",
    columns: &[
        ("t", Delta),
        ("stream", Unsigned),
        ("stack", Unsigned),
        ("cpu", Unsigned),
        ("instructions", Unsigned),
        ("cycles", Unsigned),
        ("misses", Unsigned),
        ("tlb", Unsigned),
        ("branch misses", Unsigned),
        ("pmu", Byte),
        ("stop", Byte),
        ("needed stack bytes", Unsigned),
    ],
};
pub const STACKS: Table = Table { kind: 8, name: "stacks", columns: &[("parent", Unsigned), ("frame", Unsigned)] };
pub const FRAMES: Table = Table {
    kind: 9,
    name: "frames",
    columns: &[("id", Unsigned), ("module", Unsigned), ("rva", Unsigned), ("function", Unsigned)],
};
pub const FUNCTIONS: Table = Table {
    kind: 10,
    name: "functions",
    columns: &[("module", Unsigned), ("start", Unsigned), ("name", Text)],
};
pub const MODULES: Table = Table {
    kind: 11,
    name: "modules",
    columns: &[("id", Unsigned), ("kind", Unsigned), ("base", Unsigned), ("size", Unsigned), ("path", Text)],
};
pub const SWITCHES: Table = Table {
    kind: 12,
    name: "switches",
    columns: &[("t", Delta), ("stream", Unsigned), ("cpu", Unsigned), ("how", Byte)],
};
pub const FAULTS: Table = Table {
    kind: 13,
    name: "faults",
    columns: &[("t", Delta), ("stream", Unsigned), ("address", Unsigned), ("frame", Unsigned)],
};
pub const SYSTEM: Table = Table {
    kind: 14,
    name: "system",
    columns: &[("t", Delta), ("key", Unsigned), ("value", Unsigned)],
};
pub const SYSTEM_KEYS: Table = Table {
    kind: 15,
    name: "system keys",
    columns: &[("id", Unsigned), ("name", Text), ("unit", Text)],
};
pub const NAMES: Table = Table {
    kind: 16,
    name: "names",
    columns: &[("space", Unsigned), ("id", Unsigned), ("text", Text)],
};
pub const INDEX: Table = Table {
    kind: 17,
    name: "index",
    columns: &[
        ("offset", Delta),
        ("kind", Unsigned),
        ("stream", Unsigned),
        ("count", Unsigned),
        ("t0", Unsigned),
        ("t1", Unsigned),
    ],
};
pub const FRAME_INDEX: Table = Table { kind: 18, name: "frame index", columns: &[("frame", Delta), ("t", Delta)] };
pub const SUMMARY: Table = Table { kind: 19, name: "summary", columns: &[("key", Text), ("value", Text)] };
pub const TOP: Table = Table { kind: 20, name: "top", columns: &[("function", Unsigned), ("samples", Unsigned)] };
pub const THREAD_TOTALS: Table = Table {
    kind: 21,
    name: "thread totals",
    columns: &[
        ("stream", Unsigned),
        ("cpu", Unsigned),
        ("switches", Unsigned),
        ("preempted", Unsigned),
        ("faults", Unsigned),
        ("events", Unsigned),
        ("lost", Unsigned),
        ("samples", Unsigned),
    ],
};

pub const WAITS: Table = Table {
    kind: 22,
    name: "waits",
    columns: &[("id", Unsigned), ("kind", Unsigned), ("place", Unsigned), ("object", Unsigned)],
};
pub const MARKS: Table = Table { kind: 23, name: "marks", columns: &[("t", Delta), ("stream", Unsigned)] };
pub const FACT_SCHEMA: Table = Table {
    kind: 24,
    name: "fact schema",
    columns: &[("code", Unsigned), ("index", Unsigned), ("kind", Byte), ("name", Text), ("detail", Text)],
};
pub const FACT_KINDS: u16 = 0x100;
pub const LIST_COUNT: &str = "list length";
pub const FACT_HEAD: u8 = 0;
pub const ENTITY_HEAD: u8 = 1;
pub const NAMED_HEAD: u8 = 2;
pub const LIST_FIELD: u8 = 0x80;

pub const INSTRUCTIONS: Table = Table {
    kind: 25, name: "instructions",
    columns: &[("frame", Unsigned), ("length", Byte), ("vector", Unsigned), ("reads", Unsigned), ("writes", Unsigned), ("access", Unsigned), ("linear", Byte), ("asm", Text)],
};

pub const STOPS: [&str; 9] = ["complete", "stack bytes exhausted", "missing unwind info", "title unwind failed", "unmapped address", "depth limit", "no stack", "no registers", "below stack pointer"];

pub const PERF_LOSS: Table = Table {
    kind: 26, name: "perf loss",
    columns: &[("t", Delta), ("cpu", Unsigned), ("records", Unsigned), ("scheduling", Byte)],
};

pub const TABLES: [&Table; 26] = [
    &META,
    &SITES,
    &BOUNDARIES,
    &THREADS,
    &EVENTS,
    &TALLIES,
    &SAMPLES,
    &STACKS,
    &FRAMES,
    &FUNCTIONS,
    &MODULES,
    &SWITCHES,
    &FAULTS,
    &SYSTEM,
    &SYSTEM_KEYS,
    &NAMES,
    &INDEX,
    &FRAME_INDEX,
    &SUMMARY,
    &TOP,
    &THREAD_TOTALS,
    &WAITS,
    &MARKS,
    &FACT_SCHEMA,
    &INSTRUCTIONS,
    &PERF_LOSS,
];

pub const EVENT_CARRIED: u8 = 9;

pub const SWITCH_IN: u8 = 1;
pub const SWITCH_OUT: u8 = 0;
pub const SWITCH_PREEMPTED: u8 = 2;

pub const MODULE_ELF: u64 = 0;
pub const MODULE_TITLE: u64 = 1;
pub const MODULE_THUNKS: u64 = 2;
pub const MODULE_OTHER: u64 = 3;
pub const MODULE_KERNEL: u64 = 4;

pub const NO_STACK: u64 = 0;
pub const STACK_CUT: u64 = 1;
pub const FIRST_STACK: u64 = 2;

use pengvin_probe::facts::{FACTS, Fact, Kind};

fn column_type(kind: Kind) -> Type {
    match kind {
        Kind::At | Kind::Raw | Kind::Ticks => Delta,
        Kind::Enum(_) => Byte,
        _ => Unsigned,
    }
}

fn leak(fact: &Fact) -> &'static Table {
    let mut columns: Vec<(&'static str, Type)> = vec![("t", Delta), ("stream", Unsigned)];
    columns.extend(fact.fields.iter().map(|field| (field.name, column_type(field.kind))));
    if let Some(list) = fact.list {
        columns.push((LIST_COUNT, Unsigned));
        columns.push((list.name, if matches!(list.kind, Kind::Enum(_)) { Byte } else { Delta }));
    }
    Box::leak(Box::new(Table { kind: FACT_KINDS + fact.code, name: fact.table, columns: Box::leak(columns.into_boxed_slice()) }))
}

pub fn fact_tables() -> &'static [&'static Table] {
    static MADE: std::sync::OnceLock<Vec<&'static Table>> = std::sync::OnceLock::new();
    MADE.get_or_init(|| FACTS.iter().map(leak).collect())
}

pub fn fact_table(code: u16) -> Option<&'static Table> {
    fact_tables().iter().copied().find(|table| table.kind == FACT_KINDS + code)
}

pub fn all_tables() -> impl Iterator<Item = &'static Table> {
    TABLES.iter().copied().chain(fact_tables().iter().copied())
}

pub fn fact_schema() -> crate::format::Rows {
    let mut rows = crate::format::Rows::new(&FACT_SCHEMA);
    for fact in FACTS {
        let head = match (fact.entity, fact.named) {
            (true, true) => NAMED_HEAD,
            (true, false) => ENTITY_HEAD,
            _ => FACT_HEAD,
        };
        rows.row(&[u64::from(fact.code), 0, u64::from(head)], &[fact.table, fact.about]);
        let fields = fact.fields.iter().map(|field| (field, 0)).chain(fact.list.iter().map(|field| (field, LIST_FIELD)));
        for (index, (field, flag)) in fields.enumerate() {
            let detail = match field.kind {
                Kind::Id(table) => table.to_owned(),
                Kind::Enum(names) => names.join("|"),
                _ => String::new(),
            };
            rows.row(&[u64::from(fact.code), index as u64 + 1, u64::from(field.kind.code() | flag)], &[field.name, &detail]);
        }
    }
    rows
}
