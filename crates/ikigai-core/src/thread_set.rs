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
//! - **Containment witnesses** (ledger #4591, `docs/design/golden-thread-cost.md` §8.2.5).
//!   The root of a set made by a top-level union or insertion remembers, by address, a few
//!   sets it is known to contain (its **parts**) and a short chain of sets it is exactly a
//!   small delta over (its **bases**). A union asks them before it walks: an operand known to
//!   contain the other is the answer, and an operand known to contain a basis of the other
//!   needs only that basis's delta. That is what an accumulator needs, whose new input holds
//!   members it already has but none of its nodes; without it, each step walks the whole
//!   input and the composition is quadratic (§8.1). A witness is only ever a shortcut to the
//!   answer a walk would give: it is never read for membership, iteration, the readout, the
//!   race check or the cut log.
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
    /// top-level union or insertion; `None` otherwise. Read only by [`ThreadSet::union`] to
    /// skip a walk, never for membership, iteration, the readout, the race check or the cut
    /// log: those walk the tree, so what they see does not depend on it.
    witness: Option<Box<Witness>>,
}

/// How many parts (sets known to be contained) a witness keeps. Each costs every later union
/// one address comparison per operand, and pins one 64-byte allocation after its set dies.
/// Six holds the operands of the union that made the set, then the nearest of what they knew,
/// which is as far back as an accumulator or a two-level recursion looks (§8.3).
const PARTS: usize = 6;

/// How many bases a witness keeps, nearest first. A receiver that last read a set this many
/// steps ago still finds it; six covers the stride-3 accumulator and the nested recursion of
/// §8.3 with room to spare, at the same comparison and allocation cost as a part.
const BASES: usize = 6;

/// The most threads a basis delta holds. A shortcut inserts its delta into the receiver,
/// O(|delta| log S), so past a few dozen threads the walk it replaces would be as cheap; and
/// the deltas are cloned into each new witness, so their sum bounds its size (at most
/// `BASES * DELTA` handle clones).
const DELTA: usize = 16;

/// A set this one is exactly a small delta over (`self = basis ∪ delta`), and that delta.
type Basis = (Weak<Node>, Vec<Handle>);

/// Facts about a set that are true by construction, because sets are immutable:
///
/// - a union contains its operands, and everything they are known to contain;
/// - an insertion is the set it inserted into, plus what it inserted;
/// - a set over a basis is also over that basis's own bases, with the deltas added up.
///
/// **Addresses, never upgrades.** A `Weak` here is only compared by address
/// ([`Weak::as_ptr`]) and never upgraded, so a witness cannot keep a set alive or read one.
/// Holding the `Weak` keeps its node's allocation, so no other node can be given that address
/// while the witness lives, and the fact it records stays true after the set it names is
/// dropped. A dead part pins only its 64-byte allocation, not its contents, so dead parts do
/// not chain.
///
/// **Handles stay weak** (§8.2.5). A witness holds no `Weak` to a handle. A delta holds strong
/// handles only of members of the set that owns the witness, which that set's nodes already
/// hold, so no name is kept interned beyond the set that contains it.
#[derive(Debug, Default)]
struct Witness {
    /// Sets this one contains: the operands it was made from, then what their witnesses knew.
    /// At most [`PARTS`], without repeats.
    parts: Vec<Weak<Node>>,
    /// This set is exactly `basis ∪ delta` for each entry: first the set it was made from,
    /// then that set's own bases with the deltas added up while they stay within [`DELTA`],
    /// so a receiver that knows an older version still finds one. At most [`BASES`].
    bases: Vec<Basis>,
}

#[cfg(test)]
thread_local! {
    /// How many unions this thread answered from witnesses, for the tests to count.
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

    /// The address this set's root lives at, if it has one. Compared, never dereferenced.
    fn addr(&self) -> Option<*const Node> {
        self.0.as_ref().map(Arc::as_ptr)
    }

    /// The witness on this set's root. Read only by [`ThreadSet::union`] and the helpers
    /// that build a witness from its operands' witnesses.
    fn witness(&self) -> Option<&Witness> {
        self.0.as_ref().and_then(|node| node.witness.as_deref())
    }

    /// Whether this set is known to contain the set rooted at `addr` (itself included).
    ///
    /// Sound because `addr` is either this set's own live root or the address of a `Weak`
    /// held in a witness, and a witness's `Weak`s hold their allocations: two equal addresses
    /// are the same node. Compares addresses only; nothing is upgraded.
    fn knows(&self, addr: *const Node) -> bool {
        if self.addr() == Some(addr) {
            return true;
        }
        self.witness().is_some_and(|w| {
            w.parts.iter().any(|part| part.as_ptr() == addr)
                || w.bases.iter().any(|(basis, _)| basis.as_ptr() == addr)
        })
    }

    /// This set with `witness` on its root. The members and the shape are unchanged; a root
    /// nothing else holds yet is moved, not copied.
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

    /// The parts of a set made from `operands`, which contains each of them: the operands,
    /// then what each is known to contain (its parts and its bases), without repeats and at
    /// most [`PARTS`].
    fn parts_of(operands: &[&ThreadSet]) -> Vec<Weak<Node>> {
        let mut parts: Vec<Weak<Node>> = Vec::with_capacity(PARTS);
        let mut push = |weak: &Weak<Node>| {
            if parts.len() < PARTS && !parts.iter().any(|p| p.as_ptr() == weak.as_ptr()) {
                parts.push(weak.clone());
            }
        };
        for node in operands.iter().filter_map(|operand| operand.0.as_ref()) {
            push(&Arc::downgrade(node));
        }
        for w in operands.iter().filter_map(|operand| operand.witness()) {
            w.parts.iter().for_each(&mut push);
            w.bases.iter().for_each(|(basis, _)| push(basis));
        }
        parts
    }

    /// The bases of a set that is exactly `basis ∪ delta`: `basis` itself, then each of
    /// `basis`'s own bases with `delta` added to its delta, while the sum stays within
    /// [`DELTA`], at most [`BASES`] in all. Every handle in a delta is a member of the new set.
    fn bases_over(basis: &ThreadSet, delta: Vec<Handle>) -> Vec<Basis> {
        let Some(node) = &basis.0 else {
            return Vec::new();
        };
        if delta.len() > DELTA {
            return Vec::new();
        }
        let mut bases = Vec::with_capacity(BASES);
        bases.push((Arc::downgrade(node), delta));
        if let Some(w) = basis.witness() {
            for (older, earlier) in &w.bases {
                let delta = &bases[0].1;
                if bases.len() >= BASES || earlier.len() + delta.len() > DELTA {
                    break;
                }
                let mut sum = Vec::with_capacity(earlier.len() + delta.len());
                sum.extend(earlier.iter().cloned());
                sum.extend(delta.iter().cloned());
                bases.push((older.clone(), sum));
            }
        }
        bases
    }

    /// The union, from what the witnesses know, when that is enough: `Some` only when the
    /// answer is one operand, or one operand plus a small delta.
    fn known_union(&self, other: &ThreadSet) -> Option<ThreadSet> {
        let known = self.known_union_of(other);
        #[cfg(test)]
        if known.is_some() {
            SHORTCUTS.with(|count| count.set(count.get() + 1));
        }
        known
    }

    fn known_union_of(&self, other: &ThreadSet) -> Option<ThreadSet> {
        let (Some(mine), Some(theirs)) = (self.addr(), other.addr()) else {
            return None;
        };
        // self ⊇ other, so self ∪ other = self (and the other way round).
        if self.knows(theirs) {
            return Some(self.clone());
        }
        if other.knows(mine) {
            return Some(other.clone());
        }
        // small = basis ∪ delta and big ⊇ basis, so big ∪ small = big ∪ delta. The result is
        // built by inserting the delta, and a treap's shape is a function of its members
        // (§7.1), so it is the tree the walk would have built.
        for (big, small) in [(self, other), (other, self)] {
            let Some(w) = small.witness() else { continue };
            let Some((_, delta)) = w.bases.iter().find(|(basis, _)| big.knows(basis.as_ptr()))
            else {
                continue;
            };
            let mut added = Vec::new();
            let mut joined = big.clone();
            for handle in delta {
                let next = joined.insert(handle);
                if !next.same(&joined) {
                    added.push(Arc::clone(handle));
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
        None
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
    /// and skipping the walk when the witnesses already know the answer. Either way the
    /// result has exactly the members of the walk, in the same canonical shape; a result
    /// that is neither operand carries a witness.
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
        // out = self ∪ other, so it contains both; and when one operand is small, out is the
        // other plus its members. The delta holds only members of out (§8.2.5, handles stay
        // weak).
        let bases = if other.len() <= DELTA {
            ThreadSet::bases_over(self, other.iter().cloned().collect())
        } else if self.len() <= DELTA {
            ThreadSet::bases_over(other, self.iter().cloned().collect())
        } else {
            Vec::new()
        };
        let parts = ThreadSet::parts_of(&[self, other]);
        out.witnessed(Witness { parts, bases })
    }

    /// `item` inserted, with no witness: the step [`ThreadSet::with_all`] and a witness
    /// shortcut repeat, which put one witness on the final result.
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

    /// This set with every handle in `items`. The result contains this set and, when few
    /// were added, is a delta over it: exactly the handles that were not members already.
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
        let bases = ThreadSet::bases_over(self, added);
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
        assert_eq!(shape(&forward), shape(&backward));
    }

    /// The tree's shape: each node's id and size, in preorder.
    fn shape(set: &ThreadSet) -> Vec<(u64, usize)> {
        fn walk(at: &ThreadSet, out: &mut Vec<(u64, usize)>) {
            if let Some(node) = &at.0 {
                out.push((node.item.id, node.len));
                walk(&node.left, out);
                walk(&node.right, out);
            }
        }
        let mut out = Vec::new();
        walk(set, &mut out);
        out
    }

    /// Check, from outside, every fact `set`'s witness states. A test may upgrade what the
    /// code never does: each part still alive is a subset of `set`, each basis still alive
    /// is exactly `set` less its delta, every delta handle is a member, and the limits hold.
    fn check_witness(set: &ThreadSet) {
        let Some(w) = set.witness() else { return };
        assert!(w.parts.len() <= PARTS && w.bases.len() <= BASES);
        let members: BTreeSet<u64> = set.iter().map(|h| h.id).collect();
        for part in &w.parts {
            if let Some(node) = part.upgrade() {
                let part = ThreadSet(Some(node));
                assert!(
                    part.iter().all(|h| members.contains(&h.id)),
                    "a part is a subset"
                );
            }
        }
        for (basis, delta) in &w.bases {
            assert!(delta.len() <= DELTA);
            assert!(
                delta.iter().all(|h| members.contains(&h.id)),
                "deltas hold members"
            );
            if let Some(node) = basis.upgrade() {
                let mut sum: BTreeSet<u64> = ThreadSet(Some(node)).iter().map(|h| h.id).collect();
                sum.extend(delta.iter().map(|h| h.id));
                assert_eq!(sum, members, "a set is exactly its basis plus the delta");
            }
        }
    }

    /// Check `set` against `oracle`: the same members, the same length, the canonical shape
    /// a set of those members built without witnesses has, and a true witness.
    fn check(set: &ThreadSet, oracle: &BTreeSet<String>) {
        assert_eq!(names(set), oracle.iter().cloned().collect::<Vec<_>>());
        assert_eq!(set.len(), oracle.len());
        let walked = set
            .iter()
            .fold(ThreadSet::new(), |out, handle| out.insert(handle));
        assert_eq!(shape(set), shape(&walked), "the shape a walk would build");
        check_witness(set);
    }

    fn shortcuts() -> usize {
        SHORTCUTS.with(std::cell::Cell::get)
    }

    #[test]
    fn witnessed_unions_are_the_set_union() {
        // Random unions and insertions over a pool, against a `BTreeSet` oracle after every
        // step. The pool keeps the newest sets and drops random older ones, so witnesses
        // name sets that have died. The accumulator pattern is mixed in so the shortcuts
        // fire, and both kinds are counted: an operand known to contain the other, and one
        // known to contain the other's basis.
        for seed in [
            0x2545_F491_4F6C_DD1Du64,
            0x9E37_79B9_7F4A_7C15,
            0xD1B5_4A32_D192_ED03,
        ] {
            let mut state = seed;
            let mut next = move |bound: usize| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state % bound as u64) as usize
            };
            let mut pool: Vec<(ThreadSet, BTreeSet<String>)> =
                vec![(ThreadSet::new(), BTreeSet::new())];
            let mut fresh = 0u32;
            let (mut whole, mut deltas) = (0usize, 0usize);
            SHORTCUTS.with(|c| c.set(0));
            for _ in 0..4_000 {
                let (set, oracle) = match next(5) {
                    0 => {
                        // A name from a shared range on any set: often already a member.
                        let (s, o) = &pool[next(pool.len())];
                        let name = format!("urn:test:thread-set:w:{seed}:{}", next(300));
                        let mut o = o.clone();
                        o.insert(name.clone());
                        (s.with_name(&name), o)
                    }
                    1 => {
                        // Fresh names on a recent set: chains, so bases are recent.
                        let (s, o) = &pool[pool.len().saturating_sub(1 + next(3))];
                        let mut o = o.clone();
                        let mut added = Vec::new();
                        for _ in 0..1 + next(3) {
                            fresh += 1;
                            let name = format!("urn:test:thread-set:w:{seed}:f{fresh}");
                            o.insert(name.clone());
                            added.push(Thread::new(&name));
                        }
                        (s.with_names(&added), o)
                    }
                    _ => {
                        let (a, oa) = &pool[pool.len().saturating_sub(1 + next(8))];
                        let (b, ob) = &pool[next(pool.len())];
                        let before = shortcuts();
                        let s = if next(2) == 0 { a.union(b) } else { b.union(a) };
                        if shortcuts() > before {
                            if s.same(a) || s.same(b) {
                                whole += 1;
                            } else {
                                deltas += 1;
                            }
                        }
                        (s, oa.union(ob).cloned().collect())
                    }
                };
                check(&set, &oracle);
                pool.push((set, oracle));
                if pool.len() > 64 {
                    pool.remove(next(32));
                }
            }
            assert!(whole > 100, "seed {seed:x}: {whole} unions were an operand");
            assert!(
                deltas > 100,
                "seed {seed:x}: {deltas} unions were an operand plus a delta"
            );
        }
    }

    /// `acc(k) = acc(k-1) ∪ seq(k·stride)`, then one name of its own, checked against an
    /// oracle at every step; returns how many of the unions witnesses answered.
    fn accumulate(tag: &str, steps: usize, stride: usize) -> usize {
        SHORTCUTS.with(|c| c.set(0));
        let mut seq = ThreadSet::new();
        let mut acc = ThreadSet::new();
        let mut oracle = BTreeSet::new();
        for k in 0..steps {
            for step in 0..stride {
                let name = format!("urn:test:thread-set:{tag}:s{k}:{step}");
                seq = seq.with_name(&name);
                oracle.insert(name);
            }
            let before = shortcuts();
            acc = acc.union(&seq);
            // Past the first two steps, nothing about this union may need a walk.
            assert!(k < 2 || shortcuts() == before + 1, "step {k} walked");
            let name = format!("urn:test:thread-set:{tag}:a{k}");
            acc = acc.with_name(&name);
            oracle.insert(name);
            check(&acc, &oracle);
        }
        assert_eq!(acc.len(), steps * (stride + 1));
        shortcuts()
    }

    #[test]
    fn an_accumulator_over_a_chain_is_known_without_a_walk() {
        // seq(k)'s first basis is seq(k-1), which acc(k-1) knows it contains, so the union is
        // acc(k-1) plus seq(k)'s one new thread.
        assert!(
            accumulate("acc", 500, 1) >= 498,
            "every union after the first two"
        );
        let mut seq = ThreadSet::new();
        for k in 0..4 {
            seq = seq.with_name(&format!("urn:test:thread-set:acc:basis:{k}"));
        }
        let next = seq.with_name("urn:test:thread-set:acc:basis:4");
        let (basis, delta) = &next.witness().expect("an insertion is witnessed").bases[0];
        assert_eq!(delta.len(), 1);
        assert_eq!(basis.as_ptr(), seq.addr().unwrap());
    }

    #[test]
    fn a_set_read_several_steps_late_is_known_through_its_bases() {
        // The chain grew by three since the accumulator last read it, so only seq's third
        // basis is one the accumulator knows; the chain of bases still finds it.
        assert!(
            accumulate("late", 300, 3) >= 298,
            "every union after the first two"
        );
        assert!(
            accumulate("later", 100, BASES) >= 98,
            "as far back as the chain reaches"
        );
    }

    #[test]
    fn a_set_read_one_operation_past_the_bases_walks() {
        // The cliff the cone (golden-thread-cost.md §8.2.6, ledger #4681) is to remove, and
        // `examples/thread_basis_reach.rs` measures: a chain grown by BASES + 1 insertions
        // since the accumulator last read it is not known through any basis, so every union
        // walks. If this starts failing because the union stopped walking, the reach grew:
        // update the benchmark's columns and §8.2.6's trigger with it.
        SHORTCUTS.with(|c| c.set(0));
        let mut seq = ThreadSet::new();
        let mut acc = ThreadSet::new();
        let mut oracle = BTreeSet::new();
        for k in 0..50 {
            for step in 0..=BASES {
                let name = format!("urn:test:thread-set:past:s{k}:{step}");
                seq = seq.with_name(&name);
                oracle.insert(name);
            }
            acc = acc.union(&seq);
            let name = format!("urn:test:thread-set:past:a{k}");
            acc = acc.with_name(&name);
            oracle.insert(name);
            check(&acc, &oracle);
        }
        assert_eq!(
            shortcuts(),
            0,
            "no union seven operations back is witnessed"
        );
    }

    #[test]
    fn a_witness_names_dead_sets_without_keeping_them_or_their_names() {
        // A witness pins allocations, not contents: once the sets it names are gone, so are
        // their members' handles, unless the witnessed set itself holds them.
        let gone = "urn:test:thread-set:dead:gone";
        let kept = "urn:test:thread-set:dead:kept";
        let base = ThreadSet::new().with_name(gone).with_name(kept);
        let other = ThreadSet::new().with_name(kept);
        let without = ThreadSet::new()
            .with_name("urn:test:thread-set:dead:x")
            .union(&other);
        drop(base);
        drop(other);
        assert!(lookup(gone).is_none(), "a dead basis's names are forgotten");
        assert!(lookup(kept).is_some());
        check_witness(&without);
        let w = without.witness().expect("a union is witnessed");
        // `other` is dead, but still named: the address stays reserved for it.
        assert!(w.parts.iter().any(|part| part.upgrade().is_none()));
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
