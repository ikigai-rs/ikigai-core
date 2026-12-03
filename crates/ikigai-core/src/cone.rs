//! The cone (ledger #4681, `docs/design/golden-thread-cost.md` §8.2.6): dependency sets
//! that point at their children's sets, and a cut that walks its cone.
//!
//! **Consulted only behind `Kernel::with_cone_validity` (off by default).** With the switch
//! off no kernel builds a [`ConeSet`] and no cache decision reads a stamp: today's path (the cut log, the last-cut table, the sweep of §7.2) is the only
//! one that decides validity. This module is the structure the switch (Step 2) will select,
//! landed first on its own so that §8.2.6's four conditions are pinned on the structure
//! before any cache decision depends on it.
//!
//! - A [`ConeSet`] holds the threads its answer adds itself, STRONG references to its
//!   children's sets (never their cache entries), and a weak registration of itself with
//!   each child as a parent. Sets are process-wide, like `ThreadSet`s.
//! - A [`Cone`] belongs to one cache. It holds that cache's stamps and its index from each
//!   thread to the sets that hold it as their own. Stamps are per cache (condition 3).
//! - A cut walks up from the indexed sets and stamps each set in its cone once. A set is
//!   valid for an entry stored at sequence `s` iff its stamp is at most `s`.
//!
//! Condition 1 (registration is complete and ordered against a cut) holds because a set
//! registers with every child when it is built, before anything can read the children's
//! stamps, and a cut stamps a set before it reads that set's parents, the whole walk under
//! the cone's lock. A reader that checks a child's stamp under the same lock either runs
//! before the walk (then its parent was already registered, and the walk reaches it) or
//! after (then it sees the stamp).
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::Thread;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// How many [`ConeSet`]s are alive in the process: Step 4's count of what stays after every
/// entry is evicted ([`alive`]).
static ALIVE: AtomicU64 = AtomicU64::new(0);

/// How many cone sets are alive in the process now, in every cache.
pub(crate) fn alive() -> u64 {
    ALIVE.load(Ordering::Relaxed)
}

/// One answer's dependency set in the cone.
pub(crate) struct ConeSet {
    id: u64,
    /// The threads the answer adds itself: declared, its target name, a miss's and a
    /// cached failure's threads, piped provenance.
    own: Vec<Thread>,
    /// The children's SETS, held strongly, so evicting a child's entry never loses a cut
    /// of the child's threads (C4).
    children: Vec<Arc<ConeSet>>,
    /// Every set built over this one, held weakly so a parent is freed with its last holder.
    parents: Mutex<Vec<Weak<ConeSet>>>,
    /// The id of the [`Cone`] that admitted this set (`0` before any has): a set another
    /// cache admitted is not indexed or stamped here, so a builder flattens it.
    owner: AtomicU64,
    /// The greatest cut sequence whose cone held this set (`0` before any): the owning
    /// cache's stamp, an atomic raised with `fetch_max`, so a hit reads it with no lock and
    /// walks that finish out of order keep the greater number. A set is owned by one cache
    /// (condition 3), so one stamp per set is a stamp per cache.
    stamp: AtomicU64,
}

impl std::fmt::Debug for ConeSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConeSet")
            .field("id", &self.id)
            .field("own", &self.own.len())
            .field("children", &self.children.len())
            .finish()
    }
}

impl Drop for ConeSet {
    fn drop(&mut self) {
        ALIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

impl ConeSet {
    /// A set adding `own` over `children`, registered with each child as a parent before
    /// it is returned, so no caller can read the children's stamps first (condition 1).
    pub(crate) fn new(own: Vec<Thread>, children: Vec<Arc<ConeSet>>) -> Arc<ConeSet> {
        ALIVE.fetch_add(1, Ordering::Relaxed);
        let set = Arc::new(ConeSet {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            own,
            children,
            parents: Mutex::new(Vec::new()),
            owner: AtomicU64::new(0),
            stamp: AtomicU64::new(0),
        });
        for child in &set.children {
            let mut parents = child.parents.lock().unwrap_or_else(|e| e.into_inner());
            parents.retain(|p| p.strong_count() > 0);
            parents.push(Arc::downgrade(&set));
        }
        set
    }

    /// The full closure: every thread this set or any set below it adds. The same
    /// threads today's flat `ThreadSet` names (C6).
    pub(crate) fn closure(&self) -> BTreeSet<Thread> {
        let mut out = BTreeSet::new();
        self.visit(&mut HashSet::new(), &mut |set| {
            out.extend(set.own.iter().cloned())
        });
        out
    }

    /// How many sets (nodes) and child references (edges) this set's DAG holds, each
    /// set counted once: the cone's memory, for Step 4.
    pub(crate) fn nodes_and_edges(&self) -> (usize, usize) {
        let (mut nodes, mut edges) = (0, 0);
        self.visit(&mut HashSet::new(), &mut |set| {
            nodes += 1;
            edges += set.children.len();
        });
        (nodes, edges)
    }

    /// This set's process-wide id: what a cache's stamps and [`Cone::reach`] are keyed by.
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    fn visit(&self, seen: &mut HashSet<u64>, f: &mut impl FnMut(&ConeSet)) {
        let mut stack: Vec<&ConeSet> = vec![self];
        while let Some(set) = stack.pop() {
            if seen.insert(set.id) {
                f(set);
                stack.extend(set.children.iter().map(|c| &**c));
            }
        }
    }

    fn live_parents(&self) -> Vec<Arc<ConeSet>> {
        let parents = self.parents.lock().unwrap_or_else(|e| e.into_inner());
        parents.iter().filter_map(Weak::upgrade).collect()
    }
}

/// What one cache's cone holds (`Kernel::cone_census`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConeCensus {
    /// Stamps kept (sets some cut here reached, or born stamped), live or not yet pruned.
    pub stamps: usize,
    /// Threads with an index row.
    pub rows: usize,
    /// Weak registrations across every row.
    pub registrations: usize,
    /// Of those, the ones whose set has been freed.
    pub dead_registrations: usize,
}

/// One cache's view of the cone: its stamps and its thread index.
pub(crate) struct Cone {
    id: u64,
    state: Mutex<ConeState>,
    /// Cuts numbered whose walk has not finished (ledger #4718).
    open: Mutex<Open>,
    /// The highest cut number such that every cut up to it has finished its walk: what a
    /// request snapshots, and what an entry is stored valid at. Never the highest number
    /// issued, and never "the highest finished" (a finished 6 behind an open 5 is not it).
    frontier: AtomicU64,
}

impl Default for Cone {
    fn default() -> Self {
        Cone {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            state: Mutex::default(),
            open: Mutex::default(),
            frontier: AtomicU64::new(0),
        }
    }
}

#[derive(Default)]
struct ConeState {
    /// Each thread to the sets that hold it as their own, indexed when this cache admits
    /// the set (condition 2). The only state a cut's walk takes this lock for, and only to
    /// copy one thread's holders.
    index: HashMap<Thread, Vec<Weak<ConeSet>>>,
    /// Registrations added since the last [`prune`](ConeState::prune_if_due).
    added: usize,
    /// How many may be added before the next prune: what the last one kept, at least
    /// [`PRUNE_FLOOR`].
    prune_at: usize,
}

/// The cuts numbered and not yet walked, and the highest number issued.
#[derive(Default)]
struct Open {
    walking: BTreeSet<u64>,
    high: u64,
}

/// The fewest additions between two prunes of a cone's index and stamps.
const PRUNE_FLOOR: usize = 1024;

impl ConeState {
    /// Drop every dead registration, empty row and dead set's stamp once enough were added
    /// since the last prune (ledger #4681: a thread's row is otherwise pruned only when
    /// that thread is cut or admitted again, so rows of threads never cut again would
    /// keep their dead registrations forever). The bound this keeps is the live count at
    /// the last prune plus [`PRUNE_FLOOR`], not today's live count: nothing prunes between
    /// additions, so a mass eviction with no admission after it leaves its dead behind.
    fn prune_if_due(&mut self) {
        if self.added <= self.prune_at.max(PRUNE_FLOOR) {
            return;
        }
        self.index.retain(|_, holders| {
            holders.retain(|w| w.strong_count() > 0);
            !holders.is_empty()
        });
        self.prune_at = self.index.values().map(Vec::len).sum::<usize>();
        self.added = 0;
    }
}

impl Cone {
    /// Index `set`'s own threads in this cache. Every set an entry of this cache rests on,
    /// directly or below, must be admitted, or a cut of its threads is lost.
    pub(crate) fn admit(&self, set: &Arc<ConeSet>) {
        self.admit_stamped(set, 0);
    }

    /// Whether this cache admitted `set` (so it is indexed and stamped here).
    pub(crate) fn owns(&self, set: &ConeSet) -> bool {
        set.owner.load(Ordering::Acquire) == self.id
    }

    /// [`admit`](Self::admit), with the set born already stamped at the greatest of `floor`
    /// (the last cut of any thread it adds itself, which the index never saw) and its
    /// children's stamps (a cut that reached a child before this set registered with it).
    /// A set born stamped later than a request's snapshot is declined by that request's
    /// store: the cut it missed is not lost.
    pub(crate) fn admit_stamped(&self, set: &Arc<ConeSet>, floor: u64) {
        let born = set
            .children
            .iter()
            .map(|c| c.stamp.load(Ordering::Acquire))
            .fold(floor, u64::max);
        set.stamp.fetch_max(born, Ordering::AcqRel);
        set.owner.store(self.id, Ordering::Release);
        let mut state = self.lock();
        for thread in &set.own {
            let holders = state.index.entry(thread.clone()).or_default();
            holders.retain(|w| w.strong_count() > 0);
            holders.push(Arc::downgrade(set));
        }
        state.added += set.own.len();
        state.prune_if_due();
    }

    /// The completed frontier: take it before invoking, store against it.
    pub(crate) fn snapshot(&self) -> u64 {
        self.frontier.load(Ordering::Acquire)
    }

    /// Cut `threads`: number, walk, close. Returns that sequence and how many sets the
    /// walk stamped.
    pub(crate) fn cut<'a>(&self, threads: impl IntoIterator<Item = &'a Thread>) -> (u64, usize) {
        let seq = self.open_cut(None);
        let stamped = self.walk(seq, threads);
        self.close_cut(seq);
        (seq, stamped)
    }

    /// [`cut`](Self::cut) at a sequence the caller numbers (the cache's own, so stamps and
    /// entries' store sequences share one count).
    pub(crate) fn cut_to<'a>(
        &self,
        seq: u64,
        threads: impl IntoIterator<Item = &'a Thread>,
    ) -> (u64, usize) {
        self.open_cut(Some(seq));
        let stamped = self.walk(seq, threads);
        self.close_cut(seq);
        (seq, stamped)
    }

    /// Number a cut and mark it open: O(log open). The caller does this under the lock that
    /// logs the cut, so numbering and logging are one step; the walk follows outside it.
    pub(crate) fn open_cut(&self, numbered: Option<u64>) -> u64 {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        let seq = numbered.unwrap_or(open.high + 1);
        open.high = open.high.max(seq);
        open.walking.insert(seq);
        seq
    }

    /// Whether any cut numbered after `taken` has not finished its walk.
    pub(crate) fn open_after(&self, taken: u64) -> bool {
        let open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        open.walking.range(taken + 1..).next().is_some()
    }

    /// Walk the cone of `threads` for cut `seq`: stamp every set it reaches with an atomic
    /// max, each set before its parents are read (condition 1). Holds no cache lock, and the
    /// index lock only to copy one thread's holders; a parent list's lock one node at a time.
    pub(crate) fn walk<'a>(
        &self,
        seq: u64,
        threads: impl IntoIterator<Item = &'a Thread>,
    ) -> usize {
        let mut stack: Vec<Arc<ConeSet>> = Vec::new();
        for thread in threads {
            let mut state = self.lock();
            if let Some(holders) = state.index.get_mut(thread) {
                holders.retain(|w| w.strong_count() > 0);
                stack.extend(holders.iter().filter_map(Weak::upgrade));
            }
        }
        let mut stamped = 0;
        // Only walks that overlap a later cut need this: a set a later cut stamped is still
        // descended from here (the later walk may not have reached its parents yet, and the
        // frontier may pass this cut first), so it is remembered to be descended once.
        let mut passed: HashSet<u64> = HashSet::new();
        while let Some(set) = stack.pop() {
            let before = set.stamp.fetch_max(seq, Ordering::AcqRel);
            if before == seq || (before > seq && !passed.insert(set.id)) {
                continue;
            }
            if before < seq {
                stamped += 1;
            }
            // Stamped before its parents are read: the order condition 1 needs.
            stack.extend(set.live_parents());
        }
        stamped
    }

    /// Mark cut `seq`'s walk finished and move the frontier up past every finished cut.
    pub(crate) fn close_cut(&self, seq: u64) -> u64 {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        open.walking.remove(&seq);
        let frontier = match open.walking.first() {
            Some(lowest) => lowest - 1,
            None => open.high,
        };
        // Under the open lock, so frontiers publish in order.
        self.frontier.fetch_max(frontier, Ordering::AcqRel);
        frontier
    }

    /// The ids of every set a cut of `threads` would stamp here, without stamping: the same
    /// walk as [`cut`](Self::cut), read-only. What the shadow compares with today's
    /// dependents (`urn:kernel:dependents`, the listeners).
    pub(crate) fn reach<'a>(&self, threads: impl IntoIterator<Item = &'a Thread>) -> HashSet<u64> {
        let mut stack: Vec<Arc<ConeSet>> = Vec::new();
        {
            let state = self.lock();
            for thread in threads {
                if let Some(holders) = state.index.get(thread) {
                    stack.extend(holders.iter().filter_map(Weak::upgrade));
                }
            }
        }
        let mut seen = HashSet::new();
        while let Some(set) = stack.pop() {
            if seen.insert(set.id) {
                stack.extend(set.live_parents());
            }
        }
        seen
    }

    /// What this cache's cone holds, for Step 4's memory readout: index rows, registrations
    /// in those rows, and how many of them are dead. `stamps` counts indexed live sets with
    /// a stamp (the stamp itself is one atomic in the set, no longer a table).
    pub(crate) fn census(&self) -> ConeCensus {
        let state = self.lock();
        let mut census = ConeCensus {
            rows: state.index.len(),
            ..ConeCensus::default()
        };
        for holders in state.index.values() {
            census.registrations += holders.len();
            census.dead_registrations += holders.iter().filter(|w| w.strong_count() == 0).count();
            census.stamps += holders
                .iter()
                .filter_map(Weak::upgrade)
                .filter(|s| s.stamp.load(Ordering::Relaxed) > 0)
                .count();
        }
        census
    }

    /// This cache's stamp on `set` (0 if no cut here has reached it).
    pub(crate) fn stamp(&self, set: &ConeSet) -> u64 {
        set.stamp.load(Ordering::Acquire)
    }

    /// Whether an entry on `set` stored against `stored_at` is still valid in this cache:
    /// one atomic load, no lock. Also the race check (C2).
    pub(crate) fn valid(&self, set: &ConeSet, stored_at: u64) -> bool {
        self.stamp(set) <= stored_at
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ConeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(name: &str) -> Thread {
        Thread::new(name)
    }

    /// A chain of `depth` sets, each adding its own name over the one below; every set
    /// admitted to `cone`. Returns the sets, leaf first.
    fn chain(cone: &Cone, depth: usize) -> Vec<Arc<ConeSet>> {
        let mut sets: Vec<Arc<ConeSet>> = Vec::with_capacity(depth);
        for k in 0..depth {
            let children = sets.last().cloned().into_iter().collect();
            let set = ConeSet::new(vec![t(&format!("urn:chain:{k}"))], children);
            cone.admit(&set);
            sets.push(set);
        }
        sets
    }

    #[test]
    fn a_cut_of_the_leaf_reaches_the_top_at_depth_1_and_1000() {
        for depth in [1, 1000] {
            let cone = Cone::default();
            let sets = chain(&cone, depth);
            let top = sets.last().unwrap();
            let stored_at = cone.snapshot();
            assert!(cone.valid(top, stored_at));
            let (_, stamped) = cone.cut([&t("urn:chain:0")]);
            assert_eq!(stamped, depth, "each set in the cone stamped once");
            assert!(
                !cone.valid(top, stored_at),
                "condition 4: the store's check sees the cut"
            );
            // A store against a snapshot taken after the cut is valid again.
            assert!(cone.valid(top, cone.snapshot()));
        }
    }

    #[test]
    fn a_diamond_is_stamped_once_per_set() {
        let cone = Cone::default();
        let leaf = ConeSet::new(vec![t("urn:leaf")], vec![]);
        let a = ConeSet::new(vec![t("urn:a")], vec![leaf.clone()]);
        let b = ConeSet::new(vec![t("urn:b")], vec![leaf.clone()]);
        let top = ConeSet::new(vec![], vec![a.clone(), b.clone()]);
        for s in [&leaf, &a, &b, &top] {
            cone.admit(s);
        }
        assert_eq!(cone.cut([&t("urn:leaf")]).1, 4);
        assert_eq!(top.nodes_and_edges(), (4, 4));
        let names: Vec<_> = top
            .closure()
            .into_iter()
            .map(|t| t.as_str().to_owned())
            .collect();
        assert_eq!(names, ["urn:a", "urn:b", "urn:leaf"]);
    }

    /// C4: the parent holds the child's SET, so dropping every other handle on the child
    /// (its entry evicted) still lets a cut of the child's thread reach the parent.
    #[test]
    fn a_stored_parent_of_an_evicted_child_is_still_cut() {
        let cone = Cone::default();
        let child = ConeSet::new(vec![t("urn:child")], vec![]);
        cone.admit(&child);
        let parent = ConeSet::new(vec![t("urn:parent")], vec![child]);
        cone.admit(&parent);
        let stored_at = cone.snapshot();
        cone.cut([&t("urn:child")]);
        assert!(!cone.valid(&parent, stored_at));
    }

    /// Condition 3: two caches cutting the same names never invalidate each other.
    #[test]
    fn stamps_are_per_cache() {
        // A set has one owner and carries its owner's stamp; a second cache flattens a
        // foreign set into one of its own (`ReprCache::cone_set`), as built here.
        let (one, two) = (Cone::default(), Cone::default());
        let leaf = ConeSet::new(vec![t("urn:shared")], vec![]);
        let top = ConeSet::new(vec![], vec![leaf.clone()]);
        one.admit(&leaf);
        one.admit(&top);
        let (leaf2, top2) = {
            let leaf = ConeSet::new(vec![t("urn:shared")], vec![]);
            (leaf.clone(), ConeSet::new(vec![], vec![leaf]))
        };
        two.admit(&leaf2);
        two.admit(&top2);
        let at_two = two.snapshot();
        for _ in 0..3 {
            one.cut([&t("urn:shared")]);
        }
        assert!(!one.valid(&top, 0));
        assert!(
            two.valid(&top2, at_two),
            "another cache's cuts left this one alone"
        );
    }

    /// Condition 1: a cut racing a new parent's registration is never lost. Whichever way
    /// each round interleaves, a parent built over the child and checked after building
    /// either was reached by the walk or reads the child's stamp.
    #[test]
    fn a_cut_racing_registration_is_never_lost() {
        for _ in 0..200 {
            let cone = Arc::new(Cone::default());
            let child = ConeSet::new(vec![t("urn:raced")], vec![]);
            cone.admit(&child);
            let snapshot = cone.snapshot();
            let cutter = {
                let cone = cone.clone();
                std::thread::spawn(move || cone.cut([&t("urn:raced")]).0)
            };
            let parent = ConeSet::new(vec![], vec![child.clone()]);
            // The builder's check: the children's stamps against the snapshot.
            let child_clean = cone.valid(&child, snapshot);
            let cut_seq = cutter.join().unwrap();
            assert!(cut_seq > snapshot);
            if child_clean {
                // The builder read before the cut stamped the child, so the walk must
                // have seen the registration and stamped the parent.
                assert!(
                    !cone.valid(&parent, snapshot),
                    "a cut raced the registration and was lost"
                );
            }
        }
    }

    /// Sets held only by other sets are freed once no entry holds the top.
    #[test]
    fn sets_held_only_by_sets_are_freed_with_the_last_holder() {
        let cone = Cone::default();
        let sets = chain(&cone, 50);
        let weak: Vec<Weak<ConeSet>> = sets.iter().map(Arc::downgrade).collect();
        cone.cut([&t("urn:chain:0")]);
        drop(sets);
        assert_eq!(weak.iter().filter(|w| w.strong_count() > 0).count(), 0);
        // The next cut prunes the cut thread's row. Other rows wait for the amortized prune (`dead_registrations_are_bounded`).
        cone.cut([&t("urn:chain:0")]);
        let state = cone.lock();
        assert!(state.index[&t("urn:chain:0")].is_empty());
    }

    /// A row whose thread is never cut or admitted again is pruned anyway once enough was
    /// added since the last prune: dead registrations and stamps stay within the bound
    /// (what the last prune kept, at least `PRUNE_FLOOR`), however many sets come and go.
    #[test]
    fn dead_registrations_are_bounded() {
        let cone = Cone::default();
        let live = chain(&cone, 100);
        let mut worst = 0;
        for round in 0..50 {
            // Each round admits 100 short-lived sets over distinct threads, stamps them,
            // and drops them: 100 dead registrations and stamps a round, never cut again.
            let sets: Vec<_> = (0..100)
                .map(|k| {
                    let set = ConeSet::new(vec![t(&format!("urn:gone:{round}:{k}"))], vec![]);
                    cone.admit(&set);
                    set
                })
                .collect();
            cone.cut(sets.iter().flat_map(|s| s.own.iter()));
            drop(sets);
            let census = cone.census();
            worst = worst.max(census.dead_registrations);
            // `registrations` counts the dead too: the bound is on the live ones (the
            // chain's 100), plus the floor, plus one round's additions past it. Without
            // pruning, 100 more die every round and this fails by round 12.
            let alive = census.registrations - census.dead_registrations;
            assert!(
                census.dead_registrations <= alive + PRUNE_FLOOR + 100,
                "round {round}: {census:?}"
            );
        }
        assert!(worst > 0, "something was dead before a prune");
        cone.cut([&t("urn:chain:0")]);
        assert!(
            !cone.valid(live.last().unwrap(), 0),
            "the live chain still cut"
        );
    }

    /// Condition 2 is the kernel's to keep (every thread an answer adds is admitted); here,
    /// a thread never admitted is a lost cut, which is why the kernel must admit them all.
    #[test]
    fn a_thread_left_out_of_the_index_is_a_lost_cut() {
        let cone = Cone::default();
        let set = ConeSet::new(vec![t("urn:unindexed")], vec![]);
        let stored_at = cone.snapshot();
        cone.cut([&t("urn:unindexed")]);
        assert!(cone.valid(&set, stored_at), "not admitted, so not reached");
        cone.admit(&set);
        cone.cut([&t("urn:unindexed")]);
        assert!(!cone.valid(&set, stored_at));
    }

    /// Ledger #4718: the frontier is the highest number below every open walk, not the
    /// highest finished: a finished 2 behind an open 1 leaves it at 0.
    #[test]
    fn the_frontier_waits_for_the_lowest_open_walk() {
        let cone = Cone::default();
        let (one, two) = (cone.open_cut(None), cone.open_cut(None));
        assert_eq!((one, two), (1, 2));
        assert_eq!(cone.close_cut(two), 0, "2 finished behind an open 1");
        assert_eq!(cone.snapshot(), 0);
        assert!(cone.open_after(0));
        assert_eq!(cone.close_cut(one), 2);
        assert_eq!(cone.snapshot(), 2);
        assert!(!cone.open_after(0));
    }

    /// A walk that finds a set a later cut already stamped still descends from it: the
    /// frontier may pass the earlier cut before the later walk reaches the parents.
    #[test]
    fn an_earlier_walk_descends_through_a_set_a_later_cut_stamped() {
        let cone = Cone::default();
        let sets = chain(&cone, 5);
        let (early, late) = (cone.open_cut(None), cone.open_cut(None));
        // The later cut stamped the leaf and has not walked on.
        sets[0].stamp.fetch_max(late, Ordering::AcqRel);
        cone.walk(early, [&t("urn:chain:0")]);
        cone.close_cut(early);
        assert_eq!(cone.snapshot(), early);
        for set in &sets[1..] {
            assert_eq!(
                cone.stamp(set),
                early,
                "cut {early} is complete at the frontier"
            );
        }
        cone.close_cut(late);
    }

    /// The deliberate "born unstamped" case: a set built while a walk is open, over a
    /// child the walk has not reached, is born with a stale stamp, and the walk, finishing,
    /// stamps it through its registration. Nothing at the frontier before the finish may
    /// have counted it clean: its stamp is above the snapshot once the walk ends.
    #[test]
    fn a_set_born_during_a_walk_is_stamped_when_the_walk_finishes() {
        let cone = Cone::default();
        let child = ConeSet::new(vec![t("urn:born")], vec![]);
        cone.admit(&child);
        let snapshot = cone.snapshot();
        let seq = cone.open_cut(None);
        let parent = ConeSet::new(vec![], vec![child.clone()]);
        cone.admit(&parent);
        assert!(
            cone.valid(&parent, snapshot),
            "born stale: the walk is open"
        );
        assert!(
            cone.open_after(snapshot),
            "so a store against it must decline"
        );
        cone.walk(seq, [&t("urn:born")]);
        assert!(
            !cone.valid(&parent, snapshot),
            "the finished walk reached it"
        );
        cone.close_cut(seq);
        assert!(!cone.open_after(snapshot));
    }

    /// Condition 1 under concurrency, walks outside any lock: builders race several cuts.
    #[test]
    fn concurrent_walks_and_builders_never_lose_a_cut() {
        for _ in 0..100 {
            let cone = Arc::new(Cone::default());
            let child = ConeSet::new(vec![t("urn:conc")], vec![]);
            cone.admit(&child);
            let snapshot = cone.snapshot();
            let cutters: Vec<_> = (0..3)
                .map(|_| {
                    let cone = cone.clone();
                    std::thread::spawn(move || cone.cut([&t("urn:conc")]).0)
                })
                .collect();
            let parent = ConeSet::new(vec![], vec![child.clone()]);
            cone.admit(&parent);
            for c in cutters {
                c.join().unwrap();
            }
            assert!(
                !cone.valid(&parent, snapshot),
                "every walk finished: parent cut"
            );
            assert_eq!(cone.snapshot(), 3);
        }
    }
}
