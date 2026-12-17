//! Fed from unified memory's show path under that module's lock, so it keeps a leaf lock of its own that nothing holds across a call.

use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pages {
    pub pool: u32,
    pub offset: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Again {
    Same,
    Others(Pages),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    pub hidden: Option<Pages>,
    pub shows: u32,
    pub again: Option<Again>,
}

impl Seen {
    pub(crate) fn says(&self) -> String {
        let Some(hidden) = self.hidden else {
            return "no view stood over it when its pages were hidden".into();
        };
        let was = format!("the pages hidden under it were pool {}'s at {:#x}", hidden.pool, hidden.offset);
        let times = if self.shows == 1 { "once".to_owned() } else { format!("{} times", self.shows) };
        match self.again {
            None => format!("{was}, and nothing was shown there since"),
            Some(Again::Same) => {
                format!("{was}, and the same pages are the last shown there (shown {times} since), with nothing built there")
            }
            Some(Again::Others(now)) => format!(
                "{was}, and pool {}'s at {:#x} are the last shown there (shown {times} since), with nothing built there",
                now.pool, now.offset
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Now {
    pub ms: u64,
    pub frame: u64,
}

impl Now {
    fn since(self, then: Now) -> Span {
        Span { ms: self.ms.saturating_sub(then.ms), frames: self.frame.saturating_sub(then.frame) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub ms: u64,
    pub frames: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    Built,
    Others(Pages),
    Hidden,
    Destroyed,
    Forgotten,
    Open,
}

impl Ended {
    pub(crate) fn says(&self) -> String {
        match *self {
            Ended::Built => "something was built there".into(),
            Ended::Others(now) => format!("pool {}'s pages at {:#x} were shown there", now.pool, now.offset),
            Ended::Hidden => "the pages were hidden again".into(),
            Ended::Destroyed => "the title destroyed a buffer over the address".into(),
            Ended::Forgotten => "the address left what is kept, the pages still there".into(),
            Ended::Open => "the run ended, the pages still there".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    Back { va: u64, pages: Pages, after: Span },
    Over { va: u64, stood: Span, by: Ended },
}

#[derive(Clone, Copy)]
struct Times {
    hid: Now,
    back: Option<Now>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub ended: u64,
    pub no_view: u64,
    pub rebuilt: u64,
    pub same_back: u64,
    pub others_back: u64,
    /// Counts of pages that came back; ones replaced between two readings are counted only here.
    pub same_shown: u64,
}

/// How many addresses are kept, as the ledger of what left an address keeps: the oldest leave.
const KEPT: usize = 4096;
/// How many things wait to be said: past it the oldest is not said, and the counts still have it.
const SAID: usize = 64;

pub(crate) struct Hidden {
    by: BTreeMap<u64, (u64, Seen, Times)>,
    order: VecDeque<(u64, u64)>,
    notes: u64,
    no_view: u64,
    rebuilt: u64,
    same_shown: u64,
    open: usize,
    said: VecDeque<Said>,
}

impl Hidden {
    pub(crate) const fn new() -> Self {
        Hidden {
            by: BTreeMap::new(),
            order: VecDeque::new(),
            notes: 0,
            no_view: 0,
            rebuilt: 0,
            same_shown: 0,
            open: 0,
            said: VecDeque::new(),
        }
    }

    pub(crate) fn hid(&mut self, va: u64, pages: Option<Pages>, now: Now) {
        self.notes += 1;
        self.no_view += u64::from(pages.is_none());
        let seen = Seen { hidden: pages, shows: 0, again: None };
        let before = self.by.insert(va, (self.notes, seen, Times { hid: now, back: None }));
        self.over(va, before.map(|(_, _, times)| times), now, Ended::Hidden);
        self.order.push_back((self.notes, va));
        while self.order.len() > KEPT {
            let Some((note, old)) = self.order.pop_front() else { break };
            // A newer note of the same address is not this one's to take.
            if self.by.get(&old).is_some_and(|&(kept, _, _)| kept == note) {
                let left = self.by.remove(&old);
                self.over(old, left.map(|(_, _, times)| times), now, Ended::Forgotten);
            }
        }
    }

    fn over(&mut self, va: u64, times: Option<Times>, now: Now, by: Ended) {
        if let Some(back) = times.and_then(|times| times.back) {
            self.open -= 1;
            self.say(Said::Over { va, stood: now.since(back), by });
        }
    }

    fn say(&mut self, said: Said) {
        if self.said.len() == SAID {
            self.said.pop_front();
        }
        self.said.push_back(said);
    }

    pub(crate) fn said(&mut self) -> Vec<Said> {
        self.said.drain(..).collect()
    }

    pub(crate) fn has_said(&self) -> bool {
        !self.said.is_empty()
    }

    pub(crate) fn shown(&mut self, at: u64, len: u64, pool: u32, offset: u64, now: Now) {
        let end = at.saturating_add(len);
        let (mut say, mut opened, mut closed) = (Vec::new(), 0, 0);
        for (&va, (_, seen, times)) in self.by.range_mut(at..end) {
            let pages = Pages { pool, offset: offset + (va - at) };
            seen.shows = seen.shows.saturating_add(1);
            seen.again = Some(if seen.hidden == Some(pages) {
                self.same_shown += 1;
                if times.back.is_none() {
                    times.back = Some(now);
                    opened += 1;
                    say.push(Said::Back { va, pages, after: now.since(times.hid) });
                }
                Again::Same
            } else {
                if let Some(back) = times.back.take() {
                    closed += 1;
                    say.push(Said::Over { va, stood: now.since(back), by: Ended::Others(pages) });
                }
                Again::Others(pages)
            });
        }
        self.open = self.open + opened - closed;
        for said in say {
            self.say(said);
        }
    }

    pub(crate) fn built(&mut self, va: u64, now: Now) {
        if let Some((_, _, times)) = self.by.remove(&va) {
            self.rebuilt += 1;
            self.over(va, Some(times), now, Ended::Built);
        }
    }

    pub(crate) fn let_go(&mut self, start: u64, len: u64, by: Ended, now: Now) {
        let mut say = Vec::new();
        for (&va, (_, _, times)) in self.by.range_mut(start..start.saturating_add(len)) {
            if let Some(back) = times.back.take() {
                say.push(Said::Over { va, stood: now.since(back), by });
            }
        }
        self.open -= say.len();
        for said in say {
            self.say(said);
        }
    }

    pub(crate) fn ends(&mut self, now: Now) {
        self.let_go(0, u64::MAX, Ended::Open, now);
    }

    pub(crate) fn of(&self, va: u64) -> Option<Seen> {
        self.by.get(&va).map(|&(_, seen, _)| seen)
    }

    pub(crate) fn open(&self) -> usize {
        self.open
    }

    pub(crate) fn kept(&self) -> usize {
        self.by.len()
    }

    pub(crate) fn tally(&self) -> Tally {
        let others = |(_, seen, _): &&(u64, Seen, Times)| matches!(seen.again, Some(Again::Others(_)));
        Tally {
            ended: self.notes,
            no_view: self.no_view,
            rebuilt: self.rebuilt,
            same_back: self.open as u64,
            others_back: self.by.values().filter(others).count() as u64,
            same_shown: self.same_shown,
        }
    }
}
