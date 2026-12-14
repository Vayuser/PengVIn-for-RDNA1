use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

pub const GOING_FRAMES: u64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Content {
    pub name_hash: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Name {
    pub content: Content,
    pub first: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Room {
    pub used: u64,
    pub target: u64,
    pub reserve: u64,
    pub heaps: u64,
    pub taken: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub kept: u64,
    pub kept_bytes: u64,
    pub limit: u64,
    pub from_kept: u64,
    pub from_shown: u64,
    pub not_found: u64,
    pub shown_not_shared: u64,
    pub other_desc: u64,
    pub unwritten: u64,
    pub unsubmitted: u64,
    pub entered: u64,
    pub superseded: u64,
    pub not_indexed: u64,
    pub kept_entered: u64,
    pub dropped: u64,
    pub dropped_bytes: u64,
    pub no_budget: u64,
}

struct Stored<T> {
    texture: Arc<T>,
    desc: [u32; 14],
    users: u32,
    since: u64,
    bytes: u64,
}

pub struct Store<T> {
    by_name: HashMap<Name, Stored<T>>,
    kept: BTreeMap<u64, Name>,
    tick: u64,
    kept_bytes: u64,
    going: VecDeque<(u64, u64)>,
    looks: u64,
    cap: u64,
    limit: u64,
    bytes_of: fn(&T) -> Option<u64>,
    given: fn(&T) -> bool,
    share_shown: bool,
    stats: Stats,
}

impl<T> Store<T> {
    pub fn new(cap: u64, bytes_of: fn(&T) -> Option<u64>, given: fn(&T) -> bool) -> Self {
        Self {
            by_name: HashMap::new(),
            kept: BTreeMap::new(),
            tick: 0,
            kept_bytes: 0,
            going: VecDeque::new(),
            looks: 0,
            cap,
            limit: 0,
            bytes_of,
            given,
            share_shown: true,
            stats: Stats::default(),
        }
    }

    pub fn share_shown(&mut self, share: bool) {
        self.share_shown = share;
    }

    pub fn stats(&self) -> Stats {
        Stats {
            kept: self.kept.len() as u64,
            kept_bytes: self.kept_bytes,
            limit: self.limit,
            ..self.stats
        }
    }

    pub fn find(&mut self, name: Name, desc: &[u32; 14], gone: &mut Vec<Arc<T>>) -> Option<Arc<T>> {
        let Some(s) = self.by_name.get_mut(&name) else {
            self.stats.not_found += 1;
            return None;
        };
        if s.desc != *desc {
            self.stats.other_desc += 1;
            self.stats.not_found += 1;
            return None;
        }
        if (self.bytes_of)(&s.texture).is_none() {
            self.stats.unwritten += 1;
            self.stats.not_found += 1;
            if s.users == 0 {
                self.kept.remove(&s.since);
                self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
                self.going.push_back((self.looks, s.bytes));
                if let Some(s) = self.by_name.remove(&name) {
                    gone.push(s.texture);
                }
            }
            return None;
        }
        if !(self.given)(&s.texture) {
            self.stats.unsubmitted += 1;
            self.stats.not_found += 1;
            return None;
        }
        if s.users > 0 && !self.share_shown {
            self.stats.shown_not_shared += 1;
            self.stats.not_found += 1;
            return None;
        }
        if s.users == 0 {
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            self.stats.from_kept += 1;
        } else {
            self.stats.from_shown += 1;
        }
        s.users += 1;
        Some(s.texture.clone())
    }

    pub fn enter(
        &mut self,
        name: Name,
        desc: [u32; 14],
        texture: &Arc<T>,
        gone: &mut Vec<Arc<T>>,
    ) -> bool {
        if let Some(s) = self.by_name.get(&name) {
            if s.users > 0 {
                self.stats.not_indexed += 1;
                return false;
            }
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            self.stats.superseded += 1;
            if let Some(old) = self.by_name.remove(&name) {
                gone.push(old.texture);
            }
        }
        self.by_name.insert(
            name,
            Stored {
                texture: texture.clone(),
                desc,
                users: 1,
                since: 0,
                bytes: 0,
            },
        );
        self.stats.entered += 1;
        true
    }

    pub fn release(&mut self, name: Name, texture: &Arc<T>, gone: &mut Vec<Arc<T>>) {
        let Some(s) = self
            .by_name
            .get_mut(&name)
            .filter(|s| Arc::ptr_eq(&s.texture, texture))
        else {
            return;
        };
        s.users = s.users.saturating_sub(1);
        if s.users > 0 {
            return;
        }
        let bytes = (self.bytes_of)(&s.texture);
        let Some(bytes) = bytes.filter(|_| self.limit > 0) else {
            if let Some(s) = self.by_name.remove(&name) {
                gone.push(s.texture);
            }
            return;
        };
        self.tick += 1;
        (s.since, s.bytes) = (self.tick, bytes);
        self.kept.insert(self.tick, name);
        self.kept_bytes += bytes;
        self.stats.kept_entered += 1;
        self.trim_to_limit(gone);
    }

    pub fn look(&mut self, room: Option<Room>, gone: &mut Vec<Arc<T>>) {
        self.looks += 1;
        let now = self.looks;
        self.going.retain(|&(at, _)| now < at + GOING_FRAMES);
        let Some(room) = room else {
            self.stats.no_budget += 1;
            self.limit = 0;
            self.trim_to_limit(gone);
            return;
        };
        self.limit = self.cap;
        self.trim_to_limit(gone);
        let asked = room
            .used
            .saturating_add(room.reserve)
            .saturating_sub(room.target);
        if asked == 0 {
            return;
        }
        let going: u64 = self.going.iter().map(|g| g.1).sum();
        let mut free = room.heaps.saturating_sub(room.taken) + going;
        while free < asked {
            let Some(bytes) = self.drop_oldest(gone) else {
                break;
            };
            free += bytes;
        }
    }

    fn trim_to_limit(&mut self, gone: &mut Vec<Arc<T>>) {
        while self.kept_bytes > self.limit || (self.limit == 0 && !self.kept.is_empty()) {
            if self.drop_oldest(gone).is_none() {
                break;
            }
        }
    }

    fn drop_oldest(&mut self, gone: &mut Vec<Arc<T>>) -> Option<u64> {
        let (_, name) = self.kept.pop_first()?;
        let s = self.by_name.remove(&name)?;
        self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
        self.going.push_back((self.looks, s.bytes));
        self.stats.dropped += 1;
        self.stats.dropped_bytes += s.bytes;
        gone.push(s.texture);
        Some(s.bytes)
    }
}

pub fn cap_of(megabytes: u64) -> u64 {
    megabytes << 20
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Tex(Option<u64>);

    fn bytes(t: &Tex) -> Option<u64> {
        t.0
    }

    fn name(index: u32, first: u32) -> Name {
        Name {
            content: Content {
                name_hash: 0x7_0000_0000 | u64::from(index),
            },
            first,
        }
    }

    const D: [u32; 14] = [1; 14];
    const MB: u64 = 1 << 20;

    fn room(free: u64, past: u64) -> Option<Room> {
        Some(Room {
            used: 10_000 * MB + past,
            target: 10_000 * MB,
            reserve: 0,
            heaps: 1_000 * MB + free,
            taken: 1_000 * MB,
        })
    }

    fn store(cap_mb: u64) -> Store<Tex> {
        let mut s = Store::new(cap_mb * MB, bytes, |_| true);
        s.look(room(0, 0), &mut Vec::new());
        s
    }

    #[test]
    fn a_texture_let_go_is_kept_and_found_again_with_no_read() {
        let mut s = store(512);
        let mut gone = Vec::new();
        let t = Arc::new(Tex(Some(64 * MB)));
        assert!(s.find(name(3, 2), &D, &mut Vec::new()).is_none());
        assert!(s.enter(name(3, 2), D, &t, &mut gone));
        s.release(name(3, 2), &t, &mut gone);
        assert!(gone.is_empty(), "kept, not let go");
        assert_eq!((s.stats().kept, s.stats().kept_bytes), (1, 64 * MB));
        let found = s.find(name(3, 2), &D, &mut Vec::new()).expect("found");
        assert!(Arc::ptr_eq(&found, &t));
        assert_eq!((s.stats().kept, s.stats().from_kept), (0, 1));
        assert!(s.find(name(3, 1), &D, &mut Vec::new()).is_none());
        s.release(name(3, 2), &t, &mut gone);
        assert!(s.find(name(3, 2), &[2; 14], &mut Vec::new()).is_none());
        assert_eq!(s.stats().other_desc, 1);
    }

    struct Marked(std::sync::atomic::AtomicBool);

    fn marked_bytes(t: &Marked) -> Option<u64> {
        (!t.0.load(std::sync::atomic::Ordering::Relaxed)).then_some(MB)
    }

    #[test]
    fn a_texture_the_host_left_unwritten_is_not_given_and_leaves_when_nothing_shows_it() {
        let mut s = Store::new(512 * MB, marked_bytes, |_| true);
        s.look(room(0, 0), &mut Vec::new());
        let mut gone = Vec::new();
        let t = Arc::new(Marked(false.into()));
        assert!(s.enter(name(1, 0), D, &t, &mut gone));
        t.0.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(s.find(name(1, 0), &D, &mut gone).is_none());
        assert_eq!((s.stats().unwritten, s.stats().not_found), (1, 1));
        assert!(gone.is_empty(), "its handle still shows it");
        s.release(name(1, 0), &t, &mut gone);
        assert_eq!((s.stats().kept, gone.len()), (0, 1));
        assert!(s.find(name(1, 0), &D, &mut gone).is_none());
        assert_eq!(s.stats().unwritten, 1, "gone: not found, not unwritten");

        let mut gone = Vec::new();
        let k = Arc::new(Marked(false.into()));
        assert!(s.enter(name(2, 0), D, &k, &mut gone));
        s.release(name(2, 0), &k, &mut gone);
        assert_eq!(s.stats().kept, 1);
        k.0.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(s.find(name(2, 0), &D, &mut gone).is_none());
        assert_eq!(
            (s.stats().kept, s.stats().kept_bytes, gone.len()),
            (0, 0, 1)
        );
        assert!(
            s.enter(name(2, 0), D, &Arc::new(Marked(false.into())), &mut gone),
            "read again, it enters"
        );
    }

    struct Pending(std::sync::atomic::AtomicBool);

    fn pending_given(t: &Pending) -> bool {
        t.0.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[test]
    fn a_texture_whose_writes_are_not_submitted_is_not_given_until_they_are() {
        let mut s = Store::new(512 * MB, |_: &Pending| Some(MB), pending_given);
        s.look(room(0, 0), &mut Vec::new());
        let mut gone = Vec::new();
        let t = Arc::new(Pending(false.into()));
        assert!(s.enter(name(1, 0), D, &t, &mut gone));
        assert!(s.find(name(1, 0), &D, &mut gone).is_none());
        assert_eq!((s.stats().unsubmitted, s.stats().not_found), (1, 1));
        s.release(name(1, 0), &t, &mut gone);
        assert!(s.find(name(1, 0), &D, &mut gone).is_none());
        assert_eq!((s.stats().unsubmitted, s.stats().kept, gone.len()), (2, 1, 0));
        t.0.store(true, std::sync::atomic::Ordering::Relaxed);
        let found = s.find(name(1, 0), &D, &mut gone).expect("given once submitted");
        assert!(Arc::ptr_eq(&found, &t));
        assert_eq!((s.stats().from_kept, s.stats().kept), (1, 0));
    }

    #[test]
    fn a_kept_texture_found_unwritten_leaves_and_its_bytes_count_as_going() {
        let mut s = Store::new(512 * MB, marked_bytes, |_| true);
        s.look(room(0, 0), &mut Vec::new());
        let mut gone = Vec::new();
        let (a, b) = (Arc::new(Marked(false.into())), Arc::new(Marked(false.into())));
        for (i, t) in [&a, &b].into_iter().enumerate() {
            assert!(s.enter(name(i as u32, 0), D, t, &mut gone));
            s.release(name(i as u32, 0), t, &mut gone);
        }
        assert_eq!(s.stats().kept, 2);
        a.0.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(s.find(name(0, 0), &D, &mut gone).is_none());
        assert_eq!((s.stats().kept, gone.len()), (1, 1));
        s.look(room(0, MB), &mut gone);
        assert_eq!(s.stats().kept, 1, "the unwritten texture's bytes count as going");
        for _ in 0..GOING_FRAMES {
            s.look(room(0, MB), &mut gone);
        }
        assert_eq!(s.stats().kept, 0, "once they can have gone, the other is dropped");
    }

    #[test]
    fn a_shown_texture_is_shared_and_kept_only_when_its_last_user_goes() {
        let mut s = store(512);
        let mut gone = Vec::new();
        let t = Arc::new(Tex(Some(MB)));
        s.enter(name(1, 0), D, &t, &mut gone);
        let again = s.find(name(1, 0), &D, &mut Vec::new()).unwrap();
        assert_eq!(s.stats().from_shown, 1);
        let other = Arc::new(Tex(Some(MB)));
        assert!(!s.enter(name(1, 0), D, &other, &mut gone));
        s.release(name(1, 0), &other, &mut gone);
        s.release(name(1, 0), &t, &mut gone);
        assert_eq!(s.stats().kept, 0, "one user left");
        s.release(name(1, 0), &again, &mut gone);
        assert_eq!(s.stats().kept, 1);
        assert!(s.enter(name(1, 0), D, &other, &mut gone));
        assert_eq!(gone.len(), 1);
        assert!(Arc::ptr_eq(&gone[0], &t));
        assert_eq!((s.stats().kept, s.stats().superseded), (0, 1));
    }

}
