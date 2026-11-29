//! **Shared golden-thread sets** (ledger #4581, `docs/design/golden-thread-cost.md` §3.A).
//!
//! Every cacheable answer carries the full transitive union of the threads beneath it
//! (R4.1). As private `BTreeSet<Thread>` copies, a request at depth `S` paid for all `S` of
//! them, about 175 ns a thread on the answer, and a deep composition's memory grew with the
//! square of its requests. Here a set is a persistent (immutable, structurally shared)
//! ordered set behind an `Arc`, so a composite over one sub-request shares its child's set
//! and adds its own name in O(log S).
//!
//! Two pieces:
//!
//! - **Interned names.** A thread name is interned to a [`Handle`]: an `Arc` holding a
//!   64-bit id and the name. Ids come from a counter that is never reused. The table maps a
//!   name to a `Weak` handle, so a name keeps its id exactly as long as anything holds a
//!   handle to it (a set in the cache, an in-flight request's dependency set, a
//!   representation a caller holds), and the table forgets a name when the last handle
//!   goes. An id therefore never aliases two names, and a set can never hold an id the
//!   table has forgotten: the two silent failures §4 names. The table is process-wide,
//!   because a representation declares its threads before any kernel sees it; ids mean the
//!   same thing in every kernel of the process and nothing outside it.
//! - **The set.** A treap keyed by id with a priority derived from the id alone, so its
//!   shape is a function of its members: the same members make the same tree however they
//!   were inserted. Union is the join-based algorithm, and stops at a subtree both
//!   operands share (`Arc::ptr_eq`), so a union of two sets derived from a common one costs
//!   the difference, not the size.
//!
//! - **Witnesses** (`docs/design/golden-thread-cost.md` §8, a PROTOTYPE). The result of a
//!   top-level union or insertion remembers, by address, a few sets it is known to contain and
//!   a set it is a small delta over. A union asks them first: an operand known to contain the
//!   other is the answer, and an operand known to contain the other's basis needs only the
//!   other's delta. That is what an accumulator needs, whose new input holds members it
//!   already has but none of its nodes. The witness is never read for membership.
//!
//! Correctness rests on one rule: **a set holds a handle for every member**, so any name a
//! live set contains interns to that set's id. Membership by name is then "intern the name
//! and test the id", and a cut log that holds the handles of the names it records tests
//! membership without the table at all.

use std::collections::{BTreeSet, HashMap};
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};

use crate::repr::Thread;

/// One interned thread name: a never-reused id and the name it stands for. Shared by every
/// set that contains it; the table holds it weakly.
#[derive(Debug)]
pub(crate) struct Interned {
    id: u64,
    name: Thread,
}

/// A reference-counted handle on an interned name.
pub(crate) type Handle = Arc<Interned>;

impl Interned {
    /// The name's id: unique for as long as this handle (or any clone of it) lives, and
    /// never given to another name afterwards.
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// The thread's name.
    pub(crate) fn thread(&self) -> &Thread {
        &self.name
    }
}

const SHARDS: usize = 16;

/// The process-wide intern table: name → weak handle, split into shards by the name's hash
/// so concurrent requests interning different names rarely meet on one lock.
struct Table {
    hasher: std::collections::hash_map::RandomState,
    shards: Vec<Mutex<HashMap<String, Weak<Interned>>>>,
}

static TABLE: LazyLock<Table> = LazyLock::new(|| Table {
    hasher: std::collections::hash_map::RandomState::new(),
    shards: (0..SHARDS).map(|_| Mutex::new(HashMap::new())).collect(),
});

/// The id counter: 64 bits and only ever incremented, so an id is never reused.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl Table {
    fn shard(&self, name: &str) -> &Mutex<HashMap<String, Weak<Interned>>> {
        &self.shards[(self.hasher.hash_one(name) as usize) % SHARDS]
    }
}

/// Lock a shard, past a poisoning: the map is consistent after every statement that
/// touches it, and the drop below must never panic.
fn lock(
    shard: &Mutex<HashMap<String, Weak<Interned>>>,
) -> std::sync::MutexGuard<'_, HashMap<String, Weak<Interned>>> {
    shard
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Drop for Interned {
    /// The last handle went: forget the name, unless it has already been interned afresh
    /// (a concurrent `intern` found this handle dead and replaced it), in which case the
    /// entry is the new handle's and stays.
    fn drop(&mut self) {
        let mut shard = lock(TABLE.shard(self.name.as_str()));
        if let Some(weak) = shard.get(self.name.as_str()) {
            if std::ptr::eq(weak.as_ptr(), self as *const Interned) {
                shard.remove(self.name.as_str());
            }
        }
    }
}

/// The handle for `name`, interning it when no handle is alive.
pub(crate) fn intern(name: &str) -> Handle {
    let mut shard = lock(TABLE.shard(name));
    if let Some(handle) = shard.get(name).and_then(Weak::upgrade) {
        return handle;
    }
    let handle = Arc::new(Interned {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        name: Thread::new(name),
    });
    shard.insert(name.to_string(), Arc::downgrade(&handle));
    handle
}

/// The live handle for `name`, if any set (or anything else) holds one. `None` means no
/// set anywhere contains the name.
pub(crate) fn lookup(name: &str) -> Option<Handle> {
    lock(TABLE.shard(name)).get(name).and_then(Weak::upgrade)
}

/// The treap priority of an id: a fixed mix of it (SplitMix64's finalizer), so a set's
/// shape depends only on its members.
fn priority(id: u64) -> u64 {
    let mut z = id.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[derive(Debug)]
struct Node {
    item: Handle,
    priority: u64,
    len: usize,
    left: ThreadSet,
    right: ThreadSet,
    /// What is known about how the set rooted here was made, when it was the result of a
    /// top-level union or insertion. Only ever a shortcut: never consulted for membership.
    witness: Option<Box<Witness>>,
}

/// How many known subsets a set remembers.
const PARTS: usize = 6;

/// The most members a basis delta holds.
const DELTA: usize = 16;

/// How many bases a set remembers, nearest first.
const BASES: usize = 6;

/// A set this one is exactly a small delta over, and the delta.
type Basis = (Weak<Node>, Vec<Handle>);

/// Facts about a set that are true by construction, because sets are immutable: the sets it
/// is known to contain, and a basis it is known to be a small delta over. A `Weak` is never
/// upgraded here, only compared by address: holding it keeps its allocation, so no other set
/// can ever have that address, and the fact it records stays true whether or not the set it
/// names is still alive.
#[derive(Debug, Default)]
struct Witness {
    /// Sets this one contains.
    parts: Vec<Weak<Node>>,
    /// This set is exactly `basis ∪ delta`, for each basis: the set it was made from, then
    /// that set's own bases with the deltas added up, so a receiver that knows an older
    /// version still finds one.
    bases: Vec<Basis>,
}

#[cfg(test)]
thread_local! {
    /// How many unions this thread answered from witnesses.
    static SHORTCUTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A persistent set of golden threads, shared by reference: cloning it is one atomic
/// increment, and every operation returns a new set that shares what it did not change.
#[derive(Clone, Debug, Default)]
pub(crate) struct ThreadSet(Option<Arc<Node>>);

impl ThreadSet {
    /// The empty set.
    pub(crate) const fn new() -> Self {
        ThreadSet(None)
    }

    fn node(item: Handle, left: ThreadSet, right: ThreadSet) -> ThreadSet {
        let len = 1 + left.len() + right.len();
        ThreadSet(Some(Arc::new(Node {
            priority: priority(item.id),
            item,
            len,
            left,
            right,
            witness: None,
        })))
    }

    /// The address this set's root lives at, if it has one.
    fn addr(&self) -> Option<*const Node> {
        self.0.as_ref().map(Arc::as_ptr)
    }

    fn witness(&self) -> Option<&Witness> {
        self.0.as_ref().and_then(|node| node.witness.as_deref())
    }

    /// Whether this set is known to contain the set at `addr` (itself included).
    fn knows(&self, addr: *const Node) -> bool {
        if self.addr() == Some(addr) {
            return true;
        }
        self.witness().is_some_and(|w| {
            w.parts.iter().any(|part| part.as_ptr() == addr)
                || w.bases.iter().any(|(base, _)| base.as_ptr() == addr)
        })
    }

    /// This set with the witness `witness` on its root. The members are unchanged; when the
    /// root is not shared yet it is moved, not copied.
    fn witnessed(self, witness: Witness) -> ThreadSet {
        let Some(node) = self.0 else {
            return self;
        };
        let node = match Arc::try_unwrap(node) {
            Ok(mut node) => {
                node.witness = Some(Box::new(witness));
                node
            }
            Err(shared) => Node {
                item: Arc::clone(&shared.item),
                priority: shared.priority,
                len: shared.len,
                left: shared.left.clone(),
                right: shared.right.clone(),
                witness: Some(Box::new(witness)),
            },
        };
        ThreadSet(Some(Arc::new(node)))
    }

    /// The parts a set made from `operands` knows: the operands, then what each knows,
    /// without repeats, at most [`PARTS`].
    fn parts_of(operands: &[&ThreadSet]) -> Vec<Weak<Node>> {
        let mut parts: Vec<Weak<Node>> = Vec::with_capacity(PARTS);
        let push = |weak: Weak<Node>, parts: &mut Vec<Weak<Node>>| {
            if parts.len() < PARTS && !parts.iter().any(|p| p.as_ptr() == weak.as_ptr()) {
                parts.push(weak);
            }
        };
        for operand in operands {
            if let Some(node) = &operand.0 {
                push(Arc::downgrade(node), &mut parts);
            }
        }
        for operand in operands {
            if let Some(w) = operand.witness() {
                for part in &w.parts {
                    push(part.clone(), &mut parts);
                }
                for (base, _) in &w.bases {
                    push(base.clone(), &mut parts);
                }
            }
        }
        parts
    }

    /// The members of a small set, for a basis delta.
    fn small(&self) -> Option<Vec<Handle>> {
        (self.len() <= DELTA).then(|| self.iter().cloned().collect())
    }

    /// The union, from what the witnesses know, when that is enough: `Some` only when the
    /// answer is one operand, or one operand plus a small delta.
    fn known_union(&self, other: &ThreadSet) -> Option<ThreadSet> {
        let known = self.known_union_inner(other);
        #[cfg(test)]
        if known.is_some() {
            SHORTCUTS.with(|count| count.set(count.get() + 1));
        }
        known
    }

    fn known_union_inner(&self, other: &ThreadSet) -> Option<ThreadSet> {
        let (Some(a), Some(b)) = (other.addr(), self.addr()) else {
            return None;
        };
        if self.knows(a) {
            return Some(self.clone());
        }
        if other.knows(b) {
            return Some(other.clone());
        }
        // other = base ∪ delta and self ⊇ base, so self ∪ other = self ∪ delta.
        for (big, small) in [(self, other), (other, self)] {
            let Some(w) = small.witness() else { continue };
            for (base, delta) in &w.bases {
                if big.knows(base.as_ptr()) {
                    let mut added = Vec::new();
                    let mut joined = big.clone();
                    for h in delta {
                        let next = joined.insert(h);
                        if !next.same(&joined) {
                            added.push(Arc::clone(h));
                            joined = next;
                        }
                    }
                    if added.is_empty() {
                        return Some(big.clone());
                    }
                    let bases = ThreadSet::bases_over(big, added);
                    let parts = ThreadSet::parts_of(&[big, small]);
                    return Some(joined.witnessed(Witness { parts, bases }));
                }
            }
        }
        None
    }

    /// The bases of a set that is exactly `base ∪ delta`: that, then each of `base`'s own
    /// bases with `delta` added, while the delta stays small.
    fn bases_over(base: &ThreadSet, delta: Vec<Handle>) -> Vec<Basis> {
        let Some(node) = &base.0 else {
            return Vec::new();
        };
        let mut bases = Vec::with_capacity(BASES);
        if let Some(w) = base.witness() {
            for (older, earlier) in &w.bases {
                if bases.len() + 1 >= BASES || earlier.len() + delta.len() > DELTA {
                    break;
                }
                let mut sum = earlier.clone();
                sum.extend(delta.iter().cloned());
                bases.push((older.clone(), sum));
            }
        }
        bases.insert(0, (Arc::downgrade(node), delta));
        bases
    }

    /// `node`, reusing `original` when nothing below it changed.
    fn rebuild(original: &Arc<Node>, left: ThreadSet, right: ThreadSet) -> ThreadSet {
        if left.same(&original.left) && right.same(&original.right) {
            return ThreadSet(Some(Arc::clone(original)));
        }
        ThreadSet::node(Arc::clone(&original.item), left, right)
    }

    /// Whether the two sets are the same shared tree (not merely equal).
    fn same(&self, other: &ThreadSet) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// How many threads.
    pub(crate) fn len(&self) -> usize {
        self.0.as_ref().map_or(0, |node| node.len)
    }

    /// Whether the set is empty.
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    /// Whether the set holds the thread interned as `id`.
    pub(crate) fn contains_id(&self, id: u64) -> bool {
        let mut at = &self.0;
        while let Some(node) = at {
            at = match id.cmp(&node.item.id) {
                std::cmp::Ordering::Less => &node.left.0,
                std::cmp::Ordering::Greater => &node.right.0,
                std::cmp::Ordering::Equal => return true,
            };
        }
        false
    }

    /// Whether the set holds the thread named `name`. Sound because a set holds a handle
    /// for each member: a name it contains is alive, and interns to the member's id.
    #[cfg(test)]
    pub(crate) fn contains(&self, name: &str) -> bool {
        !self.is_empty() && lookup(name).is_some_and(|handle| self.contains_id(handle.id))
    }

    /// Split by `id`: the members below it and the members above it (`id` itself dropped).
    fn split(&self, id: u64) -> (ThreadSet, ThreadSet) {
        let Some(node) = &self.0 else {
            return (ThreadSet::new(), ThreadSet::new());
        };
        match id.cmp(&node.item.id) {
            std::cmp::Ordering::Equal => (node.left.clone(), node.right.clone()),
            std::cmp::Ordering::Less => {
                let (less, more) = node.left.split(id);
                (less, ThreadSet::rebuild(node, more, node.right.clone()))
            }
            std::cmp::Ordering::Greater => {
                let (less, more) = node.right.split(id);
                (ThreadSet::rebuild(node, node.left.clone(), less), more)
            }
        }
    }

    /// The union of the two sets, sharing every subtree that one of them contributes whole,
    /// and skipping the walk when the witnesses already know the answer.
    pub(crate) fn union(&self, other: &ThreadSet) -> ThreadSet {
        match (&self.0, &other.0) {
            (None, _) => return other.clone(),
            (_, None) => return self.clone(),
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => return self.clone(),
            _ => {}
        }
        if let Some(known) = self.known_union(other) {
            return known;
        }
        let out = self.union_tree(other);
        if out.same(self) || out.same(other) {
            return out;
        }
        let bases = if let Some(delta) = other.small() {
            ThreadSet::bases_over(self, delta)
        } else if let Some(delta) = self.small() {
            ThreadSet::bases_over(other, delta)
        } else {
            Vec::new()
        };
        let parts = ThreadSet::parts_of(&[self, other]);
        out.witnessed(Witness { parts, bases })
    }

    /// `item` inserted, with no witness.
    fn insert(&self, item: &Handle) -> ThreadSet {
        if self.contains_id(item.id) {
            return self.clone();
        }
        self.union_tree(&ThreadSet::node(
            Arc::clone(item),
            ThreadSet::new(),
            ThreadSet::new(),
        ))
    }

    /// The union itself: the join-based algorithm.
    fn union_tree(&self, other: &ThreadSet) -> ThreadSet {
        let (a, b) = match (&self.0, &other.0) {
            (None, _) => return other.clone(),
            (_, None) => return self.clone(),
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => return self.clone(),
            (Some(a), Some(b)) => (a, b),
        };
        // The root of higher priority is the root of the union; split the other around it.
        // Equal roots are one member: the larger side keeps it, so a union with a subset
        // hands the larger operand back whole rather than rebuilding its path.
        let a_first = match (a.priority, a.item.id).cmp(&(b.priority, b.item.id)) {
            std::cmp::Ordering::Equal => a.len >= b.len,
            order => order == std::cmp::Ordering::Greater,
        };
        let (top, rest) = if a_first { (a, &other) } else { (b, &self) };
        let (less, more) = rest.split(top.item.id);
        let left = top.left.union_tree(&less);
        let right = top.right.union_tree(&more);
        ThreadSet::rebuild(top, left, right)
    }

    /// This set with `item` in it.
    pub(crate) fn with(&self, item: Handle) -> ThreadSet {
        self.with_all(std::iter::once(item))
    }

    /// This set with every handle in `items`, witnessed as a delta over this one.
    fn with_all(&self, items: impl IntoIterator<Item = Handle>) -> ThreadSet {
        let mut added = Vec::new();
        let mut out = self.clone();
        for item in items {
            let next = out.insert(&item);
            if !next.same(&out) {
                added.push(item);
                out = next;
            }
        }
        if added.is_empty() || self.is_empty() {
            return out;
        }
        let bases = if added.len() <= DELTA {
            ThreadSet::bases_over(self, added)
        } else {
            Vec::new()
        };
        let parts = ThreadSet::parts_of(&[self]);
        out.witnessed(Witness { parts, bases })
    }

    /// This set with the thread named `name` in it.
    pub(crate) fn with_name(&self, name: &str) -> ThreadSet {
        self.with(intern(name))
    }

    /// This set with every thread in `names` in it.
    pub(crate) fn with_names<'a>(&self, names: impl IntoIterator<Item = &'a Thread>) -> ThreadSet {
        self.with_all(names.into_iter().map(|thread| intern(thread.as_str())))
    }

    /// The set of `names`.
    pub(crate) fn from_names<'a>(names: impl IntoIterator<Item = &'a Thread>) -> ThreadSet {
        ThreadSet::new().with_names(names)
    }

    /// Every member's handle, in id order.
    pub(crate) fn iter(&self) -> Iter<'_> {
        let mut iter = Iter { stack: Vec::new() };
        iter.descend(&self.0);
        iter
    }

    /// The members by name: what the public accessors hand out.
    pub(crate) fn to_btree(&self) -> BTreeSet<Thread> {
        self.iter().map(|handle| handle.name.clone()).collect()
    }
}

/// In-order iteration over a [`ThreadSet`], with an explicit stack.
pub(crate) struct Iter<'a> {
    stack: Vec<&'a Node>,
}

impl<'a> Iter<'a> {
    fn descend(&mut self, mut at: &'a Option<Arc<Node>>) {
        while let Some(node) = at {
            self.stack.push(node);
            at = &node.left.0;
        }
    }
}

impl<'a> Iterator for Iter<'a> {
    type Item = &'a Handle;

    fn next(&mut self) -> Option<Self::Item> {
        let node = self.stack.pop()?;
        self.descend(&node.right.0);
        Some(&node.item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(set: &ThreadSet) -> Vec<String> {
        let mut out: Vec<String> = set.iter().map(|h| h.name.as_str().to_string()).collect();
        out.sort();
        out
    }

    #[test]
    fn a_live_name_keeps_its_id_and_a_dead_one_is_forgotten() {
        let a = intern("urn:test:thread-set:keep");
        let again = intern("urn:test:thread-set:keep");
        assert!(Arc::ptr_eq(&a, &again));
        let id = a.id();
        drop(a);
        drop(again);
        assert!(
            lookup("urn:test:thread-set:keep").is_none(),
            "forgotten with its last handle"
        );
        let fresh = intern("urn:test:thread-set:keep");
        assert_ne!(fresh.id(), id, "an id is never reused");
    }

    #[test]
    fn a_set_holds_its_members_alive() {
        let set = ThreadSet::new().with_name("urn:test:thread-set:held");
        assert!(lookup("urn:test:thread-set:held").is_some());
        assert!(set.contains("urn:test:thread-set:held"));
        drop(set);
        assert!(lookup("urn:test:thread-set:held").is_none());
    }

    #[test]
    fn union_is_the_set_union_and_shares_a_common_operand() {
        let base = (0..200).fold(ThreadSet::new(), |set, n| {
            set.with_name(&format!("urn:test:thread-set:u:{n}"))
        });
        let plus = base.with_name("urn:test:thread-set:u:extra");
        assert_eq!(plus.len(), 201);
        let union = base.union(&plus);
        assert_eq!(union.len(), 201);
        assert!(union.same(&plus), "the larger operand comes back whole");
        assert!(base.union(&base).same(&base));
        let other = (150..300).fold(ThreadSet::new(), |set, n| {
            set.with_name(&format!("urn:test:thread-set:u:{n}"))
        });
        let both = base.union(&other);
        assert_eq!(both.len(), 300);
        let expected: BTreeSet<String> = names(&base).into_iter().chain(names(&other)).collect();
        assert_eq!(names(&both), expected.into_iter().collect::<Vec<_>>());
        for n in 0..300 {
            assert!(both.contains(&format!("urn:test:thread-set:u:{n}")));
        }
        assert!(!both.contains("urn:test:thread-set:u:absent"));
    }

    #[test]
    fn iteration_is_in_id_order_and_complete() {
        let set = (0..64).fold(ThreadSet::new(), |set, n| {
            set.with_name(&format!("urn:test:thread-set:i:{}", 63 - n))
        });
        let ids: Vec<u64> = set.iter().map(|h| h.id()).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        assert_eq!(ids, sorted);
        assert_eq!(ids.len(), 64);
        assert_eq!(set.to_btree().len(), 64);
    }

    #[test]
    fn the_shape_depends_only_on_the_members() {
        let handles: Vec<Handle> = (0..100)
            .map(|n| intern(&format!("urn:test:thread-set:shape:{n}")))
            .collect();
        let forward = handles
            .iter()
            .fold(ThreadSet::new(), |s, h| s.with(h.clone()));
        let backward = handles
            .iter()
            .rev()
            .fold(ThreadSet::new(), |s, h| s.with(h.clone()));
        fn shape(set: &ThreadSet) -> Vec<(u64, usize)> {
            let mut out = Vec::new();
            fn walk(at: &ThreadSet, out: &mut Vec<(u64, usize)>) {
                if let Some(node) = &at.0 {
                    out.push((node.item.id, node.len));
                    walk(&node.left, out);
                    walk(&node.right, out);
                }
            }
            walk(set, &mut out);
            out
        }
        assert_eq!(shape(&forward), shape(&backward));
    }

    #[test]
    fn witnessed_unions_are_the_set_union() {
        // Random unions and insertions over a pool, with the accumulator pattern mixed in so
        // the witness shortcuts fire, against a `BTreeSet` oracle after every step.
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % bound as u64) as usize
        };
        let mut pool: Vec<(ThreadSet, BTreeSet<String>)> =
            vec![(ThreadSet::new(), BTreeSet::new())];
        let mut fresh = 0u32;
        SHORTCUTS.with(|c| c.set(0));
        for _ in 0..4_000 {
            let (set, oracle) = match next(4) {
                0 => {
                    let (s, o) = &pool[next(pool.len())];
                    let name = format!("urn:test:thread-set:w:{}", next(300));
                    let mut o = o.clone();
                    o.insert(name.clone());
                    (s.with_name(&name), o)
                }
                1 => {
                    // A fresh name on the newest set: chains, so bases are recent.
                    let (s, o) = pool.last().unwrap();
                    fresh += 1;
                    let name = format!("urn:test:thread-set:w:f{fresh}");
                    let mut o = o.clone();
                    o.insert(name.clone());
                    (s.with_name(&name), o)
                }
                _ => {
                    let at = pool.len().saturating_sub(1 + next(8));
                    let (a, oa) = &pool[at];
                    let (b, ob) = &pool[next(pool.len())];
                    let (s, o) = if next(2) == 0 {
                        (a.union(b), oa)
                    } else {
                        (b.union(a), oa)
                    };
                    (s, o.union(ob).cloned().collect())
                }
            };
            assert_eq!(names(&set), oracle.iter().cloned().collect::<Vec<_>>());
            assert_eq!(set.len(), oracle.len());
            pool.push((set, oracle));
            if pool.len() > 64 {
                pool.remove(next(32));
            }
        }
        assert!(
            SHORTCUTS.with(|c| c.get()) > 100,
            "the shortcuts were exercised"
        );
    }

    #[test]
    fn an_accumulator_over_a_chain_is_known_without_a_walk() {
        // acc(k) = acc(k-1) ∪ seq(k), where seq(k) = seq(k-1) + one: acc(k-1) knows
        // seq(k-1), so the union is acc(k-1) plus seq(k)'s one new thread.
        SHORTCUTS.with(|c| c.set(0));
        let mut seq = ThreadSet::new();
        let mut acc = ThreadSet::new();
        for k in 0..500 {
            seq = seq.with_name(&format!("urn:test:thread-set:acc:s{k}"));
            acc = acc
                .union(&seq)
                .with_name(&format!("urn:test:thread-set:acc:a{k}"));
        }
        assert_eq!(acc.len(), 1_000);
        assert!(
            SHORTCUTS.with(|c| c.get()) >= 498,
            "every union after the first two"
        );
        let next = seq.with_name("urn:test:thread-set:acc:s500");
        let (base, delta) = &next.witness().unwrap().bases[0];
        assert_eq!(delta.len(), 1);
        assert!(acc.knows(base.as_ptr()));
    }

    #[test]
    fn a_set_read_several_steps_late_is_known_through_its_bases() {
        // acc(k) = acc(k-1) ∪ seq(3k): the chain grew by three since acc last read it, so
        // only an older basis of seq(3k) is one acc knows.
        SHORTCUTS.with(|c| c.set(0));
        let mut seq = ThreadSet::new();
        let mut acc = ThreadSet::new();
        for k in 0..300 {
            for step in 0..3 {
                seq = seq.with_name(&format!("urn:test:thread-set:late:s{k}:{step}"));
            }
            acc = acc
                .union(&seq)
                .with_name(&format!("urn:test:thread-set:late:a{k}"));
        }
        assert_eq!(acc.len(), 1_200);
        assert!(SHORTCUTS.with(|c| c.get()) >= 298, "every union after the first two");
    }

    #[test]
    fn a_chain_of_insertions_shares_its_prefix() {
        // What a chain does: each level is the level below plus one name. The sets share,
        // so holding all of them costs far less than the sum of their sizes.
        let mut levels = vec![ThreadSet::new()];
        for n in 0..2_000 {
            let next = levels
                .last()
                .unwrap()
                .with_name(&format!("urn:test:thread-set:c:{n}"));
            levels.push(next);
        }
        assert_eq!(levels.last().unwrap().len(), 2_000);
        let mut nodes = std::collections::HashSet::new();
        fn count(at: &ThreadSet, nodes: &mut std::collections::HashSet<usize>) {
            if let Some(node) = &at.0 {
                if nodes.insert(Arc::as_ptr(node) as usize) {
                    count(&node.left, nodes);
                    count(&node.right, nodes);
                }
            }
        }
        for level in &levels {
            count(level, &mut nodes);
        }
        let total: usize = levels.iter().map(ThreadSet::len).sum();
        assert!(
            nodes.len() * 20 < total,
            "{} distinct nodes for {total} memberships",
            nodes.len()
        );
    }
}
