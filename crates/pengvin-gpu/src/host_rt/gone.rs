use std::collections::{HashMap, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    Committed,
    Placed,
    Address,
}

impl Held {
    /// A structure follows its memory, never its resource: only owned memory ends it with the resource.
    pub const fn owns(self) -> bool {
        matches!(self, Held::Committed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freed {
    Buffer,
    Pages(Hider),
    Alias,
    Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hider {
    Call,
    Copy,
    Release,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Holds(u8);

impl Holds {
    pub const LINE: Holds = Holds(1);
    pub const FENCE: Holds = Holds(1 << 1);
    pub const COPY: Holds = Holds(1 << 2);
    pub const MEMORY: Holds = Holds(1 << 3);

    const SAID: [(Holds, &'static str); 4] = [
        (Holds::LINE, "a busy line or lane"),
        (Holds::FENCE, "a fence wait"),
        (Holds::COPY, "an unapplied page-mapping copy"),
        (Holds::MEMORY, "a memory gate"),
    ];

    pub const fn with(self, other: Holds) -> Holds {
        Holds(self.0 | other.0)
    }

    pub const fn has(self, other: Holds) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn says(self) -> String {
        Holds::SAID.iter().filter(|(kind, _)| self.has(*kind)).map(|(_, said)| *said).collect::<Vec<_>>().join(", ")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gone {
    Nothing { asked: u32 },
    Failed,
    Overbuilt,
    Freed(Freed),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    BeforeRecording,
    BeforeGiven,
    WhileWaiting,
    BeforeSubmission,
    AfterSubmission,
}

impl When {
    pub(crate) fn of(noted: u64, recorded: u64, given: u64, filled: u64) -> When {
        if noted < recorded {
            When::BeforeRecording
        } else if noted >= filled {
            When::AfterSubmission
        } else if given == 0 {
            When::BeforeSubmission
        } else if noted < given {
            When::BeforeGiven
        } else {
            When::WhileWaiting
        }
    }

    pub(crate) const fn says(self) -> &'static str {
        match self {
            When::BeforeRecording => "before this TLAS build was recorded",
            When::BeforeGiven => "after this TLAS build was recorded and before the title gave its list to a queue",
            When::WhileWaiting => "after the title gave this TLAS build's list to a queue and before the list was sent",
            When::BeforeSubmission => "after this TLAS build was recorded and before its list was submitted",
            When::AfterSubmission => {
                "after this TLAS build's list was submitted, so its table lacked the structure for another reason"
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Order {
    pub built: Option<u64>,
    pub noted: u64,
    pub recorded: u64,
    pub filled: u64,
    pub given: u64,
    pub waited_us: u64,
    pub held: Holds,
}

impl Order {
    pub fn when(&self) -> When {
        When::of(self.noted, self.recorded, self.given, self.filled)
    }

    pub(crate) fn says(&self) -> String {
        let built = self.built.map_or_else(|| "no build of a structure there".to_owned(), |tick| format!("the structure's build {tick}"));
        let when = self.when();
        let waited = match when {
            When::WhileWaiting if self.held.is_empty() => {
                format!(", which was {} µs after it was given, with nothing seen to hold it", self.waited_us)
            }
            When::WhileWaiting => format!(", which was {} µs after it was given, held by {}", self.waited_us, self.held.says()),
            _ => String::new(),
        };
        let given = if self.given == 0 { String::new() } else { format!(", its list given {}", self.given) };
        format!(
            "{}{waited} (the ledger's ticks: {built}, what left its address {}, this TLAS build's recording {}{given}, its table {})",
            when.says(),
            self.noted,
            self.recorded,
            self.filled
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Kept {
    pub gone: Gone,
    pub when: u64,
    pub built: Option<u64>,
}

const KEPT: usize = 4096;

#[derive(Default)]
pub(crate) struct Gones {
    by: HashMap<u64, (u64, Kept)>,
    order: VecDeque<(u64, u64)>,
    notes: u64,
    live: HashMap<u64, u64>,
}

impl Gones {
    pub(crate) fn note(&mut self, va: u64, gone: Gone, when: u64) {
        self.notes += 1;
        let built = self.live.remove(&va);
        self.by.insert(va, (self.notes, Kept { gone, when, built }));
        self.order.push_back((self.notes, va));
        while self.order.len() > KEPT {
            let Some((note, va)) = self.order.pop_front() else { break };
            // A newer note of the same address is not this one's to take.
            if self.by.get(&va).is_some_and(|&(kept, _)| kept == note) {
                self.by.remove(&va);
            }
        }
    }

    pub(crate) fn built(&mut self, va: u64, tick: u64) {
        if !self.by.is_empty() {
            self.by.remove(&va);
        }
        self.live.insert(va, tick);
    }

    pub(crate) fn of(&self, va: u64) -> Option<Kept> {
        self.by.get(&va).map(|&(_, kept)| kept)
    }
}

pub(crate) fn says(gone: Option<Gone>) -> String {
    match gone {
        None => "the builder was never asked for a structure there".into(),
        Some(Gone::Nothing { asked: 1 }) => {
            "the builder was asked for a BLAS there and its 1 geometry had nothing to build".into()
        }
        Some(Gone::Nothing { asked }) => {
            format!("the builder was asked for a BLAS there and none of its {asked} geometries had anything to build")
        }
        Some(Gone::Failed) => "recording its build failed".into(),
        Some(Gone::Overbuilt) => "it was built, and a later build over its memory took its place".into(),
        Some(Gone::Freed(Freed::Buffer)) => {
            "it was built, and the title then destroyed the buffer resource that owned its memory".into()
        }
        Some(Gone::Freed(Freed::Pages(Hider::Call))) => {
            "it was built, and the title then hid its pages from the card by its own unmapping call".into()
        }
        Some(Gone::Freed(Freed::Pages(Hider::Copy))) => {
            "it was built, and a page-mapping copy the title gave a queue then hid its pages from the card".into()
        }
        Some(Gone::Freed(Freed::Pages(Hider::Release))) => {
            "it was built, and the title then released the reservation its pages were shown in, which hid them from the card"
                .into()
        }
        Some(Gone::Freed(Freed::Alias)) => "it was built, and the title then took an alias of its pages away".into(),
        Some(Gone::Freed(Freed::Span)) => "it was built, and its span of title memory then went".into(),
    }
}
