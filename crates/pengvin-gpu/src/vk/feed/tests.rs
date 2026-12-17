use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use super::card::Ring;
use super::*;

use pengvin_linux::mem::dirty::Faults;

const P: u64 = PAGE;
const T: u64 = 0x1000_0000;
const CLOCK: VkSemaphore = 0xfeed;
const BIND: (VkSemaphore, u64) = (0xb1d, 4);
const LANES: [(VkSemaphore, u64); 2] = [(0x1a0e, 7), (0x1a10, 3)];

fn quiet() -> Result<Vec<(VkSemaphore, u64)>, VkResult> {
    Ok(Vec::new())
}

#[derive(Default)]
struct Ram {
    pools: BTreeMap<u64, Vec<u8>>,
    cpu: Vec<View>,
    cpu_generation: Option<(u64, u64)>,
    scans: Cell<usize>,
    card: Vec<View>,
    card_generation: u64,
    unknown_generation: bool,
    card_scans: Cell<usize>,
    fail_read: bool,
    mapped_reads: Cell<usize>,
    read_bytes: Cell<usize>,
    racing: Rc<Cell<Option<u8>>>,
    stored: RefCell<Vec<(u64, u64, Vec<u8>)>>,
    pieces: Vec<(u64, u64, u64)>,
}

fn shown(at: u64, len: u64, pool: u64, offset: u64) -> View {
    View {
        at,
        end: at + len,
        pool,
        delta: offset.wrapping_sub(at),
    }
}

fn clip(views: &[View], at: u64, end: u64) -> Vec<View> {
    let mut over: Vec<View> = views
        .iter()
        .filter(|view| view.at < end && view.end > at)
        .map(|&view| View {
            at: view.at.max(at),
            end: view.end.min(end),
            ..view
        })
        .collect();
    over.sort_unstable_by_key(|view| view.at);
    over
}

impl Ram {
    fn one(pages: u64, step: u64) -> Self {
        let mut ram = Self::default();
        let len = pages * P;
        ram.pools.insert(1, bytes(len, step));
        ram.cpu.push(shown(T, len, 1, 0));
        ram.card.push(shown(T, len, 1, 0));
        ram
    }

    fn card_mut(&mut self) -> &mut Vec<View> {
        self.card_generation += 1;
        &mut self.card
    }

    fn write(&mut self, pool: u64, offset: u64, bytes: &[u8]) {
        let pool = self.pools.get_mut(&pool).expect("the pool");
        pool[offset as usize..offset as usize + bytes.len()].copy_from_slice(bytes);
    }

    fn bytes(&self, pool: u64, offset: u64, len: u64) -> Vec<u8> {
        self.pools[&pool][offset as usize..(offset + len) as usize].to_vec()
    }
}

impl Title for Ram {
    fn card_generation(&self) -> Option<u64> {
        (!self.unknown_generation).then_some(self.card_generation)
    }

    fn cpu_generation(&self) -> Option<(u64, u64)> {
        self.cpu_generation
    }

    fn cpu(&self) -> Vec<View> {
        self.scans.set(self.scans.get() + 1);
        clip(&self.cpu, 0, u64::MAX)
    }

    fn card(&self, at: u64, end: u64) -> Vec<View> {
        if (at, end) == (0, u64::MAX) {
            self.card_scans.set(self.card_scans.get() + 1);
        }
        clip(&self.card, at, end)
    }

    fn read_changed(&self, pool: u64, offset: u64, out: &mut [u8]) -> Result<bool, VkResult> {
        self.mapped_reads.set(self.mapped_reads.get() + 1);
        self.read(pool, offset, out)
    }

    fn read(&self, pool: u64, offset: u64, out: &mut [u8]) -> Result<bool, VkResult> {
        self.read_bytes.set(self.read_bytes.get() + out.len());
        if self.fail_read {
            return Err(VK_ERROR_MEMORY_MAP_FAILED);
        }
        let Some(pool) = self.pools.get(&pool) else {
            return Ok(false);
        };
        let Some(bytes) = pool.get(offset as usize..offset as usize + out.len()) else {
            return Ok(false);
        };
        out.copy_from_slice(bytes);
        if let Some(value) = self.racing.get().filter(|_| offset == 0) {
            out[0] = value;
            self.racing.set(Some(value + 1));
        }
        Ok(true)
    }

    fn write_pool(&self, pool: u64, offset: u64, bytes: &[u8]) -> Result<bool, VkResult> {
        let fits = self.pools.get(&pool).is_some_and(|p| offset as usize + bytes.len() <= p.len());
        if fits {
            self.stored.borrow_mut().push((pool, offset, bytes.to_vec()));
        }
        Ok(fits)
    }

    fn piece_of(&self, page: u64) -> Option<(u64, u64)> {
        let &(at, _, piece) = self.pieces.iter().find(|&&(at, end, _)| (at..end).contains(&page))?;
        Some((piece, page - at))
    }
}

fn bytes(len: u64, step: u64) -> Vec<u8> {
    (0..len).map(|k| (k * step + (k >> 9)) as u8).collect()
}

#[derive(Clone, Default)]
struct Marks {
    dirty: Rc<RefCell<BTreeSet<u64>>>,
    blind: Rc<Cell<bool>>,
    calls: Rc<RefCell<Vec<(u64, u64)>>>,
    after_scan: Rc<RefCell<Option<Box<dyn FnOnce()>>>>,
}

impl Marks {
    fn wrote(&self, at: u64, len: u64) {
        self.dirty.borrow_mut().extend(pages(at, at + len));
    }

    fn blind(&self) {
        self.blind.set(true);
    }
}

impl Watch for Marks {
    fn written(&mut self, run: &mut WatchRun) -> Written {
        let Range { start: at, end } = run.range();
        self.calls.borrow_mut().push((at, end));
        if self.blind.get() {
            return Written::All;
        }
        let mut marks = self.dirty.borrow_mut();
        let found: Vec<u64> = marks.range(at..end).copied().collect();
        for page in &found {
            marks.remove(page);
        }
        if let Some(then) = self.after_scan.borrow_mut().take() {
            then();
        }
        Written::Pages(found)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Sent {
    regions: Vec<(u64, u64)>,
    waits: Vec<(VkSemaphore, u64)>,
    signal: u64,
}

#[derive(Default)]
struct Card {
    sent: Vec<Sent>,
    refuse: Option<VkResult>,
    interrupt: Option<(u64, Result<SendResult, VkResult>)>,
    budget: usize,
    pages: BTreeMap<u64, Vec<u8>>,
}

impl Card {
    fn write(&mut self, mut at: u64, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let offset = (at % P) as usize;
            let page = self.pages.entry(at - at % P).or_insert_with(|| vec![0; P as usize]);
            let n = bytes.len().min(page.len() - offset);
            page[offset..offset + n].copy_from_slice(&bytes[..n]);
            at += n as u64;
            bytes = &bytes[n..];
        }
    }

    fn bytes(&self, at: u64, len: u64) -> Vec<u8> {
        let mut bytes = vec![0; len as usize];
        for (&base, page) in self.pages.range(at - at % P..at + len) {
            let start = at.max(base);
            let end = (at + len).min(base + P);
            bytes[(start - at) as usize..(end - at) as usize]
                .copy_from_slice(&page[(start - base) as usize..(end - base) as usize]);
        }
        bytes
    }
}

#[derive(Clone)]
struct Stub(Rc<RefCell<Card>>);

impl Copies for Stub {
    fn budget(&self) -> usize {
        self.0.borrow().budget
    }

    fn send(
        &mut self,
        staged: &[u8],
        regions: &[Region],
        zeros: &[(u64, u64)],
        waits: &[(VkSemaphore, u64)],
        signal: u64,
    ) -> Result<SendResult, VkResult> {
        let mut card = self.0.borrow_mut();
        if let Some((at, result)) = card.interrupt
            && signal == at
        {
            card.interrupt = None;
            return result;
        }
        if let Some(result) = card.refuse {
            return Err(result);
        }
        for &(at, len) in zeros {
            card.write(at, &vec![0u8; len as usize]);
        }
        for region in regions {
            let from = region.from as usize;
            card.write(region.at, &staged[from..from + region.len as usize]);
        }
        let mut sent_regions: Vec<(u64, u64)> = regions
            .iter()
            .map(|region| (region.at, region.len))
            .chain(zeros.iter().copied())
            .collect();
        sent_regions.sort_unstable_by_key(|&(at, _)| at);
        let waits = waits.to_vec();
        card.sent.push(Sent {
            regions: sent_regions,
            waits,
            signal,
        });
        Ok(SendResult::Ok)
    }
}

struct Setup {
    feed: Feed<Stub, Marks>,
    card: Rc<RefCell<Card>>,
    marks: Marks,
    ram: RefCell<Ram>,
    lanes: RefCell<Result<Vec<(VkSemaphore, u64)>, VkResult>>,
    asked: Cell<u32>,
}

impl Setup {
    fn new(ram: Ram) -> Self {
        Self::with_budget(ram, 1 << 20)
    }

    fn with_budget(ram: Ram, budget: usize) -> Self {
        let card = Rc::new(RefCell::new(Card {
            budget,
            ..Card::default()
        }));
        let marks = Marks::default();
        Self {
            feed: Feed::new(Stub(card.clone()), marks.clone(), CLOCK),
            card,
            marks,
            ram: RefCell::new(ram),
            lanes: RefCell::new(Ok(Vec::new())),
            asked: Cell::new(0),
        }
    }

    fn flush(&self, changes: &[Change]) -> Result<Option<(VkSemaphore, u64)>, VkResult> {
        let held = |then: &mut dyn FnMut(&dyn Title)| then(&*self.ram.borrow());
        let lanes = || {
            self.asked.set(self.asked.get() + 1);
            self.lanes.borrow().clone()
        };
        match self
            .feed
            .flush(&|| (changes.to_vec(), Some(BIND)), &lanes, &held)?
        {
            Flushed::Ready(point) => Ok(point),
            Flushed::Wait(_, _) => panic!("unexpected ring-full wait in Setup::flush"),
        }
    }

    fn cpu_writes(&self, at: u64, bytes: &[u8]) {
        self.ram.borrow_mut().write(1, at - T, bytes);
        self.marks.wrote(at, bytes.len() as u64);
    }

    fn card_wrote(&self, at: u64, bytes: &[u8]) -> Result<u64, VkResult> {
        let stored = {
            let held = |then: &mut dyn FnMut(&dyn Title)| then(&*self.ram.borrow());
            self.feed.card_wrote(at, bytes, &held)
        };
        let mut ram = self.ram.borrow_mut();
        let writes = std::mem::take(&mut *ram.stored.borrow_mut());
        for (pool, offset, bytes) in writes {
            ram.write(pool, offset, &bytes);
        }
        stored
    }

    fn sent(&self) -> Vec<Sent> {
        std::mem::take(&mut self.card.borrow_mut().sent)
    }

    fn on_card(&self, at: u64, len: u64) -> Vec<u8> {
        self.card.borrow().bytes(at, len)
    }

    fn in_ram(&self, at: u64, len: u64) -> Vec<u8> {
        self.ram.borrow().bytes(1, at - T, len)
    }
}

#[test]
fn the_runs_of_changed_words_are_exact() {
    let was = vec![0u8; 64];
    let mut runs = Vec::new();
    let mut now = was.clone();
    now[0] = 1;
    now[7] = 1;
    now[8] = 1;
    now[20..37].fill(1);
    now[63] = 1;
    changed_capped(&was, &now, None, &mut runs);
    assert_eq!(runs, [(0, 12), (20, 40), (60, 64)]);
    changed_capped(&was, &was, None, &mut runs);
    assert!(runs.is_empty());
    now.fill(0);
    now[62] = 1;
    changed_capped(&was[..63], &now[..63], None, &mut runs);
    assert_eq!(runs, [(60, 63)]);
    changed_capped(&was[..63], &[1; 63], None, &mut runs);
    assert_eq!(runs, [(0, 63)]);
}

#[test]
fn the_feed_reuses_merged_watch_runs_until_cpu_views_change() {
    let views = [
        shown(T, P, 1, 0),
        shown(T + P, 2 * P, 2, 0),
        shown(T + 5 * P, P, 1, P),
    ];
    let mut ram = Ram { cpu: views.to_vec(), cpu_generation: Some((1, 0)), ..Ram::default() };
    let mut pages = Pages::default();
    let mut marks = Marks::default();
    pages.written(&ram, &mut marks);
    marks.calls.borrow_mut().clear();
    pages.written(&ram, &mut marks);
    assert_eq!(ram.scans.get(), 1);
    assert_eq!(*marks.calls.borrow(), [(T, T + 3 * P), (T + 5 * P, T + 6 * P)]);

    ram.cpu.remove(1);
    ram.cpu_generation = Some((1, 1));
    marks.calls.borrow_mut().clear();
    pages.written(&ram, &mut marks);
    assert_eq!(*marks.calls.borrow(), [(T, T + P), (T + 5 * P, T + 6 * P)]);
}

#[test]
fn the_feed_rescans_card_views_each_flush_without_a_generation() {
    let setup = Setup::new(Ram { unknown_generation: true, ..Ram::default() });
    setup.flush(&[]).unwrap();
    setup.flush(&[]).unwrap();
    assert_eq!(setup.ram.borrow().card_scans.get(), 2);
}

#[test]
fn a_retried_offset_and_a_new_write_keep_the_unwatched_read() {
    let ram = Ram::one(1, 0);
    for blind in [false, true] {
        let mut pages = Pages::default();
        pages.unsent(&[(T, Kind::Changed { pool: 1, offset: 0, unwatched: !blind })]);
        let mut marks = Marks::default();
        marks.wrote(T, P);
        marks.blind.set(blind);
        assert_eq!(pages.written(&ram, &mut marks).0, [(1, 0, true)]);
    }
}

#[test]
fn a_page_given_to_the_card_is_sent_whole_once_behind_the_bind() {
    let setup = Setup::new(Ram::one(4, 3));
    assert_eq!(
        setup.flush(&[Change::Given(T, 4 * P)]),
        Ok(Some((CLOCK, 1)))
    );
    assert_eq!(
        setup.sent(),
        [Sent {
            regions: vec![(T, 4 * P)],
            waits: vec![BIND],
            signal: 1
        }],
        "four pages, one region, behind the arena's last bind"
    );
    assert_eq!(setup.on_card(T, 4 * P), setup.in_ram(T, 4 * P));
    assert_eq!(setup.flush(&[]), Ok(Some((CLOCK, 1))));
    assert!(setup.sent().is_empty());
    let (shadows, owed, counts) = setup.feed.counts();
    assert_eq!((shadows, owed, counts.whole, counts.copies), (4, 0, 4, 1));
}

#[test]
fn nothing_is_waited_for_before_the_first_copy() {
    let setup = Setup::new(Ram::one(1, 3));
    assert_eq!(setup.feed.wait(), None);
    assert_eq!(setup.flush(&[]), Ok(None));
    assert!(setup.sent().is_empty());
}

#[test]
fn a_page_given_again_with_no_new_piece_keeps_what_the_card_wrote() {
    let setup = Setup::new(Ram::one(2, 3));
    setup.flush(&[Change::Given(T, 2 * P)]).unwrap();
    setup.sent();
    setup.card.borrow_mut().write(T + 10, &[0xcc; 4]);
    setup.flush(&[Change::Given(T, 2 * P)]).unwrap();
    assert!(setup.sent().is_empty());
    assert_eq!(setup.on_card(T + 10, 4), [0xcc; 4]);
}

#[test]
fn the_cpu_s_writes_go_as_the_words_it_changed_and_the_card_matches_ram() {
    let setup = Setup::new(Ram::one(4, 3));
    setup.flush(&[Change::Given(T, 4 * P)]).unwrap();
    setup.sent();
    setup.cpu_writes(T + P + 100, &[1, 2, 3]);
    setup.cpu_writes(T + 3 * P + 4000, &[9; 96]);
    assert_eq!(setup.flush(&[]), Ok(Some((CLOCK, 2))));
    assert_eq!(
        setup.sent(),
        [Sent {
            regions: vec![(T + P + 100, 4), (T + 3 * P + 4000, 96)],
            waits: vec![BIND, (CLOCK, 1)],
            signal: 2
        }]
    );
    assert_eq!(setup.on_card(T, 4 * P), setup.in_ram(T, 4 * P));
    assert_eq!(setup.feed.counts().2.compared, 2);
}

#[test]
fn a_page_only_the_card_wrote_is_left_as_the_card_wrote_it() {
    let setup = Setup::new(Ram::one(2, 3));
    setup.flush(&[Change::Given(T, 2 * P)]).unwrap();
    setup.sent();
    setup.card.borrow_mut().write(T + P, &[0xcc; 64]);
    setup.cpu_writes(T + 5, &[1]);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.sent()[0].regions, [(T + 4, 4)]);
    assert_eq!(setup.on_card(T + P, 64), [0xcc; 64]);
}

#[test]
fn a_cpu_pointer_replaces_the_whole_card_counter_and_keeps_the_next_word() {
    let setup = Setup::new(unwritten(1));
    setup.flush(&[Change::Given(T, P)]).unwrap();
    let mut card = setup.card.borrow_mut();
    card.write(T + 0x40, &0x50u32.to_le_bytes());
    card.write(T + 0x44, &0xdeadbeefu32.to_le_bytes());
    drop(card);
    setup.cpu_writes(T + 0x40, &0x05bff800u32.to_le_bytes());

    setup.flush(&[]).unwrap();

    let pointer = setup.on_card(T + 0x40, 4);
    assert_eq!(
        pointer,
        0x05bff800u32.to_le_bytes(),
        "card pointer {:#010x}, expected 0x05bff800",
        u32::from_le_bytes(pointer.as_slice().try_into().unwrap())
    );
    assert_eq!(setup.on_card(T + 0x44, 4), 0xdeadbeefu32.to_le_bytes());
}

#[test]
fn where_the_card_and_the_cpu_write_one_page_each_keeps_its_own_bytes() {
    let setup = Setup::new(Ram::one(1, 3));
    setup.flush(&[Change::Given(T, P)]).unwrap();
    setup.sent();
    setup.card.borrow_mut().write(T, &[0xcc; 64]);
    setup.cpu_writes(T + 32, &[0xee; 64]);
    setup.cpu_writes(T + 1000, &[0x22; 4]);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.sent()[0].regions, [(T + 32, 64), (T + 1000, 4)]);
    assert_eq!(
        setup.on_card(T, 32),
        [0xcc; 32],
        "the card's bytes the CPU did not change"
    );
    assert_eq!(
        setup.on_card(T + 32, 64),
        [0xee; 64],
        "the CPU's bytes, written after"
    );
    assert_eq!(setup.on_card(T + 96, 904), setup.in_ram(T + 96, 904));
    assert_eq!(setup.on_card(T + 1000, 4), [0x22; 4]);
}

#[test]
fn a_write_matching_the_shadow_keeps_card_bytes_except_where_announced() {
    let mut ram = Ram::one(1, 0);
    ram.pools.get_mut(&1).unwrap().fill(0);
    let setup = Setup::new(ram);
    setup.flush(&[Change::Given(T, P)]).unwrap();
    setup.sent();
    setup.card.borrow_mut().write(T + 8, &[0xcc; 4]);
    setup.cpu_writes(T + 8, &[0; 4]);
    setup.flush(&[]).unwrap();
    assert!(setup.sent().is_empty());
    assert_eq!(setup.on_card(T + 8, 4), [0xcc; 4]);

    setup.cpu_writes(T + 9, &[0; 2]);
    setup.feed.announce(T + 9, T + 11);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.on_card(T + 8, 4), [0xcc, 0, 0, 0xcc]);
    assert_eq!(setup.sent()[0].regions, [(T + 9, 2)]);
}

#[test]
fn a_value_the_card_wrote_is_stored_in_ram_and_never_sent_back_over_a_newer_one() {
    let setup = Setup::new(Ram::one(1, 3));
    setup.card_wrote(T, &[1]).unwrap();
    assert_eq!(setup.ram.borrow().card_scans.get(), 0);
    setup.flush(&[Change::Given(T, P)]).unwrap();
    setup.sent();
    setup.card.borrow_mut().write(T + 8, &[0x11; 4]);
    setup.card.borrow_mut().write(T + 8, &[0x22; 4]);
    assert_eq!(setup.card_wrote(T + 8, &[0x11; 4]), Ok(4));
    assert_eq!(setup.in_ram(T + 8, 4), [0x11; 4], "the CPU reads the card's value");
    setup.marks.wrote(T + 8, 4);
    setup.cpu_writes(T + 1000, &[0x33; 4]);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.sent()[0].regions, [(T + 1000, 4)]);
    assert_eq!(setup.ram.borrow().card_scans.get(), 1);
    assert_eq!(setup.on_card(T + 8, 4), [0x22; 4], "the card's newer value stays");
    assert_eq!(setup.card_wrote(T + 2 * P, &[0x44; 4]), Ok(0), "no pool page under it");
}

#[test]
fn a_new_piece_under_a_page_gets_the_page_whole_again() {
    let setup = Setup::new(Ram::one(16, 3));
    setup.flush(&[Change::Given(T, 16 * P)]).unwrap();
    setup.sent();
    setup.card.borrow_mut().pages.clear();
    let piece = 16 * P;
    setup
        .flush(&[Change::Fresh(T, piece), Change::Given(T, piece)])
        .unwrap();
    assert_eq!(setup.sent()[0].regions, [(T, piece)]);
    assert_eq!(setup.on_card(T, piece), setup.in_ram(T, piece));
}

#[test]
fn a_page_shown_other_pool_pages_is_sent_the_new_pages_whole() {
    let mut ram = Ram::one(2, 3);
    ram.pools.insert(2, bytes(2 * P, 7));
    let setup = Setup::new(ram);
    setup.flush(&[Change::Given(T, 2 * P)]).unwrap();
    setup.sent();
    {
        let mut ram = setup.ram.borrow_mut();
        *ram.card_mut() = vec![shown(T, P, 1, 0), shown(T + P, P, 2, 0)];
        ram.cpu = ram.card.clone();
    }
    setup
        .flush(&[Change::Fresh(T + P, P), Change::Given(T + P, P)])
        .unwrap();
    assert_eq!(setup.sent()[0].regions, [(T + P, P)]);
    assert_eq!(setup.on_card(T + P, P), setup.ram.borrow().bytes(2, 0, P));
}

#[test]
fn pages_whose_pieces_were_taken_are_sent_nothing_until_given_again() {
    let setup = Setup::new(Ram::one(2, 3));
    setup.flush(&[Change::Given(T, 2 * P)]).unwrap();
    setup.sent();
    setup.ram.borrow_mut().card_mut().clear();
    setup.flush(&[Change::Taken(T, 2 * P)]).unwrap();
    assert_eq!(setup.feed.counts().0, 0, "what was sent there is forgotten");
    setup.cpu_writes(T + 5, &[1]);
    setup.flush(&[]).unwrap();
    assert!(
        setup.sent().is_empty(),
        "no view, no piece: nothing to send"
    );
    setup.ram.borrow_mut().card_mut().push(shown(T, 2 * P, 1, 0));
    setup
        .flush(&[Change::Fresh(T, 2 * P), Change::Given(T, 2 * P)])
        .unwrap();
    assert_eq!(setup.sent()[0].regions, [(T, 2 * P)]);
    assert_eq!(setup.on_card(T, 2 * P), setup.in_ram(T, 2 * P));
}

#[test]
fn taken_removes_only_owed_page_starts_in_the_range() {
    let edge = 64 * P;
    let last = u64::MAX - (P - 1);
    let ram = Ram {
        card: vec![shown(edge - 2 * P, 6 * P, 1, 0), shown(last, P - 1, 2, 0)],
        ..Ram::default()
    };
    let mut pages = Pages::default();
    let changes = [
        Change::Given(last, P),
        Change::Fresh(edge - 2 * P, 6 * P),
        Change::Given(edge - 2 * P, 6 * P),
        Change::Taken(edge - P + 1, P),
        Change::Taken(edge + 2 * P, P),
    ];
    pages.work(&changes, &ram, &mut Marks::default());
    let whole = &mut pages.whole;
    whole.remove(edge - P + 1);
    whole.remove(edge + 4 * P);
    assert!(!whole.contains(edge - P + 1));
    assert!(whole.contains(edge - P));
    assert_eq!(whole.len, 5);
    assert_eq!(
        whole.over(0, u64::MAX).collect::<Vec<_>>(),
        [edge - 2 * P, edge - P, edge + P, edge + 3 * P, last]
    );

    let clear = Change::Taken(edge - 2 * P, u64::MAX);
    let plan = pages.work(&[clear], &ram, &mut Marks::default());
    assert!(plan.work.is_empty());
    assert!(pages.whole.is_empty());
}

#[test]
fn a_page_owed_whole_whose_view_went_is_owed_nothing() {
    let setup = Setup::new(Ram::one(2, 3));
    setup.card.borrow_mut().refuse = Some(VK_ERROR_DEVICE_LOST);
    assert!(setup.flush(&[Change::Given(T, 2 * P)]).is_err());
    assert_eq!(setup.feed.counts().1, 2);
    setup.card.borrow_mut().refuse = None;
    setup.ram.borrow_mut().card_mut().clear();
    assert_eq!(setup.flush(&[]), Ok(None));
    assert!(setup.sent().is_empty(), "nothing read, nothing sent");
    assert_eq!(setup.feed.counts().1, 0);
}

#[test]
fn a_page_written_through_one_view_is_sent_where_the_card_reads_it_through_another() {
    const U: u64 = 0x2000_0000;
    let mut ram = Ram::default();
    ram.pools.insert(1, bytes(4 * P, 3));
    ram.cpu.push(shown(T, 4 * P, 1, 0));
    ram.card.push(shown(U - P, P, 1, P));
    ram.card.push(shown(U, P, 1, P));
    ram.card.push(shown(U + P, 2 * P, 1, P));
    ram.card.push(shown(U + 3 * P, P, 1, 0));
    let setup = Setup::new(ram);
    setup.flush(&[Change::Given(U - P, 5 * P)]).unwrap();
    assert_eq!(setup.sent()[0].regions, [(U - P, 5 * P)]);
    setup.cpu_writes(T, &[0x77]);
    setup.cpu_writes(T + 2 * P + 9, &[0x55; 3]);
    setup.cpu_writes(T + 3 * P, &[0x66]);
    setup.flush(&[]).unwrap();
    assert_eq!(
        setup.sent()[0].regions,
        [(U + 2 * P + 8, 4), (U + 3 * P, 4)]
    );
    assert_eq!(setup.on_card(U + 2 * P + 9, 3), [0x55; 3]);
}

#[test]
fn a_range_the_watch_cannot_see_is_compared_whole_at_every_flush() {
    let setup = Setup::new(Ram::one(4, 3));
    setup.flush(&[Change::Given(T, 4 * P)]).unwrap();
    setup.sent();
    setup.marks.blind();
    setup.flush(&[]).unwrap();
    assert!(setup.sent().is_empty(), "compared, and nothing changed");
    setup.ram.borrow_mut().write(1, 2 * P + 7, &[0x77]);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.sent()[0].regions, [(T + 2 * P + 4, 4)]);
    let counts = setup.feed.counts().2;
    assert_eq!((counts.unwatched, counts.compared), (2, 8));
}

#[test]
fn a_copy_the_card_refuses_changes_nothing_and_the_next_flush_sends_it() {
    let setup = Setup::new(Ram::one(2, 3));
    setup.flush(&[Change::Given(T, 2 * P)]).unwrap();
    setup.sent();
    setup.cpu_writes(T + 70, &[1, 2]);
    setup.card.borrow_mut().refuse = Some(VK_ERROR_DEVICE_LOST);
    assert_eq!(setup.flush(&[]), Err(VK_ERROR_DEVICE_LOST));
    assert_eq!(
        setup.feed.wait(),
        Some((CLOCK, 1)),
        "no submission waits for it"
    );
    setup.card.borrow_mut().refuse = None;
    assert_eq!(setup.flush(&[]), Ok(Some((CLOCK, 2))));
    assert_eq!(setup.ram.borrow().card_scans.get(), 2);
    let sent = setup.sent();
    assert_eq!(sent[0].regions, [(T + 68, 4)]);
    assert_eq!(sent[0].waits, [BIND, (CLOCK, 1)]);
    assert_eq!(setup.on_card(T, 2 * P), setup.in_ram(T, 2 * P));
}

#[test]
fn a_first_copy_the_card_refuses_leaves_the_pages_owed_whole() {
    let setup = Setup::new(Ram::one(2, 3));
    setup.card.borrow_mut().refuse = Some(VK_ERROR_OUT_OF_DEVICE_MEMORY);
    let given = Change::Given(T, 2 * P);
    assert_eq!(setup.flush(&[given]), Err(VK_ERROR_OUT_OF_DEVICE_MEMORY));
    let (shadows, owed, _) = setup.feed.counts();
    assert_eq!((shadows, owed), (0, 2));
    setup.card.borrow_mut().refuse = None;
    assert_eq!(setup.flush(&[]), Ok(Some((CLOCK, 1))));
    assert_eq!(setup.sent()[0].regions, [(T, 2 * P)]);
}

#[test]
fn copies_are_cut_at_the_budget_and_each_waits_for_the_one_before() {
    let setup = Setup::with_budget(Ram::one(5, 3), 2 * P as usize);
    assert_eq!(
        setup.flush(&[Change::Given(T, 5 * P)]),
        Ok(Some((CLOCK, 3)))
    );
    let sent = setup.sent();
    let each: Vec<_> = sent
        .iter()
        .map(|s| (s.regions.clone(), s.waits.clone(), s.signal))
        .collect();
    assert_eq!(
        each,
        [
            (vec![(T, 2 * P)], vec![BIND], 1),
            (vec![(T + 2 * P, 2 * P)], vec![BIND, (CLOCK, 1)], 2),
            (vec![(T + 4 * P, P)], vec![BIND, (CLOCK, 2)], 3),
        ]
    );
    assert_eq!(setup.feed.wait(), Some((CLOCK, 3)));
}

#[test]
fn a_copy_refused_part_of_the_way_keeps_what_went_and_owes_the_rest() {
    let setup = Setup::with_budget(Ram::one(3, 3), P as usize);
    let refuse_second = Rc::new(Cell::new(0));
    {
        let count = refuse_second.clone();
        let held = |then: &mut dyn FnMut(&dyn Title)| {
            count.set(count.get() + 1);
            if count.get() == 3 {
                setup.card.borrow_mut().refuse = Some(VK_ERROR_DEVICE_LOST);
            }
            then(&*setup.ram.borrow())
        };
        let given = [Change::Given(T, 3 * P)];
        assert_eq!(
            setup.feed.flush(&|| (given.to_vec(), None), &quiet, &held),
            Err(VK_ERROR_DEVICE_LOST)
        );
    }
    assert_eq!(setup.sent().len(), 1);
    assert_eq!(setup.feed.wait(), Some((CLOCK, 1)));
    assert_eq!((setup.feed.counts().0, setup.feed.counts().1), (1, 2));
    setup.card.borrow_mut().refuse = None;
    setup.flush(&[]).unwrap();
    let regions: Vec<_> = setup.sent().into_iter().flat_map(|s| s.regions).collect();
    assert_eq!(regions, [(T + P, P), (T + 2 * P, P)]);
    assert_eq!(setup.on_card(T, 3 * P), setup.in_ram(T, 3 * P));
}

#[test]
fn successive_flushes_signal_in_order_each_behind_the_last() {
    let setup = Setup::new(Ram::one(1, 3));
    setup.flush(&[Change::Given(T, P)]).unwrap();
    for value in 2..6 {
        setup.cpu_writes(T + value, &[value as u8]);
        assert_eq!(setup.flush(&[]), Ok(Some((CLOCK, value))));
    }
    let sent = setup.sent();
    let order: Vec<_> = sent
        .iter()
        .map(|s| (s.waits.last().copied(), s.signal))
        .collect();
    assert_eq!(
        order,
        [
            (Some(BIND), 1),
            (Some((CLOCK, 1)), 2),
            (Some((CLOCK, 2)), 3),
            (Some((CLOCK, 3)), 4),
            (Some((CLOCK, 4)), 5)
        ]
    );
}

#[test]
fn every_copy_waits_for_each_lanes_last_point_read_once_before_the_first() {
    let setup = Setup::with_budget(Ram::one(3, 3), P as usize);
    *setup.lanes.borrow_mut() = Ok(LANES.to_vec());
    setup.flush(&[Change::Given(T, 3 * P)]).unwrap();
    let waits: Vec<_> = setup.sent().into_iter().map(|s| s.waits).collect();
    let behind = |clock: &[(VkSemaphore, u64)]| [&[BIND][..], &LANES, clock].concat();
    assert_eq!(
        waits,
        [behind(&[]), behind(&[(CLOCK, 1)]), behind(&[(CLOCK, 2)])]
    );
    assert_eq!(setup.asked.get(), 1, "one reading for the flush");
    setup.flush(&[]).unwrap();
    assert_eq!(setup.asked.get(), 1);
}

#[test]
fn lanes_that_cannot_be_read_send_nothing_and_lose_nothing() {
    let setup = Setup::new(Ram::one(2, 3));
    *setup.lanes.borrow_mut() = Err(VK_ERROR_INITIALIZATION_FAILED);
    assert_eq!(
        setup.flush(&[Change::Given(T, 2 * P)]),
        Err(VK_ERROR_INITIALIZATION_FAILED)
    );
    assert!(setup.sent().is_empty());
    assert_eq!(setup.feed.wait(), None);
    assert_eq!(setup.feed.counts().1, 2, "both pages are still owed whole");
    *setup.lanes.borrow_mut() = Ok(Vec::new());
    setup.flush(&[]).unwrap();
    setup.cpu_writes(T + 10, &[0xee; 4]);
    *setup.lanes.borrow_mut() = Err(VK_ERROR_DEVICE_LOST);
    assert_eq!(setup.flush(&[]), Err(VK_ERROR_DEVICE_LOST));
    *setup.lanes.borrow_mut() = Ok(LANES.to_vec());
    setup.flush(&[]).unwrap();
    let sent = setup.sent();
    let last = sent.last().expect("the CPU's bytes went");
    assert_eq!(last.regions, [(T + 8, 8)]);
    assert_eq!(last.waits, [&[BIND][..], &LANES, &[(CLOCK, 1)]].concat());
    assert_eq!(setup.on_card(T, 2 * P), setup.in_ram(T, 2 * P));
}

#[test]
fn a_page_whose_pool_went_is_not_read_and_sends_nothing() {
    let setup = Setup::new(Ram::one(2, 3));
    setup.ram.borrow_mut().pools.clear();
    setup.flush(&[Change::Given(T, 2 * P)]).unwrap();
    assert!(setup.sent().is_empty());
    let (_, owed, counts) = setup.feed.counts();
    assert_eq!((owed, counts.unread), (0, 2));
}

#[test]
fn a_ring_stages_after_the_last_copy_and_wraps_once_the_start_is_free() {
    let mut ring = Ring::new(100);
    assert_eq!(ring.room(101), None, "more than the ring");
    assert_eq!(ring.room(40), Some(0));
    ring.taken(1, 0, 40);
    assert_eq!(ring.room(40), Some(40));
    ring.taken(2, 40, 40);
    assert_eq!(ring.room(30), None);
    assert_eq!(ring.oldest(), Some(1));
    ring.settle(1);
    assert_eq!(ring.room(30), Some(0), "wrapped to the start");
    ring.taken(3, 0, 30);
    assert_eq!(ring.room(10), Some(30));
    assert_eq!(ring.room(11), None);
    ring.settle(2);
    assert_eq!(ring.room(70), Some(30));
    ring.settle(3);
    assert_eq!(
        ring.room(100),
        Some(0),
        "all of it once every copy has finished"
    );
}

mod on_the_card {
    use super::super::super::arena::tests::SMALL;
    use super::super::super::arena::tests::{
        DESTINATION, copy, finish, for_the_cpu, host_buffer, no_lanes, on_the_card, read, send,
    };
    use super::super::super::arena::{Arena, IDLE};
    use super::*;
    use crate::vk::VkContext;

    fn card_waits(
        ctx: &VkContext,
        arena: &Arena,
        feed: &Feed<VkCopies, Marks>,
        ram: &RefCell<Ram>,
        lanes: &[(VkSemaphore, u64)],
    ) -> Vec<(VkSemaphore, u64)> {
        let bind = Cell::new(None);
        let changes = || {
            let changes = arena.changes();
            let wait = arena.wait();
            bind.set(wait);
            (changes, wait)
        };
        let held = |then: &mut dyn FnMut(&dyn Title)| then(&*ram.borrow());
        let lanes = || Ok(lanes.to_vec());
        loop {
            match feed
                .flush(&changes, &lanes, &held)
                .expect("the feed's copies")
            {
                Flushed::Ready(fed) => return bind.get().into_iter().chain(fed).collect(),
                Flushed::Wait(sem, val) => ctx.wait_card(sem, val).expect("wait for staging ring"),
            }
        }
    }

    fn lane_reads(
        ctx: &VkContext,
        arena: &Arena,
        waits: &[(VkSemaphore, u64)],
        at: u64,
        len: u64,
    ) -> Vec<u8> {
        let back = host_buffer(ctx, len, DESTINATION);
        let lane = send(ctx, ctx.graphics_queue(), waits, &[], |cmd| {
            copy(ctx, cmd, (arena.buffer(), at), (back.buffer, 0), len);
            for_the_cpu(ctx, cmd);
        });
        finish(ctx, lane);
        let bytes = read(&back, len).to_vec();
        ctx.destroy_buffer_alloc(back);
        bytes
    }

    fn fed(
        pages: u64,
    ) -> (
        &'static VkContext,
        Arena,
        Feed<VkCopies, Marks>,
        Marks,
        RefCell<Ram>,
        u64,
    ) {
        let (ctx, arena, page) = on_the_card(SMALL, IDLE);
        let len = pages * page;
        let at = 4 * page;
        arena.map(at, len);
        assert_eq!(arena.flush(&[(at, len)], &no_lanes), Ok(1));
        let on = On {
            device: ctx.device,
            dev: &ctx.dev,
            queue: ctx.transfer_queue().clone(),
            memory: &ctx.memory_properties,
            arena: arena.buffer(),
            origin: arena.origin(),
        };
        let (copies, clock) = VkCopies::new(on).expect("the feed's copies are made");
        let marks = Marks::default();
        let feed = Feed::new(copies, marks.clone(), clock);
        let mut ram = Ram::default();
        ram.pools.insert(1, bytes(len, 31));
        ram.cpu.push(shown(at, len, 1, 0));
        ram.card.push(shown(at, len, 1, 0));
        (ctx, arena, feed, marks, RefCell::new(ram), at)
    }

    #[test]
    fn on_the_card_more_than_a_staging_ring_lands_without_losing_bytes() {
        let (_, probe, page) = on_the_card(SMALL, IDLE);
        unsafe { probe.destroy() };
        let count = super::super::card::STAGING / page + 1;
        let (ctx, arena, feed, _, ram, at) = fed(count);
        let len = count * page;
        let waits = card_waits(ctx, &arena, &feed, &ram, &[]);
        assert_eq!(feed.counts().2.bytes, len);
        assert_eq!(
            lane_reads(ctx, &arena, &waits, at, len),
            ram.borrow().pools[&1]
        );
        unsafe {
            feed.destroy();
            arena.destroy();
        }
    }

    #[test]
    fn on_the_card_the_titles_writes_reach_the_arena_before_a_lane_reads_them() {
        let (ctx, arena, feed, marks, ram, at) = fed(2);
        let len = ram.borrow().pools[&1].len() as u64;
        let waits = card_waits(ctx, &arena, &feed, &ram, &[]);
        assert_eq!(waits.len(), 2, "the bind and the copy: {waits:?}");
        let seen = lane_reads(ctx, &arena, &waits, at, len);
        assert!(
            seen == ram.borrow().pools[&1],
            "the lane reads what the title holds"
        );

        for (offset, written) in [(5000, &[1u8, 2, 3][..]), (len - 1, &[9][..])] {
            ram.borrow_mut().write(1, offset, written);
            marks.wrote(at + offset, written.len() as u64);
        }
        let before = feed.counts().2.bytes;
        let waits = card_waits(ctx, &arena, &feed, &ram, &[]);
        assert_eq!(
            feed.counts().2.bytes - before,
            8,
            "only the words the CPU changed are sent"
        );
        let seen = lane_reads(ctx, &arena, &waits, at, len);
        assert!(
            seen == ram.borrow().pools[&1],
            "the lane reads the CPU's new bytes"
        );

        for (clock, value) in [feed.wait(), arena.wait()].into_iter().flatten() {
            ctx.wait_card(clock, value).expect("the card runs the last copy and bind");
        }
        unsafe { feed.destroy() };
        unsafe { arena.destroy() };
    }

    #[test]
    fn on_the_card_what_the_card_wrote_stays_when_the_cpu_writes_the_rest_of_the_page() {
        let (ctx, arena, feed, marks, ram, at) = fed(1);
        let len = P;
        let waits = card_waits(ctx, &arena, &feed, &ram, &[]);
        let (gate, lane) = (
            ctx.create_timeline_semaphore(0).expect("a gate"),
            ctx.create_timeline_semaphore(0).expect("a lane's clock"),
        );
        let card = [0xc0de_c0deu32; 64];
        let held_back = [&waits[..], &[(gate, 1)]].concat();
        let wrote = send(
            ctx,
            ctx.graphics_queue(),
            &held_back,
            &[(lane, 1)],
            |cmd| unsafe {
                let data = card.as_ptr().cast();
                (ctx.dev.cmd_update_buffer)(cmd, arena.buffer(), at + 256, 256, data)
            },
        );
        for (offset, bytes) in [(384, 16), (1024, 76)] {
            ram.borrow_mut().write(1, offset, &vec![0x5a; bytes]);
            marks.wrote(at + offset, bytes as u64);
        }
        let waits = card_waits(ctx, &arena, &feed, &ram, &[(lane, 1)]);
        ctx.signal_timeline(gate, 1).expect("the lane goes");
        finish(ctx, wrote);
        let seen = lane_reads(ctx, &arena, &waits, at, len);
        let mut expected = ram.borrow().bytes(1, 0, len);
        let card: Vec<u8> = card.iter().flat_map(|word| word.to_le_bytes()).collect();
        expected[256..384].copy_from_slice(&card[..128]);
        expected[400..512].copy_from_slice(&card[144..]);
        assert!(
            seen[256..384] == card[..128] && seen[400..512] == card[144..],
            "the card's bytes stay"
        );
        assert!(
            seen[384..400] == [0x5a; 16],
            "the CPU's bytes land after the lane's"
        );
        assert!(seen[1024..1100] == [0x5a; 76], "the CPU's bytes are there");
        assert!(seen == expected, "and the rest is the title's");

        for (clock, value) in [feed.wait(), arena.wait()].into_iter().flatten() {
            ctx.wait_card(clock, value).expect("the card runs the last copy and bind");
        }
        ctx.destroy_semaphore(gate);
        ctx.destroy_semaphore(lane);
        unsafe { feed.destroy() };
        unsafe { arena.destroy() };
    }

    #[test]
    #[ignore = "hardware: requires a Vulkan sparse arena"]
    fn on_the_card_zero_fills_overwrite_stale_card_bytes_without_staging_bytes() {
        let (ctx, arena, feed, _, ram, at) = fed(2);
        let len = ram.borrow().pools[&1].len() as u64;
        // Pre-seed the card memory with non-zero bytes so the fill must actually zero VRAM.
        let pattern = [0xDEAD_BEEFu32; 64];
        let seed = send(
            ctx,
            ctx.graphics_queue(),
            &arena.wait().into_iter().collect::<Vec<_>>(),
            &[],
            |cmd| unsafe {
                (ctx.dev.cmd_update_buffer)(
                    cmd,
                    arena.buffer(),
                    at,
                    256,
                    pattern.as_ptr().cast(),
                );
                (ctx.dev.cmd_update_buffer)(
                    cmd,
                    arena.buffer(),
                    at + len - 256,
                    256,
                    pattern.as_ptr().cast(),
                );
            },
        );
        finish(ctx, seed);

        ram.borrow_mut().pools.insert(1, vec![0u8; len as usize]);
        let waits = card_waits(ctx, &arena, &feed, &ram, &[]);
        assert_eq!(
            feed.counts().2.bytes,
            0,
            "all-zero whole pages must use GPU fills with 0 staged bytes"
        );
        assert_eq!(feed.counts().2.copies, 1);
        let seen = lane_reads(ctx, &arena, &waits, at, len);
        assert!(seen.iter().all(|&b| b == 0), "card bytes must be zeroed");

        for (clock, value) in [feed.wait(), arena.wait()].into_iter().flatten() {
            ctx.wait_card(clock, value)
                .expect("the card runs the zero fill and bind");
        }
        unsafe { feed.destroy() };
        unsafe { arena.destroy() };
    }
}

#[test]
fn a_read_failure_keeps_whole_and_dirty_pages_and_counts_only_successful_sends() {
    let setup = Setup::new(Ram::one(2, 13));
    setup.flush(&[Change::Given(T, P)]).unwrap();
    setup.cpu_writes(T + 9, &[91]);
    setup.ram.borrow_mut().fail_read = true;
    let counts = setup.feed.inner().pages.counts;
    assert_eq!(
        setup.flush(&[Change::Given(T + P, P)]),
        Err(VK_ERROR_MEMORY_MAP_FAILED)
    );
    assert_eq!(setup.feed.inner().pages.counts.whole, counts.whole);
    assert_eq!(setup.feed.inner().pages.counts.compared, counts.compared);
    setup.ram.borrow_mut().fail_read = false;
    setup.flush(&[]).unwrap();
    assert_eq!(setup.on_card(T, 2 * P), setup.in_ram(T, 2 * P));
}

#[test]
fn fragmented_writes_obey_the_region_cap_as_well_as_the_byte_budget() {
    let page_count = (MAX_REGIONS / MAX_PAGE_RUNS) as u64 + 8;
    let setup = Setup::new(Ram::one(page_count, 0));
    setup.flush(&[Change::Given(T, page_count * P)]).unwrap();
    setup.sent();
    for page in 0..page_count {
        for run in 0..MAX_PAGE_RUNS as u64 {
            setup.cpu_writes(T + page * P + run * 8, &[231]);
        }
    }
    setup.flush(&[]).unwrap();
    let sent = setup.sent();
    assert!(sent.len() > 1);
    assert!(sent.iter().all(|sent| sent.regions.len() <= MAX_REGIONS));
    assert_eq!(
        setup.on_card(T, page_count * P),
        setup.in_ram(T, page_count * P)
    );
}

#[test]
fn up_to_sixteen_disjoint_runs_in_one_page_keep_card_only_bytes_between_them() {
    let setup = Setup::new(Ram::one(1, 0));
    setup.flush(&[Change::Given(T, P)]).unwrap();
    setup.sent();
    for run in 0..MAX_PAGE_RUNS as u64 {
        setup
            .card
            .borrow_mut()
            .write(T + 100 + run * 8 + 4, &[0xaa]);
        setup.cpu_writes(T + 100 + run * 8, &[0x55]);
    }
    setup.flush(&[]).unwrap();
    let sent = setup.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].regions.len(), MAX_PAGE_RUNS);
    for run in 0..MAX_PAGE_RUNS as u64 {
        assert_eq!(setup.on_card(T + 100 + run * 8, 1), [0x55]);
        assert_eq!(setup.on_card(T + 100 + run * 8 + 4, 1), [0xaa]);
    }
}

#[test]
fn more_than_sixteen_disjoint_runs_in_one_page_collapse_to_one_span() {
    let setup = Setup::new(Ram::one(1, 0));
    setup.flush(&[Change::Given(T, P)]).unwrap();
    setup.sent();
    let runs = (MAX_PAGE_RUNS + 1) as u64;
    let first = 100u64;
    let last = first + (runs - 1) * 8;
    setup.card.borrow_mut().write(T + first - 1, &[0xcc]);
    setup.card.borrow_mut().write(T + last + 4, &[0xdd]);
    setup.card.borrow_mut().write(T + first + 4, &[0xee]);
    for run in 0..runs {
        setup.cpu_writes(T + first + run * 8, &[0x77]);
    }
    setup.flush(&[]).unwrap();
    let sent = setup.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].regions, [(T + first, last - first + 4)]);
    assert_eq!(setup.on_card(T + first - 1, 1), [0xcc]);
    assert_eq!(setup.on_card(T + last + 4, 1), [0xdd]);
    assert_eq!(
        setup.on_card(T + first + 4, 1),
        setup.in_ram(T + first + 4, 1)
    );
    assert_eq!(setup.on_card(T + first, 1), [0x77]);
    assert_eq!(setup.on_card(T + last, 1), [0x77]);
}

#[test]
fn change_drain_and_bind_read_run_under_the_feed_lock() {
    let setup = Setup::new(Ram::one(1, 7));
    let changes = || {
        assert!(setup.feed.inner.try_lock().is_err());
        (vec![Change::Given(T, P)], Some(BIND))
    };
    let held = |then: &mut dyn FnMut(&dyn Title)| then(&*setup.ram.borrow());
    setup.feed.flush(&changes, &quiet, &held).unwrap();
    assert_eq!(setup.on_card(T, P), setup.in_ram(T, P));
    assert_eq!(setup.sent()[0].waits, [BIND]);
}

#[test]
fn unmap_remap_of_a_slice_uploads_it_whole_and_keeps_its_neighbours_gpu_bytes() {
    for another_pool in [false, true] {
        let setup = Setup::new(Ram::one(16, 11));
        setup.flush(&[Change::Given(T, 16 * P)]).unwrap();
        setup.card.borrow_mut().write(T + P, &[221; 16]);
        setup.card.borrow_mut().write(T, &[222; 16]);
        *setup.ram.borrow_mut().card_mut() = vec![shown(T + P, 15 * P, 1, P)];
        setup.flush(&[Change::Taken(T, P)]).unwrap();
        let pool = if another_pool { 2 } else { 1 };
        {
            let mut ram = setup.ram.borrow_mut();
            if another_pool {
                ram.pools.insert(2, bytes(P, 5));
            }
            ram.card_mut().insert(0, shown(T, P, pool, 0));
        }
        setup.sent();
        setup.flush(&[Change::Given(T, P)]).unwrap();
        assert_eq!(setup.sent()[0].regions, [(T, P)]);
        assert_eq!(setup.on_card(T, P), setup.ram.borrow().bytes(pool, 0, P));
        assert_eq!(setup.on_card(T + P, 16), vec![221; 16]);
    }
}

#[test]
fn destructive_binds_wait_for_copies_left_by_a_partial_batch_failure() {
    struct FailSecond(Stub);
    impl Copies for FailSecond {
        fn budget(&self) -> usize {
            P as usize
        }
        fn send(
            &mut self,
            bytes: &[u8],
            regions: &[Region],
            zeros: &[(u64, u64)],
            waits: &[(VkSemaphore, u64)],
            signal: u64,
        ) -> Result<SendResult, VkResult> {
            if signal == 2 {
                return Err(VK_ERROR_DEVICE_LOST);
            }
            self.0.send(bytes, regions, zeros, waits, signal)
        }
    }
    let (mut arena, card) = super::super::arena::tests::arena();
    let setup = Setup::new(Ram::one(2, 7));
    let feed = Feed::new(
        FailSecond(Stub(setup.card.clone())),
        Marks::default(),
        CLOCK,
    );
    arena.copies = Some(feed.point());
    arena.map(0, 65536);
    arena
        .flush(&[(0, 65536)], &|send| {
            send(&[]);
            Ok(())
        })
        .unwrap();
    let held = |then: &mut dyn FnMut(&dyn Title)| then(&*setup.ram.borrow());
    assert_eq!(
        feed.flush(
            &|| (vec![Change::Given(T, 2 * P)], arena.wait()),
            &quiet,
            &held
        ),
        Err(VK_ERROR_DEVICE_LOST)
    );
    assert_eq!(feed.wait(), Some((CLOCK, 1)));
    arena.replaced(0, 65536);
    arena
        .flush(&[(0, 65536)], &|send| {
            send(&[]);
            Ok(())
        })
        .unwrap();
    let sent = card.0.lock().unwrap();
    assert!(sent.copies.last().unwrap().1.contains(&(CLOCK, 1)));
    assert_eq!(
        sent.binds.last().unwrap().1,
        [(
            super::super::arena::tests::CLOCK,
            sent.copies.last().unwrap().2
        )]
    );
}

#[test]
fn a_real_dirty_write_between_scan_and_read_is_caught_by_the_next_flush() {
    let _serial = crate::vk::feed::watch::serial_watch_tests();
    use pengvin_linux::mem::{self, Access, Owner, Place};
    struct Live(u64);
    impl Title for Live {
        fn cpu(&self) -> Vec<View> {
            vec![shown(self.0, 2 * P, 1, 0)]
        }
        fn card(&self, at: u64, end: u64) -> Vec<View> {
            clip(&[shown(T, 2 * P, 1, 0)], at, end)
        }
        fn read(&self, _: u64, offset: u64, out: &mut [u8]) -> Result<bool, VkResult> {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    (self.0 + offset) as *const u8,
                    out.as_mut_ptr(),
                    out.len(),
                );
            }
            Ok(true)
        }
    }
    let at = mem::reserve(Place::Anywhere, (2 * P) as usize, P as usize, Owner::Title).unwrap();
    mem::commit(at, (2 * P) as usize, Access::ReadWrite).unwrap();
    let title = Live(at as u64);
    let card = Rc::new(RefCell::new(Card {
        budget: P as usize,
        ..Card::default()
    }));
    let feed = Feed::new(Stub(card.clone()), Dirty::new(Faults::Afforded), CLOCK);
    let held = |then: &mut dyn FnMut(&dyn Title)| then(&title);
    feed.flush(&|| (vec![Change::Given(T, 2 * P)], None), &quiet, &held)
        .unwrap();
    unsafe {
        std::ptr::write_volatile(at as *mut u8, 3);
    }
    let calls = Cell::new(0);
    let held = |then: &mut dyn FnMut(&dyn Title)| {
        if calls.get() == 1 {
            unsafe {
                std::ptr::write_volatile((at + P as usize) as *mut u8, 7);
            }
        }
        calls.set(calls.get() + 1);
        then(&title);
    };
    feed.flush(&|| (Vec::new(), None), &quiet, &held).unwrap();
    assert_eq!(card.borrow().bytes(T, 1), [3]);
    assert_eq!(card.borrow().bytes(T + P, 1), [0]);
    let held = |then: &mut dyn FnMut(&dyn Title)| then(&title);
    feed.flush(&|| (Vec::new(), None), &quiet, &held).unwrap();
    assert_eq!(card.borrow().bytes(T + P, 1), [7]);
    mem::release(at).unwrap();
}

#[test]
fn a_full_ring_waits_for_the_oldest_copy_before_reusing_its_bytes() {
    let mut ring = Ring::new(super::card::STAGING);
    let chunk = super::card::BUDGET as u64;
    for value in 1..=4 {
        let at = ring.room(chunk).unwrap();
        ring.taken(value, at, chunk);
    }
    assert_eq!(ring.room(chunk), None);
    assert_eq!(ring.oldest(), Some(1));
    ring.settle(1);
    assert_eq!(ring.room(chunk), Some(0));
    ring.taken(5, 0, chunk);
    assert_eq!(ring.room(chunk), None);
    assert_eq!(ring.oldest(), Some(2));
    ring.settle(5);
    assert_eq!(ring.room(super::card::STAGING), Some(0));
}

#[test]
fn claim_retries_the_final_compare_then_releases_the_shadow_and_watch() {
    let setup = Setup::new(Ram::one(3, 0));
    setup.flush(&[Change::Given(T, 2 * P)]).unwrap();
    setup.sent();
    setup.marks.calls.borrow_mut().clear();
    setup.card.borrow_mut().write(T, &[0xaa; 160]);
    setup.card.borrow_mut().write(T + P, &[0xbb; 64]);
    setup.card.borrow_mut().write(T + 2 * P, &[0xcc; 64]);
    let mut expected = vec![0xaa; 160];
    for offset in (0..160).step_by(8) {
        expected[offset..offset + 4].fill(0xff);
        setup.ram.borrow_mut().write(1, offset as u64, &[0xff; 4]);
    }
    setup.feed.claim(T, T + 3 * P);
    setup.feed.claim(T + P, T + 3 * P);
    setup.card.borrow_mut().refuse = Some(VK_ERROR_DEVICE_LOST);
    assert_eq!(setup.flush(&[]), Err(VK_ERROR_DEVICE_LOST));
    assert_eq!(setup.feed.shadowed().0, [(T, T + 2 * P)]);
    assert_eq!(setup.feed.counts().2.compared, 0);

    setup.card.borrow_mut().refuse = None;
    setup.flush(&[]).unwrap();
    assert_eq!(setup.on_card(T, 160), expected);
    assert_eq!(setup.on_card(T + P, 64), [0xbb; 64], "clean shadow");
    assert_eq!(setup.on_card(T + 2 * P, 64), [0xcc; 64], "never shadowed");
    assert_eq!(setup.feed.counts().2.bytes, 2 * P + 80);
    assert_eq!(setup.feed.counts().2.compared, 2);
    assert!(setup.feed.shadowed().0.is_empty());
    setup.cpu_writes(T + 8, &[0x88]);
    setup.marks.blind();
    assert_eq!(setup.flush(&[]), Ok(Some((CLOCK, 2))));
    assert_eq!(setup.on_card(T + 8, 1), [0xff]);
    assert!(setup.marks.calls.borrow().is_empty());
}

#[test]
fn the_watch_receives_only_the_unclaimed_parts_of_each_view() {
    let mut ram = Ram::one(5, 0);
    ram.cpu_generation = Some((1, 0));
    let setup = Setup::new(ram);
    setup.flush(&[Change::Given(T + P, 4 * P)]).unwrap();
    setup.cpu_writes(T + P, &[1]);
    setup.flush(&[Change::Given(T, P)]).unwrap();
    assert_eq!(setup.ram.borrow().read_bytes.get(), 6 * P as usize);
    setup.feed.claim(T + P, T + 2 * P);
    setup.feed.claim(T + 3 * P, T + 4 * P);
    setup.marks.calls.borrow_mut().clear();
    setup.marks.blind();
    setup.flush(&[]).unwrap();
    let remaining = [(T, T + P), (T + 2 * P, T + 3 * P), (T + 4 * P, T + 5 * P)];
    assert_eq!(*setup.marks.calls.borrow(), remaining);
    assert_eq!(setup.feed.shadowed().0, remaining);
    setup.ram.borrow_mut().write(1, 4 * P + 31, &[9]);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.on_card(T + 4 * P + 31, 1), [9]);
    assert_eq!(setup.ram.borrow().mapped_reads.get(), 1);
    assert_eq!(
        setup.feed.counts().2.unwatched_preads,
        4,
        "1 batched pread on the contiguous handoff flush + 3 disjoint preads after"
    );
}

#[test]
fn announcements_read_current_pool_bytes_across_views_and_keep_the_gaps() {
    let mut ram = Ram::one(2, 0);
    ram.pools.insert(2, bytes(P, 5));
    ram.card = vec![shown(T, P, 1, P), shown(T + P, P, 2, 0)];
    let setup = Setup::new(ram);
    setup.feed.claim(T, T + 2 * P);
    setup.feed.announce(T + P, T + P + 4);
    setup.feed.announce(T + P - 3, T + P + 2);
    setup.feed.announce(T + P + 4, T + P + 5);
    setup.feed.announce(T + P + 7, T + P + 8);
    setup.card.borrow_mut().write(T + P - 4, &[0xcc; 13]);
    setup.ram.borrow_mut().write(1, 2 * P - 3, &[1, 2, 3]);
    setup
        .ram
        .borrow_mut()
        .write(2, 0, &[4, 5, 6, 7, 8, 9, 10, 11]);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.sent()[0].regions, [(T + P - 3, 8), (T + P + 7, 1)]);
    assert_eq!(
        setup.on_card(T + P - 4, 13),
        [0xcc, 1, 2, 3, 4, 5, 6, 7, 8, 0xcc, 0xcc, 11, 0xcc]
    );
    assert_eq!(setup.feed.counts().2.bytes, 9);
}

#[test]
fn a_claimed_page_is_initialized_once_per_backing_without_a_shadow() {
    let setup = Setup::new(Ram::one(1, 5));
    setup.feed.claim(T, T + P);
    let given = Change::Given(T, P);
    for change in [given, Change::Fresh(T, P)] {
        setup.feed.announce(T + 3, T + 8);
        setup.flush(&[change, given]).unwrap();
        assert_eq!(setup.sent()[0].regions, [(T, P)]);
        assert_eq!(setup.on_card(T, P), setup.in_ram(T, P));
        assert_eq!(setup.feed.shadowed().0, []);
        assert_eq!(setup.feed.counts().1, 0);
        setup.card.borrow_mut().write(T, &[0xaa; 7]);
        setup.flush(&[given]).unwrap();
        assert!(setup.sent().is_empty());
        assert_eq!(setup.on_card(T, 7), [0xaa; 7]);
    }
    assert_eq!(setup.feed.counts().2.bytes, 2 * P);
    assert_eq!(setup.feed.counts().2.whole, 2);
}

#[test]
fn wait_and_send_error_retry_only_unsent_bytes_and_keep_concurrent_announcements() {
    for interruption in [Ok(SendResult::Wait(CLOCK, 1)), Err(VK_ERROR_DEVICE_LOST)] {
        let setup = Setup::with_budget(Ram::one(3, 9), P as usize);
        setup.feed.claim(T, T + 3 * P);
        setup.feed.announce(T + 1, T + 3 * P - 1);
        setup.card.borrow_mut().interrupt = Some((2, interruption));
        let held = |then: &mut dyn FnMut(&dyn Title)| then(&*setup.ram.borrow());
        let lanes = || {
            assert!(setup.feed.is_locked());
            assert!(setup.feed.announced.try_lock().is_ok());
            setup.feed.announce(T + 3, T + 4);
            Ok(LANES.to_vec())
        };
        let flushed = setup.feed.flush(&|| (vec![], Some(BIND)), &lanes, &held);
        assert_eq!(flushed, interruption.map(|_| Flushed::Wait(CLOCK, 1)));
        assert_eq!(
            setup.sent(),
            [Sent {
                regions: vec![(T + 1, P - 1)],
                waits: [&[BIND][..], &LANES].concat(),
                signal: 1,
            }]
        );
        let counts = setup.feed.counts().2;
        assert_eq!((counts.copies, counts.bytes), (1, P - 1));
        setup.card.borrow_mut().write(T + 4, &[77]);
        setup.ram.borrow_mut().write(1, 3, &[99]);
        setup.ram.borrow_mut().write(1, P + 1, &[55]);
        *setup.lanes.borrow_mut() = Ok(LANES.to_vec());
        assert_eq!(setup.flush(&[]), Ok(Some((CLOCK, 4))));
        let sent = setup.sent();
        let regions: Vec<_> = sent
            .iter()
            .flat_map(|s| s.regions.iter().copied())
            .collect();
        assert_eq!(regions, [(T + 3, 1), (T + P, P), (T + 2 * P, P - 1)]);
        for s in sent {
            assert_eq!(
                s.waits,
                [&[BIND][..], &LANES, &[(CLOCK, s.signal - 1)]].concat()
            );
        }
        assert_eq!(setup.on_card(T + 3, 2), [99, 77]);
        assert_eq!(
            setup.on_card(T + P, 2 * P - 1),
            setup.in_ram(T + P, 2 * P - 1)
        );
        let counts = setup.feed.counts().2;
        assert_eq!((counts.copies, counts.bytes), (4, 3 * P - 1));
        setup.flush(&[]).unwrap();
        assert!(setup.sent().is_empty());
    }
}

#[test]
fn taken_subtracts_only_its_pages_from_both_retried_and_new_announcements() {
    let setup = Setup::new(Ram::one(3, 5));
    setup.feed.claim(T, T + 3 * P);
    setup.feed.announce(T + P - 3, T + 2 * P + 5);
    setup.ram.borrow_mut().fail_read = true;
    assert_eq!(setup.flush(&[]), Err(VK_ERROR_MEMORY_MAP_FAILED));
    setup.ram.borrow_mut().fail_read = false;
    setup.feed.announce(T + P + 2, T + P + 4);
    setup.card.borrow_mut().write(T + P, &[99; 8]);
    setup.flush(&[Change::Taken(T + P, P)]).unwrap();
    assert_eq!(setup.sent()[0].regions, [(T + P - 3, 3), (T + 2 * P, 5)]);
    assert_eq!(setup.on_card(T + P, 8), [99; 8]);
}

#[test]
fn an_unmapped_hole_in_an_announcement_is_skipped_and_forgotten() {
    let setup = Setup::new(Ram::one(3, 5));
    setup.ram.borrow_mut().card = vec![shown(T, P, 1, 0), shown(T + 2 * P, P, 1, 2 * P)];
    setup.feed.announce(T + P - 1, T + 2 * P + 1);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.sent()[0].regions, [(T + P - 1, 1), (T + 2 * P, 1)]);
    *setup.ram.borrow_mut().card_mut() = vec![shown(T, 3 * P, 1, 0)];
    setup.flush(&[]).unwrap();
    assert!(setup.sent().is_empty());
}

#[test]
fn announcements_merge_with_watched_changes_and_keep_the_shadow_current() {
    let setup = Setup::new(Ram::one(1, 0));
    setup.flush(&[Change::Given(T, P)]).unwrap();
    setup.sent();
    setup.cpu_writes(T + 3, &[4, 5]);
    setup.feed.announce(T + 4, T + 9);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.sent()[0].regions, [(T, 9)]);
    setup.ram.borrow_mut().write(1, 4, &[8]);
    setup.feed.announce(T + 4, T + 5);
    setup.flush(&[]).unwrap();
    setup.cpu_writes(T + 4, &[5]);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.on_card(T + 3, 2), [4, 5]);
}

const ALIAS: u64 = T + (1 << 24);

fn aliased(pages: u64) -> Ram {
    let mut ram = Ram::one(pages, 7);
    ram.card.push(shown(ALIAS, pages * P, 1, 0));
    ram
}

#[test]
fn staging_uses_the_pool_that_joined_the_piece_after_planning() {
    for unmap in [false, true] {
        let mut ram = Ram::one(1, 0);
        ram.pools.insert(2, vec![0; P as usize]);
        ram.cpu.push(shown(ALIAS, P, 2, 0));
        ram.card = ram.cpu.clone();
        ram.pieces = vec![(T, T + P, 1), (ALIAS, ALIAS + P, 2)];
        let setup = Setup::new(ram);
        setup.flush(&[Change::Given(T, P), Change::Given(ALIAS, P)]).unwrap();
        setup.cpu_writes(T, &[0x22; 4]);
        setup.ram.borrow_mut().write(2, 0, &[0x11; 4]);
        setup.marks.wrote(ALIAS, 4);
        let planned = Cell::new(false);
        let held = |then: &mut dyn FnMut(&dyn Title)| {
            then(&*setup.ram.borrow());
            if !planned.replace(true) {
                let mut ram = setup.ram.borrow_mut();
                if unmap {
                    ram.card_mut().remove(0);
                    ram.pieces.remove(0);
                    ram.pools.remove(&1);
                } else {
                    ram.card_mut()[0] = shown(T, P, 2, 0);
                    ram.pieces[0].2 = 2;
                }
            }
        };
        setup.feed.flush(&|| (vec![], None), &quiet, &held).unwrap();
        {
            let inner = setup.feed.inner();
            assert_eq!(&inner.pages.shadows.get(ALIAS).unwrap()[..4], &[0x11; 4]);
            assert_eq!(inner.pages.counts.unread, 0);
        }
        setup.ram.borrow_mut().write(2, 0, &[0x33; 4]);
        setup.feed.announce(T, T + 4);
        setup.flush(&[]).unwrap();
        assert_eq!(setup.ram.borrow().card_scans.get(), 2);
        assert_eq!(setup.on_card(T, 4), if unmap { [0; 4] } else { [0x33; 4] });
    }
}

#[test]
fn addresses_that_show_one_pool_page_hold_one_shadow() {
    let setup = Setup::new(aliased(4));
    setup
        .flush(&[Change::Given(T, 4 * P), Change::Given(ALIAS, 4 * P)])
        .unwrap();
    assert_eq!(setup.feed.counts().0, 8, "a shadow at each address");
    assert_eq!(
        setup.feed.shadow_held(),
        4 * P,
        "one copy for each pool page"
    );
    assert_eq!(setup.on_card(T, 4 * P), setup.in_ram(T, 4 * P));
    assert_eq!(setup.on_card(ALIAS, 4 * P), setup.in_ram(T, 4 * P));
}

#[test]
fn an_address_given_later_shares_the_shadow_the_first_one_holds() {
    let setup = Setup::new(aliased(2));
    setup.flush(&[Change::Given(T, 2 * P)]).unwrap();
    setup.cpu_writes(T + P + 9, &[41; 3]);
    setup.flush(&[]).unwrap();
    assert_eq!(
        (setup.feed.counts().0, setup.feed.shadow_held()),
        (2, 2 * P)
    );
    setup.flush(&[Change::Given(ALIAS, 2 * P)]).unwrap();
    assert_eq!(
        (setup.feed.counts().0, setup.feed.shadow_held()),
        (4, 2 * P)
    );
    assert_eq!(setup.on_card(ALIAS, 2 * P), setup.in_ram(T, 2 * P));
}

#[test]
fn a_cpu_write_to_a_shared_page_goes_to_each_address_and_leaves_one_shadow() {
    let setup = Setup::new(aliased(1));
    setup
        .flush(&[Change::Given(T, P), Change::Given(ALIAS, P)])
        .unwrap();
    setup.sent();
    setup.cpu_writes(T + 31, &[219; 8]);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.sent()[0].regions, [(T + 28, 12), (ALIAS + 28, 12)]);
    assert_eq!(setup.feed.shadow_held(), P);
    assert_eq!(setup.on_card(ALIAS, P), setup.in_ram(T, P));
}

#[test]
fn what_the_card_wrote_at_one_address_of_a_shared_page_stays_there_alone() {
    let setup = Setup::new(aliased(1));
    setup
        .flush(&[Change::Given(T, P), Change::Given(ALIAS, P)])
        .unwrap();
    setup.card.borrow_mut().write(ALIAS + 100, &[5; 4]);
    setup.cpu_writes(T + 31, &[219; 8]);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.on_card(ALIAS + 100, 4), [5; 4]);
    assert_eq!(setup.on_card(ALIAS + 31, 8), [219; 8]);
    assert_eq!(setup.on_card(T, P), setup.in_ram(T, P));
    assert_eq!(setup.feed.shadow_held(), P);
}

#[test]
fn what_the_card_wrote_through_one_address_of_a_piece_is_not_sent_back_through_another() {
    #[derive(Clone, Copy)]
    enum Case {
        Shadowed,
        Claimed,
        PartlyShownAlias,
        SecondViewOnAlias,
        PartlyShownWriter,
    }
    let cases = [
        ("shadowed", Case::Shadowed, ALIAS, 64),
        ("claimed", Case::Claimed, ALIAS, 64),
        ("partly shown alias", Case::PartlyShownAlias, T, 64),
        ("second view on alias", Case::SecondViewOnAlias, T, P / 2 + 64),
        ("partly shown writer", Case::PartlyShownWriter, T, 64),
    ];
    for (name, case, writer, at) in cases {
        let mut ram = Ram::one(1, 5);
        ram.card.push(shown(ALIAS, P, 1, 0));
        ram.pieces = vec![(T, T + P, 1), (ALIAS, ALIAS + P, 1)];
        let setup = Setup::new(ram);
        if matches!(case, Case::Claimed) {
            setup.feed.claim(ALIAS, ALIAS + P);
        }
        setup
            .flush(&[Change::Given(T, P), Change::Given(ALIAS, P)])
            .unwrap();
        match case {
            Case::PartlyShownAlias => {
                setup.ram.borrow_mut().card_mut()[1].end = ALIAS + P / 2;
                setup.flush(&[Change::Taken(ALIAS + P / 2, P / 2)]).unwrap();
            }
            Case::SecondViewOnAlias => {
                let q = P / 4;
                {
                    let mut ram = setup.ram.borrow_mut();
                    let card = ram.card_mut();
                    card[1].end = ALIAS + q;
                    card.push(shown(ALIAS + P / 2, P / 2, 1, P / 2));
                }
                setup.flush(&[Change::Taken(ALIAS + q, q)]).unwrap();
            }
            Case::PartlyShownWriter => {
                setup.ram.borrow_mut().card_mut()[0].end = T + P / 2;
                setup.flush(&[Change::Taken(T + P / 2, P / 2)]).unwrap();
            }
            Case::Shadowed | Case::Claimed => {}
        }
        setup.card_wrote(writer + at, &[1, 2, 3, 4]).unwrap();

        setup.sent();
        setup.card.borrow_mut().write(T + at, &[9; 4]);
        setup.cpu_writes(T + 8, &[3]);
        setup.flush(&[]).unwrap();
        let regions: Vec<_> = setup.sent().into_iter().flat_map(|s| s.regions).collect();
        assert_eq!(regions, [(T + 8, 4)], "{name}: regions");
        assert_eq!(setup.on_card(T + at, 4), [9; 4], "{name}: card bytes");
    }
}

#[test]
fn card_bytes_do_not_reach_the_unshown_half_of_a_partly_shown_alias() {
    let mut ram = Ram::one(1, 5);
    ram.pools.insert(2, vec![0x77; P as usize]);
    ram.card.push(shown(ALIAS, P / 2, 1, 0));
    ram.card.push(shown(ALIAS + P / 2, P / 2, 2, P / 2));
    ram.cpu.push(shown(ALIAS, P / 2, 1, 0));
    ram.cpu.push(shown(ALIAS + P / 2, P / 2, 2, P / 2));
    ram.pieces = vec![
        (T, T + P, 1),
        (ALIAS, ALIAS + P / 2, 1),
        (ALIAS + P / 2, ALIAS + P, 2),
    ];
    let setup = Setup::new(ram);
    setup
        .flush(&[Change::Given(T, P), Change::Given(ALIAS, P)])
        .unwrap();
    setup.sent();

    // Straddle the half-page boundary: `[P/2 - 2, P/2)` is pool 1, `[P/2, P/2 + 2)` is pool 2.
    setup.card_wrote(T + P / 2 - 2, &[1, 2, 3, 4]).unwrap();
    assert_eq!(setup.ram.borrow().card_scans.get(), 1);
    setup.sent();

    let at = ALIAS + P / 2;
    setup.ram.borrow_mut().write(2, P / 2, &[3, 4]);
    setup.marks.wrote(at, 2);
    setup.flush(&[]).unwrap();
    let regions: Vec<_> = setup.sent().into_iter().flat_map(|s| s.regions).collect();
    assert_eq!(regions, [(at, 4)], "the write to pool 2 is sent");
}

#[test]
fn card_wrote_rechecks_the_first_view_after_a_remap() {
    for unknown in [false, true] {
        let mut ram = Ram::one(1, 5);
        ram.pools.insert(2, vec![0; P as usize]);
        let setup = Setup::new(ram);
        setup.flush(&[Change::Given(T, P)]).unwrap();
        let at = P / 2 + 1;
        let before = setup.in_ram(T + at, 1)[0];
        {
            let mut ram = setup.ram.borrow_mut();
            *ram.card_mut() = vec![shown(T, P / 2, 2, 0), shown(T + P / 2, P / 2, 1, P / 2)];
            ram.unknown_generation = unknown;
        }

        setup.card_wrote(T + at, &[!before]).unwrap();
        assert_eq!(setup.in_ram(T + at, 1), [!before]);
        let byte = setup.feed.inner().pages.shadows.get(T).unwrap()[at as usize];
        assert_eq!(byte, before, "unknown={unknown}");

        setup.card_wrote(T + at + 1, &[2]).unwrap();
        assert_eq!(setup.ram.borrow().card_scans.get(), if unknown { 3 } else { 2 });
    }
}

#[test]
fn card_wrote_leaves_pages_whose_first_view_is_another_pool_alone() {
    for (name, on_alias) in [("alias", true), ("writer", false)] {
        let mut ram = Ram::default();
        ram.pools.insert(1, bytes(P, 5));
        ram.pools.insert(2, vec![0x77; 2 * P as usize]);
        let split = if on_alias { ALIAS } else { T };
        let (first_pool, second_pool) = if on_alias { (2, 1) } else { (1, 2) };
        if on_alias {
            ram.card.push(shown(T, P, 1, 0));
            ram.cpu.push(shown(T, P, 1, 0));
            ram.pieces = vec![(T, T + P, 1), (ALIAS, ALIAS + P, 1)];
        }
        ram.card.push(shown(split, P / 2, first_pool, 0));
        ram.card.push(shown(split + P / 2, P / 2, second_pool, P / 2));
        ram.cpu.push(shown(split, P / 2, first_pool, 0));
        ram.cpu.push(shown(split + P / 2, P / 2, second_pool, P / 2));
        let setup = Setup::new(ram);
        setup.flush(&[Change::Given(split, P)]).unwrap();
        if on_alias {
            setup.flush(&[Change::Given(T, P)]).unwrap();
        }
        setup.sent();

        setup.card_wrote(T + P / 2 + 64, &[1, 2, 3, 4]).unwrap();
        setup.sent();

        setup.ram.borrow_mut().write(first_pool, 8, &[3]);
        setup.marks.wrote(split + 8, 1);
        setup.flush(&[]).unwrap();
        let regions: Vec<_> = setup.sent().into_iter().flat_map(|s| s.regions).collect();
        assert_eq!(regions, [(split + 8, 4)], "{name}: regions");
    }
}

#[test]
fn an_address_whose_copy_the_card_refused_keeps_its_own_shadow_until_it_is_sent() {
    let setup = Setup::with_budget(aliased(1), P as usize);
    setup
        .flush(&[Change::Given(T, P), Change::Given(ALIAS, P)])
        .unwrap();
    assert_eq!(setup.sent().len(), 2, "a copy for each address");
    let was = setup.in_ram(T, P);
    let turned: Vec<u8> = was.iter().map(|byte| !byte).collect();
    setup.cpu_writes(T, &turned);
    setup.card.borrow_mut().interrupt = Some((4, Err(VK_ERROR_DEVICE_LOST)));
    assert_eq!(setup.flush(&[]), Err(VK_ERROR_DEVICE_LOST));
    assert_eq!(setup.on_card(T, P), turned);
    assert_eq!(setup.on_card(ALIAS, P), was);
    assert_eq!(
        setup.feed.shadow_held(),
        2 * P,
        "each address holds what it was sent"
    );
    setup.sent();
    setup.flush(&[]).unwrap();
    assert_eq!(
        setup.sent()[0].regions,
        [(ALIAS, P)],
        "only what was not sent"
    );
    assert_eq!(setup.on_card(ALIAS, P), turned);
    assert_eq!(setup.feed.shadow_held(), P);
}

#[test]
fn a_wait_keeps_the_unsent_address_on_its_old_shadow_until_retry() {
    let setup = Setup::with_budget(aliased(1), P as usize);
    setup
        .flush(&[Change::Given(T, P), Change::Given(ALIAS, P)])
        .unwrap();
    setup.sent();
    setup.cpu_writes(T + 35, &[99]);
    setup.cpu_writes(T + P / 2, &[99; P as usize / 2]);
    setup.card.borrow_mut().interrupt = Some((4, Ok(SendResult::Wait(CLOCK, 1))));
    let held = |then: &mut dyn FnMut(&dyn Title)| then(&*setup.ram.borrow());
    let flushed = setup.feed.flush(&|| (vec![], None), &quiet, &held);
    assert_eq!(flushed, Ok(Flushed::Wait(CLOCK, 1)));
    {
        let inner = setup.feed.inner();
        for page in [T, ALIAS] {
            let shadow = inner.pages.shadows.get(page).unwrap();
            assert_eq!(shadow[35], setup.on_card(page + 35, 1)[0]);
        }
    }
    setup.sent();
    setup.flush(&[]).unwrap();
    assert_eq!(setup.ram.borrow().card_scans.get(), 2);
    assert_eq!(setup.sent()[0].regions, [(ALIAS + 32, 4), (ALIAS + P / 2, P / 2)]);
    assert_eq!(setup.feed.shadow_held(), P);
}

#[test]
fn addresses_sent_other_bytes_between_two_reads_are_each_compared_with_their_own() {
    let setup = Setup::new(aliased(1));
    setup.ram.borrow().racing.set(Some(100));
    setup
        .flush(&[Change::Given(T, P), Change::Given(ALIAS, P)])
        .unwrap();
    assert_eq!(setup.on_card(T, 1), [100]);
    assert_eq!(setup.on_card(ALIAS, 1), [101]);
    assert_eq!(setup.feed.shadow_held(), 2 * P);
    setup.sent();
    setup.ram.borrow().racing.set(None);
    setup.cpu_writes(T, &[101]);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.sent()[0].regions, [(T, 4)]);
    assert_eq!(setup.on_card(T, P), setup.in_ram(T, P));
    assert_eq!(setup.on_card(ALIAS, P), setup.in_ram(T, P));
    assert_eq!(setup.feed.shadow_held(), P);
}

#[test]
fn a_shared_shadow_is_held_until_the_last_address_is_taken() {
    let setup = Setup::new(aliased(2));
    setup
        .flush(&[Change::Given(T, 2 * P), Change::Given(ALIAS, 2 * P)])
        .unwrap();
    setup.flush(&[Change::Taken(T, 2 * P)]).unwrap();
    assert_eq!(
        (setup.feed.counts().0, setup.feed.shadow_held()),
        (2, 2 * P)
    );
    setup.cpu_writes(T + 5, &[77; 2]);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.on_card(ALIAS, 2 * P), setup.in_ram(T, 2 * P));
    setup.flush(&[Change::Taken(ALIAS, 2 * P)]).unwrap();
    assert_eq!((setup.feed.counts().0, setup.feed.shadow_held()), (0, 0));
}

#[test]
fn joined_alias_inherits_shadow_and_is_not_sent_whole() {
    let alias = T + 16 * P;
    let mut ram = Ram::default();
    ram.pools.insert(1, bytes(2 * P, 41));
    ram.cpu.push(shown(T, 2 * P, 1, 0));
    ram.card.push(shown(T, 2 * P, 1, 0));
    let setup = Setup::new(ram);
    setup.flush(&[Change::Given(T, 2 * P)]).unwrap();
    assert_eq!(setup.sent().len(), 1);

    setup.ram.borrow_mut().card_mut().push(shown(alias, 2 * P, 1, 0));
    setup
        .flush(&[
            Change::Fresh(alias, 2 * P),
            Change::Joined {
                at: alias,
                from: T,
                len: 2 * P,
            },
            Change::Given(alias, 2 * P),
        ])
        .unwrap();
    assert!(setup.sent().is_empty(), "joined alias must not send whole");
    assert_eq!(setup.feed.counts().0, 4, "both addresses hold shadows");
    assert_eq!(setup.feed.shadow_held(), 2 * P, "shared shadow uses one copy");
    assert_eq!(setup.feed.counts().1, 0, "no pages owed whole");
}

#[test]
fn joining_a_claimed_initialized_page_sends_nothing_and_the_cpu_s_later_writes_there_are_sent() {
    let setup = Setup::new(Ram::one(1, 5));
    setup.feed.claim(T, T + P);
    setup.flush(&[Change::Given(T, P)]).unwrap();
    setup.sent();
    assert!(setup.feed.shadowed().0.is_empty());

    let alias = T + 16 * P;
    setup.ram.borrow_mut().card_mut().push(shown(alias, P, 1, 0));
    setup.ram.borrow_mut().cpu.push(shown(alias, P, 1, 0));
    setup
        .flush(&[
            Change::Joined {
                at: alias,
                from: T,
                len: P,
            },
            Change::Given(alias, P),
        ])
        .unwrap();
    assert!(setup.sent().is_empty(), "joining sends nothing whole");
    assert_eq!(setup.feed.counts().1, 0, "no page owed whole");
    assert_eq!(setup.feed.shadowed().0, [(alias, alias + P)]);

    setup.ram.borrow_mut().write(1, 5, &[3; 6]);
    setup.marks.wrote(alias + 5, 6);
    setup.flush(&[]).unwrap();
    let regions: Vec<_> = setup.sent().into_iter().flat_map(|s| s.regions).collect();
    assert_eq!(regions, [(alias + 4, 8)]);
}

#[test]
fn an_address_joining_a_piece_its_source_left_in_the_same_flush_is_sent_only_the_cpu_s_write() {
    let setup = Setup::new(Ram::one(1, 5));
    setup.flush(&[Change::Given(T, P)]).unwrap();
    setup.sent();

    let alias = T + 16 * P;
    *setup.ram.borrow_mut().card_mut() = vec![shown(alias, P, 1, 0)];
    setup.ram.borrow_mut().write(1, 5, &[3; 6]);
    setup.marks.wrote(T + 5, 6);
    setup
        .flush(&[
            Change::Taken(T, P),
            Change::Joined {
                at: alias,
                from: T,
                len: P,
            },
            Change::Given(alias, P),
        ])
        .unwrap();
    let regions: Vec<_> = setup.sent().into_iter().flat_map(|s| s.regions).collect();
    assert_eq!(regions, [(alias + 4, 8)]);
    assert_eq!(setup.feed.shadowed().0, [(alias, alias + P)]);
    assert_eq!(
        setup.feed.shadow_held(),
        P,
        "the source's old copy is let go"
    );
}

#[test]
fn an_address_joining_a_claimed_page_its_source_left_in_the_same_flush_sends_nothing() {
    let setup = Setup::new(Ram::one(1, 5));
    setup.feed.claim(T, T + P);
    setup.flush(&[Change::Given(T, P)]).unwrap();
    setup.sent();

    let alias = T + 16 * P;
    *setup.ram.borrow_mut().card_mut() = vec![shown(alias, P, 1, 0)];
    setup.ram.borrow_mut().cpu.push(shown(alias, P, 1, 0));
    setup
        .flush(&[
            Change::Taken(T, P),
            Change::Joined {
                at: alias,
                from: T,
                len: P,
            },
            Change::Given(alias, P),
        ])
        .unwrap();
    assert_eq!(setup.sent(), []);

    setup.ram.borrow_mut().write(1, 5, &[3; 6]);
    setup.marks.wrote(alias + 5, 6);
    setup.flush(&[]).unwrap();
    let regions: Vec<_> = setup.sent().into_iter().flat_map(|s| s.regions).collect();
    assert_eq!(regions, [(alias + 4, 8)]);
}

#[test]
fn a_cpu_write_made_before_an_address_joins_a_claimed_page_is_sent() {
    let setup = Setup::new(Ram::one(1, 5));
    setup.feed.claim(T, T + P);
    setup.flush(&[Change::Given(T, P)]).unwrap();
    setup.sent();

    let alias = T + 16 * P;
    setup.ram.borrow_mut().card_mut().push(shown(alias, P, 1, 0));
    setup.ram.borrow_mut().cpu.push(shown(alias, P, 1, 0));
    setup.ram.borrow_mut().write(1, 5, &[3; 6]);
    setup.marks.wrote(alias + 5, 6);
    setup
        .flush(&[
            Change::Joined {
                at: alias,
                from: T,
                len: P,
            },
            Change::Given(alias, P),
        ])
        .unwrap();
    let regions: Vec<_> = setup.sent().into_iter().flat_map(|s| s.regions).collect();
    assert_eq!(regions, [(alias, P)]);
    assert_eq!(setup.on_card(alias + 5, 6), [3; 6]);
}

#[test]
fn addresses_on_one_piece_are_sent_once_and_addresses_on_their_own_pieces_each() {
    let alias = T + 16 * P;
    let cases = [
        ("one piece", [1, 1], &[T][..]),
        ("own pieces", [1, 2], &[T, alias]),
    ];
    for (case, pieces, to) in cases {
        let mut ram = Ram::one(1, 5);
        ram.card.push(shown(alias, P, 1, 0));
        ram.pieces = vec![(T, T + P, pieces[0]), (alias, alias + P, pieces[1])];
        let setup = Setup::new(ram);
        let sent = || -> Vec<_> { setup.sent().into_iter().flat_map(|s| s.regions).collect() };

        setup
            .flush(&[Change::Given(T, P), Change::Given(alias, P)])
            .unwrap();
        let whole: Vec<_> = to.iter().map(|&at| (at, P)).collect();
        assert_eq!(sent(), whole, "{case}: given");
        setup.flush(&[]).unwrap();
        assert_eq!(sent(), [], "{case}: nothing written");

        setup.cpu_writes(T + 5, &[3; 6]);
        setup.flush(&[]).unwrap();
        let written: Vec<_> = to.iter().map(|&at| (at + 4, 8)).collect();
        assert_eq!(sent(), written, "{case}: the cpu's write");
    }
}

fn unwritten(pages: u64) -> Ram {
    let mut ram = Ram::default();
    ram.pools.insert(1, vec![0; (pages * P) as usize]);
    ram.cpu.push(shown(T, pages * P, 1, 0));
    ram.card.push(shown(T, pages * P, 1, 0));
    ram
}

#[test]
fn pages_of_zeros_are_sent_whole_over_what_the_piece_held_and_hold_no_shadow_copy() {
    let setup = Setup::new(unwritten(4));
    setup.card.borrow_mut().write(T + P + 17, &[0xee; 40]);
    setup.flush(&[Change::Given(T, 4 * P)]).unwrap();
    assert_eq!(setup.sent()[0].regions, [(T, 4 * P)], "zeros go whole");
    assert_eq!(setup.on_card(T, 4 * P), vec![0; 4 * P as usize]);
    assert_eq!(setup.feed.counts().0, 4, "each page has a shadow");
    assert_eq!(setup.feed.shadow_held(), 0, "of zeros, which hold no copy");
}

#[test]
fn the_cpu_s_first_write_to_a_page_of_zeros_sends_the_words_it_changed_and_takes_a_copy() {
    let setup = Setup::new(unwritten(2));
    setup.flush(&[Change::Given(T, 2 * P)]).unwrap();
    setup.sent();
    setup.card.borrow_mut().write(T + P + 300, &[9; 4]);
    setup.cpu_writes(T + P + 5, &[3; 6]);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.sent()[0].regions, [(T + P + 4, 8)]);
    assert_eq!(
        setup.on_card(T + P + 300, 4),
        [9; 4],
        "the card's bytes stay"
    );
    assert_eq!(setup.on_card(T + P + 5, 6), [3; 6]);
    assert_eq!(setup.feed.shadow_held(), P);
}

#[test]
fn a_page_the_cpu_writes_back_to_zeros_is_sent_them_and_lets_its_copy_go() {
    let setup = Setup::new(unwritten(1));
    setup.flush(&[Change::Given(T, P)]).unwrap();
    setup.cpu_writes(T + 40, &[8; 16]);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.feed.shadow_held(), P);
    setup.sent();
    setup.cpu_writes(T + 40, &[0; 16]);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.sent()[0].regions, [(T + 40, 16)]);
    assert_eq!(setup.on_card(T, P), vec![0; P as usize]);
    assert_eq!((setup.feed.counts().0, setup.feed.shadow_held()), (1, 0));
}

#[test]
fn a_value_the_card_wrote_into_a_page_of_zeros_is_not_sent_back() {
    let setup = Setup::new(unwritten(1));
    setup.flush(&[Change::Given(T, P)]).unwrap();
    setup.sent();
    assert_eq!(setup.card_wrote(T + 64, &[1, 2, 3, 4]), Ok(4));
    setup.card.borrow_mut().write(T + 64, &[1, 2, 3, 4]);
    setup.cpu_writes(T + 8, &[5]);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.sent()[0].regions, [(T + 8, 4)]);
    assert_eq!(setup.on_card(T, P), setup.in_ram(T, P));
    assert_eq!(setup.feed.shadow_held(), P);
}

#[test]
fn an_address_joining_a_holder_that_moves_to_another_pool_in_the_same_bind_is_sent_whole() {
    let (d, f, b) = (T, T + 16 * P, T + 32 * P);
    let mut ram = Ram::default();
    ram.pools.insert(1, vec![0x11; P as usize]);
    ram.pools.insert(2, vec![0x22; P as usize]);
    ram.card = vec![shown(d, P, 1, 0), shown(f, P, 2, 0)];
    ram.cpu = vec![shown(b, P, 1, 0)];
    let setup = Setup::new(ram);
    setup
        .flush(&[Change::Given(d, P), Change::Given(f, P)])
        .unwrap();
    setup.sent();

    // `d` leaves pool 1's piece for pool 2's, and `b` takes pool 1's piece from `d`.
    *setup.ram.borrow_mut().card_mut() = vec![shown(d, P, 2, 0), shown(f, P, 2, 0), shown(b, P, 1, 0)];
    setup
        .flush(&[
            Change::Fresh(d, P),
            Change::Fresh(b, P),
            Change::Joined {
                at: d,
                from: f,
                len: P,
            },
            Change::Joined {
                at: b,
                from: d,
                len: P,
            },
            Change::Given(d, P),
            Change::Given(b, P),
        ])
        .unwrap();
    let regions: Vec<_> = setup.sent().into_iter().flat_map(|s| s.regions).collect();
    assert_eq!(regions, [(b, P)]);
    assert_eq!(setup.on_card(b, P), vec![0x11; P as usize]);

    setup.ram.borrow_mut().write(1, 8, &[0x22; 16]);
    setup.marks.wrote(b + 8, 16);
    setup.flush(&[]).unwrap();
    let regions: Vec<_> = setup.sent().into_iter().flat_map(|s| s.regions).collect();
    assert_eq!(regions, [(b + 8, 16)]);
}

#[test]
fn a_first_shadow_includes_the_part_already_sent_through_another_address() {
    let mut ram = aliased(1);
    ram.pieces = vec![(T, T + P, 1), (ALIAS, ALIAS + P, 1)];
    let setup = Setup::new(ram);
    setup.flush(&[Change::Given(T, P)]).unwrap();
    setup.feed.announce(T, T + 1);
    setup.ram.borrow().racing.set(Some(17));
    setup.flush(&[Change::Given(ALIAS, P)]).unwrap();

    let inner = setup.feed.inner();
    let shadow = inner.pages.shadows.get(ALIAS).unwrap();
    assert_eq!(shadow[0], 17);
    assert_eq!(shadow[1..], setup.on_card(ALIAS + 1, P - 1));
}

#[test]
fn an_address_whose_run_another_address_of_its_piece_sent_keeps_the_bytes_the_card_got() {
    let alias = T + 16 * P;
    let cases = [
        ("whole overlap", false, &[(T, 8)][..]),
        ("partial overlap", true, &[(T, 8), (alias + 8, 1)]),
    ];
    for (case, announced, sent) in cases {
        let mut ram = Ram::one(1, 5);
        ram.card.push(shown(alias, P, 1, 0));
        ram.cpu.push(shown(alias, P, 1, 0));
        ram.pieces = vec![(T, T + P, 1), (alias, alias + P, 1)];
        let setup = Setup::new(ram);
        setup
            .flush(&[Change::Given(T, P), Change::Given(alias, P)])
            .unwrap();
        setup.sent();
        if announced {
            // only `alias` is announced there, so it has a longer run to send
            setup.feed.announce(alias + 8, alias + 9);
        }

        // RAM's byte 0 reads as 17 for `T` and 18 for `alias`: a CPU write between the reads
        setup.ram.borrow().racing.set(Some(17));
        setup.cpu_writes(T, &[3; 8]);
        setup.flush(&[]).unwrap();
        let regions: Vec<_> = setup.sent().into_iter().flat_map(|s| s.regions).collect();
        assert_eq!(regions, sent, "{case}: runs sent");
        {
            let inner = setup.feed.inner();
            let shadows = &inner.pages.shadows;
            assert_eq!(shadows.get(alias), shadows.get(T), "{case}: copies");
        }

        setup.ram.borrow().racing.set(None);
        setup.ram.borrow_mut().write(1, 0, &[18]);
        setup.ram.borrow_mut().card_mut().remove(0);
        setup.marks.wrote(alias, 1);
        setup.flush(&[Change::Taken(T, P)]).unwrap();
        let regions: Vec<_> = setup.sent().into_iter().flat_map(|s| s.regions).collect();
        assert_eq!(regions, [(alias, 4)], "{case}: the byte the card missed");
        assert_eq!(setup.on_card(alias, 1), [18], "{case}");
    }
}

#[test]
fn a_cpu_write_after_the_scan_to_an_address_joining_a_claimed_page_is_sent_next_flush() {
    let setup = Setup::new(Ram::one(1, 5));
    setup.feed.claim(T, T + P);
    setup.flush(&[Change::Given(T, P)]).unwrap();
    setup.sent();

    let alias = T + 16 * P;
    setup.ram.borrow_mut().card_mut().push(shown(alias, P, 1, 0));
    setup.ram.borrow_mut().cpu.push(shown(alias, P, 1, 0));
    let racing = setup.ram.borrow().racing.clone();
    *setup.marks.after_scan.borrow_mut() = Some(Box::new(move || racing.set(Some(17))));
    setup
        .flush(&[
            Change::Fresh(alias, P),
            Change::Joined {
                at: alias,
                from: T,
                len: P,
            },
            Change::Given(alias, P),
        ])
        .unwrap();
    assert_eq!(setup.sent(), []);

    setup.ram.borrow().racing.set(None);
    setup.ram.borrow_mut().write(1, 0, &[17]);
    setup.marks.wrote(alias, 1);
    setup.flush(&[]).unwrap();
    let regions: Vec<_> = setup.sent().into_iter().flat_map(|s| s.regions).collect();
    assert_eq!(regions, [(alias, 4)]);
    assert_eq!(setup.on_card(alias, 1), [17]);
}

#[test]
fn changed_capped_matches_naive_scan_across_edge_cases_and_run_cap() {
    fn naive(was: &[u8], now: &[u8], cap: Option<usize>) -> Vec<(u64, u64)> {
        let mut runs: Vec<(u64, u64)> = Vec::new();
        let mut k = 0;
        while k < now.len() {
            let end = (k + 4).min(now.len());
            if was[k..end] != now[k..end] {
                match runs.last_mut() {
                    Some(last) if last.1 == k as u64 => last.1 = end as u64,
                    _ => runs.push((k as u64, end as u64)),
                }
            }
            k = end;
        }
        if let Some(limit) = cap
            && runs.len() > limit
        {
            return vec![(runs[0].0, runs[runs.len() - 1].1)];
        }
        runs
    }

    let was = vec![0u8; P as usize];
    // Identical, single-byte boundary diffs, aligned/unaligned multi-word runs, full page, and >16 runs.
    let mut cases: Vec<Vec<u8>> = vec![vec![0xFFu8; P as usize], was.clone()];
    for pos in [0usize, 1, 7, 8, 9, 4088, 4095] {
        let mut buf = was.clone();
        buf[pos] = 1;
        cases.push(buf);
    }
    let mut many = was.clone();
    for i in 0..15 {
        many[i * 8] = 1;
    }
    many[124..133].fill(1);
    cases.push(many.clone());
    let mut tail = many.clone();
    tail[4000..4012].fill(1);
    cases.push(tail);
    for pos in [144, 156, 168] {
        many[pos] = 1;
    }
    cases.push(many.clone());
    many[4091] = 1;
    cases.push(many);
    let mut mixed = was.clone();
    mixed[5..45].fill(0xAA);
    mixed[100..108].fill(0xBB);
    mixed[4090..4096].fill(0xCC);
    cases.push(mixed);

    let mut runs = Vec::new();
    for (i, now) in cases.iter().enumerate() {
        for cap in [None, Some(MAX_PAGE_RUNS)] {
            for len in [P as usize, P as usize - 4] {
                changed_capped(&was[..len], &now[..len], cap, &mut runs);
                assert_eq!(runs, naive(&was[..len], &now[..len], cap), "case {i} len={len} cap={cap:?}");
            }
        }
    }
}

struct SparseTitle {
    ram: Ram,
    report_holes: bool,
    reads: Cell<usize>,
}

impl Title for SparseTitle {
    fn cpu(&self) -> Vec<View> {
        self.ram.cpu()
    }

    fn card(&self, at: u64, end: u64) -> Vec<View> {
        self.ram.card(at, end)
    }

    fn sparse_run(&self, pool: u64, offset: u64, end: u64) -> Option<(bool, u64)> {
        if !self.report_holes {
            return None;
        }
        let bytes = self.ram.pools.get(&pool)?;
        let zero = |at: u64| bytes[at as usize..(at + P) as usize].iter().all(|&b| b == 0);
        let hole = zero(offset);
        let mut next = offset + P;
        while next < end && zero(next) == hole {
            next += P;
        }
        Some((hole, next.min(end)))
    }

    fn read(&self, pool: u64, offset: u64, out: &mut [u8]) -> Result<bool, VkResult> {
        self.reads.set(self.reads.get() + 1);
        self.ram.read(pool, offset, out)
    }

    fn piece_of(&self, page: u64) -> Option<(u64, u64)> {
        self.ram.piece_of(page)
    }

    fn piece_run(&self, page: u64) -> Option<(u64, u64, u64)> {
        let &(at, end, mem) = self.ram.pieces.iter().find(|&&(at, end, _)| (at..end).contains(&page))?;
        Some((end, mem, 0u64.wrapping_sub(at)))
    }
}

#[test]
fn sparse_holes_and_zero_whole_pages_skip_reads_and_preserve_piece_aliases() {
    // 16 zero pages (>= MIN_ZERO_FILL -> GPU fill), 1 non-zero page, 2 zero pages (< MIN_ZERO_FILL -> copy).
    let hole_pages = MIN_ZERO_FILL / P;
    let total_pages = hole_pages + 3;
    let mut pool = vec![0u8; (total_pages * P) as usize];
    pool[(hole_pages * P) as usize..((hole_pages + 1) * P) as usize].fill(0x55);
    let title = SparseTitle {
        ram: Ram {
            pools: BTreeMap::from([(1, pool)]),
            card: vec![shown(T, total_pages * P, 1, 0), shown(ALIAS, 2 * P, 1, 0)],
            pieces: vec![(T, T + total_pages * P, 10), (ALIAS, ALIAS + 2 * P, 10)],
            ..Ram::default()
        },
        report_holes: true,
        reads: Cell::new(0),
    };
    let card = Rc::new(RefCell::new(Card {
        budget: 16 * P as usize,
        ..Card::default()
    }));
    card.borrow_mut()
        .write(T, &vec![0xEE; (total_pages * P) as usize]);
    let feed = Feed::new(Stub(card.clone()), Marks::default(), CLOCK);
    let held = |then: &mut dyn FnMut(&dyn Title)| then(&title);
    feed.flush(
        &|| {
            (
                vec![Change::Given(T, total_pages * P), Change::Given(ALIAS, 2 * P)],
                None,
            )
        },
        &quiet,
        &held,
    )
    .unwrap();

    // Only the single non-zero page should have been read; the >= 64 KiB leading hole uses a GPU
    // zero fill (0 staged bytes), while the small 2-page trailing hole (< MIN_ZERO_FILL) stages
    // through the single copy buffer so RADV does not emit scattered small SDMA fills.
    assert_eq!(title.reads.get(), 1, "hole pages must skip title.read");
    assert_eq!(
        feed.counts().2.bytes,
        3 * P,
        "1 non-zero page + 2 small-hole pages use staging; the 64 KiB hole uses a GPU fill"
    );
    assert_eq!(
        feed.counts().0,
        (total_pages + 2) as usize,
        "all addresses hold shadows"
    );
    assert_eq!(
        feed.shadow_held(),
        P,
        "only the 1 non-zero page allocates shadow bytes"
    );
    assert_eq!(
        card.borrow().bytes(T, hole_pages * P),
        vec![0u8; (hole_pages * P) as usize]
    );
    assert_eq!(
        card.borrow().bytes(T + hole_pages * P, P),
        vec![0x55u8; P as usize]
    );
    assert_eq!(
        card.borrow().bytes(T + (hole_pages + 1) * P, 2 * P),
        vec![0u8; (2 * P) as usize]
    );
    // Alias [ALIAS, ALIAS + 2*P) shares piece (10, 0..2*P) already zero-filled by T: must NOT emit a duplicate region.
    let sent = std::mem::take(&mut card.borrow_mut().sent);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].regions,
        vec![(T, hole_pages * P), (T + hole_pages * P, 3 * P)]
    );
}

#[test]
fn lower_address_copy_blocks_higher_address_zero_fill_on_shared_piece() {
    // Regression for WAW race when a lower-address non-zero copy and a higher-address
    // fill-eligible alias share the same backing piece in one submit (no barrier between
    // `vkCmdCopyBuffer` and `vkCmdFillBuffer`): tests both reported holes (`overlaps_any`)
    // and resident all-zero pages (`has_nonzero_alias`).
    let run_pages = MIN_ZERO_FILL / P;
    let run_bytes = run_pages * P;
    let higher_alias = T + P;
    for (report_holes, announced) in [(true, false), (false, false), (true, true)] {
        // Pool 1 (mapped at lower address `T`) has non-zero bytes on page 0; Pool 2 (mapped at
        // higher address `higher_alias` sharing piece `(10, 0)`) is all zeros across `run_pages`.
        // Because `T < higher_alias`, `T` stages its non-zero copy first, and `higher_alias` must
        // NOT emit a GPU zero fill covering page 0 (either via `!scratch.overlaps_any` when
        // `report_holes` is true or via `!has_nonzero_alias` when reading resident zeros).
        let mut pool1 = vec![0u8; run_bytes as usize];
        pool1[..P as usize].fill(0xAB);
        let pool2 = vec![0u8; run_bytes as usize];
        let title = SparseTitle {
            ram: Ram {
                pools: BTreeMap::from([(1, pool1), (2, pool2)]),
                card: vec![shown(T, P, 1, 0), shown(higher_alias, run_bytes, 2, 0)],
                pieces: vec![(T, T + P, 10), (higher_alias, higher_alias + run_bytes, 10)],
                ..Ram::default()
            },
            report_holes,
            reads: Cell::new(0),
        };
        let card = Rc::new(RefCell::new(Card {
            budget: (run_bytes * 4) as usize,
            ..Card::default()
        }));
        let feed = Feed::new(Stub(card.clone()), Marks::default(), CLOCK);
        let held = |then: &mut dyn FnMut(&dyn Title)| then(&title);
        let higher = Change::Given(higher_alias, run_bytes);
        let changes = if announced {
            feed.announce(T, T + P);
            vec![higher]
        } else {
            vec![Change::Given(T, P), higher]
        };
        feed.flush(&|| (changes.clone(), None), &quiet, &held).unwrap();
        let sent = std::mem::take(&mut card.borrow_mut().sent);
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0].regions,
            [(T, P), (higher_alias + P, run_bytes - P)],
            "report_holes={report_holes}, announced={announced}"
        );
        if announced {
            assert_eq!(feed.shadowed().0, [(higher_alias, higher_alias + run_bytes)]);
        }
        assert_eq!(
            card.borrow().bytes(T, P),
            vec![0xABu8; P as usize],
            "report_holes={report_holes}, announced={announced}: lower-address copy must stay intact"
        );
    }
}

#[test]
fn large_zero_fill_run_splits_across_bounded_batches() {
    let budget = MIN_ZERO_FILL as usize;
    let total_bytes = 6 * MIN_ZERO_FILL; // > 4 * budget cap -> must split into >= 2 submits
    let ram = unwritten(total_bytes / P);
    let card = Rc::new(RefCell::new(Card {
        budget,
        ..Card::default()
    }));
    let feed = Feed::new(Stub(card.clone()), Marks::default(), CLOCK);
    let held = |then: &mut dyn FnMut(&dyn Title)| then(&ram);
    feed.flush(&|| (vec![Change::Given(T, total_bytes)], None), &quiet, &held)
        .unwrap();
    let sent = std::mem::take(&mut card.borrow_mut().sent);
    assert_eq!(
        sent.len(),
        2,
        "6 * MIN_ZERO_FILL with 4 * budget cap must split into exactly two submits"
    );
    assert_eq!(
        sent[0].regions,
        vec![(T, 4 * MIN_ZERO_FILL)],
        "first batch must cover the first 4 * MIN_ZERO_FILL bytes (64 pages) contiguously"
    );
    assert_eq!(
        sent[1].regions,
        vec![(T + 4 * MIN_ZERO_FILL, 2 * MIN_ZERO_FILL)],
        "second batch must cover the remaining 2 * MIN_ZERO_FILL bytes (32 pages) contiguously"
    );
    assert_eq!(
        feed.counts().2.bytes,
        0,
        "all-zero pages should still stage 0 bytes"
    );
    assert_eq!(
        card.borrow().bytes(T, total_bytes),
        vec![0u8; total_bytes as usize]
    );
}

#[test]
fn non_page_aligned_sparse_run_preserves_nonzero_tail_bytes() {
    struct UnalignedSparse(Ram);
    impl Title for UnalignedSparse {
        fn cpu(&self) -> Vec<View> {
            self.0.cpu()
        }
        fn card(&self, at: u64, end: u64) -> Vec<View> {
            self.0.card(at, end)
        }
        fn sparse_run(&self, _: u64, offset: u64, _end: u64) -> Option<(bool, u64)> {
            // Report a sub-page hole `[offset, offset + 512)` even though bytes at +2048 are non-zero.
            Some((true, offset + 512))
        }
        fn read(&self, pool: u64, offset: u64, out: &mut [u8]) -> Result<bool, VkResult> {
            self.0.read(pool, offset, out)
        }
    }

    let mut ram = unwritten(1);
    ram.write(1, 2048, &[0xAB; 16]);
    let title = UnalignedSparse(ram);
    let card = Rc::new(RefCell::new(Card {
        budget: 4 * P as usize,
        ..Card::default()
    }));
    let feed = Feed::new(Stub(card.clone()), Marks::default(), CLOCK);
    let held = |then: &mut dyn FnMut(&dyn Title)| then(&title);
    feed.flush(&|| (vec![Change::Given(T, P)], None), &quiet, &held)
        .unwrap();
    assert_eq!(
        card.borrow().bytes(T + 2048, 16),
        vec![0xAB; 16],
        "non-page-aligned hole must not erase non-zero tail bytes"
    );
}

#[test]
fn zero_room_never_exceeds_max_regions_at_fill_boundary() {
    let mut batch = Batch::default();
    for i in 0..MAX_REGIONS {
        batch.zeros.push((T + (i as u64) * 2 * MAX_ZERO_FILL, MAX_ZERO_FILL - P));
    }
    let last_end = batch.zeros.last().unwrap().0 + batch.zeros.last().unwrap().1;
    assert_eq!(batch.region_count(), MAX_REGIONS);
    let big_budget = usize::MAX / 4;
    assert_eq!(
        batch.zero_room(last_end, big_budget),
        P,
        "only the remaining tail headroom before MAX_ZERO_FILL fits"
    );
    assert_eq!(
        batch.zero_room(last_end + 2 * P, big_budget),
        0,
        "disjoint fill must report 0 room at MAX_REGIONS"
    );
    batch.push_zero(last_end, batch.zero_room(last_end, big_budget));
    assert_eq!(batch.region_count(), MAX_REGIONS);
}

#[test]
fn batched_unwatched_read_counts_one_pread_per_title_read() {
    let setup = Setup::new(Ram::one(4, 7));
    setup.flush(&[Change::Given(T, 4 * P)]).unwrap();
    setup.sent();
    setup.marks.blind();
    setup.flush(&[]).unwrap();
    assert_eq!(
        setup.feed.counts().2.unwatched_preads,
        1,
        "a single 4-page contiguous batched title.read counts as 1 unwatched pread"
    );
}

#[test]
fn a_recycled_upload_keeps_the_mesh_count_null_after_gpu_output() {
    let mut ram = Ram::one(8, 0);
    ram.pools.get_mut(&1).unwrap().fill(0);
    let setup = Setup::new(ram);
    setup.flush(&[Change::Given(T, 8 * P)]).unwrap();
    // Row 85 starts 16 bytes before the page boundary. Its count starts on the next page.
    let rows = [0; 86 * 48];
    let (output, table) = crate::d3d12x::list::recycled_upload_addresses(T as usize, rows.len());
    setup.card.borrow_mut().write(output + P, &[0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0]);
    setup.cpu_writes(table, &rows);
    setup.flush(&[]).unwrap();
    assert_eq!(setup.on_card(table + P, 8), [0; 8]);
}
