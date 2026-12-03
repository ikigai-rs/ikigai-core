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

impl ConeSet {
    /// A set adding `own` over `children`, registered with each child as a parent before
    /// it is returned, so no caller can read the children's stamps first (condition 1).
    pub(crate) fn new(own: Vec<Thread>, children: Vec<Arc<ConeSet>>) -> Arc<ConeSet> {
        let set = Arc::new(ConeSet {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            own,
            children,
            parents: Mutex::new(Vec::new()),
            owner: AtomicU64::new(0),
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

/// One cache's view of the cone: its stamps and its thread index.
pub(crate) struct Cone {
    id: u64,
    state: Mutex<ConeState>,
}

impl Default for Cone {
    fn default() -> Self {
        Cone {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            state: Mutex::default(),
        }
    }
}

#[derive(Default)]
struct ConeState {
    /// This cache's cut counter.
    seq: u64,
    /// Each set's stamp in this cache: the sequence of the last cut whose cone held it.
    stamps: HashMap<u64, (Weak<ConeSet>, u64)>,
    /// Each thread to the sets that hold it as their own, indexed when this cache admits
    /// the set (condition 2).
    index: HashMap<Thread, Vec<Weak<ConeSet>>>,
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
        let mut state = self.lock();
        let born = set
            .children
            .iter()
            .filter_map(|c| state.stamps.get(&c.id).map(|(_, s)| *s))
            .fold(floor, u64::max);
        if born > 0 {
            state.stamps.insert(set.id, (Arc::downgrade(set), born));
        }
        set.owner.store(self.id, Ordering::Release);
        for thread in &set.own {
            let holders = state.index.entry(thread.clone()).or_default();
            holders.retain(|w| w.strong_count() > 0);
            holders.push(Arc::downgrade(set));
        }
    }

    /// The cut counter now: take it before invoking, store against it.
    pub(crate) fn snapshot(&self) -> u64 {
        self.lock().seq
    }

    /// Cut `threads`: stamp every set in their cones once with a new sequence. Returns
    /// that sequence and how many sets the walk stamped.
    pub(crate) fn cut<'a>(&self, threads: impl IntoIterator<Item = &'a Thread>) -> (u64, usize) {
        self.cut_numbered(None, threads)
    }

    /// [`cut`](Self::cut) at a sequence the caller numbers (the cache's own, so stamps and
    /// entries' store sequences share one count).
    pub(crate) fn cut_to<'a>(
        &self,
        seq: u64,
        threads: impl IntoIterator<Item = &'a Thread>,
    ) -> (u64, usize) {
        self.cut_numbered(Some(seq), threads)
    }

    fn cut_numbered<'a>(
        &self,
        numbered: Option<u64>,
        threads: impl IntoIterator<Item = &'a Thread>,
    ) -> (u64, usize) {
        let mut state = self.lock();
        state.seq = numbered.unwrap_or(state.seq + 1);
        let seq = state.seq;
        let mut stack: Vec<Arc<ConeSet>> = Vec::new();
        for thread in threads {
            if let Some(holders) = state.index.get_mut(thread) {
                holders.retain(|w| w.strong_count() > 0);
                stack.extend(holders.iter().filter_map(Weak::upgrade));
            }
        }
        let mut stamped = 0;
        while let Some(set) = stack.pop() {
            let slot = state
                .stamps
                .entry(set.id)
                .or_insert_with(|| (Arc::downgrade(&set), 0));
            if slot.1 == seq {
                continue;
            }
            slot.1 = seq;
            stamped += 1;
            // Stamped before its parents are read: the order condition 1 needs.
            stack.extend(set.live_parents());
        }
        state.stamps.retain(|_, (w, _)| w.strong_count() > 0);
        (seq, stamped)
    }

    /// This cache's stamp on `set` (0 if no cut here has reached it).
    pub(crate) fn stamp(&self, set: &ConeSet) -> u64 {
        self.lock().stamps.get(&set.id).map_or(0, |(_, s)| *s)
    }

    /// Whether an entry on `set` stored against `stored_at` is still valid in this cache.
    /// Also the race check (C2): a store against a snapshot is declined when this is false.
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
        let (one, two) = (Cone::default(), Cone::default());
        let leaf = ConeSet::new(vec![t("urn:shared")], vec![]);
        let top = ConeSet::new(vec![], vec![leaf.clone()]);
        for cone in [&one, &two] {
            cone.admit(&leaf);
            cone.admit(&top);
        }
        let at_two = two.snapshot();
        for _ in 0..3 {
            one.cut([&t("urn:shared")]);
        }
        assert!(!one.valid(&top, 0));
        assert!(
            two.valid(&top, at_two),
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
        // The next cut prunes this cache's stamps of the freed sets, and the cut thread's
        // index. Other threads' index rows keep dead registrations until they are cut or
        // admitted again: bounded by what was admitted, and measured in Step 4.
        cone.cut([&t("urn:chain:0")]);
        let state = cone.lock();
        assert!(state.stamps.is_empty());
        assert!(state.index[&t("urn:chain:0")].is_empty());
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
}
