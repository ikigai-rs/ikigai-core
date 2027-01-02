//! The representation cache: what the kernel keeps, how long it stays valid, and
//! what it is willing to forget.
//!
//! Three concerns live here, and keeping them apart is the whole design:
//!
//! 1. **Validity** — golden threads (no [`Thread`] an entry hangs from cut since it
//!    was stored) and the time deadline on [`Expiry::At`]. This decides whether an entry is *correct* to
//!    serve, and nothing else in this module may override it.
//! 2. **Admission and eviction** — [`CachePolicy`]. This decides whether an entry is
//!    *worth keeping*. A policy can never make the kernel serve something stale: it
//!    is consulted only on the way in and on the way out, never on the way back.
//! 3. **Bounds** — [`CacheBound`]. Before this module the cache was two bare
//!    `HashMap`s with no eviction anywhere: entries left only when a lookup happened
//!    to find them invalid, so a long-lived process driven by ungated cacheable
//!    operations grew without limit. Both maps are bounded now.
//!
//! # Byte accounting
//!
//! The byte bound charges resident payload: a buffer's length, or a replay's
//! [`resident_bytes`](crate::Replay::resident_bytes) estimate. A file-backed replay
//! can report zero when it retains no payload in memory; file length is not memory
//! usage. Existing replay implementations default to their length hint, so memory-backed
//! replays keep their charge. Unknown or unrepresentable sizes count as `usize::MAX`.
//! Shared payload is charged per entry, without deduplication. This is an estimate,
//! not a process-memory limit: reader buffers are outside the cache, and handles and
//! metadata are bounded separately by [`CacheBound::max_entries`]. Producers must opt
//! in to a smaller charge by implementing `Replay::resident_bytes`; simply returning
//! a `Replay` does not make an in-memory body free.
//!
//! # The lost-cut race
//!
//! A cache entry is valid while no thread in its set has been cut *since the entry was
//! stored*: it records the cut sequence at its store, and each thread's last cut is
//! compared against it (ledger #4581; before, it pinned one generation per thread).
//! Taking that sequence after the invocation returns is wrong, and silently so:
//!
//! - t0 — a read begins; the endpoint observes state S.
//! - t1 — a `Sink` cuts thread T, as cut number 6.
//! - t2 — the read returns a representation built from S, which is now stale.
//! - t3 — the store records sequence **6**, and the stale representation is filed as
//!   valid against the very cut that should have invalidated it.
//!
//! The entry then stays "fresh" until some future, unrelated cut. [`ReprCache`]
//! closes this with a **cut sequence**: every cut takes the next number from one
//! monotonic counter and is recorded in a bounded log. A request takes a
//! [`CutSnapshot`] before it invokes anything, and [`ReprCache::store`] declines the
//! entry if any thread it depends on was cut after that snapshot. Declining is
//! always safe — not caching is never wrong — so this never tries to reconcile.
//!
//! Two properties of that choice are worth stating, because both were deliberate:
//!
//! - It is **per-thread, not global**. A global "did anything get cut?" check would
//!   be simpler and far more destructive: a one-second graph build on a busy host
//!   would decline to cache because some unrelated resource was written during it,
//!   turning a correctness fix into the kind of ~2000× read regression that
//!   propagation bugs cause. Only a cut to a thread *this result depends on*
//!   declines the store.
//! - It is **conservative when it cannot tell**. The cut log is bounded
//!   ([`CUT_LOG`]); if a snapshot is older than the oldest cut still retained, cuts
//!   in between may have been forgotten, and the store is declined rather than
//!   guessed at.

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use serde::{Deserialize, Serialize};

use crate::body::Body;
use crate::cone::{Cone, ConeSet};
use crate::error::Error;
use crate::leaf::{ContextReads, LeafIdentity};
use crate::repr::{Expiry, Provenance, Representation, Stale, Thread, Time};
use crate::request::RequestId;
use crate::thread_set::{lookup, Handle, Interned, ThreadSet};
use crate::uncached::Declined;

/// How many recent cuts the race check remembers. A store whose snapshot predates
/// the oldest retained cut is declined (see the module docs): the bound costs
/// missed caching under an implausible burst, never correctness.
pub const CUT_LOG: usize = 4096;

/// How many failures the cache holds at once (ledger #2657). A failure is small (an
/// error and its edges), but a misbehaving origin can fail under many names; past
/// this the soonest-expiring is forgotten first, which only costs a recompute.
pub(crate) const CACHED_FAILURES: usize = 1024;

/// A cached representation's key: the content-addressed request, the
/// fingerprint of the authority that computed it, **and** the fingerprint of the
/// resolution chain it was computed in.
///
/// The capability half is not decoration. A cache hit is served *before* the
/// endpoint runs, so an entry keyed only by request id would let one authority read
/// another's cached result, skipping the capability check entirely.
///
/// The scope half is the same argument for the chain: a request resolved inside a
/// confined chain, or with a corridor injected ahead of the root, can resolve one
/// name to a *different endpoint* than the same request in the plain chain. A cached
/// representation may be shared across that boundary only when the corridors
/// consulted are the same on both sides; with the whole chain in the key that holds
/// by construction, over-partitioned rather than unsound. The empty chain's
/// fingerprint is `0`, so [`new`](Self::new) — which does not take one — is the empty
/// chain's key, and every key built before scopes existed is unchanged.
///
/// The kernel additionally checks incoming pipe provenance in the private cache
/// slot before reuse. A changed upstream expiry or thread set is a miss, even for
/// the same public key; a successful store replaces that key's previous variant.
///
/// ★ **What is NOT in the key cannot decide an answer** (ledger #3869), and the kernel
/// guarantees it when endpoint-owned refusals follow the API contract:
/// - **Depth and the run context are admission inputs only.** The depth a request runs
///   at, and its memory and retry pools, deadline and time left, may decide whether an
///   answer is produced, never what it is. A depth refusal, run-bound `OverBudget`, `Timeout` and
///   `GaveUp` are never stored, even with a stated failure expiry. An endpoint may opt its
///   own count or size limit in via
///   [`Invocation::failure_is_own_bound`](crate::Invocation::failure_is_own_bound).
///   A stored answer records the depth it consumed and is served only where it fits. With
///   [`Kernel::with_clean_reuse`](crate::Kernel::with_clean_reuse) on (the default since
///   0.5.7, ledger #4581, #4598), a CLEAN answer is served at any depth within the budget: depth then
///   decides whether an answer is produced from the cache or refused, and still never
///   what a clean answer is.
/// - **The clock reaches content only through an expiry or a named instant.** A live
///   read states how long it holds, judged on the kernel's clock; a temporal corridor's
///   identity in the chain fingerprint is its name and the instant its clock read
///   ([`Scope::with_named_at`](crate::Scope::with_named_at)), and a deadline stated
///   after a pinned future instant is served at most its window on the kernel's clock.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct CacheKey {
    /// The content-addressed identity of the request that produced the entry.
    pub request: RequestId,
    /// A stable fingerprint of the capability the request was issued under.
    pub capability: u64,
    /// A stable fingerprint of the resolution chain the request was resolved in
    /// ([`Scope::fingerprint`](crate::Scope::fingerprint)); `0` for the empty chain.
    #[serde(default)]
    pub scope: u64,
}

impl CacheKey {
    /// A key over a request id and a capability fingerprint, in the empty
    /// resolution chain (scope fingerprint `0`).
    pub fn new(request: RequestId, capability: u64) -> Self {
        CacheKey {
            request,
            capability,
            scope: 0,
        }
    }

    /// The same key in the resolution chain `scope` fingerprints (builder).
    pub fn in_scope(mut self, scope: u64) -> Self {
        self.scope = scope;
        self
    }
}

/// A cached representation plus the golden-thread edges that keep it valid: each
/// `(thread, generation)` records the generation that thread held when the entry was
/// stored. The entry is valid only while every thread is still at that generation —
/// cut any of them and it is stale.
///
/// The public shape of an entry, kept as 0.1.112 published it. Since 0.5.4 the cache
/// itself judges an entry by the cut sequence it was stored at against each thread's last
/// cut (ledger #4581), which says the same thing: a thread's generation is how many times
/// it has been cut, so it moves exactly when a cut is recorded.
///
/// `Serialize`/`Deserialize` are derived because everything inside already is, and
/// keeping the door open for an ejected cache costs nothing here. **Serializing one
/// of these is not the hard part of ejection, and this derive is not permission to
/// import one** — `generation` is a per-process counter and means nothing in another
/// instance. See `docs/design/cache-ejection.md`.
///
/// This is the BUFFER face of an entry, exactly as 0.1.112 published it (ledger #2261).
/// Since streamed bodies (ledger #2237) the cache itself holds a body that can be read
/// again (a buffer or a [`Replay`](crate::Replay)) in a private slot of the same shape;
/// [`ReprCache::get_body`] and [`ReprCache::store_body`] are its body face.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CacheEntry {
    /// The IRI of the request that produced this entry — kept so `urn:kernel:cache`
    /// can name what is cached (the cache is otherwise keyed by a content hash).
    pub target: String,
    /// The cached representation itself.
    pub representation: Representation,
    /// The golden threads this entry depends on, each pinned to a generation.
    pub edges: Vec<(Thread, u64)>,
    /// What it cost to produce, in milliseconds, when the kernel had a clock to
    /// measure with. `None` on a clock-free kernel — a policy that reads it must
    /// degrade rather than assume.
    pub cost_millis: Option<u64>,
    /// How many times this entry has been served since it was stored.
    pub hits: u64,
    /// The cache tick at which it was stored (insertion order — FIFO reads this).
    pub stored_tick: u64,
    /// The cache tick at which it was last served (recency — LRU reads this).
    pub last_used_tick: u64,
}

impl CacheEntry {
    /// The entry's size in bytes: the representation's payload. Metadata overhead is
    /// deliberately not counted — the bound is about what the cache is *holding*,
    /// and a policy comparing entries wants the number it can also reason about.
    pub fn bytes(&self) -> usize {
        self.representation.bytes.len()
    }
}

/// What an answer records about its depth (ledger #3792, #4581).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DepthFacts {
    /// δ: the deepest level any part of the computation reached, minus `at`.
    pub(crate) consumed: u32,
    /// The depth it was computed at.
    pub(crate) at: u32,
    /// **Clean**: no [`Error::DepthExceeded`] occurred anywhere in the computation,
    /// including inside the computation of every cached entry it hit.
    pub(crate) clean: bool,
}

impl DepthFacts {
    /// What the public [`ReprCache::store`] records: it issued nothing, so δ = 0, and
    /// nothing in it was refused.
    pub(crate) const ISSUED_NOTHING: DepthFacts = DepthFacts {
        consumed: 0,
        at: 0,
        clean: true,
    };
}

/// Where a lookup may reuse an entry, by depth (ledger #3792, #4581). The kernel's budget
/// check runs before any lookup, so `at <= max_depth` always holds here.
///
/// - **Clean reuse on** (the default since 0.5.7, [`Kernel::with_clean_reuse`](crate::Kernel::with_clean_reuse)):
///   a clean entry is served at any depth; an entry that is not clean only at the depth it
///   was computed at.
/// - **Clean reuse off**: served only where `at + δ ≤ max_depth`, i.e. `δ ≤ room`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Admit {
    /// The nesting budget left at the lookup's depth: `max_depth - at`.
    pub(crate) room: u32,
    /// The lookup's depth.
    pub(crate) at: u32,
    /// Whether clean reuse is on.
    pub(crate) clean_reuse: bool,
}

impl Admit {
    /// No depth limit: what a lookup outside any nesting (a kernel operation) uses.
    pub(crate) const ANYWHERE: Admit = Admit {
        room: u32::MAX,
        at: 0,
        clean_reuse: false,
    };

    fn admits(self, facts: DepthFacts) -> bool {
        if self.clean_reuse {
            facts.clean || facts.at == self.at
        } else {
            facts.consumed <= self.room
        }
    }
}

/// What the cache actually holds for one key: [`CacheEntry`]'s fields over a body that
/// can be read again (ledger #2237). Private, so the public entry keeps its 0.1.112
/// shape (ledger #2261).
///
/// ★ **And the depth its computation consumed** (`consumed`, δ; ledger #3792): the
/// deepest nesting level any part of the computation reached, minus the depth it started
/// at, a sub-request served from the cache counting its own entry's δ. The kernel serves
/// the entry to a request at depth `n` only when `n + δ ≤ max_depth`
/// ([`Kernel::with_max_depth`](crate::Kernel::with_max_depth)): anywhere deeper, a fresh
/// evaluation would be refused somewhere below with
/// [`Error::DepthExceeded`](crate::Error::DepthExceeded), so the entry is a miss there
/// and the request evaluates afresh. With the entry, not in the [`CacheKey`], so one entry
/// serves every depth it fits. The public [`CacheEntry`] does not carry it (adding a field
/// would break its 0.1.112 shape), and an entry stored through the public
/// [`store`](ReprCache::store) records δ = 0, the claim that it issued nothing.
///
/// ★ **And whether it is clean, and the depth it was computed at** (ledger #4581): clean
/// when no [`Error::DepthExceeded`](crate::Error::DepthExceeded) occurred anywhere in its
/// computation, a hit counting its entry's bit. With
/// [`Kernel::with_clean_reuse`](crate::Kernel::with_clean_reuse) on, the default since
/// 0.5.7, a clean entry is served at any depth within the budget, and one that is not
/// clean only at the depth it was computed at ([`Admit`]); off, the rule above applies.
/// An entry stored through the public `store` is clean, the claim its δ = 0 already makes.
/// The example below shows both.
///
/// ```
/// use std::sync::Arc;
/// use futures::executor::block_on;
/// use ikigai_core::{
///     AsyncFnEndpoint, Capability, EndpointSpace, Error, Exact, Iri, Kernel, ReprType,
///     Representation, Request, Verb,
/// };
///
/// let iri = |s: &str| Iri::parse(s).unwrap();
/// // `urn:two` sources `urn:one` sources `urn:leaf`: δ = 2. `urn:pad` issues `urn:two` at
/// // depth 1, where 1 + 2 = 3 > the budget of 2.
/// let relay = |next: &'static str| {
///     AsyncFnEndpoint::new("relay", move |inv| {
///         Box::pin(async move { Ok(inv.source(&Iri::parse(next).unwrap()).await?.cacheable()) })
///     })
/// };
/// let leaf = || AsyncFnEndpoint::new("leaf", |_| {
///     Box::pin(async { Ok(Representation::new(ReprType::new("text/plain"), b"x".to_vec()).cacheable()) })
/// });
/// let space = || {
///     Arc::new(
///         EndpointSpace::new()
///             .bind(Exact::new("urn:pad"), relay("urn:two"))
///             .bind(Exact::new("urn:two"), relay("urn:one"))
///             .bind(Exact::new("urn:one"), relay("urn:leaf"))
///             .bind(Exact::new("urn:leaf"), leaf()),
///     )
/// };
/// let source = |kernel: &Kernel, target: &str| {
///     block_on(kernel.issue(Request::new(Verb::Source, iri(target)), &Capability::root()))
/// };
/// // Clean reuse off: not served at depth 1, so the fresh evaluation's refusal comes back.
/// let fitting = Kernel::new(space()).with_max_depth(2).with_clean_reuse(false);
/// assert!(source(&fitting, "urn:two").is_ok()); // computed at depth 0 and cached, δ = 2
/// assert!(matches!(source(&fitting, "urn:pad"), Err(Error::DepthExceeded { depth: 3, .. })));
/// // The default: the clean entry is served at depth 1, and `urn:pad` is answered.
/// let reusing = Kernel::new(space()).with_max_depth(2);
/// assert!(source(&reusing, "urn:two").is_ok());
/// assert!(source(&reusing, "urn:pad").is_ok());
/// ```
#[derive(Debug)]
struct Slot {
    // The incoming provenance is a logical part of the kernel's cache key. Keep
    // one variant per public CacheKey, replacing it on a mismatched computation:
    // this preserves the public key's shape and keeps variants within its bound.
    incoming: Option<Provenance>,
    target: String,
    representation: Representation<Body>,
    /// The cut sequence it is known valid at (ledger #4581): no thread in its
    /// representation's set was cut after it. Set at the store, and moved forward by a
    /// hit whose check found nothing cut, so the next hit is one comparison again.
    valid_at: u64,
    cost_millis: Option<u64>,
    hits: u64,
    decayed_uses: f64,
    decay_tick: u64,
    decay_half_life: Option<u64>,
    stored_tick: u64,
    last_used_tick: u64,
    facts: DepthFacts,
    /// The constraint-totals row of the endpoint that computed it, which a hit on it
    /// credits (`crate::constraint`); [`NO_ROW`](crate::constraint::NO_ROW) when it was
    /// stored through the public [`store`](ReprCache::store).
    row: u32,
    /// Its cone set (ledger #4681), when cone validity was on at the store.
    cone: Option<Arc<ConeSet>>,
    /// The leaf identity it was stored under (ledger #4844), when it is a leaf entry: a
    /// leaf lookup serves only an entry marked with the identity it asks for, and every
    /// other lookup only an unmarked one, so the two kinds of key are told apart by tag.
    leaf: Option<LeafIdentity>,
    /// What a leaf entry varies on (ledger #4855), and whether it is the MARKER under the
    /// base key naming that set rather than an answer.
    vary: Vary,
}

/// What a leaf entry varies on, and whether it is a marker (ledger #4855).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Vary {
    pub(crate) reads: ContextReads,
    pub(crate) marker: bool,
}

/// One failure the cache holds until a stated time (ledger #2657).
#[derive(Debug)]
struct FailedSlot {
    incoming: Option<Provenance>,
    target: String,
    error: Error,
    until: Time,
    threads: BTreeSet<Thread>,
    /// Its cone set (ledger #4681): a leaf over `threads`, when cone validity was on.
    cone: Option<Arc<ConeSet>>,
    /// `threads`, shared and interned: what its validity is judged on.
    set: ThreadSet,
    /// The cut sequence it is known valid at, as for an entry ([`Slot`]).
    valid_at: u64,
    facts: DepthFacts,
    /// The constraint-totals row of the endpoint that failed, as for an entry.
    row: u32,
}

/// A failure served from the cache (ledger #2657): the error as the endpoint answered
/// it, when it stops being served, and the threads a cut drops it by — what a caller
/// that catches it hangs its own answer from.
#[derive(Clone, Debug)]
pub(crate) struct CachedFailure {
    pub(crate) error: Error,
    pub(crate) until: Time,
    pub(crate) threads: BTreeSet<Thread>,
    pub(crate) facts: DepthFacts,
    pub(crate) row: u32,
}

/// One cached failure for the readouts (`urn:kernel:cache`, `urn:kernel:uncached`):
/// the IRI that failed, the error it answered, and the time it is served until.
#[derive(Clone, Debug)]
pub(crate) struct FailureRow {
    pub(crate) key: CacheKey,
    pub(crate) target: String,
    pub(crate) error: Error,
    pub(crate) until: Time,
    pub(crate) state: EntryState,
}

/// What the kernel's resolution path answers with (ledger #2237): a body, or, for a
/// buffer caller's cache hit, the buffer already copied out of the entry. Internal: the
/// public faces are `Representation<Body>` and `Representation<Vec<u8>>`.
pub(crate) enum Answer {
    /// The body as the endpoint (or the cache) holds it.
    Body(Representation<Body>),
    /// A streamed body (a `Replay` or a `Once`) with the byte pool of the run it was
    /// answered in (ledger #2238): what a buffer caller collects it under.
    Streamed(Representation<Body>, crate::MemoryBudget),
    /// A buffer copied out of a cache entry for a caller that wants bytes.
    Buffer(Representation),
}

impl Answer {
    /// The answer's golden threads, whatever its face.
    pub(crate) fn thread_set(&self) -> &ThreadSet {
        match self {
            Answer::Body(r) | Answer::Streamed(r, _) => r.thread_set(),
            Answer::Buffer(r) => r.thread_set(),
        }
    }

    /// This answer also hanging from `route` (ledger #4844): a leaf's stored answer,
    /// delivered with the route dependencies of the resolution that reached it. With the
    /// cone on, its set is wrapped in one that adds the route (`recone`), so a reader's
    /// cone hangs from the route too.
    pub(crate) fn with_route(
        self,
        route: &[Thread],
        recone: impl Fn(&Arc<ConeSet>) -> Arc<ConeSet>,
    ) -> Answer {
        if route.is_empty() {
            return self;
        }
        fn hang<B>(
            r: Representation<B>,
            route: &[Thread],
            recone: &dyn Fn(&Arc<ConeSet>) -> Arc<ConeSet>,
        ) -> Representation<B> {
            let threads = r.thread_set().with_names(route);
            let cone = r.cone().map(recone);
            let r = r.with_threads(threads);
            match cone {
                Some(set) => r.with_cone(set),
                None => r,
            }
        }
        match self {
            Answer::Body(r) => Answer::Body(hang(r, route, &recone)),
            Answer::Streamed(r, pool) => Answer::Streamed(hang(r, route, &recone), pool),
            Answer::Buffer(r) => Answer::Buffer(hang(r, route, &recone)),
        }
    }

    /// Mark the answer as crossed after `attempts` attempts (ledger #4724).
    pub(crate) fn mark_crossed(&mut self, attempts: u32) {
        match self {
            Answer::Body(r) | Answer::Streamed(r, _) => r.mark_crossed(attempts),
            Answer::Buffer(r) => r.mark_crossed(attempts),
        }
    }

    /// The body face: a copied buffer becomes [`Body::Bytes`] without another copy.
    pub(crate) fn into_body(self) -> Representation<Body> {
        match self {
            Answer::Body(representation) | Answer::Streamed(representation, _) => representation,
            Answer::Buffer(representation) => representation.into_body(),
        }
    }

    /// This answer with the run's byte pool attached when its body is streamed: `pool`
    /// is asked only then, so a buffer answer (every cache hit on a buffer) admits
    /// nothing and allocates nothing.
    pub(crate) fn budgeted(self, pool: impl FnOnce() -> Option<crate::MemoryBudget>) -> Answer {
        match self {
            Answer::Body(representation) if representation.bytes.as_bytes().is_none() => {
                match pool() {
                    Some(pool) => Answer::Streamed(representation, pool),
                    None => Answer::Body(representation),
                }
            }
            other => other,
        }
    }
}

/// What the kernel's lookup found (ledger #2534): an answer to serve, a stale answer to
/// offer the endpoint for revalidation, or nothing.
enum Lookup {
    /// A live entry in the requested face, its computation facts and the
    /// constraint-totals row that computed it.
    Hit((Answer, DepthFacts, u32)),
    /// An entry expired by time only, carrying an origin validator: kept, and offered.
    /// Shared: the kernel's resolution path and its `Revalidate` wrapper each hold one
    /// pointer to it.
    Offer(Arc<Offer>),
    /// Nothing to serve or offer.
    Miss,
    /// A [`Pass::LeafFirst`] lookup that did not hit, counted nowhere: `None` when there
    /// was no entry, else why the entry could not serve. The chain's-key lookup that
    /// follows counts the request once.
    LeafMiss(Option<MissCause>),
}

/// Why a lookup did not serve: which [`CacheCounts`] miss counter it adds to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum MissCause {
    Never,
    Evicted,
    Expired,
    Cut,
    Unusable,
}

impl MissCause {
    fn count(self, counts: &mut CacheCounts) {
        match self {
            MissCause::Never => counts.miss_never += 1,
            MissCause::Evicted => counts.miss_evicted += 1,
            MissCause::Expired => counts.miss_expired += 1,
            MissCause::Cut => counts.miss_cut += 1,
            MissCause::Unusable => counts.miss_unusable += 1,
        }
    }
}

/// Which lookup of a request this is (ledger #4844). A request on a kernel with the leaf
/// key on looks under the leaf key first and then under the chain's key; between them it
/// is counted ONCE (a leaf hit, a hit, or one miss by one cause), registers its miss once,
/// and advances the request tick once.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pass {
    /// The request's only lookup: everything as it always was.
    Only,
    /// The leaf key, first: a hit is a leaf hit; anything else is counted nowhere and
    /// reported to the second lookup. A stale leaf entry is removed (a leaf entry is
    /// never offered for revalidation, so nothing would ever read it again), an unusable
    /// live one left.
    LeafFirst,
    /// The chain's key after a leaf lookup that did not hit, without a second tick: a hit
    /// is counted as a hit; a miss is counted once, by the leaf entry's cause when there
    /// was one (the request's own entry), else by the chain's key's.
    AfterLeaf(Option<MissCause>),
}

/// What a leaf lookup found (ledger #4844).
pub(crate) enum LeafLookup {
    /// A live leaf entry.
    Hit((Answer, DepthFacts, u32)),
    /// A live MARKER under the base key (ledger #4855): the set this identity's answers
    /// vary on. Counted nowhere; the caller probes the secondary key it names.
    Marker(ContextReads),
    /// No hit, counted nowhere: `None` when there was no entry, else why the entry could
    /// not serve. Pass it to
    /// [`get_or_offer_after_leaf`](ReprCache::get_or_offer_after_leaf).
    Miss(Option<MissCause>),
}

/// A stale answer offered for revalidation: what the endpoint is told
/// ([`Invocation::stale`](crate::Invocation::stale)), and a second handle on the stored
/// body the kernel serves if the endpoint answers "still valid".
pub(crate) struct Offer {
    /// The stored validator and type, as the invocation hands them to the endpoint.
    pub(crate) stale: Arc<Stale>,
    /// The stored representation: its body, threads and validator. Behind a lock only
    /// because a [`Body`] is not `Sync` as a type; the one held here can always be read
    /// again ([`Offer::stored`]).
    stored: Mutex<Representation<Body>>,
    /// Which entry it was ([`ReprCache::discard`] forgets only that one).
    stored_tick: u64,
    /// The depth the stored answer's computation consumed, δ ([`Slot`]): an answer of
    /// "still valid" serves that computation's body, so its refreshed entry keeps at least
    /// this δ, whatever the revalidating invocation itself issued.
    pub(crate) consumed: u32,
    /// Whether the stored answer's computation was clean ([`DepthFacts`]): a refreshed
    /// entry is clean only if it was too.
    pub(crate) clean: bool,
}

impl Offer {
    /// A second handle on the stored representation: what the kernel serves when the
    /// endpoint answers "still valid".
    pub(crate) fn stored(&self) -> Option<Representation<Body>> {
        self.stored.lock().expect("offer lock").share()
    }
}

#[cfg(test)]
impl Offer {
    /// An offer of `stored` with no cache behind it, for a unit test that needs a
    /// `Revalidate` to hold one.
    pub(crate) fn for_test(stored: Representation<Body>) -> Self {
        Offer {
            stale: Arc::new(Stale {
                validator: crate::repr::OriginValidator {
                    etag: Some("\"t\"".to_string()),
                    last_modified: None,
                },
                repr_type: stored.repr_type.clone(),
            }),
            stored: Mutex::new(stored),
            stored_tick: 0,
            consumed: 0,
            clean: true,
        }
    }
}

/// [`ReprCache::serve_or_offer`]'s three outcomes.
enum Served<T> {
    Hit(T),
    Offer(Arc<Offer>),
    Miss,
    LeafMiss(Option<MissCause>),
}

/// Resident payload charged to the byte bound; unknown sizes are conservative.
fn body_size(body: &Body) -> usize {
    let resident = match body {
        Body::Bytes(bytes) => return bytes.len(),
        Body::Replay(replay) => replay.resident_bytes(),
        Body::Once(_) => None,
    };
    resident
        .and_then(|len| usize::try_from(len).ok())
        .unwrap_or(usize::MAX)
}

impl Slot {
    /// Resident payload charged as described in the module's byte accounting docs.
    fn bytes(&self) -> usize {
        body_size(&self.representation.bytes)
    }

    fn facts(&self, request: RequestId, now: u64) -> EntryFacts<'_> {
        EntryFacts {
            request,
            target: &self.target,
            media_type: &self.representation.repr_type.media_type,
            bytes: self.bytes(),
            cost_millis: self.cost_millis,
            hits: self.hits,
            decayed_uses: self.decayed_uses,
            decay_tick: self.decay_tick,
            request_tick: now,
            threads: self.representation.thread_set().len(),
            stored_tick: self.stored_tick,
            last_used_tick: self.last_used_tick,
        }
    }
}

/// What a [`CachePolicy`] may see about one entry — resident or candidate.
///
/// This is the smallest set that supports FIFO ([`Fifo`], on `stored_tick`), LRU
/// ([`Lru`], on `last_used_tick`) and a cost-versus-size heuristic ([`CostAware`], on
/// `cost_millis` and `bytes`), which is the bar the design set. It is a struct rather
/// than a widening argument list so adding a fact later is not a signature change for
/// every implementor.
///
/// Deliberately absent: the representation's bytes and the capability fingerprint.
/// A policy decides what is worth keeping; it has no business reading the payload,
/// and nothing it returns may depend on *whose* entry it is.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct EntryFacts<'a> {
    /// The content-addressed request identity, including verb, target and arguments.
    pub request: RequestId,
    /// The IRI the entry was resolved from.
    pub target: &'a str,
    /// The representation's media type.
    pub media_type: &'a str,
    /// The entry's resident payload charge in bytes.
    pub bytes: usize,
    /// What it cost to produce, in milliseconds — `None` on a clock-free kernel.
    pub cost_millis: Option<u64>,
    /// How many times it has been served since being stored (0 for a candidate).
    pub hits: u64,
    /// Decayed uses as of `decay_tick`, including the original computation.
    pub decayed_uses: f64,
    /// Request tick at which `decayed_uses` was last updated.
    pub decay_tick: u64,
    /// Current cache lookup tick, including misses.
    pub request_tick: u64,
    /// How many golden threads it depends on.
    pub threads: usize,
    /// The cache tick at which it was stored: a monotonic insertion order.
    pub stored_tick: u64,
    /// The cache tick at which it was last served, or stored if never served.
    pub last_used_tick: u64,
}

/// One resident entry as `urn:kernel:cache` reports it — a human face
/// (ledger #59), not a wire format; `#[non_exhaustive]` so a later fact is not a
/// break for a reader.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CacheRow {
    /// The IRI the entry was resolved from.
    pub target: String,
    /// The representation's media type.
    pub media_type: String,
    /// The entry's resident payload charge in bytes.
    pub bytes: usize,
    /// How many golden threads it depends on.
    pub threads: usize,
    /// The fingerprint of the resolution chain it was computed in
    /// ([`Scope::fingerprint`](crate::Scope::fingerprint)); `0` for the empty chain.
    pub scope: u64,
    /// Whether the entry would be served right now — the same predicate serving and
    /// [`ReprCache::probe`] use (ledger #612).
    pub state: EntryState,
    /// The leaf identity it was stored under, when it is a leaf entry (ledger #4844,
    /// [`Kernel::with_leaf_key`](crate::Kernel::with_leaf_key)); `None` for every entry
    /// keyed by its chain. A leaf entry's `scope` is the leaf key's partition, not a
    /// chain's fingerprint.
    pub leaf: Option<LeafIdentity>,
    /// What a leaf entry varies on (ledger #4855, `docs/design/context-reads.md`): empty
    /// for every other entry. For a [`marker`](Self::marker), the set it names.
    pub varies: ContextReads,
    /// Whether the entry is a leaf MARKER: stored under the base key, it names the set
    /// the identity's answers vary on and holds no answer of its own.
    pub marker: bool,
}

/// Whether a resident entry would be served, and if not, why not.
///
/// A cut is LAZY: it records the thread's last cut and leaves every entry stored
/// before it resident until a read finds it stale and evicts it. So "what the cache holds"
/// and "what the cache would serve" differ right after every edit, and a readout that
/// listed rows without saying which was which read like the edit had invalidated
/// nothing (ledger #612). Stale rows are still worth listing — they occupy the bound
/// until something reads them — so the readout marks them rather than hiding them.
///
/// ```
/// use ikigai_core::EntryState;
///
/// assert_eq!(EntryState::Live.word(), "live");
/// assert_eq!(EntryState::Cut.word(), "cut");
/// assert_eq!(EntryState::Expired.word(), "expired");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EntryState {
    /// No golden thread it hangs from has been cut since it was stored, and any deadline
    /// is still ahead: a read is served from this entry.
    Live,
    /// A thread it depends on was cut since it was stored: the next read evicts it
    /// and recomputes.
    Cut,
    /// Its threads stand but its deadline has passed (or the kernel has no clock to
    /// say it has not): the next read evicts it and recomputes, unless it carries an
    /// origin validator, in which case the next read offers it to its endpoint for
    /// revalidation (ledger #2534) and the entry stays until that read refreshes or
    /// replaces it.
    Expired,
}

impl EntryState {
    /// The word `urn:kernel:cache` prints for the state: `live`, `cut` or `expired`.
    pub fn word(self) -> &'static str {
        match self {
            EntryState::Live => "live",
            EntryState::Cut => "cut",
            EntryState::Expired => "expired",
        }
    }

    /// Whether a read would be served from the entry.
    pub fn is_live(self) -> bool {
        self == EntryState::Live
    }
}

/// The ceiling a [`CachePolicy`] enforces: a count and a byte budget, both hard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheBound {
    /// The most entries the cache may hold.
    pub max_entries: usize,
    /// The most resident payload bytes it may hold in total (see the module docs).
    pub max_bytes: usize,
}

impl CacheBound {
    /// A bound of `max_entries` entries and `max_bytes` bytes.
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        CacheBound {
            max_entries,
            max_bytes,
        }
    }
}

impl Default for CacheBound {
    /// The default bound: **4096 entries and 64 MiB**.
    ///
    /// It is a real number rather than "unbounded, configure it yourself" because
    /// the process that most needs a bound is the edge — the one facing strangers —
    /// and it is exactly the process nobody remembers to configure. The two halves
    /// do different jobs: the byte budget bounds estimated resident payload, and the entry count
    /// guards against a flood of tiny entries whose per-entry overhead (key, target
    /// IRI, thread names) the byte budget does not see.
    ///
    /// 64 MiB is chosen to sit *above* the working set of the live services
    /// (derived graphs measured in single-digit MiB) and well below anything that
    /// threatens a small VM or a browser tab. A host that knows better should say
    /// so: `Kernel::with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(256,
    /// 8 << 20))))`.
    fn default() -> Self {
        CacheBound::new(4096, 64 << 20)
    }
}

/// Admission and eviction — never validity.
///
/// The kernel consults a policy in exactly two places: when it is about to store an
/// entry ([`admit`](CachePolicy::admit)), and when the cache is over its
/// [`capacity`](CachePolicy::capacity) and something must go
/// ([`victim`](CachePolicy::victim)). It is never consulted when serving, so no
/// policy — including a hostile one — can make the kernel hand back a representation
/// whose golden thread was cut or whose deadline has passed.
///
/// Implement it to trade differently: keep what was expensive, evict what is large,
/// bias toward what an operator knows is hot. [`Lru`] is the default, [`Fifo`] and
/// [`CostAware`] ship beside it.
pub trait CachePolicy: Send + Sync {
    /// The ceiling this policy enforces. Read on every store, so keep it cheap.
    fn capacity(&self) -> CacheBound {
        CacheBound::default()
    }

    /// Half-life for the per-entry use count, in cache lookups. `None` disables it.
    /// Called once per admitted store under the cache lock; implementations must not
    /// reenter the cache. The returned value is retained until replacement or removal.
    fn decay_half_life(&self, _target: &str) -> Option<u64> {
        None
    }

    /// Whether to store a candidate at all. The default refuses a single entry
    /// larger than the whole byte budget — admitting it would evict everything else
    /// and still leave the cache over its bound.
    fn admit(&self, candidate: &EntryFacts<'_>) -> bool {
        candidate.bytes <= self.capacity().max_bytes
    }

    /// Pick the resident entry to evict, as an index into `resident`. `None` leaves
    /// the cache over its bound, which the kernel accepts as the policy's decision —
    /// so a policy that wants an unbounded cache says so by returning `None` here,
    /// visibly, rather than by omission.
    fn victim(&self, resident: &[EntryFacts<'_>]) -> Option<usize>;

    /// Whether an admitted candidate is worth what it would displace (ledger #2687).
    /// Asked only when storing it would put the cache over its bound (or, for a
    /// [`partitioned`](Self::partitioned) policy, on every store of a new key), with
    /// the entries resident before it; `false` declines the store exactly as
    /// [`admit`](Self::admit) does, so the residents stay and nothing is evicted.
    ///
    /// The default is `true`: a candidate always displaces a victim, which is what every
    /// policy did before this seam. [`ScanResistant`] answers from how often each name
    /// has been wanted, which is what keeps a one-pass scan out.
    fn contest(&self, candidate: &EntryFacts<'_>, resident: &[EntryFacts<'_>]) -> bool {
        let _ = (candidate, resident);
        true
    }

    /// Whether this policy keeps bounds beyond [`capacity`](Self::capacity) — a budget
    /// per partition of the cache, as [`Partitioned`] does (ledger #2687). Only then is
    /// [`over_partition`](Self::over_partition) asked, and [`contest`](Self::contest)
    /// asked on every store: both read every resident entry, which a policy without
    /// partitions should not pay for.
    fn partitioned(&self) -> bool {
        false
    }

    /// Whether the residents break a bound this policy keeps beyond
    /// [`capacity`](Self::capacity), when the cache as a whole is within it: the kernel
    /// keeps asking for a [`victim`](Self::victim) until it says `false`. Asked only of
    /// a [`partitioned`](Self::partitioned) policy.
    fn over_partition(&self, resident: &[EntryFacts<'_>]) -> bool {
        let _ = resident;
        false
    }

    /// What `urn:kernel:cache` names this policy as (ledger #2687): one line, the policy
    /// and the parameters it was built with. `custom` for a host's own policy that does
    /// not say.
    fn describe(&self) -> String {
        "custom".to_string()
    }

    /// Whether this policy's victim is always the resident entry with the smallest
    /// tick of one kind (ledger #60), so the cache may keep the entries in that order
    /// and find a victim without building the list [`victim`](Self::victim) reads.
    ///
    /// The default, `None`, keeps the full list: [`victim`](Self::victim),
    /// [`contest`](Self::contest) and the rest are asked exactly as they always were.
    /// [`Lru`] answers [`EvictionOrder::LeastRecentlyUsed`] and [`Fifo`]
    /// [`EvictionOrder::FirstStored`].
    ///
    /// Answering `Some` is a promise the cache acts on without checking: `victim` picks
    /// the entry with the smallest tick of that kind, [`contest`](Self::contest) is
    /// always `true`, and the policy is not [`partitioned`](Self::partitioned). The
    /// cache reads this once, when it is built. Ticks are unique while the cache runs;
    /// if two entries ever share the smallest one, the cache asks `victim` over the full
    /// list, so a tie is decided as `victim` decides it.
    fn eviction_order(&self) -> Option<EvictionOrder> {
        None
    }
}

/// The order a policy evicts in, when it is one the cache can keep an index of
/// ([`CachePolicy::eviction_order`], ledger #60).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EvictionOrder {
    /// The smallest [`EntryFacts::last_used_tick`] goes first: [`Lru`].
    LeastRecentlyUsed,
    /// The smallest [`EntryFacts::stored_tick`] goes first: [`Fifo`].
    FirstStored,
}

impl EvictionOrder {
    /// The tick of `slot` this order ranks by.
    fn tick(self, slot: &Slot) -> u64 {
        match self {
            EvictionOrder::LeastRecentlyUsed => slot.last_used_tick,
            EvictionOrder::FirstStored => slot.stored_tick,
        }
    }
}

/// One entry's place in the eviction order (ledger #60): the tick it was ranked by when
/// the record was made, and which stored entry under `key` it belongs to. A hit moves an
/// entry's tick without touching its record; the record is brought up to date only when
/// it reaches the front of the order, which is when something is being dropped.
#[derive(Clone, Copy, Debug)]
struct Ranked {
    tick: u64,
    stored: u64,
    key: CacheKey,
}

impl PartialEq for Ranked {
    fn eq(&self, other: &Self) -> bool {
        (self.tick, self.stored) == (other.tick, other.stored)
    }
}
impl Eq for Ranked {}
impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Ranked {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.tick, self.stored).cmp(&(other.tick, other.stored))
    }
}

/// What the ordered index found at its front.
enum Front {
    /// The entry the policy would pick.
    Victim(CacheKey),
    /// Two entries share the smallest tick, or the index has nothing: ask the policy.
    Ask,
}

/// Evict the least recently served entry. **The default policy.**
///
/// Recency is the right default for a resolution cache because resolution is bursty
/// and composite: a page resolves the same sub-resources repeatedly within a request
/// and then moves on.
#[derive(Clone, Copy, Debug, Default)]
pub struct Lru(CacheBound);

impl Lru {
    /// An LRU policy with a non-default bound.
    pub fn with_bound(bound: CacheBound) -> Self {
        Lru(bound)
    }
}

impl CachePolicy for Lru {
    fn capacity(&self) -> CacheBound {
        self.0
    }

    fn describe(&self) -> String {
        describe_bound("lru", self.0)
    }

    fn victim(&self, resident: &[EntryFacts<'_>]) -> Option<usize> {
        argmin(resident, |facts| facts.last_used_tick)
    }

    fn eviction_order(&self) -> Option<EvictionOrder> {
        Some(EvictionOrder::LeastRecentlyUsed)
    }
}

/// Evict the oldest entry, however recently it was served.
#[derive(Clone, Copy, Debug, Default)]
pub struct Fifo(CacheBound);

impl Fifo {
    /// A FIFO policy with a non-default bound.
    pub fn with_bound(bound: CacheBound) -> Self {
        Fifo(bound)
    }
}

impl CachePolicy for Fifo {
    fn capacity(&self) -> CacheBound {
        self.0
    }

    fn describe(&self) -> String {
        describe_bound("fifo", self.0)
    }

    fn victim(&self, resident: &[EntryFacts<'_>]) -> Option<usize> {
        argmin(resident, |facts| facts.stored_tick)
    }

    fn eviction_order(&self) -> Option<EvictionOrder> {
        Some(EvictionOrder::FirstStored)
    }
}

/// Evict the entry with the least value per byte: what it cost to recompute, times
/// how often it has been wanted, divided by what it occupies.
///
/// ⚠ Cost is measured with the kernel's [`Clock`](crate::Clock). A kernel with no
/// clock measures nothing, and this policy degrades to [`Lru`] rather than treating
/// every entry as free — an unmeasured cost is not a zero cost.
#[derive(Clone, Copy, Debug, Default)]
pub struct CostAware(CacheBound);

impl CostAware {
    /// A cost-versus-size policy with a non-default bound.
    pub fn with_bound(bound: CacheBound) -> Self {
        CostAware(bound)
    }
}

impl CachePolicy for CostAware {
    fn capacity(&self) -> CacheBound {
        self.0
    }

    fn describe(&self) -> String {
        describe_bound("cost-aware", self.0)
    }

    fn victim(&self, resident: &[EntryFacts<'_>]) -> Option<usize> {
        // No entry carries a measured cost ⇒ nothing to weigh; fall back to recency.
        if resident.iter().all(|facts| facts.cost_millis.is_none()) {
            return argmin(resident, |facts| facts.last_used_tick);
        }
        // Integer arithmetic, scaled: a millisecond of compute per KiB held, times
        // one plus the hit count. Ties (including every unmeasured entry, which
        // scores zero) fall back to recency via the tick in the tuple.
        argmin(resident, |facts| {
            let cost = facts.cost_millis.unwrap_or(0);
            let density = cost
                .saturating_mul(1024)
                .saturating_mul(facts.hits.saturating_add(1))
                / (facts.bytes.max(1) as u64);
            (density, facts.last_used_tick)
        })
    }
}

/// Cost per resident byte weighted by decayed uses and recency.
///
/// This opt-in policy leaves [`CostAware`] unchanged. Each lookup, including a miss,
/// advances the cache's request clock. On a hit the stored count is decayed to the
/// current tick and incremented. At eviction the count is decayed lazily and the
/// score is divided by one plus the lookups since the last use. The original
/// computation counts as one use. Unmeasured costs fall back as in CostAware.
#[derive(Clone, Copy, Debug)]
pub struct DecayingCostAware {
    bound: CacheBound,
    half_life: u64,
}

impl DecayingCostAware {
    /// Default half-life, in cache lookups. Hosts should tune it to their workload.
    pub const DEFAULT_HALF_LIFE: u64 = 4096;

    /// Construct the policy. A zero half-life is clamped to one lookup.
    pub fn new(bound: CacheBound, half_life: u64) -> Self {
        Self {
            bound,
            half_life: half_life.max(1),
        }
    }
}

impl Default for DecayingCostAware {
    fn default() -> Self {
        Self::new(CacheBound::default(), Self::DEFAULT_HALF_LIFE)
    }
}

fn decay(uses: f64, elapsed: u64, half_life: u64) -> f64 {
    uses * (-((elapsed as f64) / (half_life.max(1) as f64))).exp2()
}

impl CachePolicy for DecayingCostAware {
    fn capacity(&self) -> CacheBound {
        self.bound
    }
    fn decay_half_life(&self, _target: &str) -> Option<u64> {
        Some(self.half_life)
    }
    fn describe(&self) -> String {
        format!(
            "{}; half-life {} lookups",
            describe_bound("decaying-cost-aware", self.bound),
            self.half_life
        )
    }
    fn victim(&self, resident: &[EntryFacts<'_>]) -> Option<usize> {
        if resident.iter().all(|f| f.cost_millis.is_none()) {
            return argmin(resident, |f| f.last_used_tick);
        }
        resident
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let elapsed = f.request_tick.saturating_sub(f.decay_tick);
                let score = (f.cost_millis.unwrap_or(0) as f64)
                    * decay(f.decayed_uses, elapsed, self.half_life)
                    / (elapsed as f64 + 1.0)
                    / (f.bytes.max(1) as f64);
                (i, score, f.last_used_tick)
            })
            .min_by(|(_, a, a_tick), (_, b, b_tick)| {
                a.total_cmp(b).then_with(|| a_tick.cmp(b_tick))
            })
            .map(|(i, _, _)| i)
    }
}

/// Evict what has not earned its place by being wanted again, so that a one-pass scan
/// cannot flush the set that is used over and over (ledger #2687).
///
/// Plain [`Lru`] loses everything to a scan: a river read walks every feed once, in
/// order, and each read evicts the entry the next read will want first. The feed scale
/// round (ikigai-devtools `claude/scale/register.md`, entry 11) measured the default
/// cache going from about 100% hits to none between 300 and 350 mapped feeds. This
/// policy is segmented LRU behind a frequency filter, in the spirit of SLRU and
/// TinyLFU:
///
/// - **Two segments, read off the entries.** An entry that has never been served since
///   it was stored ([`EntryFacts::hits`] `== 0`) is *probationary*; one that has is
///   *protected*. The victim is the least recently served probationary entry, so a scan
///   churns probation and leaves the protected set alone. Protected entries may hold at
///   most `protected_percent` of either half of the bound; past that the protected entry
///   served least often for the time it has been resident goes (a rate, which fades a
///   name that was hot once without a count to age), which is how a working set that
///   has moved on gives way.
/// - **A frequency filter at the door.** The policy counts, in a small sketch keyed by
///   the full request identity, how often each request has been computed, halving
///   every count from time to time so the past fades. When a new entry would displace
///   a probationary one, it is stored only if its request has been wanted more often
///   than the victim's ([`CachePolicy::contest`]); otherwise it is declined and the
///   residents stay. A request asked for once does not get in over a full cache;
///   asked for again, it does. Under
///   a scan wider than the cache that keeps a stable part of the scan resident rather
///   than none of it, which is the difference between LRU's 0% and a hit rate of about
///   the share of the scan the cache can hold.
///
/// The sketch is approximate (counts can collide upward, never downward) and bounded:
/// about four bytes per entry of [`CacheBound::max_entries`], capped at 4 MiB. It is
/// keyed by request identity without capability or scope fingerprints.
#[derive(Debug)]
pub struct ScanResistant {
    bound: CacheBound,
    protected_percent: u8,
    sketch: Mutex<Sketch>,
}

impl Default for ScanResistant {
    fn default() -> Self {
        ScanResistant::with_bound(CacheBound::default())
    }
}

impl ScanResistant {
    /// The share of the bound protected entries may hold when none is given: 80%.
    pub const DEFAULT_PROTECTED_PERCENT: u8 = 80;

    /// A scan-resistant policy over `bound`, protecting up to 80% of it.
    pub fn with_bound(bound: CacheBound) -> Self {
        ScanResistant {
            bound,
            protected_percent: Self::DEFAULT_PROTECTED_PERCENT,
            sketch: Mutex::new(Sketch::new(bound.max_entries)),
        }
    }

    /// The same policy with protected entries allowed `percent` of the bound (builder).
    /// Clamped to `1..=99`: a protected segment of nothing is LRU with a filter, and one
    /// of everything never lets a working set move on.
    pub fn protecting(mut self, percent: u8) -> Self {
        self.protected_percent = percent.clamp(1, 99);
        self
    }

    /// The share of the bound protected entries may hold, in percent.
    pub fn protected_percent(&self) -> u8 {
        self.protected_percent
    }

    /// How often the sketch says `facts`' request has been wanted: the times it was computed,
    /// plus the times it was served while resident.
    fn frequency(&self, sketch: &Sketch, facts: &EntryFacts<'_>) -> u64 {
        u64::from(sketch.estimate(facts.request)).saturating_add(facts.hits)
    }

    /// Whether the protected entries hold more than their share of the bound.
    fn protected_over(&self, resident: &[EntryFacts<'_>]) -> bool {
        let (count, bytes) = resident
            .iter()
            .filter(|facts| facts.hits > 0)
            .fold((0usize, 0usize), |(count, bytes), facts| {
                (count + 1, bytes.saturating_add(facts.bytes))
            });
        let share = |of: usize| {
            usize::try_from(of as u128 * u128::from(self.protected_percent) / 100)
                .unwrap_or(usize::MAX)
        };
        count > share(self.bound.max_entries) || bytes > share(self.bound.max_bytes)
    }
}

impl CachePolicy for ScanResistant {
    fn capacity(&self) -> CacheBound {
        self.bound
    }

    fn admit(&self, candidate: &EntryFacts<'_>) -> bool {
        // Every candidate is a request wanted once more: count it, admitted or not, so a
        // request declined today is let in when it is asked for again.
        self.sketch
            .lock()
            .expect("sketch lock")
            .increment(candidate.request);
        candidate.bytes <= self.bound.max_bytes
    }

    fn victim(&self, resident: &[EntryFacts<'_>]) -> Option<usize> {
        let protected = |facts: &EntryFacts<'_>| facts.hits > 0;
        let lru_of = |keep: &dyn Fn(&EntryFacts<'_>) -> bool| {
            resident
                .iter()
                .enumerate()
                .filter(|(_, facts)| keep(facts))
                .min_by_key(|(_, facts)| facts.last_used_tick)
                .map(|(index, _)| index)
        };
        if let Some(index) = lru_of(&|facts| !protected(facts)) {
            if !self.protected_over(resident) {
                return Some(index);
            }
        }
        // A protected entry gives way by how often it has been served for how long it
        // has been resident — a rate, so a name that was hot once fades as the cache
        // moves on without any count to age — and the least recently served of equals.
        let now = resident
            .iter()
            .map(|facts| facts.last_used_tick)
            .max()
            .unwrap_or(0);
        let rate = |facts: &EntryFacts<'_>| HitRate {
            hits: facts.hits,
            ticks: now.saturating_sub(facts.stored_tick).saturating_add(1),
        };
        resident
            .iter()
            .enumerate()
            .filter(|(_, facts)| protected(facts))
            .min_by(|(_, a), (_, b)| {
                rate(a)
                    .cmp(&rate(b))
                    .then(a.last_used_tick.cmp(&b.last_used_tick))
            })
            .map(|(index, _)| index)
    }

    fn contest(&self, candidate: &EntryFacts<'_>, resident: &[EntryFacts<'_>]) -> bool {
        let Some(victim) = self.victim(resident).and_then(|index| resident.get(index)) else {
            return true;
        };
        // A protected victim means the protected segment is over its share (or nothing
        // is probationary): it is giving way to whatever comes next, unconditionally.
        if victim.hits > 0 {
            return true;
        }
        let sketch = self.sketch.lock().expect("sketch lock");
        self.frequency(&sketch, candidate) > self.frequency(&sketch, victim)
    }

    fn describe(&self) -> String {
        format!(
            "scan-resistant ({} entries, {} bytes, protected {}%)",
            self.bound.max_entries, self.bound.max_bytes, self.protected_percent
        )
    }
}

/// Hits per tick resident, compared without division.
#[derive(Clone, Copy, PartialEq, Eq)]
struct HitRate {
    hits: u64,
    ticks: u64,
}

impl Ord for HitRate {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (u128::from(self.hits) * u128::from(other.ticks))
            .cmp(&(u128::from(other.hits) * u128::from(self.ticks)))
    }
}

impl PartialOrd for HitRate {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// A count-min sketch of how often each request has been wanted, with four-bit counters
/// that halve every `sample` increments, as TinyLFU ages its sketch.
#[derive(Debug)]
struct Sketch {
    /// One counter per byte, saturating at [`Sketch::MAX`].
    counters: Vec<u8>,
    /// `counters.len() - 1`; the length is a power of two.
    mask: usize,
    /// Increments since the last halving.
    additions: usize,
    /// How many increments trigger a halving: ten per entry the cache can hold.
    sample: usize,
}

impl Sketch {
    const MAX: u8 = 15;
    const ROWS: u64 = 4;

    fn new(max_entries: usize) -> Self {
        let width = max_entries
            .saturating_mul(4)
            .clamp(64, 4 << 20)
            .next_power_of_two();
        Sketch {
            counters: vec![0; width],
            mask: width - 1,
            additions: 0,
            sample: max_entries.saturating_mul(10).max(64),
        }
    }

    /// The counter indices for a request, one per row, using its existing content hash.
    fn cells(&self, request: RequestId) -> [usize; Self::ROWS as usize] {
        let content = request.content_id();
        let bytes = content.as_bytes();
        let mut cells = [0; Self::ROWS as usize];
        for (row, cell) in cells.iter_mut().enumerate() {
            let mut word = [0u8; 8];
            word.copy_from_slice(&bytes[row * 8..row * 8 + 8]);
            *cell = (u64::from_le_bytes(word) as usize) & self.mask;
        }
        cells
    }

    fn estimate(&self, request: RequestId) -> u8 {
        self.cells(request)
            .iter()
            .map(|&cell| self.counters[cell])
            .min()
            .unwrap_or(0)
    }

    fn increment(&mut self, request: RequestId) {
        for cell in self.cells(request) {
            let counter = &mut self.counters[cell];
            *counter = counter.saturating_add(1).min(Self::MAX);
        }
        self.additions += 1;
        if self.additions >= self.sample {
            for counter in &mut self.counters {
                *counter /= 2;
            }
            self.additions = 0;
        }
    }
}

/// Separate budgets per name prefix (ledger #2687): a river under `urn:feed:` cannot
/// evict the REPL's working set or another tenant's views, because each partition is
/// held to its own bound and evicts only its own entries.
///
/// Each partition is a prefix of the entry's IRI ([`EntryFacts::target`]) and a policy
/// of its own, whose [`capacity`](CachePolicy::capacity) is the partition's budget and
/// whose victim is chosen among the partition's entries alone; an entry belongs to the
/// longest prefix it starts with, and to the *rest* when it starts with none. The
/// cache's bound is the sum of every partition's and the rest's. The budgets are hard:
/// a partition over its bound evicts even when the cache as a whole has room, so what
/// one partition holds never depends on how full another is.
///
/// ⚠ A partition's own policy is asked for [`admit`](CachePolicy::admit),
/// [`victim`](CachePolicy::victim) and [`contest`](CachePolicy::contest) over the
/// partition's entries; a partitioned policy nested inside a partition is not asked
/// for its own partitions.
pub struct Partitioned {
    /// `(prefix, policy)`, in the order given.
    partitions: Vec<(String, Arc<dyn CachePolicy>)>,
    /// The policy and budget of every entry no prefix claims.
    rest: Arc<dyn CachePolicy>,
}

impl std::fmt::Debug for Partitioned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Partitioned")
            .field("describe", &self.describe())
            .finish()
    }
}

impl Partitioned {
    /// A partitioned policy with no partitions yet: every entry is the rest's, under
    /// `rest` and its bound.
    pub fn new(rest: Arc<dyn CachePolicy>) -> Self {
        Partitioned {
            partitions: Vec::new(),
            rest,
        }
    }

    /// The same policy with entries whose IRI starts with `prefix` held to `policy` and
    /// its bound (builder). A prefix given twice keeps the first.
    pub fn partition(mut self, prefix: impl Into<String>, policy: Arc<dyn CachePolicy>) -> Self {
        let prefix = prefix.into();
        if !self.partitions.iter().any(|(given, _)| *given == prefix) {
            self.partitions.push((prefix, policy));
        }
        self
    }

    /// Which partition `target` belongs to: an index into `partitions`, or
    /// `partitions.len()` for the rest.
    fn partition_of(&self, target: &str) -> usize {
        self.partitions
            .iter()
            .enumerate()
            .filter(|(_, (prefix, _))| target.starts_with(prefix.as_str()))
            .max_by_key(|(_, (prefix, _))| prefix.len())
            .map_or(self.partitions.len(), |(index, _)| index)
    }

    fn policy(&self, partition: usize) -> &Arc<dyn CachePolicy> {
        self.partitions
            .get(partition)
            .map_or(&self.rest, |(_, policy)| policy)
    }

    /// The residents of one partition, with their indices into `resident`.
    fn members<'a>(
        &self,
        partition: usize,
        resident: &[EntryFacts<'a>],
    ) -> (Vec<usize>, Vec<EntryFacts<'a>>) {
        resident
            .iter()
            .enumerate()
            .filter(|(_, facts)| self.partition_of(facts.target) == partition)
            .map(|(index, facts)| (index, *facts))
            .unzip()
    }

    /// How far a partition's residents are over its bound, in bytes and entries, or
    /// `None` when they are within it.
    fn overflow(&self, partition: usize, members: &[EntryFacts<'_>]) -> Option<(usize, usize)> {
        let bound = self.policy(partition).capacity();
        let bytes = members
            .iter()
            .fold(0usize, |total, facts| total.saturating_add(facts.bytes));
        (members.len() > bound.max_entries || bytes > bound.max_bytes).then(|| {
            (
                bytes.saturating_sub(bound.max_bytes),
                members.len().saturating_sub(bound.max_entries),
            )
        })
    }
}

impl CachePolicy for Partitioned {
    fn decay_half_life(&self, target: &str) -> Option<u64> {
        self.policy(self.partition_of(target))
            .decay_half_life(target)
    }

    fn capacity(&self) -> CacheBound {
        self.partitions
            .iter()
            .map(|(_, policy)| policy.capacity())
            .fold(self.rest.capacity(), |total, bound| {
                CacheBound::new(
                    total.max_entries.saturating_add(bound.max_entries),
                    total.max_bytes.saturating_add(bound.max_bytes),
                )
            })
    }

    fn admit(&self, candidate: &EntryFacts<'_>) -> bool {
        self.policy(self.partition_of(candidate.target))
            .admit(candidate)
    }

    fn victim(&self, resident: &[EntryFacts<'_>]) -> Option<usize> {
        // The partition furthest over its own bound gives up an entry, chosen by its own
        // policy among its own entries. The cache's bound is the sum of the partitions',
        // so a cache over it always has one.
        let (indices, members, partition) = (0..=self.partitions.len())
            .filter_map(|partition| {
                let (indices, members) = self.members(partition, resident);
                let overflow = self.overflow(partition, &members)?;
                Some((indices, members, (overflow, partition)))
            })
            .max_by_key(|(_, _, (overflow, partition))| (*overflow, std::cmp::Reverse(*partition)))
            .map(|(indices, members, (_, partition))| (indices, members, partition))?;
        let chosen = self.policy(partition).victim(&members)?;
        indices.get(chosen).copied()
    }

    fn contest(&self, candidate: &EntryFacts<'_>, resident: &[EntryFacts<'_>]) -> bool {
        let partition = self.partition_of(candidate.target);
        let policy = self.policy(partition);
        let (_, members) = self.members(partition, resident);
        let bound = policy.capacity();
        let bytes = members.iter().fold(candidate.bytes, |total, facts| {
            total.saturating_add(facts.bytes)
        });
        if members.len() < bound.max_entries && bytes <= bound.max_bytes {
            return true;
        }
        policy.contest(candidate, &members)
    }

    fn partitioned(&self) -> bool {
        true
    }

    fn over_partition(&self, resident: &[EntryFacts<'_>]) -> bool {
        (0..=self.partitions.len()).any(|partition| {
            let (entries, bytes) = resident
                .iter()
                .filter(|facts| self.partition_of(facts.target) == partition)
                .fold((0, 0usize), |(entries, bytes), facts| {
                    (entries + 1, bytes.saturating_add(facts.bytes))
                });
            let bound = self.policy(partition).capacity();
            entries > bound.max_entries || bytes > bound.max_bytes
        })
    }

    fn describe(&self) -> String {
        let mut out = String::from("partitioned (");
        for (prefix, policy) in &self.partitions {
            out.push_str(&format!("{prefix}* {}; ", policy.describe()));
        }
        out.push_str(&format!("rest {})", self.rest.describe()));
        out
    }
}

/// `word` and its bound, as [`CachePolicy::describe`] says it: `lru (4096 entries, 67108864 bytes)`.
fn describe_bound(word: &str, bound: CacheBound) -> String {
    format!(
        "{word} ({} entries, {} bytes)",
        bound.max_entries, bound.max_bytes
    )
}

/// The index of the smallest score, or `None` for an empty slice. Ties take the
/// first, which is stable given the unique ticks every score carries.
fn argmin<T: Ord>(
    resident: &[EntryFacts<'_>],
    score: impl Fn(&EntryFacts<'_>) -> T,
) -> Option<usize> {
    resident
        .iter()
        .enumerate()
        .min_by_key(|(_, facts)| score(facts))
        .map(|(index, _)| index)
}

/// Whether this build forces the cone on, with its shadow, for every cache: the feature
/// `cone-shadow-env` and the variable `IKIGAI_CONE_SHADOW`, so a whole test suite can run
/// under the comparison (`cargo test --features cone-shadow-env`). Never on in a release.
pub(crate) fn forced_shadow() -> bool {
    cfg!(feature = "cone-shadow-env") && std::env::var_os("IKIGAI_CONE_SHADOW").is_some()
}

/// A point in the kernel's cut history, taken **before** a request invokes anything.
/// [`ReprCache::store`] compares it against the cuts that have happened since; see
/// the module docs for why the comparison has to run in that direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CutSnapshot(u64);

/// The kernel's representation cache: valid entries, each thread's last cut, and the
/// bounded cut log that makes the race check possible.
pub struct ReprCache {
    state: Mutex<CacheState>,
    #[cfg(test)]
    legacy_enforcement: AtomicBool,
    policy: Arc<dyn CachePolicy>,
    /// The policy's [`eviction_order`](CachePolicy::eviction_order), read once: when it is
    /// `Some`, `CacheState::ranked` keeps the entries in that order (ledger #60).
    order: Option<EvictionOrder>,
    /// The cut counter, mirrored out of the lock so [`snapshot`](Self::snapshot) —
    /// taken on every request — costs one atomic load.
    ///
    /// Ordering: the counter is only ever advanced while the state lock is held, and
    /// published with `Release` *after* the cut is recorded. A snapshot loading with
    /// `Acquire` therefore either sees the new value (and the recorded cut with it)
    /// or the old one — in which case the cut's sequence is greater than the
    /// snapshot and the race check catches it anyway. Both readings are safe.
    cut_seq: AtomicU64,
    /// Set the first time a failure is stored (ledger #2657) and never cleared: the
    /// resolution path looks a failure up only on a cache that has ever held one, so a
    /// kernel whose endpoints state no failure expiry pays one atomic load for it.
    failed_once: AtomicBool,
    /// How many changes are open on any thread (ledger #4724, `docs/design/validate-and-retry.md`
    /// §6): the fast path of the open-change check. Advanced and retired only under the state
    /// lock, beside `CacheState::open`, so a reader that sees zero has nothing to look up.
    opens: std::sync::atomic::AtomicUsize,
}

struct CacheState {
    /// Changes open per thread (ledger #4724): a change opened before it touched state and
    /// not yet closed by the completed propagation of its cut. A store declines an answer
    /// that carries one of these threads.
    open: HashMap<Thread, usize>,
    entries: HashMap<CacheKey, Slot>,
    /// Failures answered with a stated expiry (ledger #2657), beside the entries and
    /// judged by the same rules: no thread it hangs from cut since it was stored, the
    /// deadline in the future. Apart from `entries` so a failure is never a `CacheEntry`, never
    /// counted against the byte bound, and never handed to a [`CachePolicy`].
    failures: HashMap<CacheKey, FailedSlot>,
    /// Each cut thread's LAST cut, by name (ledger #4581). An entry is valid while every
    /// thread in its set was last cut at or before the entry's `valid_at`.
    last_cut: HashMap<Thread, LastCut>,
    /// The most recent cuts, oldest first. See [`Logged`].
    cuts: VecDeque<Logged>,
    /// The highest cut sequence no longer retained in `cuts`. A snapshot older than
    /// this cannot be checked, so a store against it is declined.
    horizon: u64,
    /// The cut counter (the authoritative copy; `ReprCache::cut_seq` mirrors it).
    seq: u64,
    /// A monotonic tick advanced on every store and every hit, giving the policy an
    /// insertion order and a recency order without a clock.
    tick: u64,
    request_tick: u64,
    /// Running total of `entries`' payload bytes.
    bytes: usize,
    /// The eviction order, smallest first, when the policy has one the cache can index
    /// (ledger #60); empty otherwise. Every resident entry has a record whose tick is at
    /// most its current one; a record for an entry since removed or replaced, or whose
    /// tick a hit has moved, is set right when it reaches the front.
    ranked: BinaryHeap<Reverse<Ranked>>,
    /// Lifetime representation removals, excluding replacements and failures.
    evictions: u64,
    /// Lifetime lookup outcomes (ledger #4740): plain counters, bumped under the lock the
    /// lookup already holds, so a lookup allocates nothing for them.
    counts: CacheCounts,
    /// Active miss computations per key, initialized only when the kernel opts in.
    in_flight: Option<HashMap<CacheKey, usize>>,
    /// Keys the policy evicted to enforce a bound and that have not been stored since, so
    /// a later miss can say `evicted`. Bounded by `EVICTED_KEYS`; only an eviction (never a
    /// lookup) inserts.
    evicted_keys: HashSet<CacheKey>,
    /// The size `last_cut` must exceed before the next sweep: twice what the last
    /// sweep kept (`0` before any sweep). See `sweep_last_cuts`.
    sweep_at: usize,
    /// The cone (ledger #4681): this cache's stamps and thread index. Maintained on every
    /// cut only while `cone_on`.
    cone: Arc<Cone>,
    /// Whether the cone decides validity (`Kernel::with_cone_validity`). Off by default.
    cone_on: bool,
    /// Whether, with the cone on, every decision is also made by today's path and compared
    /// (`Kernel::with_cone_shadow`); a disagreement is recorded, never acted on.
    cone_shadow: bool,
    disagreements: Mutex<Vec<String>>,
    /// How many sweeps scanned the entries, so a test can count them.
    #[cfg(test)]
    sweeps: u64,
}

/// State carried by the caller when a miss will compute an answer.
#[derive(Default)]
pub(crate) struct Miss<'a> {
    pub(crate) offer: Option<Arc<Offer>>,
    in_flight: Option<InFlight<'a>>,
}

impl<'a> Miss<'a> {
    /// Register under the same lock as the lookup, before another lookup can miss.
    #[inline(never)]
    fn register(
        &mut self,
        cache: &'a ReprCache,
        key: &'a CacheKey,
        in_flight: &mut HashMap<CacheKey, usize>,
        overlapping: &mut u64,
    ) {
        debug_assert!(self.in_flight.is_none(), "miss state already registered");
        let count = in_flight.entry(*key).or_default();
        if *count != 0 {
            *overlapping += 1;
        }
        *count += 1;
        self.in_flight = Some(InFlight { cache, key });
    }
}

/// A miss computation, removed even when its future is canceled.
struct InFlight<'a> {
    cache: &'a ReprCache,
    key: &'a CacheKey,
}

impl Drop for InFlight<'_> {
    #[inline(never)]
    fn drop(&mut self) {
        // This guard can itself be dropped during unwinding.
        let mut state = self
            .cache
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let std::collections::hash_map::Entry::Occupied(mut entry) = state
            .in_flight
            .as_mut()
            .expect("overlap enabled")
            .entry(*self.key)
        else {
            unreachable!("in-flight key");
        };
        if *entry.get() == 1 {
            entry.remove();
        } else {
            *entry.get_mut() -= 1;
        }
    }
}

impl Default for ReprCache {
    fn default() -> Self {
        ReprCache::new(Arc::new(Lru::default()))
    }
}

impl ReprCache {
    /// An empty cache under `policy`.
    pub fn new(policy: Arc<dyn CachePolicy>) -> Self {
        ReprCache {
            #[cfg(test)]
            legacy_enforcement: AtomicBool::new(false),
            state: Mutex::new(CacheState {
                open: HashMap::new(),
                entries: HashMap::new(),
                failures: HashMap::new(),
                last_cut: HashMap::new(),
                cuts: VecDeque::new(),
                horizon: 0,
                seq: 0,
                tick: 0,
                request_tick: 0,
                bytes: 0,
                ranked: BinaryHeap::new(),
                evictions: 0,
                counts: CacheCounts::default(),
                in_flight: None,
                evicted_keys: HashSet::new(),
                sweep_at: 0,
                cone: Arc::new(Cone::default()),
                cone_on: forced_shadow(),
                cone_shadow: forced_shadow(),
                disagreements: Mutex::new(Vec::new()),
                #[cfg(test)]
                sweeps: 0,
            }),
            order: policy.eviction_order().filter(|_| !policy.partitioned()),
            policy,
            cut_seq: AtomicU64::new(0),
            failed_once: AtomicBool::new(false),
            opens: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Open a change on `thread` (ledger #4724): until the matching [`close`](Self::close),
    /// no answer that carries the thread is stored, and the top-level check
    /// ([`crossed`](Self::crossed)) reports such an answer as crossed.
    pub(crate) fn open(&self, thread: &Thread) {
        let mut state = self.state.lock().expect("cache lock");
        *state.open.entry(thread.clone()).or_insert(0) += 1;
        self.opens.fetch_add(1, Ordering::SeqCst);
    }

    /// Close one change opened on `thread`. Called after the change's cut has completed its
    /// propagation (with the cone on, after its walk closed), so the bracket covers the walk.
    pub(crate) fn close(&self, thread: &Thread) {
        let mut state = self.state.lock().expect("cache lock");
        if let Some(count) = state.open.get_mut(thread) {
            *count -= 1;
            if *count == 0 {
                state.open.remove(thread);
            }
            self.opens.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// How many changes are open on any thread (for tests and the readout).
    pub fn open_changes(&self) -> usize {
        self.opens.load(Ordering::SeqCst)
    }

    /// Whether an answer carrying `threads`, computed from `taken`, crossed a change: a cut
    /// since `taken` on one of its threads, or a change still open on one (ledger #4724). The
    /// race check without the store. Quiet, two atomic loads and no lock.
    pub(crate) fn crossed(&self, threads: &ThreadSet, taken: CutSnapshot) -> bool {
        if threads.is_empty() {
            return false;
        }
        let open = self.opens.load(Ordering::SeqCst) > 0;
        if !open && self.cut_seq.load(Ordering::Acquire) == taken.0 {
            return false;
        }
        let state = self.state.lock().expect("cache lock");
        (open && state.open_on(threads)) || state.cut_since(threads, taken)
    }

    /// Whether a change is open on one of `threads`, behind the global count's fast path.
    fn open_on(&self, state: &CacheState, threads: &ThreadSet) -> bool {
        self.opens.load(Ordering::SeqCst) > 0 && state.open_on(threads)
    }

    /// Choose how validity is decided (ledger #4681): with `on`, by the cone's stamps;
    /// with `shadow` as well, today's path also decides and every disagreement is recorded.
    /// Set before the cache is used: the cone indexes only what is admitted after.
    pub(crate) fn set_cone_validity(&self, on: bool, shadow: bool) {
        let mut state = self.state.lock().expect("cache lock");
        state.cone_on = on;
        state.cone_shadow = on && shadow;
    }

    /// Whether the shadow is on.
    pub(crate) fn cone_shadowing(&self) -> bool {
        self.state.lock().expect("cache lock").cone_shadow
    }

    /// Whether `set` was admitted by this cache.
    pub(crate) fn owns_cone(&self, set: &ConeSet) -> bool {
        self.state.lock().expect("cache lock").cone.owns(set)
    }

    /// What this cache's cone holds ([`Cone::census`]).
    pub(crate) fn cone_census(&self) -> crate::cone::ConeCensus {
        self.state.lock().expect("cache lock").cone.census()
    }

    /// Every disagreement the shadow found between the cone and today's path.
    pub(crate) fn cone_disagreements(&self) -> Vec<String> {
        let state = self.state.lock().expect("cache lock");
        let found = state.disagreements.lock().expect("shadow lock").clone();
        found
    }

    /// A cone set adding `own` over `children`, admitted to this cache (ledger #4681).
    ///
    /// Built under the cache lock, which every cut also holds, so a cut either lands before
    /// (and the set is born stamped by it: its own threads' last cuts, its children's
    /// stamps) or after (and its walk finds the registration). A child another cache
    /// admitted is flattened into a leaf here, since its stamps are not ours.
    pub(crate) fn cone_set(&self, own: Vec<Thread>, children: Vec<Arc<ConeSet>>) -> Arc<ConeSet> {
        let state = self.state.lock().expect("cache lock");
        let children = children
            .into_iter()
            .map(|child| {
                if state.cone.owns(&child) {
                    child
                } else {
                    state.admit_cone(child.closure().into_iter().collect(), Vec::new())
                }
            })
            .collect();
        state.admit_cone(own, children)
    }

    /// The cut history as of now. Take this **before** invoking, and hand it back to
    /// [`store`](Self::store).
    pub fn snapshot(&self) -> CutSnapshot {
        CutSnapshot(self.cut_seq.load(Ordering::Acquire))
    }

    /// Serve `key` if a valid entry exists, evicting it if it has gone stale.
    /// `now` is the kernel's clock reading, or `None` on a clock-free kernel (which
    /// conservatively treats any deadline as passed).
    ///
    /// The buffer face, as 0.1.112 published it (ledger #2261): the answer is the stored
    /// buffer, copied out. An entry whose body is a [`Replay`](crate::Replay) (stored
    /// through [`store_body`](Self::store_body)) is not a buffer and is not read behind
    /// the caller's back: it answers `None` here, without counting a hit, and is served by
    /// [`get_body`](Self::get_body).
    pub fn get(&self, key: &CacheKey, now: Option<Time>) -> Option<Representation> {
        self.serve(key, now, |entry| entry.representation.copied())
    }

    /// [`get`](Self::get)'s body face (ledger #2237): a second handle on the stored body,
    /// a buffer shared without copying or a [`Replay`](crate::Replay).
    pub fn get_body(&self, key: &CacheKey, now: Option<Time>) -> Option<Representation<Body>> {
        self.serve(key, now, |entry| entry.representation.share())
    }

    /// [`get`](Self::get), in the face the kernel's caller asked for (ledger #2237): with
    /// `buffer`, an entry holding a buffer is copied out as a `Representation<Vec<u8>>`,
    /// exactly what a hit cost before bodies existed; otherwise, and for an entry holding
    /// a [`Replay`](crate::Replay), a second handle on the stored body.
    pub(crate) fn get_answer<'a>(
        &'a self,
        key: &'a CacheKey,
        now: Option<Time>,
        buffer: bool,
        incoming: Option<&Provenance>,
        miss: &mut Miss<'a>,
    ) -> Option<Answer> {
        match self.lookup(
            (key, None, Pass::Only),
            now,
            buffer,
            incoming,
            (false, miss),
            Admit::ANYWHERE,
            &std::cell::Cell::new(None),
        ) {
            Lookup::Hit((answer, ..)) => Some(answer),
            Lookup::Offer(_) | Lookup::Miss | Lookup::LeafMiss(_) => None,
        }
    }

    /// [`get_answer`](Self::get_answer), with the stale answer OFFERED when the entry
    /// expired by time only and carries an origin validator (ledger #2534): the kernel
    /// invokes the endpoint with the offer, and either refreshes the entry
    /// ([`store_outcome`](Self::store_outcome) of the offered body under the new
    /// deadline) or [`discard`](Self::discard)s it. A cut entry is never offered: it is
    /// evicted, as every stale entry was before.
    ///
    /// `admit` says where by depth an entry may be reused ([`Admit`]): with clean reuse
    /// off, an entry whose computation consumed more than the budget left at the lookup's
    /// depth ([`Slot`]'s δ) is neither served nor offered nor evicted, so the request
    /// evaluates afresh (ledger #3792). A hit answers with the entry's δ, the
    /// constraint-totals row that computed it, and whether it is clean (ledger #4581).
    pub(crate) fn get_or_offer<'a>(
        &'a self,
        key: &'a CacheKey,
        now: Option<Time>,
        buffer: bool,
        incoming: Option<&Provenance>,
        miss: &mut Miss<'a>,
        admit: Admit,
    ) -> Option<(Answer, DepthFacts, u32)> {
        self.get_or_offer_as(key, Pass::Only, now, buffer, incoming, miss, admit)
    }

    /// [`get_or_offer`](Self::get_or_offer) as the SECOND lookup of a request whose leaf
    /// lookup did not hit (ledger #4844, [`Pass::AfterLeaf`]), with what that lookup found.
    #[allow(clippy::too_many_arguments)] // `get_or_offer`'s facts and what the leaf lookup found
    pub(crate) fn get_or_offer_after_leaf<'a>(
        &'a self,
        key: &'a CacheKey,
        leaf: Option<MissCause>,
        now: Option<Time>,
        buffer: bool,
        incoming: Option<&Provenance>,
        miss: &mut Miss<'a>,
        admit: Admit,
    ) -> Option<(Answer, DepthFacts, u32)> {
        self.get_or_offer_as(
            key,
            Pass::AfterLeaf(leaf),
            now,
            buffer,
            incoming,
            miss,
            admit,
        )
    }

    #[allow(clippy::too_many_arguments)] // `get_or_offer`'s facts and which pass this is
    fn get_or_offer_as<'a>(
        &'a self,
        key: &'a CacheKey,
        pass: Pass,
        now: Option<Time>,
        buffer: bool,
        incoming: Option<&Provenance>,
        miss: &mut Miss<'a>,
        admit: Admit,
    ) -> Option<(Answer, DepthFacts, u32)> {
        match self.lookup(
            (key, None, pass),
            now,
            buffer,
            incoming,
            (true, miss),
            admit,
            &std::cell::Cell::new(None),
        ) {
            Lookup::Hit(answer) => Some(answer),
            Lookup::Offer(stale) => {
                miss.offer = Some(stale);
                None
            }
            Lookup::Miss | Lookup::LeafMiss(_) => None,
        }
    }

    /// The leaf-key lookup of a request (ledger #4844), first of its two ([`Pass`]): only
    /// an entry marked with `leaf` is served, a hit is counted in
    /// [`CacheCounts::leaf_hits`], and nothing is offered (a stale leaf entry is removed
    /// and recomputed, never revalidated, for now). Anything but a hit is counted nowhere.
    #[allow(clippy::too_many_arguments)] // `get_or_offer`'s facts and the identity asked for
    pub(crate) fn get_leaf<'a>(
        &'a self,
        key: &'a CacheKey,
        leaf: &LeafIdentity,
        now: Option<Time>,
        buffer: bool,
        incoming: Option<&Provenance>,
        miss: &mut Miss<'a>,
        admit: Admit,
    ) -> LeafLookup {
        let marked = std::cell::Cell::new(None);
        match self.lookup(
            (key, Some(leaf), Pass::LeafFirst),
            now,
            buffer,
            incoming,
            (false, miss),
            admit,
            &marked,
        ) {
            Lookup::Hit(answer) => LeafLookup::Hit(answer),
            Lookup::LeafMiss(_) if marked.get().is_some() => {
                LeafLookup::Marker(marked.get().expect("marker"))
            }
            Lookup::LeafMiss(cause) => LeafLookup::Miss(cause),
            // A leaf lookup neither offers nor misses: it reports.
            Lookup::Offer(_) | Lookup::Miss => LeafLookup::Miss(None),
        }
    }

    #[allow(clippy::too_many_arguments)] // the key and its tag, the face, the offer rule, the depth rule
    fn lookup<'a>(
        &'a self,
        (key, leaf, pass): (&'a CacheKey, Option<&LeafIdentity>, Pass),
        now: Option<Time>,
        buffer: bool,
        incoming: Option<&Provenance>,
        (offer, miss): (bool, &mut Miss<'a>),
        admit: Admit,
        marked: &std::cell::Cell<Option<ContextReads>>,
    ) -> Lookup {
        let served = self.serve_or_offer(
            key,
            now,
            |entry| {
                // Effective expiry/threads already include the upstream. They cannot
                // be reused under a different upstream, even when the bytes match.
                // Nor at a depth the admission rule does not reuse it at.
                if entry.incoming.as_ref() != incoming
                    || entry.leaf.as_ref() != leaf
                    || !admit.admits(entry.facts)
                {
                    return None;
                }
                // A marker holds no answer: it reports the set (ledger #4855).
                if entry.vary.marker {
                    marked.set(Some(entry.vary.reads));
                    return None;
                }
                let stored = &entry.representation;
                if buffer {
                    if let Some(copy) = stored.copied() {
                        return Some((Answer::Buffer(copy), entry.facts, entry.row));
                    }
                }
                stored
                    .share()
                    .map(|body| (Answer::Body(body), entry.facts, entry.row))
            },
            |entry| {
                // An offer is an answer too: only under the upstream it was stored under,
                // and only where it fits.
                if !offer
                    || entry.incoming.as_ref() != incoming
                    || entry.leaf.as_ref() != leaf
                    || !admit.admits(entry.facts)
                {
                    return None;
                }
                let stored = entry.representation.share()?;
                let validator = stored.origin_validator()?.clone();
                Some(Arc::new(Offer {
                    stale: Arc::new(Stale {
                        validator,
                        repr_type: stored.repr_type.clone(),
                    }),
                    stored: Mutex::new(stored),
                    stored_tick: entry.stored_tick,
                    consumed: entry.facts.consumed,
                    clean: entry.facts.clean,
                }))
            },
            |state| {
                if let Some(in_flight) = &mut state.in_flight {
                    miss.register(self, key, in_flight, &mut state.counts.miss_overlapping);
                }
            },
            pass,
        );
        match served {
            Served::Hit(answer) => Lookup::Hit(answer),
            Served::Offer(offer) => Lookup::Offer(offer),
            Served::Miss => Lookup::Miss,
            Served::LeafMiss(cause) => Lookup::LeafMiss(cause),
        }
    }

    /// Forget the entry an [`Offer`] was made from, when the endpoint's answer to it was
    /// anything but "still valid" (ledger #2534): what the lookup would have done before
    /// revalidation existed. Only that entry: one stored under `key` since (a concurrent
    /// computation's) is left as it is.
    pub(crate) fn discard(&self, key: &CacheKey, offer: &Option<Arc<Offer>>) {
        let Some(offer) = offer else {
            return;
        };
        let mut state = self.state.lock().expect("cache lock");
        if state
            .entries
            .get(key)
            .is_some_and(|entry| entry.stored_tick == offer.stored_tick)
        {
            if let Some(evicted) = state.entries.remove(key) {
                state.bytes = state.bytes.saturating_sub(evicted.bytes());
                state.evictions = state.evictions.saturating_add(1);
            }
        }
    }

    /// The one serving path behind every face: a stale entry is evicted, and a valid one
    /// counts a hit only when `face` can answer from it.
    ///
    /// ★ One exception (ledger #2534): an entry expired BY TIME ONLY (no golden thread
    /// it hangs from cut since it was stored) that carries an origin validator is NOT evicted. Its body
    /// and validator are what lets the endpoint ask the origin "has it changed?", so it
    /// stays until the kernel's revalidation refreshes or discards it (or the policy
    /// evicts it). It is never served as it is: a face sees only a live entry.
    fn serve<T>(
        &self,
        key: &CacheKey,
        now: Option<Time>,
        face: impl FnOnce(&Slot) -> Option<T>,
    ) -> Option<T> {
        match self.serve_or_offer(
            key,
            now,
            face,
            |_| None,
            |state| {
                // A standalone get can observe overlap but does not promise a computation.
                if state
                    .in_flight
                    .as_ref()
                    .is_some_and(|active| active.contains_key(key))
                {
                    state.counts.miss_overlapping += 1;
                }
            },
            Pass::Only,
        ) {
            Served::Hit(answer) => Some(answer),
            Served::Offer(_) | Served::Miss | Served::LeafMiss(_) => None,
        }
    }

    /// [`serve`](Self::serve), asking `offer` about an entry kept for revalidation.
    fn serve_or_offer<T>(
        &self,
        key: &CacheKey,
        now: Option<Time>,
        face: impl FnOnce(&Slot) -> Option<T>,
        offer: impl FnOnce(&Slot) -> Option<Arc<Offer>>,
        on_miss: impl FnOnce(&mut CacheState),
        pass: Pass,
    ) -> Served<T> {
        let mut state = self.state.lock().expect("cache lock");
        // One tick, one count and one registered miss per request, across its two lookups
        // (ledger #4844): the leaf lookup counts only its hit, and the chain's-key lookup
        // counts the rest, by the leaf entry's cause when there was one.
        let leaf_first = pass == Pass::LeafFirst;
        let prior = match pass {
            Pass::AfterLeaf(cause) => cause,
            _ => None,
        };
        if !matches!(pass, Pass::AfterLeaf(_)) {
            state.request_tick = state.request_tick.saturating_add(1);
        }
        let missed =
            |state: &mut CacheState, own: MissCause| prior.unwrap_or(own).count(&mut state.counts);
        let Some(entry) = state.entries.get(key) else {
            if leaf_first {
                return Served::LeafMiss(None);
            }
            let own = if state.evicted_keys.remove(key) {
                MissCause::Evicted
            } else {
                MissCause::Never
            };
            missed(&mut state, own);
            on_miss(&mut state);
            return Served::Miss;
        };
        match state.state_of(entry, now) {
            EntryState::Live => {
                let Some(answer) = face(entry) else {
                    if leaf_first {
                        return Served::LeafMiss(Some(MissCause::Unusable));
                    }
                    missed(&mut state, MissCause::Unusable);
                    on_miss(&mut state);
                    return Served::Miss;
                };
                if leaf_first {
                    state.counts.leaf_hits += 1;
                } else {
                    state.counts.hits += 1;
                }
                state.tick += 1;
                let tick = state.tick;
                let seq = state.valid_point();
                let now = state.request_tick;
                let entry = state.entries.get_mut(key).expect("entry present");
                if let Some(half_life) = entry.decay_half_life {
                    entry.decayed_uses = decay(
                        entry.decayed_uses,
                        now.saturating_sub(entry.decay_tick),
                        half_life,
                    ) + 1.0;
                    entry.decay_tick = now;
                }
                entry.hits += 1;
                entry.last_used_tick = tick;
                // Its check just showed no thread in its set was cut up to now, under this
                // lock, so no cut came in between: the next hit is one comparison.
                entry.valid_at = seq;
                Served::Hit(answer)
            }
            stale @ (EntryState::Expired | EntryState::Cut) => {
                let own = match stale {
                    EntryState::Cut => MissCause::Cut,
                    _ => MissCause::Expired,
                };
                // A leaf entry is never offered for revalidation, so a stale one is removed
                // whatever it carries: nothing would read it again.
                let offered = (!leaf_first
                    && stale == EntryState::Expired
                    && entry.representation.origin_validator().is_some())
                .then(|| offer(entry));
                if !leaf_first {
                    missed(&mut state, own);
                    on_miss(&mut state);
                }
                if let Some(offered) = offered {
                    return offered.map_or(Served::Miss, Served::Offer);
                }
                if let Some(evicted) = state.entries.remove(key) {
                    state.bytes = state.bytes.saturating_sub(evicted.bytes());
                    state.evictions = state.evictions.saturating_add(1);
                }
                if leaf_first {
                    return Served::LeafMiss(Some(own));
                }
                Served::Miss
            }
        }
    }

    /// Whether `key` would be served right now — read-only: it neither evicts a
    /// stale entry nor counts as a hit, so a probe cannot perturb what a policy
    /// sees.
    pub fn probe(&self, key: &CacheKey, now: Option<Time>) -> bool {
        let state = self.state.lock().expect("cache lock");
        state
            .entries
            .get(key)
            .is_some_and(|entry| state.is_valid(entry, now))
    }

    /// Store a computed representation, unless a thread it depends on was cut since
    /// `taken` (the lost-cut race) or the policy declines to admit it. Returns
    /// whether it was stored — `false` is always a safe outcome.
    ///
    /// The buffer face, as 0.1.112 published it (ledger #2261); the buffer moves into the
    /// entry without a copy. [`store_body`](Self::store_body) is the body face.
    pub fn store(
        &self,
        key: CacheKey,
        target: String,
        representation: Representation,
        taken: CutSnapshot,
        cost_millis: Option<u64>,
    ) -> bool {
        self.store_body(key, target, representation.into_body(), taken, cost_millis)
    }

    /// [`store`](Self::store)'s body face (ledger #2237). A one-shot body
    /// ([`Body::Once`]) is never stored: `false`.
    pub fn store_body(
        &self,
        key: CacheKey,
        target: String,
        representation: Representation<Body>,
        taken: CutSnapshot,
        cost_millis: Option<u64>,
    ) -> bool {
        self.store_outcome(
            key,
            target,
            &representation,
            taken,
            cost_millis,
            None,
            DepthFacts::ISSUED_NOTHING,
            crate::constraint::NO_ROW,
        )
        .is_ok()
    }

    /// [`store`](Self::store), saying WHICH of the two declines it was — the
    /// kernel's answer to "why was this read not cached" needs the difference
    /// (`crate::uncached`).
    ///
    /// The kernel lends the answer it is about to hand back, and the entry takes a
    /// second handle on its body only once the policy has ADMITTED it. Since bodies
    /// (ledger #2237) that handle is a reference count, not a copy; before them an answer
    /// over the byte budget was cloned in full and then thrown away, so it cost twice its
    /// size (ledger #1734, measured 832 MB against 509 MB on a store dump).
    ///
    /// `facts` records the computation's depth and cleanliness, and `row` the
    /// constraint-totals row of the endpoint that computed it, which a hit credits.
    #[allow(clippy::too_many_arguments)] // the key, the answer, its facts, its race check
    pub(crate) fn store_outcome(
        &self,
        key: CacheKey,
        target: String,
        representation: &Representation<Body>,
        taken: CutSnapshot,
        cost_millis: Option<u64>,
        incoming: Option<&Provenance>,
        facts: DepthFacts,
        row: u32,
    ) -> Result<(), Declined> {
        self.store_marked(
            (key, None, Vary::default()),
            target,
            representation,
            taken,
            cost_millis,
            incoming,
            facts,
            row,
        )
    }

    /// [`store_outcome`](Self::store_outcome) under the leaf key (ledger #4844): the entry
    /// is marked with `leaf`, so only a leaf lookup for that identity serves it, and the
    /// store is counted in [`CacheCounts::leaf_stores`].
    #[allow(clippy::too_many_arguments)] // the key, the answer, its facts, its race check
    pub(crate) fn store_leaf_outcome(
        &self,
        key: CacheKey,
        leaf: LeafIdentity,
        reads: ContextReads,
        target: String,
        representation: &Representation<Body>,
        taken: CutSnapshot,
        cost_millis: Option<u64>,
        incoming: Option<&Provenance>,
        row: u32,
    ) -> Result<(), Declined> {
        // A leaf issued nothing: it consumed no depth, and nothing in it was refused.
        self.store_marked(
            (
                key,
                Some(leaf),
                Vary {
                    reads,
                    marker: false,
                },
            ),
            target,
            representation,
            taken,
            cost_millis,
            incoming,
            DepthFacts::ISSUED_NOTHING,
            row,
        )
    }

    /// The set the MARKER under `key` names, if one is resident (ledger #4855): what a leaf
    /// run's own read set is joined with, so the marker only grows. Read-only.
    pub(crate) fn leaf_marker(&self, key: &CacheKey) -> Option<ContextReads> {
        let state = self.state.lock().expect("cache lock");
        state
            .entries
            .get(key)
            .filter(|entry| entry.vary.marker)
            .map(|entry| entry.vary.reads)
    }

    /// Store the MARKER under the base key `key` naming `reads` (ledger #4855): an entry
    /// that holds no answer, hangs from nothing and is never counted as a store. Its key
    /// names the instance's generation, so a reload leaves it unreachable and it ages out.
    pub(crate) fn store_leaf_marker(
        &self,
        key: CacheKey,
        leaf: LeafIdentity,
        reads: ContextReads,
        target: String,
        taken: CutSnapshot,
    ) -> Result<(), Declined> {
        let empty = Representation::new(
            crate::repr::ReprType::new("application/vnd.ikigai.leaf-marker"),
            Vec::new(),
        )
        .cacheable()
        .into_body();
        self.store_marked(
            (
                key,
                Some(leaf),
                Vary {
                    reads,
                    marker: true,
                },
            ),
            target,
            &empty,
            taken,
            None,
            None,
            DepthFacts::ISSUED_NOTHING,
            crate::constraint::NO_ROW,
        )
    }

    #[allow(clippy::too_many_arguments)] // the key, the answer, its facts, its race check
    fn store_marked(
        &self,
        (key, leaf, mut vary): (CacheKey, Option<LeafIdentity>, Vary),
        target: String,
        representation: &Representation<Body>,
        taken: CutSnapshot,
        cost_millis: Option<u64>,
        incoming: Option<&Provenance>,
        facts: DepthFacts,
        row: u32,
    ) -> Result<(), Declined> {
        // A one-shot body cannot be read again, so there is nothing to keep. The kernel
        // never offers one (it names the cause itself, `one-shot body`); this is the
        // public `store`'s answer, and the policy's word is the nearest one it has.
        if representation.bytes.is_one_shot() {
            return Err(Declined::Policy);
        }
        let mut state = self.state.lock().expect("cache lock");
        // An answer that read nothing never replaces a marker under its key: the marker
        // says answers of this identity vary, and one run's say-so is not theirs
        // (ledger #4855). The next run that reads something grows the marker instead.
        if leaf.is_some()
            && !vary.marker
            && vary.reads.is_empty()
            && state.entries.get(&key).is_some_and(|e| e.vary.marker)
        {
            return Err(Declined::Policy);
        }
        // The marker only grows (ledger #4855): a marker stored over a resident one names
        // the union of both sets, taken under this lock. Two first runs that read different
        // sets, each having seen no marker, leave one marker naming both, never whichever
        // landed last.
        if vary.marker {
            if let Some(resident) = state.entries.get(&key).filter(|e| e.vary.marker) {
                vary.reads = vary.reads.union(resident.vary.reads);
            }
        }

        // ★ THE RACE CHECK. The representation was built from state observed before
        // any of this; if a thread it depends on was cut in the meantime, what came
        // back is already stale and must not be filed as valid after that cut.
        // Declining is free — the next read recomputes.
        let threads = representation.thread_set();
        let by_log = state.cut_since(threads, taken);
        // …and, with the cone on, the same check on stamps (condition 4): a cut since the
        // set was built stamped it, and one before it was born into its stamp. Today's
        // check stays too: it reads the cut log by name, which also covers a cut that
        // landed before a thread was indexed. Either declines; under the shadow, a
        // difference between them is recorded.
        let cone = if state.cone_on {
            representation.cone().cloned()
        } else {
            None
        };
        if let Some(set) = &cone {
            let by_cone = !state.cone.valid(set, taken.0);
            if state.cone_shadow && by_cone != by_log {
                state.record_disagreement(format!(
                    "{target}: store against {}: cone declines={by_cone}, today's race check declines={by_log}",
                    taken.0
                ));
            }
            if by_cone {
                return Err(Declined::CutInFlight);
            }
        }
        if by_log || self.open_on(&state, threads) {
            return Err(Declined::CutInFlight);
        }

        // Valid as of now: the race check above showed nothing it depends on was cut
        // since the snapshot, and this lock holds every later cut off.
        // With the cone on, valid at the completed frontier, not the highest number issued:
        // a walk still open will stamp the sets it reaches with a number above this, and an
        // entry stored while it ran must read as cut when it lands (ledger #4718).
        let valid_at = state.valid_point();
        state.tick += 1;
        // The candidate's facts are exactly what `CacheEntry::facts` would report for
        // the entry below, read off the borrowed answer: nothing is copied until the
        // policy says it will be kept.
        let candidate = EntryFacts {
            request: key.request,
            target: &target,
            media_type: &representation.repr_type.media_type,
            bytes: body_size(&representation.bytes),
            cost_millis,
            hits: 0,
            decayed_uses: 1.0,
            decay_tick: state.request_tick,
            request_tick: state.request_tick,
            threads: threads.len(),
            stored_tick: state.tick,
            last_used_tick: state.tick,
        };
        if !self.policy.admit(&candidate) {
            return Err(Declined::Policy);
        }
        // The contest (ledger #2687): when this candidate would displace a resident, the
        // policy may keep the residents instead. A replacement displaces only its own
        // key's entry, so it is not asked.
        if !state.entries.contains_key(&key) {
            let bound = self.policy.capacity();
            let over = state.entries.len() >= bound.max_entries
                || state.bytes.saturating_add(candidate.bytes) > bound.max_bytes;
            if self.order.is_none() && (over || self.policy.partitioned()) {
                let resident: Vec<EntryFacts<'_>> = state
                    .entries
                    .iter()
                    .map(|(key, slot)| slot.facts(key.request, state.request_tick))
                    .collect();
                if !self.policy.contest(&candidate, &resident) {
                    return Err(Declined::Policy);
                }
            }
        }
        let decay_half_life = self.policy.decay_half_life(&target);
        let entry = Slot {
            incoming: incoming.cloned(),
            target,
            representation: representation.share().ok_or(Declined::Policy)?,
            valid_at,
            cost_millis,
            hits: 0,
            decayed_uses: 1.0,
            decay_tick: state.request_tick,
            decay_half_life,
            stored_tick: state.tick,
            last_used_tick: state.tick,
            facts,
            row,
            cone,
            leaf,
            vary,
        };
        let counted_leaf = entry.leaf.is_some() && !vary.marker;
        let bytes = entry.bytes();
        // An answer supersedes a failure cached under the same key (ledger #2657).
        state.failures.remove(&key);
        state.evicted_keys.remove(&key);
        let stored = entry.stored_tick;
        if let Some(replaced) = state.entries.insert(key, entry) {
            state.bytes = state.bytes.saturating_sub(replaced.bytes());
        }
        state.bytes = state.bytes.saturating_add(bytes);
        if let Some(order) = self.order {
            state.rank(order, key, stored);
        }
        if counted_leaf {
            state.counts.leaf_stores += 1;
        }
        self.enforce_bound(&mut state);
        state.sweep_last_cuts(self.policy.capacity().max_entries);
        Ok(())
    }

    /// Store a failure the endpoint answered with a stated expiry (ledger #2657), to be
    /// served instead of recomputing until `until` or until a cut of one of `threads`
    /// — the same two rules every entry is judged by. Declined, as an entry is, when a
    /// thread it depends on was cut since `taken`. The kernel clamps `until` to its
    /// ceiling before it gets here; the cache holds what it is given.
    #[allow(clippy::too_many_arguments)] // the key, the failure, its validity, its race check
    pub(crate) fn store_failure(
        &self,
        key: CacheKey,
        target: String,
        error: &Error,
        until: Time,
        threads: &BTreeSet<Thread>,
        taken: CutSnapshot,
        incoming: Option<&Provenance>,
        facts: DepthFacts,
        row: u32,
    ) -> Result<(), Declined> {
        let set = ThreadSet::from_names(threads);
        let mut state = self.state.lock().expect("cache lock");
        if state.cut_since(&set, taken) || self.open_on(&state, &set) {
            return Err(Declined::CutInFlight);
        }
        let cone = (state.cone_on && !threads.is_empty())
            .then(|| state.admit_cone(threads.iter().cloned().collect(), Vec::new()));
        if cone
            .as_ref()
            .is_some_and(|set| !state.cone.valid(set, taken.0))
        {
            return Err(Declined::CutInFlight);
        }
        let valid_at = state.valid_point();
        if state.failures.len() >= CACHED_FAILURES && !state.failures.contains_key(&key) {
            if let Some(soonest) = state
                .failures
                .iter()
                .min_by_key(|(_, slot)| slot.until)
                .map(|(key, _)| *key)
            {
                state.failures.remove(&soonest);
            }
        }
        self.failed_once.store(true, Ordering::Release);
        state.failures.insert(
            key,
            FailedSlot {
                incoming: incoming.cloned(),
                target,
                error: error.clone(),
                until,
                threads: threads.clone(),
                cone,
                set,
                valid_at,
                facts,
                row,
            },
        );
        Ok(())
    }

    /// Whether a failure has ever been stored here — one atomic load, so the resolution
    /// path looks a failure up only on a cache that has held one.
    pub(crate) fn has_failures(&self) -> bool {
        self.failed_once.load(Ordering::Acquire)
    }

    /// The failure cached under `key`, if it is still to be served as of `now` (and was
    /// stored under the same upstream); a stale one is forgotten. `None` on a
    /// clock-free kernel, which can never tell a deadline has not passed. Nor at a depth
    /// `admit` does not reuse it at (ledger #3792, #4581), as for an entry.
    pub(crate) fn get_failure(
        &self,
        key: &CacheKey,
        now: Option<Time>,
        incoming: Option<&Provenance>,
        admit: Admit,
    ) -> Option<CachedFailure> {
        let mut state = self.state.lock().expect("cache lock");
        let slot = state.failures.get(key)?;
        match state.failure_state(slot, now) {
            EntryState::Live if slot.incoming.as_ref() == incoming && admit.admits(slot.facts) => {
                Some(CachedFailure {
                    error: slot.error.clone(),
                    until: slot.until,
                    threads: slot.threads.clone(),
                    facts: slot.facts,
                    row: slot.row,
                })
            }
            EntryState::Live => None,
            _ => {
                state.failures.remove(key);
                None
            }
        }
    }

    /// One row per cached failure, marked as of `now`. Read-only, like
    /// [`rows_at`](Self::rows_at).
    pub(crate) fn failure_rows_at(&self, now: Option<Time>) -> Vec<FailureRow> {
        let state = self.state.lock().expect("cache lock");
        let mut rows: Vec<FailureRow> = state
            .failures
            .iter()
            .map(|(&key, slot)| FailureRow {
                key,
                target: slot.target.clone(),
                error: slot.error.clone(),
                until: slot.until,
                state: state.failure_state(slot, now),
            })
            .collect();
        rows.sort_by(|a, b| a.until.cmp(&b.until).then_with(|| a.target.cmp(&b.target)));
        rows
    }

    /// Cut a golden thread: record it as the thread's last cut (invalidating every entry
    /// stored before it that hangs from the thread) and log it, so an in-flight request
    /// cannot file a result that predates it.
    pub fn cut(&self, thread: Thread) {
        let mut state = self.state.lock().expect("cache lock");
        let (seq, _, _) = state.record_cut(thread.clone());
        let walk = self.cone_cut(&mut state, &thread, seq);
        drop(state);
        self.finish_walk(walk, &thread);
    }

    /// With the cone on, number the cut (under the lock that logged it) and, unless the
    /// shadow is comparing right after it, leave the walk for after the lock is released
    /// (ledger #4718). Without the cone, publish the cut as before.
    fn cone_cut(
        &self,
        state: &mut CacheState,
        thread: &Thread,
        seq: u64,
    ) -> Option<(Arc<Cone>, u64)> {
        if !state.cone_on {
            // Published last: a snapshot that sees this value has seen the record above.
            self.cut_seq.store(seq, Ordering::Release);
            return None;
        }
        if state.cone_shadow {
            // The shadow compares stamps with the flat path right after the cut, so its
            // walk stays inside the lock: the frontier is the cut counter here.
            state.cone.cut_to(seq, [thread]);
            state.shadow_cut(thread, seq);
            self.cut_seq.fetch_max(seq, Ordering::Release);
            return None;
        }
        state.cone.open_cut(Some(seq));
        Some((state.cone.clone(), seq))
    }

    /// Walk a numbered cut outside the cache lock, close it, and publish the frontier.
    ///
    /// The close is an RAII guard (`cone-lock-hold.md` §7): a walk that panics still closes
    /// its cut and publishes the frontier, so a stuck frontier cannot make the cache useless.
    fn finish_walk(&self, walk: Option<(Arc<Cone>, u64)>, thread: &Thread) {
        struct Closing<'a> {
            cone: &'a Cone,
            seq: u64,
            published: &'a AtomicU64,
        }
        impl Drop for Closing<'_> {
            fn drop(&mut self) {
                let frontier = self.cone.close_cut(self.seq);
                self.published.fetch_max(frontier, Ordering::Release);
            }
        }
        if let Some((cone, seq)) = walk {
            let _closing = Closing {
                cone: &cone,
                seq,
                published: &self.cut_seq,
            };
            cone.walk(seq, [thread]);
        }
    }

    /// [`cut`](Self::cut), and while the lock is still held, hand `observe` the cut's
    /// sequence and every resident entry that depended on the thread — the kernel's
    /// cut listeners (`crate::listen`). Observed under the lock so two concurrent cuts
    /// reach every listener in sequence order; `observe` must therefore take no lock
    /// the cache's own callers might hold, and must not call back into the kernel.
    ///
    /// Costs one pass over the resident entries' edges, which is why the kernel calls
    /// it only when some listener's spec matches the thread.
    pub(crate) fn cut_with<R>(
        &self,
        thread: Thread,
        observe: impl FnOnce(u64, &[Dependent<'_>]) -> R,
    ) -> R {
        let mut state = self.state.lock().expect("cache lock");
        let (seq, handle, previous) = state.record_cut(thread.clone());
        let walk = self.cone_cut(&mut state, &thread, seq);
        // Judged against the thread's PREVIOUS cut: `record_cut` just replaced it.
        let dependents = state.dependents_before(handle.as_ref(), previous);
        let seen = observe(seq, &dependents);
        drop(dependents);
        drop(state);
        self.finish_walk(walk, &thread);
        seen
    }

    /// The number of entries currently held.
    pub fn len(&self) -> usize {
        self.state.lock().expect("cache lock").entries.len()
    }

    /// The scope fingerprints of the entries currently held — what the kernel's
    /// memory of rendered chains may keep (`Kernel::scope_names`).
    pub(crate) fn resident_scopes(&self) -> std::collections::HashSet<u64> {
        let state = self.state.lock().expect("cache lock");
        state.entries.keys().map(|key| key.scope).collect()
    }

    /// Whether the cache is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Total resident payload bytes charged to the cache (see the module docs).
    pub fn bytes(&self) -> usize {
        self.state.lock().expect("cache lock").bytes
    }

    /// Lifetime count of representation entries removed to enforce a bound or
    /// discard stale data (including discarded revalidation offers). Saturates at
    /// `u64::MAX`, so it never decreases. Replacements, declined admissions and
    /// cached failures are excluded. Probes and readouts do not change it.
    pub fn evictions(&self) -> u64 {
        self.state.lock().expect("cache lock").evictions
    }

    pub(crate) fn set_overlap_counting(&mut self, enabled: bool) {
        let state = self.state.get_mut().expect("cache lock");
        if enabled {
            state.in_flight.get_or_insert_with(HashMap::new);
        } else {
            state.in_flight = None;
        }
    }

    pub(crate) fn overlap_counting(&self) -> bool {
        self.state.lock().expect("cache lock").in_flight.is_some()
    }

    /// Lifetime lookup totals, kernel-wide (ledger #4740). Reading them changes nothing.
    pub fn counts(&self) -> CacheCounts {
        self.state.lock().expect("cache lock").counts
    }

    pub(crate) fn counts_with_overlap_mode(&self) -> (CacheCounts, bool) {
        let state = self.state.lock().expect("cache lock");
        (state.counts, state.in_flight.is_some())
    }

    /// The bound in force, for the operator readout.
    pub fn bound(&self) -> CacheBound {
        self.policy.capacity()
    }

    /// The policy in force, as it describes itself ([`CachePolicy::describe`]), for the
    /// operator readout.
    pub fn policy_description(&self) -> String {
        self.policy.describe()
    }

    /// One row per entry for `urn:kernel:cache`, with the resolution chain each
    /// was computed in — as the key's scope fingerprint, which is all the cache
    /// holds; the kernel maps it back to a rendered chain for the readout.
    ///
    /// With no clock reading, so every entry with a deadline reads
    /// [`Expired`](EntryState::Expired) — the conservative answer serving gives too.
    /// [`rows_at`](Self::rows_at) takes the reading.
    pub fn rows_with_scope(&self) -> Vec<CacheRow> {
        self.rows_at(None)
    }

    /// [`rows_with_scope`](Self::rows_with_scope), each row marked with whether it
    /// would be served as of `now` ([`EntryState`]). Read-only, like
    /// [`probe`](Self::probe): a stale row is reported, not evicted, so reading the
    /// readout cannot change what it reads (ledger #612).
    pub fn rows_at(&self, now: Option<Time>) -> Vec<CacheRow> {
        let state = self.state.lock().expect("cache lock");
        state
            .entries
            .iter()
            .map(|(key, entry)| CacheRow {
                target: entry.target.clone(),
                media_type: entry.representation.repr_type.media_type.clone(),
                bytes: entry.bytes(),
                threads: entry.representation.thread_set().len(),
                scope: key.scope,
                state: state.state_of(entry, now),
                leaf: entry.leaf.clone(),
                varies: entry.vary.reads,
                marker: entry.vary.marker,
            })
            .collect()
    }

    /// Every resident entry with its key and the NAMES of the golden threads it hangs
    /// from, marked as of `now` — what the graph faces of `urn:kernel:cache` and
    /// `urn:kernel:dependents` read. Read-only, like [`rows_at`](Self::rows_at).
    pub(crate) fn edges_at(&self, now: Option<Time>) -> Vec<EntryEdges> {
        let state = self.state.lock().expect("cache lock");
        state
            .entries
            .iter()
            .map(|(key, entry)| EntryEdges {
                key: *key,
                row: CacheRow {
                    target: entry.target.clone(),
                    media_type: entry.representation.repr_type.media_type.clone(),
                    bytes: entry.bytes(),
                    threads: entry.representation.thread_set().len(),
                    scope: key.scope,
                    state: state.state_of(entry, now),
                    leaf: entry.leaf.clone(),
                    varies: entry.vary.reads,
                    marker: entry.vary.marker,
                },
                threads: entry
                    .representation
                    .thread_set()
                    .iter()
                    .map(|thread| thread.thread().as_str().to_string())
                    .collect(),
            })
            .collect()
    }

    /// What a cut of `thread` would recompute, as of `now`: every resident entry
    /// that hangs from it AND would be served right now. A live entry has had no thread
    /// cut since it was stored, so a cut of `thread` makes it stale; an entry already stale (cut by another thread, or expired) is
    /// recomputed on its next read whatever happens to `thread`, so a cut changes
    /// nothing for it and it is not listed. Read-only.
    pub(crate) fn dependents_at(&self, thread: &Thread, now: Option<Time>) -> Vec<EntryEdges> {
        self.state
            .lock()
            .expect("cache lock")
            .shadow_dependents(thread, None);
        self.edges_at(now)
            .into_iter()
            .filter(|entry| {
                entry.row.state.is_live() && entry.threads.iter().any(|t| t == thread.as_str())
            })
            .collect()
    }

    /// How many times `thread` has been cut, as tracked (`0` for a thread never cut,
    /// or one swept because nothing held it — see `sweep_last_cuts`).
    pub(crate) fn generation(&self, thread: &Thread) -> u64 {
        let state = self.state.lock().expect("cache lock");
        state.last_cut.get(thread).map_or(0, |last| last.count)
    }

    /// One row per entry for `urn:kernel:cache`: the IRI it was resolved from, its
    /// media type, its size in bytes, and how many golden threads it depends on.
    /// [`rows_with_scope`](Self::rows_with_scope) adds the chain.
    pub fn rows(&self) -> Vec<(String, String, usize, usize)> {
        let state = self.state.lock().expect("cache lock");
        state
            .entries
            .values()
            .map(|entry| {
                (
                    entry.target.clone(),
                    entry.representation.repr_type.media_type.clone(),
                    entry.bytes(),
                    entry.representation.thread_set().len(),
                )
            })
            .collect()
    }

    /// One row per tracked thread for `urn:kernel:threads`: its name and how many
    /// times it has been cut. A thread no live entry depends on may have been swept,
    /// so this is the *tracked* history, not the total one.
    pub fn generation_rows(&self) -> Vec<(String, u64)> {
        let state = self.state.lock().expect("cache lock");
        state
            .last_cut
            .iter()
            .map(|(thread, last)| (thread.as_str().to_string(), last.count))
            .collect()
    }

    /// Evict until the policy's bound is met (and, for a partitioned policy, every
    /// partition's), or until the policy declines to name a victim.
    fn enforce_bound(&self, state: &mut CacheState) {
        #[cfg(test)]
        if self.legacy_enforcement.load(Ordering::Relaxed) {
            return self.enforce_bound_legacy(state);
        }
        let bound = self.policy.capacity();
        let partitioned = self.policy.partitioned();
        let over = state.entries.len() > bound.max_entries || state.bytes > bound.max_bytes;
        if !over && !partitioned {
            return;
        }
        if let Some(order) = self.order {
            // The indexed order (ledger #60): the victim is the front of `ranked`, the
            // same entry the policy would pick from the full list.
            loop {
                let over = state.entries.len() > bound.max_entries || state.bytes > bound.max_bytes;
                if !over {
                    return;
                }
                let Front::Victim(key) = state.front(order) else {
                    break;
                };
                let evicted = state
                    .entries
                    .remove(&key)
                    .expect("a ranked victim is resident");
                state.bytes = state.bytes.saturating_sub(evicted.bytes());
                state.evictions = state.evictions.saturating_add(1);
                if state.evicted_keys.len() >= EVICTED_KEYS {
                    state.evicted_keys.clear();
                }
                state.evicted_keys.insert(key);
            }
        }

        // Keep the map intact while the policy reads borrowed facts. The slices start
        // in map iteration order and shrink in lockstep, preserving the first-in-slice
        // tie rule and any custom dependence on order.
        let (mut keys, mut facts): (Vec<_>, Vec<_>) = if over {
            let mut keys = Vec::with_capacity(state.entries.len());
            let mut facts = Vec::with_capacity(state.entries.len());
            for (key, slot) in &state.entries {
                keys.push(key);
                facts.push(slot.facts(key.request, state.request_tick));
            }
            (keys, facts)
        } else {
            // Custom partition checks may need the whole resident view even below
            // the aggregate bound. Defer the keys until there is something to evict.
            let facts: Vec<_> = state
                .entries
                .iter()
                .map(|(key, slot)| slot.facts(key.request, state.request_tick))
                .collect();
            if !self.policy.over_partition(&facts) {
                return;
            }
            (state.entries.keys().collect(), facts)
        };
        let Some(index) = self.policy.victim(&facts) else {
            return;
        };
        let Some(&&first) = keys.get(index) else {
            return;
        };
        // Keep the first victim inline: single-victim stores need no selection buffer.
        let mut more = Vec::new();
        let mut bytes = state.bytes;
        let mut index = index;
        loop {
            // Replay's resident byte charge is stable for its lifetime, like a buffer's.
            bytes = bytes.saturating_sub(facts[index].bytes);
            let over = facts.len() - 1 > bound.max_entries || bytes > bound.max_bytes;
            if !over && !partitioned {
                break;
            }
            keys.remove(index);
            facts.remove(index);
            if !over && !self.policy.over_partition(&facts) {
                break;
            }
            let Some(next) = self.policy.victim(&facts) else {
                break;
            };
            let Some(&&key) = keys.get(next) else {
                break;
            };
            more.push(key);
            index = next;
        }

        // Selection borrows have ended. Apply removals (including any selected
        // before a policy stopped) in the same order as the legacy loop.
        state.bytes = bytes;
        for key in std::iter::once(first).chain(more) {
            state.entries.remove(&key);
            state.evictions = state.evictions.saturating_add(1);
            if state.evicted_keys.len() >= EVICTED_KEYS {
                state.evicted_keys.clear();
            }
            state.evicted_keys.insert(key);
        }
    }
    // The pre-step-1 implementation, retained only as the differential test oracle.
    #[cfg(test)]
    fn enforce_bound_legacy(&self, state: &mut CacheState) {
        let bound = self.policy.capacity();
        let partitioned = self.policy.partitioned();
        loop {
            let over = state.entries.len() > bound.max_entries || state.bytes > bound.max_bytes;
            if !over && !partitioned {
                return;
            }
            let keys: Vec<_> = state.entries.keys().copied().collect();
            let facts: Vec<_> = keys
                .iter()
                .map(|key| state.entries[key].facts(key.request, state.request_tick))
                .collect();
            if !over && !self.policy.over_partition(&facts) {
                return;
            }
            let Some(index) = self.policy.victim(&facts) else {
                return;
            };
            let Some(key) = keys.get(index).copied() else {
                return;
            };
            match state.entries.remove(&key) {
                Some(evicted) => {
                    state.bytes = state.bytes.saturating_sub(evicted.bytes());
                    state.evictions = state.evictions.saturating_add(1);
                    if state.evicted_keys.len() >= EVICTED_KEYS {
                        state.evicted_keys.clear();
                    }
                    state.evicted_keys.insert(key);
                }
                None => return,
            }
        }
    }
}

/// How many keys the cache remembers as evicted, to attribute a later miss.
const EVICTED_KEYS: usize = 4096;

/// Kernel-wide lookup totals by cause (ledger #4740). Each lookup of a cacheable request
/// bumps exactly one cause field; overlapping misses are also counted separately.
/// Counters saturate nowhere reachable (`u64`). A cached failure
/// served, and a lookup the kernel never makes (an uncacheable request), count in none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CacheCounts {
    /// Lookups served from an entry.
    pub hits: u64,
    /// Misses with no entry and no memory of one being evicted.
    pub miss_never: u64,
    /// Misses on an entry whose deadline had passed.
    pub miss_expired: u64,
    /// Misses on an entry a cut thread invalidated.
    pub miss_cut: u64,
    /// Misses on a key the policy evicted to enforce the bound (remembered for
    /// `EVICTED_KEYS` keys; an older eviction reads as `miss_never`).
    pub miss_evicted: u64,
    /// Misses where an entry was valid but not usable for this request (another upstream,
    /// a depth it is not admitted at, or a face it cannot answer).
    pub miss_unusable: u64,
    /// Misses observed while another computation of the same key was in flight.
    /// Zero unless the kernel opts in with [`Kernel::with_overlap_counting`](crate::Kernel::with_overlap_counting).
    pub miss_overlapping: u64,
    /// Lookups served from a LEAF entry (ledger #4844), counted here and not in
    /// [`hits`](Self::hits). Zero unless the kernel opts in with
    /// [`Kernel::with_leaf_key`](crate::Kernel::with_leaf_key).
    pub leaf_hits: u64,
    /// Answers stored under the leaf key (ledger #4844). Zero unless the kernel opts in.
    pub leaf_stores: u64,
}

/// One resident entry with its key and its golden threads by name — the graph
/// faces' view ([`ReprCache::edges_at`]).
#[derive(Clone, Debug)]
pub(crate) struct EntryEdges {
    /// The entry's key: what it is stored under.
    pub(crate) key: CacheKey,
    /// The facts the text readout prints.
    pub(crate) row: CacheRow,
    /// The threads it hangs from, by name.
    pub(crate) threads: Vec<String>,
}

/// One thread's last cut (ledger #4581): the sequence of its latest cut, how many times it
/// has been cut (which `urn:kernel:threads` reports), and a WEAK handle on the thread as it
/// was interned at that cut, which the sweep asks first whether any set still holds it.
///
/// Weak, not strong: the intern table is process-wide, so a strong handle here would keep
/// the name alive for every OTHER cache in the process too, and two kernels cutting the
/// same names would each hold the other's alive, so neither sweep could forget one.
#[derive(Debug)]
struct LastCut {
    handle: Weak<Interned>,
    seq: u64,
    count: u64,
}

/// One cut in the bounded log the race check and validity read: its sequence, the cut
/// thread by name, and a WEAK handle on it. Weak, so the log keeps no name alive and the
/// sweep can forget a thread nothing holds; while the handle lives it answers membership
/// by id, and once it has died the name is looked up again ([`CacheState::logged_in`]).
#[derive(Debug)]
struct Logged {
    handle: Weak<Interned>,
    thread: Thread,
    seq: u64,
}

/// One resident entry that depended on a thread being cut, as the kernel's cut
/// listeners see it (`crate::listen`). Borrowed from the entry: it lives only as
/// long as the cut holds the cache lock, so building it allocates nothing.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Dependent<'a> {
    /// The IRI the entry was resolved from.
    pub(crate) target: &'a str,
    /// The fingerprint of the capability it was computed under — the partition a
    /// listener's authority is matched against.
    pub(crate) capability: u64,
    /// Whether THIS cut invalidated it: it was known valid since the thread's previous
    /// cut. An entry stored before that previous cut is still a dependent (its reader
    /// was handed the thread's name) but this cut changed nothing for it. Judged on the
    /// cut thread alone, deliberately: checking every other thread would cost a lookup
    /// per thread per dependent under the lock, and an entry some OTHER thread already
    /// made stale is listed as invalidated here, which only ever over-reports something
    /// that needs recomputing anyway.
    pub(crate) live: bool,
}

impl CacheState {
    /// Record a newly stored entry's place in the eviction order (ledger #60), and
    /// rebuild the order from the entries once stale records outnumber live ones.
    fn rank(&mut self, order: EvictionOrder, key: CacheKey, stored: u64) {
        let tick = self
            .entries
            .get(&key)
            .map_or(stored, |slot| order.tick(slot));
        self.ranked.push(Reverse(Ranked { tick, stored, key }));
        if self.ranked.len() > 2 * self.entries.len() + 64 {
            self.rerank(order);
        }
    }

    /// Rebuild the eviction order from the resident entries: one record each, at its
    /// current tick. Linear, and run only after as many stale records have piled up.
    fn rerank(&mut self, order: EvictionOrder) {
        let records: Vec<_> = self
            .entries
            .iter()
            .map(|(key, slot)| {
                Reverse(Ranked {
                    tick: order.tick(slot),
                    stored: slot.stored_tick,
                    key: *key,
                })
            })
            .collect();
        self.ranked = BinaryHeap::from(records);
    }

    /// The entry with the smallest tick, setting right the stale records in front of it:
    /// a record for an entry since removed or replaced is dropped, and one whose tick a
    /// hit moved is put back at the tick it has now. Each hit causes at most one such
    /// move, so a store pays `O(log n)` amortized.
    fn front(&mut self, order: EvictionOrder) -> Front {
        while let Some(Reverse(record)) = self.ranked.pop() {
            let Some(slot) = self
                .entries
                .get(&record.key)
                .filter(|slot| slot.stored_tick == record.stored)
            else {
                continue;
            };
            let tick = order.tick(slot);
            if tick != record.tick {
                self.ranked.push(Reverse(Ranked { tick, ..record }));
                continue;
            }
            // Ticks are unique while the cache runs, so this never holds outside a test
            // that sets them; when it does, the policy breaks the tie as it always has.
            let tied = self
                .ranked
                .peek()
                .is_some_and(|Reverse(next)| next.tick == tick);
            self.ranked.push(Reverse(record));
            if tied {
                return Front::Ask;
            }
            self.ranked.pop();
            return Front::Victim(record.key);
        }
        Front::Ask
    }

    /// Record a cut of `thread` as the next sequence and log it; returns the sequence,
    /// the thread's handle, and the sequence of its previous cut (`0` if none is tracked).
    /// The sequence an entry stored or re-checked now is valid at: the cut counter, or with
    /// the cone on, the completed frontier (ledger #4718).
    fn valid_point(&self) -> u64 {
        if self.cone_on {
            self.cone.snapshot().min(self.seq)
        } else {
            self.seq
        }
    }

    fn record_cut(&mut self, thread: Thread) -> (u64, Option<Handle>, u64) {
        // The thread's live handle, if any set holds it. None means no set contains the
        // thread, so nothing needs its id: a set that takes the name later is stored after
        // this cut, and the race check finds the cut by name.
        let handle = lookup(thread.as_str());
        let weak = handle.as_ref().map_or_else(Weak::new, Arc::downgrade);
        self.seq += 1;
        let seq = self.seq;
        let last = self
            .last_cut
            .entry(thread.clone())
            .or_insert_with(|| LastCut {
                handle: Weak::new(),
                seq: 0,
                count: 0,
            });
        let previous = std::mem::replace(&mut last.seq, seq);
        last.count += 1;
        last.handle = weak.clone();
        if self.cuts.len() >= CUT_LOG {
            if let Some(forgotten) = self.cuts.pop_front() {
                self.horizon = forgotten.seq;
            }
        }
        self.cuts.push_back(Logged {
            handle: weak,
            thread,
            seq,
        });
        (seq, handle, previous)
    }

    /// Every resident entry whose set holds `thread`, judged against the thread's cut
    /// before the one just recorded (`previous`): one membership test per entry, no
    /// allocation per entry.
    fn dependents_before(&self, thread: Option<&Handle>, previous: u64) -> Vec<Dependent<'_>> {
        // No live handle: no set holds the thread, so no entry depends on it.
        let Some(thread) = thread else {
            return Vec::new();
        };
        self.entries
            .iter()
            .filter(|(_, entry)| entry.representation.thread_set().contains_id(thread.id()))
            .map(|(key, entry)| Dependent {
                target: &entry.target,
                capability: key.capability,
                // Known valid since the thread's previous cut: this cut invalidated it.
                live: entry.valid_at >= previous,
            })
            .collect()
    }

    /// Whether a logged cut is of a thread in `set`. The log holds the cut thread weakly:
    /// while that handle lives, every set containing the thread holds its id. Once it
    /// has died, a set that contains the name holds a handle interned since, so the name
    /// is looked up afresh; no live handle means no set contains it.
    fn logged_in(set: &ThreadSet, logged: &Logged) -> bool {
        match logged.handle.upgrade() {
            Some(handle) => set.contains_id(handle.id()),
            None => lookup(logged.thread.as_str()).is_some_and(|h| set.contains_id(h.id())),
        }
    }

    /// Whether any thread in `set` was cut after sequence `since`: one comparison when
    /// nothing was cut since; otherwise the cheaper of the cuts logged since (each a
    /// membership test) and the set's members (each a last-cut lookup). The log answers
    /// only while it still holds every cut since `since` (`since >= horizon`).
    fn cut_after(&self, set: &ThreadSet, since: u64) -> bool {
        if set.is_empty() || self.seq <= since {
            return false;
        }
        let recent = self.seq - since;
        if since >= self.horizon && recent <= set.len() as u64 {
            return self
                .cuts
                .iter()
                .rev()
                .take_while(|logged| logged.seq > since)
                .any(|logged| Self::logged_in(set, logged));
        }
        set.iter().any(|thread| {
            self.last_cut
                .get(thread.thread())
                .is_some_and(|last| last.seq > since)
        })
    }

    /// Whether an entry is valid *right now*: no golden thread it hangs from has been cut
    /// since it was stored, and any deadline is still in the future. The single
    /// source of truth behind both [`ReprCache::get`] and [`ReprCache::probe`], so
    /// the serving path and the read-only probe can never disagree.
    fn is_valid(&self, entry: &Slot, now: Option<Time>) -> bool {
        self.state_of(entry, now).is_live()
    }

    /// [`is_valid`](Self::is_valid), saying which half failed — a cut edge is
    /// reported ahead of a passed deadline, since the cut is the one an edit caused.
    fn state_of(&self, entry: &Slot, now: Option<Time>) -> EntryState {
        if self.cut_since_stored(
            entry.representation.thread_set(),
            entry.cone.as_ref(),
            entry.valid_at,
            &entry.target,
        ) {
            return EntryState::Cut;
        }
        match entry.representation.expiry {
            Expiry::At(deadline) if !now.is_some_and(|now| now < deadline) => EntryState::Expired,
            _ => EntryState::Live,
        }
    }

    /// [`state_of`](Self::state_of) for a cached failure: cut first, then its
    /// deadline, which a clock-free kernel always reads as passed.
    fn failure_state(&self, slot: &FailedSlot, now: Option<Time>) -> EntryState {
        if self.cut_since_stored(&slot.set, slot.cone.as_ref(), slot.valid_at, &slot.target) {
            return EntryState::Cut;
        }
        if now.is_some_and(|now| now < slot.until) {
            EntryState::Live
        } else {
            EntryState::Expired
        }
    }

    /// Note a place the cone and today's path decided differently. Under the forced shadow
    /// (a test run of a whole suite) it fails the test that met it, never passes quietly.
    fn record_disagreement(&self, found: String) {
        self.disagreements
            .lock()
            .expect("shadow lock")
            .push(found.clone());
        assert!(!forced_shadow(), "cone disagreement: {found}");
    }

    /// The shadow of a cut (ledger #4681, Step 3): with the shadow on, compare which entries
    /// and cached failures each path says the cut of `thread` (numbered `seq`) reached, and
    /// then every one's validity after it. Today's path: the entry's flat set names the
    /// thread (what the listeners and `urn:kernel:dependents` list). The cone's: the walk
    /// stamped the entry's set. Costs a pass over every entry, so only under the shadow.
    fn shadow_cut(&self, thread: &Thread, seq: u64) {
        if !self.cone_shadow {
            return;
        }
        self.shadow_dependents(thread, Some(seq));
        for entry in self.entries.values() {
            self.cut_since_stored(
                entry.representation.thread_set(),
                entry.cone.as_ref(),
                entry.valid_at,
                &entry.target,
            );
        }
        for slot in self.failures.values() {
            self.cut_since_stored(&slot.set, slot.cone.as_ref(), slot.valid_at, &slot.target);
        }
    }

    /// The shadow of a dependents query: for every entry and cached failure with a cone
    /// set, whether today's path says it hangs from `thread` (its flat set names it) and
    /// whether the cone does (`thread`'s cone holds its set; or, just after the cut
    /// numbered `cut`, the walk stamped it). A difference is recorded.
    fn shadow_dependents(&self, thread: &Thread, cut: Option<u64>) {
        if !self.cone_shadow {
            return;
        }
        let reach = self.cone.reach([thread]);
        let names = |set: &ThreadSet| set.iter().any(|t| t.thread().as_str() == thread.as_str());
        let by_cone = |set: &Arc<ConeSet>| match cut {
            Some(seq) => self.cone.stamp(set) == seq,
            None => reach.contains(&set.id()),
        };
        let what = if cut.is_some() { "cut" } else { "dependents" };
        let rows = self
            .entries
            .values()
            .map(|e| (&e.target, e.representation.thread_set(), e.cone.as_ref()))
            .chain(
                self.failures
                    .values()
                    .map(|f| (&f.target, &f.set, f.cone.as_ref())),
            );
        for (target, set, cone) in rows {
            let Some(cone) = cone else { continue };
            let (log, walked) = (names(set), by_cone(cone));
            if log != walked {
                self.record_disagreement(format!(
                    "{what} of {thread}: {target}: the cone reaches it={walked}, today's path says it hangs from it={log}",
                    thread = thread.as_str()
                ));
            }
        }
    }

    /// A cone set adding `own` over `children`, registered and admitted: the caller holds
    /// the cache lock, which every cut holds.
    fn admit_cone(&self, own: Vec<Thread>, children: Vec<Arc<ConeSet>>) -> Arc<ConeSet> {
        let floor = own
            .iter()
            .filter_map(|thread| self.last_cut.get(thread))
            .map(|last| last.seq)
            .max()
            .unwrap_or(0);
        let set = ConeSet::new(own, children);
        self.cone.admit_stamped(&set, floor);
        set
    }

    /// Whether anything an entry stored at `valid_at` hangs from was cut since. With the cone
    /// on and a set for it, one stamp lookup; otherwise today's path. With the shadow on,
    /// both run and a disagreement is recorded (the decision stays the cone's).
    fn cut_since_stored(
        &self,
        threads: &ThreadSet,
        cone: Option<&Arc<ConeSet>>,
        valid_at: u64,
        target: &str,
    ) -> bool {
        let Some(set) = cone.filter(|_| self.cone_on) else {
            return self.cut_after(threads, valid_at);
        };
        let by_cone = !self.cone.valid(set, valid_at);
        if self.cone_shadow {
            let by_log = self.cut_after(threads, valid_at);
            if by_cone != by_log {
                self.record_disagreement(format!(
                    "{target}: stored at {valid_at}: cone says cut={by_cone}, today's path says cut={by_log}"
                ));
            }
        }
        by_cone
    }

    /// Whether a change is open on one of `threads` (ledger #4724). Walks the open map, which
    /// holds only changes in progress, so it is short.
    fn open_on(&self, threads: &ThreadSet) -> bool {
        !threads.is_empty()
            && self
                .open
                .keys()
                .any(|thread| threads.contains(thread.as_str()))
    }

    /// Whether any of `threads` was cut after `taken` — or whether the log can no
    /// longer answer, in which case the answer is yes.
    fn cut_since(&self, threads: &ThreadSet, taken: CutSnapshot) -> bool {
        if threads.is_empty() {
            // Nothing to invalidate: a thread-free entry (pure computation) cannot
            // be raced by a cut at all.
            return false;
        }
        if taken.0 < self.horizon {
            return true;
        }
        self.cuts
            .iter()
            .rev()
            .take_while(|logged| logged.seq > taken.0)
            .any(|logged| Self::logged_in(threads, logged))
    }

    /// Forget the last cut of every thread no set holds.
    ///
    /// The map is keyed by thread, and a thread name can derive from caller input (a
    /// mutating verb auto-cuts a thread named after its target), so it is the same
    /// exhaustion vector as the entry map with a different key. Forgetting is safe
    /// exactly when no SET holds the thread (ledger #4581): a last cut is only ever
    /// compared for a member of a resident entry's set, and every set holds a handle on
    /// each of its members, so a thread no live handle names is one no entry, in-flight
    /// request or held representation can contain. A set that takes the name later is
    /// stored valid after every cut forgotten here; the race check reads the cut log, not
    /// this map. Liveness is the process-wide table's, never another cache's: this map
    /// holds its handles weakly.
    ///
    /// The sweep costs one pass over the map, not over the entries' threads. When the
    /// threads still held alone exceed the base watermark, a sweep cannot bring the map
    /// under it, so the next sweep waits until the map holds twice what this one kept
    /// (ledger #707).
    fn sweep_last_cuts(&mut self, max_entries: usize) {
        let watermark = max_entries.saturating_mul(2).max(1024).max(self.sweep_at);
        if self.last_cut.len() <= watermark {
            return;
        }
        #[cfg(test)]
        {
            self.sweeps += 1;
        }
        // The handle as of the last cut answers first; a thread no set held then may be
        // held now (an entry stored after the cut), so a dead one is looked up by name.
        self.last_cut.retain(|thread, last| {
            last.handle.strong_count() > 0 || lookup(thread.as_str()).is_some()
        });
        self.sweep_at = self.last_cut.len().saturating_mul(2);
    }
}

#[cfg(test)]
#[path = "cache_workloads.rs"]
mod workloads;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iri::Iri;
    use crate::repr::ReprType;
    use crate::request::Request;
    use crate::verb::Verb;

    #[test]
    fn second_lookup_sees_first_miss_before_dispatch() {
        let mut cache = ReprCache::default();
        cache.set_overlap_counting(true);
        let key = key(1);
        // Schedule both lookups before either caller starts computing the answer.
        let (mut first, mut second, mut third) = Default::default();
        assert!(cache
            .get_answer(&key, None, true, None, &mut first)
            .is_none());
        assert!(cache
            .get_answer(&key, None, true, None, &mut second)
            .is_none());
        assert_eq!(cache.counts().miss_overlapping, 1);
        // One completion must not release the key while the other miss is still active.
        drop(first);
        assert!(cache
            .get_answer(&key, None, true, None, &mut third)
            .is_none());
        assert_eq!(cache.counts().miss_overlapping, 2);
        drop((second, third));
        assert!(cache
            .state
            .lock()
            .unwrap()
            .in_flight
            .as_ref()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn public_reads_observe_overlap_without_registering() {
        let mut cache = ReprCache::default();
        cache.set_overlap_counting(true);
        let key = key(1);
        let mut miss = Miss::default();
        assert!(cache
            .get_answer(&key, None, true, None, &mut miss)
            .is_none());

        assert!(cache.get(&key, None).is_none());
        assert_eq!(cache.counts().miss_overlapping, 1);
        assert!(cache.get_body(&key, None).is_none());
        assert_eq!(cache.counts().miss_overlapping, 2);

        drop(miss);
        assert!(cache.get(&key, None).is_none());
        assert!(cache.get_body(&key, None).is_none());
        assert_eq!(cache.counts().miss_overlapping, 2);
    }

    #[test]
    fn disabled_overlap_counting_does_not_create_a_guard() {
        let cache = ReprCache::default();
        let key = key(1);
        let mut miss = Miss::default();
        assert!(cache
            .get_answer(&key, None, true, None, &mut miss)
            .is_none());
        assert!(miss.in_flight.is_none());
        assert!(cache.state.lock().unwrap().in_flight.is_none());
    }

    #[test]
    fn in_flight_guard_releases_key_during_cache_lock_unwind() {
        let mut cache = ReprCache::default();
        cache.set_overlap_counting(true);
        let key = key(1);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut miss = Miss::default();
            assert!(cache
                .get_answer(&key, None, true, None, &mut miss)
                .is_none());
            let state = cache.state.lock().unwrap();
            assert_eq!(state.in_flight.as_ref().unwrap().get(&key), Some(&1));
            // The mutex poisons before the miss guard runs, in reverse declaration order.
            std::panic::panic_any("poison cache lock");
        }));
        assert_eq!(
            result.unwrap_err().downcast_ref::<&str>(),
            Some(&"poison cache lock")
        );
        assert!(cache
            .state
            .lock()
            .err()
            .unwrap()
            .into_inner()
            .in_flight
            .as_ref()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn a_marker_stored_over_a_marker_names_both_sets() {
        // Two first runs of one leaf, one reading the clock and one the grant, each saw no
        // marker and stores its own: the marker only grows, so the second names both
        // (ledger #4855), whichever order they land in.
        for (first, second) in [
            (ContextReads::TEMPORAL, ContextReads::GRANT),
            (ContextReads::GRANT, ContextReads::TEMPORAL),
        ] {
            let cache = ReprCache::default();
            let identity = LeafIdentity {
                endpoint: Arc::from("leaf"),
                token: 1,
                generation: 0,
            };
            let base = key(1);
            assert_eq!(cache.leaf_marker(&base), None);
            for reads in [first, second] {
                cache
                    .store_leaf_marker(
                        base,
                        identity.clone(),
                        reads,
                        "urn:test:1".into(),
                        cache.snapshot(),
                    )
                    .expect("stored");
            }
            assert_eq!(
                cache.leaf_marker(&base),
                Some(ContextReads::TEMPORAL.union(ContextReads::GRANT)),
                "{first} then {second}"
            );
            // A smaller set stored later never shrinks it.
            cache
                .store_leaf_marker(base, identity, first, "urn:test:1".into(), cache.snapshot())
                .expect("stored");
            assert_eq!(
                cache.leaf_marker(&base),
                Some(ContextReads::TEMPORAL.union(ContextReads::GRANT))
            );
        }
    }

    fn key(n: u8) -> CacheKey {
        let request = Request::new(
            Verb::Source,
            Iri::parse(format!("urn:test:{n}")).expect("iri"),
        );
        CacheKey::new(request.id(), 0)
    }

    pub(super) fn repr(bytes: usize) -> Representation {
        Representation::new(ReprType::new("text/plain"), vec![b'x'; bytes]).cacheable()
    }

    fn threaded(bytes: usize, thread: &str) -> Representation {
        repr(bytes).depends_on(thread)
    }

    #[test]
    fn each_lookup_counter_moves_on_its_cause() {
        let cache = ReprCache::new(Arc::new(Lru::with_bound(CacheBound::new(1, 64))));
        let at = |ms| Some(Time::from_millis(ms));
        // Never cached.
        assert!(cache.get(&key(1), at(0)).is_none());
        assert_eq!(cache.counts().miss_never, 1);
        // Hit.
        assert!(cache.store(
            key(1),
            "a".into(),
            threaded(4, "urn:data:t"),
            cache.snapshot(),
            None
        ));
        assert!(cache.get(&key(1), at(0)).is_some());
        assert_eq!(cache.counts().hits, 1);
        // Invalidated by a cut thread.
        cache.cut(Thread::new("urn:data:t"));
        assert!(cache.get(&key(1), at(0)).is_none());
        assert_eq!(cache.counts().miss_cut, 1);
        // Expired.
        let short = repr(4).cacheable_until(Time::from_millis(10));
        assert!(cache.store(key(1), "a".into(), short, cache.snapshot(), None));
        assert!(cache.get(&key(1), at(10)).is_none());
        assert_eq!(cache.counts().miss_expired, 1);
        // Evicted by the bound (one entry): key 2 pushes key 1 out.
        assert!(cache.store(key(1), "a".into(), repr(4), cache.snapshot(), None));
        assert!(cache.store(key(2), "b".into(), repr(4), cache.snapshot(), None));
        assert!(cache.get(&key(1), at(0)).is_none());
        assert_eq!(cache.counts().miss_evicted, 1);
        // Asked again, it was never stored since: no longer "evicted".
        assert!(cache.get(&key(1), at(0)).is_none());
        let counts = cache.counts();
        assert_eq!((counts.miss_evicted, counts.miss_never), (1, 2));
        assert_eq!(counts.hits, 1);
        // A probe moves nothing.
        let before = cache.counts();
        cache.probe(&key(2), at(0));
        assert_eq!(cache.counts(), before);
    }

    #[test]
    fn kernel_hits_require_the_same_incoming_provenance_for_both_faces() {
        let cache = ReprCache::default();
        let up = Provenance::new(Expiry::Never, BTreeSet::from([Thread::new("urn:up:a")]));
        let other = Provenance::new(Expiry::Never, BTreeSet::from([Thread::new("urn:up:b")]));
        cache
            .store_outcome(
                key(1),
                "urn:test:1".into(),
                &repr(8).into_body(),
                cache.snapshot(),
                None,
                Some(&up),
                DepthFacts::ISSUED_NOTHING,
                crate::constraint::NO_ROW,
            )
            .unwrap();
        for buffer in [false, true] {
            assert!(cache
                .get_answer(&key(1), None, buffer, Some(&up), &mut Miss::default())
                .is_some());
            assert!(cache
                .get_answer(&key(1), None, buffer, Some(&other), &mut Miss::default())
                .is_none());
            assert!(cache
                .get_answer(&key(1), None, buffer, None, &mut Miss::default())
                .is_none());
        }
        let state = cache.state.lock().unwrap();
        assert_eq!(state.entries[&key(1)].hits, 2, "mismatches are not hits");
    }

    /// Ledger #4718, the deliberate "born unstamped" case: a cut is numbered and its walk
    /// is still open when a computation builds a parent over a child the walk has not
    /// reached. The parent's stamp at birth is stale; the computation's store is declined
    /// anyway (its snapshot is the completed frontier, below the open cut), and once the
    /// walk finishes the parent is stamped. A plain hit on the child during the walk is
    /// served, as a hit before the change.
    #[test]
    fn a_set_built_during_an_open_walk_is_declined_and_then_stamped() {
        let cache = ReprCache::default();
        cache.set_cone_validity(true, false);
        let child_set = cache.cone_set(vec![Thread::new("urn:test:child")], Vec::new());
        let child = threaded(8, "urn:test:child").with_cone(child_set.clone());
        assert!(cache.store(
            key(1),
            "urn:test:child".into(),
            child,
            cache.snapshot(),
            None
        ));

        let taken = cache.snapshot();
        // The cut is numbered under the lock and its walk left open, as `cut` does.
        let open = {
            let mut state = cache.state.lock().unwrap();
            let (seq, _, _) = state.record_cut(Thread::new("urn:test:child"));
            let walk = cache.cone_cut(&mut state, &Thread::new("urn:test:child"), seq);
            assert!(walk.is_some(), "the walk is left for after the lock");
            walk
        };
        assert_eq!(cache.snapshot().0, taken.0, "the frontier has not moved");
        assert!(
            cache.get(&key(1), None).is_some(),
            "a hit during the walk is a hit before the change"
        );

        let parent_set = cache.cone_set(Vec::new(), vec![child_set]);
        assert_eq!(
            cache.state.lock().unwrap().cone.stamp(&parent_set),
            0,
            "born stale"
        );
        let parent = threaded(8, "urn:test:child").with_cone(parent_set.clone());
        assert!(
            !cache.store(key(2), "urn:test:parent".into(), parent, taken, None),
            "the computation that built it is declined"
        );

        cache.finish_walk(open, &Thread::new("urn:test:child"));
        assert!(cache.state.lock().unwrap().cone.stamp(&parent_set) > taken.0);
        assert!(cache.snapshot().0 > taken.0, "the frontier passed the cut");
        assert!(
            cache.get(&key(1), None).is_none(),
            "the child is cut once the walk ends"
        );
    }

    #[test]
    fn a_cut_after_the_snapshot_declines_the_store() {
        let cache = ReprCache::default();
        let taken = cache.snapshot();
        cache.cut(Thread::new("urn:data:state"));
        assert!(
            !cache.store(
                key(1),
                "urn:test:a".into(),
                threaded(8, "urn:data:state"),
                taken,
                None
            ),
            "a result predating the cut must not be stored"
        );
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn a_cut_to_an_unrelated_thread_still_stores() {
        // The check is per-thread on purpose: a busy host cutting other resources
        // must not stop an expensive result from ever being cached.
        let cache = ReprCache::default();
        let taken = cache.snapshot();
        cache.cut(Thread::new("urn:data:elsewhere"));
        assert!(cache.store(
            key(1),
            "urn:test:a".into(),
            threaded(8, "urn:data:state"),
            taken,
            None
        ));
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn a_snapshot_older_than_the_cut_log_declines() {
        let cache = ReprCache::default();
        let taken = cache.snapshot();
        for n in 0..(CUT_LOG + 1) {
            cache.cut(Thread::new(format!("urn:data:{n}")));
        }
        assert!(
            !cache.store(
                key(1),
                "urn:test:a".into(),
                threaded(8, "urn:data:state"),
                taken,
                None
            ),
            "cuts it can no longer see must be assumed hostile"
        );
    }

    /// An entry that outlives the cut log (more cuts since its store than `CUT_LOG`
    /// retains) is judged by its own threads' last cuts instead (ledger #4581), and still
    /// served exactly while none of them was cut.
    #[test]
    fn an_entry_older_than_the_cut_log_is_judged_by_its_threads() {
        let cache = ReprCache::default();
        assert!(cache.store(
            key(1),
            "urn:test:a".into(),
            threaded(8, "urn:data:state"),
            cache.snapshot(),
            None
        ));
        for n in 0..(CUT_LOG + 10) {
            cache.cut(Thread::new(format!("urn:data:other:{n}")));
        }
        assert!(cache.probe(&key(1), None), "nothing it hangs from was cut");
        assert!(cache.get(&key(1), None).is_some(), "and a hit serves it");
        cache.cut(Thread::new("urn:data:state"));
        assert!(
            !cache.probe(&key(1), None),
            "its own thread's cut still reaches it"
        );
    }

    /// The cut log holds a cut thread weakly. When nothing held the thread, its handle
    /// dies once the sweep forgets its last cut, and a set interning the name afterwards
    /// gets a NEW id. A store raced by that cut must still be declined: the log matches
    /// a dead handle by name (ledger #4581).
    #[test]
    fn a_logged_cut_whose_handle_died_still_races_a_store_by_name() {
        let cache = ReprCache::new(Arc::new(Lru::with_bound(CacheBound::new(4, 1 << 20))));
        let taken = cache.snapshot();
        let old = crate::thread_set::intern("urn:data:raced").id();
        cache.cut(Thread::new("urn:data:raced"));
        for n in 0..1_100 {
            cache.cut(Thread::new(format!("urn:data:noise:{n}")));
        }
        // A store runs the sweep: nothing holds `urn:data:raced`, so it is forgotten.
        assert!(cache.store(key(2), "urn:test:b".into(), repr(8), cache.snapshot(), None));
        assert!(crate::thread_set::lookup("urn:data:raced").is_none());
        let answer = threaded(8, "urn:data:raced");
        assert_ne!(crate::thread_set::intern("urn:data:raced").id(), old);
        assert!(
            !cache.store(key(1), "urn:test:a".into(), answer, taken, None),
            "a cut after the snapshot declines the store, whatever id the name has now"
        );
    }

    /// The admission rule by depth (ledger #3792, #4581), at a budget of 4. Off: served
    /// where `at + δ ≤ 4`. On: a clean entry at any depth, one that is not clean only at
    /// the depth it was computed at, and an entry stored through the public `store` is
    /// clean. The same rule for a cached failure, which carries its own clean bit.
    #[test]
    fn clean_reuse_admits_a_clean_entry_anywhere_and_any_other_only_at_its_own_depth() {
        const MAX: u32 = 4;
        let on = |at: u32| Admit {
            room: MAX - at,
            at,
            clean_reuse: true,
        };
        let off = |at: u32| Admit {
            room: MAX - at,
            at,
            clean_reuse: false,
        };
        let cache = ReprCache::default();
        let store = |k: u8, facts: DepthFacts| {
            cache
                .store_outcome(
                    key(k),
                    format!("urn:test:{k}"),
                    &repr(8).into_body(),
                    cache.snapshot(),
                    None,
                    None,
                    facts,
                    crate::constraint::NO_ROW,
                )
                .unwrap();
        };
        let hit = |k: u8, admit: Admit| {
            cache
                .get_or_offer(&key(k), None, true, None, &mut Miss::default(), admit)
                .map(|(_, facts, _)| (facts.consumed, facts.clean))
        };
        store(
            1,
            DepthFacts {
                consumed: 5,
                at: 0,
                clean: true,
            },
        );
        store(
            2,
            DepthFacts {
                consumed: 5,
                at: 2,
                clean: false,
            },
        );
        assert!(cache.store(key(3), "urn:test:3".into(), repr(8), cache.snapshot(), None));

        assert_eq!(hit(1, off(0)), None, "0 + 5 > 4: today's rule refuses it");
        for at in 0..=MAX {
            assert_eq!(
                hit(1, on(at)),
                Some((5, true)),
                "clean: served at depth {at}"
            );
            assert_eq!(hit(3, on(at)), Some((0, true)), "the public store is clean");
        }
        assert_eq!(
            hit(2, on(2)),
            Some((5, false)),
            "unclean: served at its own depth"
        );
        for at in [0, 1, 3, 4] {
            assert_eq!(hit(2, on(at)), None, "unclean: a miss at depth {at}");
        }
        assert_eq!(hit(2, off(2)), None, "off, 2 + 5 > 4");

        let now = Some(Time::from_millis(1));
        let until = Time::from_millis(100);
        let fail = |k: u8, facts: DepthFacts| {
            cache
                .store_failure(
                    key(k),
                    format!("urn:test:{k}"),
                    &Error::Conflict("no".into()),
                    until,
                    &BTreeSet::new(),
                    cache.snapshot(),
                    None,
                    facts,
                    crate::constraint::NO_ROW,
                )
                .unwrap();
        };
        fail(
            10,
            DepthFacts {
                consumed: 5,
                at: 0,
                clean: true,
            },
        );
        fail(
            11,
            DepthFacts {
                consumed: 5,
                at: 2,
                clean: false,
            },
        );
        let failed = |k: u8, admit: Admit| {
            cache
                .get_failure(&key(k), now, None, admit)
                .map(|failure| failure.facts.clean)
        };
        assert_eq!(failed(10, off(0)), None);
        assert_eq!(failed(10, on(4)), Some(true));
        assert_eq!(failed(11, on(2)), Some(false));
        assert_eq!(failed(11, on(1)), None);
        assert_eq!(failed(11, on(3)), None);
    }

    #[test]
    fn a_thread_free_entry_is_never_raced() {
        let cache = ReprCache::default();
        let taken = cache.snapshot();
        cache.cut(Thread::new("urn:data:state"));
        assert!(
            cache.store(key(1), "urn:test:a".into(), repr(8), taken, None),
            "no threads ⇒ no cut can invalidate it"
        );
    }

    /// A key and target per name, for workloads wider than `key`'s 256.
    pub(super) fn named(name: &str) -> (CacheKey, String) {
        let request = Request::new(Verb::Source, Iri::parse(name.to_string()).expect("iri"));
        (CacheKey::new(request.id(), 0), name.to_string())
    }

    /// Read `name` through `cache` as the kernel does: serve a hit, or compute and
    /// store. Answers whether it was a hit.
    fn read_through(cache: &ReprCache, name: &str, bytes: usize) -> bool {
        let (key, target) = named(name);
        if cache.get(&key, None).is_some() {
            return true;
        }
        cache.store(key, target, repr(bytes), cache.snapshot(), None);
        false
    }

    /// The feed scale round's shape (ikigai-devtools `claude/scale/register.md` entry
    /// 11, as ledger #2680 reports it): each mapped feed holds about six entries and
    /// 219 KB, and a river read walks every feed once, in order.
    const ENTRIES_PER_FEED: usize = 6;
    const ENTRY_BYTES: usize = 219_000 / ENTRIES_PER_FEED;

    /// One river read over `feeds` feeds; answers (hits, reads).
    fn river(cache: &ReprCache, feeds: usize) -> (usize, usize) {
        let mut hits = 0;
        for feed in 0..feeds {
            for part in 0..ENTRIES_PER_FEED {
                hits += usize::from(read_through(
                    cache,
                    &format!("urn:feed:{feed}/{part}"),
                    ENTRY_BYTES,
                ));
            }
        }
        (hits, feeds * ENTRIES_PER_FEED)
    }

    /// A REPL's working set: `size` entries, each read `reads` times in a row.
    fn repl(cache: &ReprCache, size: usize, reads: usize) -> (usize, usize) {
        let mut hits = 0;
        for _ in 0..reads {
            for n in 0..size {
                hits += usize::from(read_through(cache, &format!("urn:repl:{n}"), ENTRY_BYTES));
            }
        }
        (hits, size * reads)
    }

    fn percent((hits, reads): (usize, usize)) -> usize {
        hits * 100 / reads.max(1)
    }

    /// The river's hit rate, in percent, over rounds 3 to 6 (warm), under `policy`.
    fn river_rate(policy: Arc<dyn CachePolicy>, feeds: usize) -> usize {
        let cache = ReprCache::new(policy);
        let mut total = (0, 0);
        for round in 0..6 {
            let (hits, reads) = river(&cache, feeds);
            if round >= 2 {
                total = (total.0 + hits, total.1 + reads);
            }
        }
        percent(total)
    }

    /// The measurement behind ledger #2687, on the default bound (4096 entries, 64 MiB):
    /// below the cliff both policies serve the river from the cache; past it LRU serves
    /// nothing and the scan-resistant policy keeps a stable part of the river resident.
    /// `cargo test -p ikigai-core feed_round -- --nocapture` prints the table.
    #[test]
    fn feed_round_river_lru_against_scan_resistant() {
        println!("feeds  lru  scan-resistant   (warm river hit rate, %)");
        let mut rates = Vec::new();
        for feeds in [250, 350, 700] {
            let lru = river_rate(Arc::new(Lru::default()), feeds);
            let scan = river_rate(Arc::new(ScanResistant::default()), feeds);
            println!("{feeds:>5}  {lru:>3}  {scan:>14}");
            rates.push((feeds, lru, scan));
        }
        for (feeds, lru, scan) in rates {
            if feeds * 219_000 <= 64 << 20 {
                assert_eq!((lru, scan), (100, 100), "{feeds} feeds fit either way");
            } else {
                assert_eq!(
                    lru, 0,
                    "{feeds} feeds: LRU loses the whole river to the scan"
                );
                assert!(
                    scan > 0,
                    "{feeds} feeds: some of the river stays resident ({scan}%)"
                );
            }
        }
    }

    /// The test the ledger asked for (#2687): a REPL works a hot set, a river read
    /// scans past it, and the REPL comes back. LRU has evicted the hot set; the
    /// scan-resistant policy has not.
    #[test]
    fn a_scan_evicts_the_hot_set_under_lru_and_not_under_scan_resistant() {
        let run = |policy: Arc<dyn CachePolicy>| {
            let cache = ReprCache::new(policy);
            // The REPL warms up: 200 entries (about 7 MB), each read a few times.
            repl(&cache, 200, 3);
            let mut after = (0, 0);
            for _ in 0..4 {
                river(&cache, 500); // 3000 entries, about 110 MB: wider than the cache
                let (hits, reads) = repl(&cache, 200, 1);
                after = (after.0 + hits, after.1 + reads);
            }
            percent(after)
        };
        let lru = run(Arc::new(Lru::default()));
        let scan = run(Arc::new(ScanResistant::default()));
        println!("hot set after each river read: lru {lru}%, scan-resistant {scan}%");
        assert_eq!(lru, 0, "under LRU every river read flushes the hot set");
        assert_eq!(
            scan, 100,
            "under the scan-resistant policy the hot set stays"
        );
    }

    #[test]
    fn unique_queries_to_a_hot_endpoint_do_not_evict_the_working_set() {
        let cache = ReprCache::new(Arc::new(ScanResistant::with_bound(CacheBound::new(
            128,
            16 * 8,
        ))));
        let query = |n: u64| {
            let request = Request::new(Verb::Source, Iri::parse("urn:query").unwrap())
                .with_arg("query", crate::ArgRef::Inline(n.to_le_bytes().to_vec()));
            CacheKey::new(request.id(), 0)
        };
        // Fill the byte budget, with a sketch large enough to avoid incidental
        // collisions. Multiple queries make one endpoint popular, but each request
        // is distinct. Keep the older entries probationary to exercise admission.
        let mut working_set = Vec::new();
        for n in 0..8 {
            let (key, target) = named(&format!("urn:working:{n}"));
            assert!(cache.store(key, target, repr(8), cache.snapshot(), None));
            working_set.push(key);
        }
        for n in 0..8 {
            let key = query(n);
            assert!(cache.store(key, "urn:query".into(), repr(8), cache.snapshot(), None));
            working_set.push(key);
        }
        // A one-off scan must earn admission per request, not inherit the endpoint's
        // popularity and displace the other resident computations.
        for n in 8..40 {
            cache.store(
                query(n),
                "urn:query".into(),
                repr(8),
                cache.snapshot(),
                None,
            );
        }
        assert_eq!(
            working_set
                .iter()
                .filter(|key| cache.probe(key, None))
                .count(),
            working_set.len(),
            "unique queries must leave the working set resident"
        );
    }

    #[test]
    fn scan_resistant_admits_a_name_the_second_time_it_is_wanted() {
        let cache = ReprCache::new(Arc::new(ScanResistant::with_bound(CacheBound::new(
            2,
            1 << 20,
        ))));
        assert!(!read_through(&cache, "urn:test:a", 8));
        assert!(!read_through(&cache, "urn:test:b", 8));
        // Full: a name wanted once does not displace a resident wanted as often.
        let (c, target) = named("urn:test:c");
        assert!(!cache.store(c, target.clone(), repr(8), cache.snapshot(), None));
        assert_eq!(cache.evictions(), 0, "a declined candidate evicts nothing");
        // Wanted again, it has earned a place: the probationary LRU entry gives way.
        assert!(cache.store(c, target, repr(8), cache.snapshot(), None));
        assert!(cache.probe(&c, None));
        assert!(
            !cache.probe(&named("urn:test:a").0, None),
            "a was the LRU newcomer"
        );
        assert!(cache.probe(&named("urn:test:b").0, None));
    }

    #[test]
    fn scan_resistant_lets_a_working_set_move_on() {
        // Protected entries may hold 50% of four entries: two.
        let cache = ReprCache::new(Arc::new(
            ScanResistant::with_bound(CacheBound::new(4, 1 << 20)).protecting(50),
        ));
        for name in ["urn:old:a", "urn:old:b", "urn:old:c", "urn:old:d"] {
            read_through(&cache, name, 8);
            assert!(
                read_through(&cache, name, 8),
                "{name} is served and protected"
            );
        }
        // A new working set, each name wanted twice and then served, displaces the old.
        for _ in 0..4 {
            for name in ["urn:new:a", "urn:new:b", "urn:new:c", "urn:new:d"] {
                read_through(&cache, name, 8);
            }
        }
        let resident: Vec<String> = cache.rows().into_iter().map(|row| row.0).collect();
        assert!(
            resident
                .iter()
                .filter(|name| name.starts_with("urn:new:"))
                .count()
                >= 3,
            "the new working set took over: {resident:?}"
        );
    }

    #[test]
    fn a_partition_holds_its_budget_while_another_fills() {
        let cache = ReprCache::new(Arc::new(
            Partitioned::new(Arc::new(Lru::with_bound(CacheBound::new(100, 400)))).partition(
                "urn:feed:",
                Arc::new(Lru::with_bound(CacheBound::new(100, 1000))),
            ),
        ));
        // The REPL (the rest) holds its working set: 4 × 100 bytes, its whole budget.
        for n in 0..4 {
            read_through(&cache, &format!("urn:repl:{n}"), 100);
        }
        // The river fills its partition many times over.
        for n in 0..50 {
            read_through(&cache, &format!("urn:feed:{n}"), 100);
        }
        let rows = cache.rows();
        let bytes = |prefix: &str| -> usize {
            rows.iter()
                .filter(|row| row.0.starts_with(prefix))
                .map(|row| row.2)
                .sum()
        };
        assert_eq!(
            bytes("urn:feed:"),
            1000,
            "the river is held to its own budget"
        );
        assert_eq!(bytes("urn:repl:"), 400, "and evicted none of the REPL's");
        for n in 0..4 {
            assert!(read_through(&cache, &format!("urn:repl:{n}"), 100));
        }
        // The budget is hard: with the REPL's partition empty, the river still stops at
        // its own.
        let cache = ReprCache::new(Arc::new(
            Partitioned::new(Arc::new(Lru::with_bound(CacheBound::new(100, 400)))).partition(
                "urn:feed:",
                Arc::new(Lru::with_bound(CacheBound::new(3, 1000))),
            ),
        ));
        for n in 0..10 {
            read_through(&cache, &format!("urn:feed:{n}"), 10);
        }
        assert_eq!(cache.len(), 3, "the partition's entry count holds too");
        assert!(
            read_through(&cache, "urn:feed:9", 10),
            "LRU within the partition"
        );
    }

    #[test]
    fn a_partition_refuses_what_its_own_budget_cannot_hold() {
        let policy = Partitioned::new(Arc::new(Lru::with_bound(CacheBound::new(10, 1000))))
            .partition(
                "urn:feed:",
                Arc::new(Lru::with_bound(CacheBound::new(10, 100))),
            );
        assert_eq!(policy.capacity(), CacheBound::new(20, 1100));
        let cache = ReprCache::new(Arc::new(policy));
        let (key, target) = named("urn:feed:big");
        assert!(!cache.store(key, target, repr(101), cache.snapshot(), None));
        let (key, target) = named("urn:repl:big");
        assert!(cache.store(key, target, repr(101), cache.snapshot(), None));
    }

    #[test]
    fn the_longest_prefix_claims_an_entry() {
        let cache = ReprCache::new(Arc::new(
            Partitioned::new(Arc::new(Lru::with_bound(CacheBound::new(10, 1000))))
                .partition(
                    "urn:feed:",
                    Arc::new(Lru::with_bound(CacheBound::new(10, 1000))),
                )
                .partition(
                    "urn:feed:hot/",
                    Arc::new(Lru::with_bound(CacheBound::new(1, 1000))),
                ),
        ));
        read_through(&cache, "urn:feed:hot/a", 8);
        read_through(&cache, "urn:feed:hot/b", 8);
        read_through(&cache, "urn:feed:cold", 8);
        assert_eq!(cache.len(), 2, "the hot partition holds one entry");
        assert!(cache.probe(&named("urn:feed:cold").0, None));
        assert!(cache.probe(&named("urn:feed:hot/b").0, None));
    }

    #[test]
    fn every_shipped_policy_describes_itself() {
        let bound = CacheBound::new(8, 64);
        assert_eq!(
            Lru::with_bound(bound).describe(),
            "lru (8 entries, 64 bytes)"
        );
        assert_eq!(
            Fifo::with_bound(bound).describe(),
            "fifo (8 entries, 64 bytes)"
        );
        assert_eq!(
            CostAware::with_bound(bound).describe(),
            "cost-aware (8 entries, 64 bytes)"
        );
        assert_eq!(
            ScanResistant::with_bound(bound).protecting(70).describe(),
            "scan-resistant (8 entries, 64 bytes, protected 70%)"
        );
        assert_eq!(
            Partitioned::new(Arc::new(Lru::with_bound(bound)))
                .partition("urn:feed:", Arc::new(ScanResistant::with_bound(bound)))
                .describe(),
            "partitioned (urn:feed:* scan-resistant (8 entries, 64 bytes, protected 80%); \
             rest lru (8 entries, 64 bytes))"
        );
        struct Mine;
        impl CachePolicy for Mine {
            fn victim(&self, _resident: &[EntryFacts<'_>]) -> Option<usize> {
                None
            }
        }
        assert_eq!(Mine.describe(), "custom");
        assert_eq!(
            ReprCache::default().policy_description(),
            "lru (4096 entries, 67108864 bytes)"
        );
    }

    /// Ledger #60: the ordered index drops the same entries, in the same order, as the
    /// full-list enforcement it replaced, under long random runs of stores (of every
    /// size, including too large), hits, cuts, expiries and replacements, for every
    /// built-in policy, indexed or not.
    #[test]
    fn indexed_eviction_matches_legacy_for_random_sequences() {
        fn policy(kind: usize) -> Arc<dyn CachePolicy> {
            let bound = CacheBound::new(8, 96);
            match kind {
                0 => Arc::new(Lru::with_bound(bound)),
                1 => Arc::new(Fifo::with_bound(bound)),
                2 => Arc::new(CostAware::with_bound(bound)),
                3 => Arc::new(ScanResistant::with_bound(bound)),
                4 => Arc::new(DecayingCostAware::new(bound, 16)),
                5 => Arc::new(
                    Partitioned::new(Arc::new(Lru::with_bound(bound)))
                        .partition("urn:test:a", Arc::new(Fifo::with_bound(bound))),
                ),
                _ => Arc::new(Lru::with_bound(CacheBound::new(1, 96))),
            }
        }
        fn next(seed: &mut u64) -> u64 {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            *seed
        }
        let threads = ["urn:t:0", "urn:t:1", "urn:t:2", "urn:t:3"];
        let mut indexed_evictions = 0;
        for kind in 0..7 {
            for run in 0..4u64 {
                let old = ReprCache::new(policy(kind));
                let new = ReprCache::new(policy(kind));
                old.legacy_enforcement.store(true, Ordering::Relaxed);
                let hasher = old.state.lock().unwrap().entries.hasher().clone();
                new.state.lock().unwrap().entries = HashMap::with_hasher(hasher);
                let mut seed = 0x9e37_79b9_7f4a_7c15 ^ (run * 7919 + kind as u64 + 1);
                let mut now = 0u64;
                for step in 0..5_000 {
                    let roll = next(&mut seed) % 100;
                    let id = (next(&mut seed) % 24) as u8;
                    let at = Some(Time::from_millis(now));
                    if roll < 45 {
                        // A hit (or a miss that drops a cut or expired entry).
                        let a = old.get(&key(id), at).map(|r| r.bytes);
                        let b = new.get(&key(id), at).map(|r| r.bytes);
                        assert_eq!(a, b, "kind {kind} run {run} step {step}: lookup");
                    } else if roll < 90 {
                        let bytes = [4, 8, 8, 16, 40, 97][(next(&mut seed) % 6) as usize];
                        let mut r = repr(bytes);
                        if next(&mut seed).is_multiple_of(2) {
                            r = r.depends_on(threads[(next(&mut seed) % 4) as usize]);
                        }
                        if next(&mut seed).is_multiple_of(3) {
                            r = r.cacheable_until(Time::from_millis(now + next(&mut seed) % 40));
                        }
                        let side = if id.is_multiple_of(2) { "a" } else { "b" };
                        let target = format!("urn:test:{side}:{id}");
                        let cost = Some(next(&mut seed) % 5);
                        let a = old.store(key(id), target.clone(), r.clone(), old.snapshot(), cost);
                        let b = new.store(key(id), target, r, new.snapshot(), cost);
                        assert_eq!(a, b, "kind {kind} run {run} step {step}: admission");
                    } else if roll < 95 {
                        let thread = threads[(next(&mut seed) % 4) as usize];
                        old.cut(Thread::new(thread));
                        new.cut(Thread::new(thread));
                    } else {
                        now += next(&mut seed) % 20;
                    }
                    let a = old.state.lock().unwrap();
                    let b = new.state.lock().unwrap();
                    let residents =
                        |s: &CacheState| s.entries.keys().copied().collect::<HashSet<_>>();
                    assert_eq!(
                        residents(&a),
                        residents(&b),
                        "kind {kind} run {run} step {step}"
                    );
                    assert_eq!((a.bytes, a.evictions), (b.bytes, b.evictions));
                    assert_eq!(a.evicted_keys, b.evicted_keys);
                    let bound = new.policy.capacity();
                    assert!(b.entries.len() <= bound.max_entries && b.bytes <= bound.max_bytes);
                    if new.order.is_some() {
                        // Stale records never pile up past the rebuild threshold.
                        assert!(b.ranked.len() <= 2 * b.entries.len() + 65);
                        indexed_evictions += b.evictions;
                    }
                }
            }
        }
        assert!(indexed_evictions > 0, "the index never evicted");
        assert_eq!(
            policy(0).eviction_order(),
            Some(EvictionOrder::LeastRecentlyUsed)
        );
        assert_eq!(policy(1).eviction_order(), Some(EvictionOrder::FirstStored));
        for kind in 2..6 {
            assert_eq!(ReprCache::new(policy(kind)).order, None, "kind {kind}");
        }
    }

    /// Ledger #60: what the ordered index costs per entry, as the hand-back states it.
    #[test]
    fn a_ranked_record_costs_sixty_four_bytes() {
        assert_eq!(std::mem::size_of::<Reverse<Ranked>>(), 64);
    }

    /// Ledger #60: a custom policy that does not say otherwise is still handed the full list.
    #[test]
    fn a_custom_policy_is_still_given_every_resident() {
        use std::sync::Mutex;
        struct Oldest(Mutex<Vec<usize>>);
        impl CachePolicy for Oldest {
            fn capacity(&self) -> CacheBound {
                CacheBound::new(4, usize::MAX)
            }
            fn victim(&self, resident: &[EntryFacts<'_>]) -> Option<usize> {
                self.0.lock().unwrap().push(resident.len());
                argmin(resident, |facts| facts.last_used_tick)
            }
        }
        let policy = Arc::new(Oldest(Mutex::new(Vec::new())));
        let cache = ReprCache::new(policy.clone());
        assert_eq!(cache.order, None);
        for n in 0..6u8 {
            assert!(cache.store(key(n), n.to_string(), repr(8), cache.snapshot(), None));
        }
        assert_eq!(*policy.0.lock().unwrap(), vec![5, 5]);
    }

    #[test]
    fn snapshot_enforcement_matches_legacy_for_operation_sequences() {
        struct Trace {
            inner: Arc<dyn CachePolicy>,
            victims: Mutex<Vec<Option<RequestId>>>,
        }
        impl CachePolicy for Trace {
            fn capacity(&self) -> CacheBound {
                self.inner.capacity()
            }
            fn admit(&self, candidate: &EntryFacts<'_>) -> bool {
                self.inner.admit(candidate)
            }
            fn contest(&self, candidate: &EntryFacts<'_>, resident: &[EntryFacts<'_>]) -> bool {
                self.inner.contest(candidate, resident)
            }
            fn partitioned(&self) -> bool {
                self.inner.partitioned()
            }
            fn over_partition(&self, resident: &[EntryFacts<'_>]) -> bool {
                self.inner.over_partition(resident)
            }
            fn victim(&self, resident: &[EntryFacts<'_>]) -> Option<usize> {
                let index = self.inner.victim(resident);
                self.victims
                    .lock()
                    .unwrap()
                    .push(index.and_then(|i| resident.get(i)).map(|f| f.request));
                index
            }
        }
        struct Custom(u8);
        impl CachePolicy for Custom {
            fn capacity(&self) -> CacheBound {
                CacheBound::new(8, 64)
            }
            fn victim(&self, resident: &[EntryFacts<'_>]) -> Option<usize> {
                match self.0 {
                    0 => Some(resident.len() / 2),
                    1 => None,
                    _ => Some(resident.len()),
                }
            }
        }
        fn policy(kind: usize) -> Arc<dyn CachePolicy> {
            let bound = CacheBound::new(8, 64);
            match kind {
                0 => Arc::new(Lru::with_bound(bound)),
                1 => Arc::new(Fifo::with_bound(bound)),
                2 => Arc::new(CostAware::with_bound(bound)),
                3 => Arc::new(ScanResistant::with_bound(bound)),
                4 => Arc::new(
                    Partitioned::new(Arc::new(Fifo::with_bound(CacheBound::new(4, 32)))).partition(
                        "urn:test:a",
                        Arc::new(Lru::with_bound(CacheBound::new(4, 32))),
                    ),
                ),
                _ => Arc::new(Custom((kind - 5) as u8)),
            }
        }
        for kind in 0..8 {
            let make = || {
                Arc::new(Trace {
                    inner: policy(kind),
                    victims: Mutex::new(Vec::new()),
                })
            };
            let old_policy = make();
            let new_policy = make();
            let old = ReprCache::new(old_policy.clone());
            let new = ReprCache::new(new_policy.clone());
            old.legacy_enforcement.store(true, Ordering::Relaxed);
            // Identical hash seed and mutations preserve the same iteration order, including ties.
            let hasher = old.state.lock().unwrap().entries.hasher().clone();
            new.state.lock().unwrap().entries = HashMap::with_hasher(hasher);
            let mut hits = 0;
            for n in 0..100u8 {
                // Touch older entries as well as recent ones before the next contest.
                for id in [n % 31, n.saturating_sub(1) % 31, n.saturating_sub(3) % 31] {
                    let a = old.get(&key(id), None).map(|repr| repr.bytes);
                    let b = new.get(&key(id), None).map(|repr| repr.bytes);
                    assert_eq!(a, b, "lookup kind {kind} step {n} id {id}");
                    hits += usize::from(a.is_some());
                }
                if n == 50 {
                    // Equal scores force the policy's first-in-slice tie rule.
                    for cache in [&old, &new] {
                        let mut state = cache.state.lock().unwrap();
                        for slot in state.entries.values_mut() {
                            slot.stored_tick = 0;
                            slot.last_used_tick = 0;
                        }
                        // The ordered index is derived from the ticks just set by hand.
                        if let Some(order) = cache.order {
                            state.rerank(order);
                        }
                    }
                }
                let id = if n % 7 == 0 { n / 2 } else { n % 31 };
                let target = format!("urn:test:{}:{id}", if id % 2 == 0 { "a" } else { "b" });
                let bytes = if n % 9 == 0 { 32 } else { 8 };
                let a = old.store(
                    key(id),
                    target.clone(),
                    repr(bytes),
                    old.snapshot(),
                    Some(u64::from(n % 3)),
                );
                let b = new.store(
                    key(id),
                    target,
                    repr(bytes),
                    new.snapshot(),
                    Some(u64::from(n % 3)),
                );
                assert_eq!(a, b, "admission kind {kind} step {n}");
                let a = old.state.lock().unwrap();
                let b = new.state.lock().unwrap();
                assert_eq!(
                    a.entries.keys().collect::<Vec<_>>(),
                    b.entries.keys().collect::<Vec<_>>(),
                    "residents kind {kind} step {n}"
                );
                assert_eq!((a.bytes, a.evictions), (b.bytes, b.evictions));
                assert_eq!(a.evicted_keys, b.evicted_keys);
                for (key, slot) in &a.entries {
                    assert_eq!(slot.hits, b.entries[key].hits);
                    assert_eq!(slot.last_used_tick, b.entries[key].last_used_tick);
                }
                assert_eq!(
                    *old_policy.victims.lock().unwrap(),
                    *new_policy.victims.lock().unwrap(),
                    "victims kind {kind} step {n}"
                );
            }
            assert!(hits > 0, "no successful lookups for policy kind {kind}");
        }
    }

    #[test]
    fn enforcement_keeps_victims_selected_before_a_policy_stops() {
        struct StopAfterOne(bool);
        impl CachePolicy for StopAfterOne {
            fn capacity(&self) -> CacheBound {
                CacheBound::new(4, 32)
            }
            fn victim(&self, resident: &[EntryFacts<'_>]) -> Option<usize> {
                if resident.len() == 5 {
                    resident.iter().position(|facts| facts.bytes == 8)
                } else {
                    self.0.then_some(resident.len())
                }
            }
        }
        for invalid_index in [false, true] {
            let run = |legacy| {
                let cache = ReprCache::new(Arc::new(StopAfterOne(invalid_index)));
                cache.legacy_enforcement.store(legacy, Ordering::Relaxed);
                for id in 0..4 {
                    assert!(cache.store(key(id), id.to_string(), repr(8), cache.snapshot(), None));
                }
                assert!(cache.store(key(4), "4".into(), repr(24), cache.snapshot(), None));
                (cache.len(), cache.bytes(), cache.evictions())
            };
            let after = run(false);
            assert_eq!(after, run(true));
            assert_eq!(after, (4, 48, 1));
        }
    }

    #[test]
    fn victim_receives_current_residents_on_each_call() {
        use std::sync::Mutex;
        struct Observe(Mutex<Vec<usize>>);
        impl CachePolicy for Observe {
            fn capacity(&self) -> CacheBound {
                CacheBound::new(100, usize::MAX)
            }
            fn victim(&self, resident: &[EntryFacts<'_>]) -> Option<usize> {
                self.0.lock().unwrap().push(resident.len());
                Some(0)
            }
        }
        let policy = Arc::new(Observe(Mutex::new(Vec::new())));
        let cache = ReprCache::new(policy.clone());
        for n in 0..102u8 {
            assert!(cache.store(
                key(n),
                format!("urn:test:{n}"),
                repr(8),
                cache.snapshot(),
                None
            ));
        }
        assert_eq!(*policy.0.lock().unwrap(), vec![101, 101]);
    }

    #[test]
    fn the_entry_bound_evicts() {
        let cache = ReprCache::new(Arc::new(Lru::with_bound(CacheBound::new(2, 1 << 20))));
        for n in 0..4u8 {
            assert!(cache.store(
                key(n),
                format!("urn:test:{n}"),
                repr(8),
                cache.snapshot(),
                None
            ));
        }
        assert_eq!(cache.len(), 2, "the bound is enforced on every store");
        assert_eq!(cache.evictions(), 2, "each victim counts once");
    }

    #[test]
    fn the_byte_bound_evicts_and_refuses_the_oversized() {
        let cache = ReprCache::new(Arc::new(Lru::with_bound(CacheBound::new(16, 64))));
        assert!(cache.store(
            key(1),
            "urn:test:a".into(),
            repr(40),
            cache.snapshot(),
            None
        ));
        assert!(cache.store(
            key(2),
            "urn:test:b".into(),
            repr(40),
            cache.snapshot(),
            None
        ));
        assert_eq!(cache.len(), 1, "80 bytes does not fit in 64");
        assert_eq!(cache.evictions(), 1);
        assert!(
            !cache.store(
                key(3),
                "urn:test:c".into(),
                repr(65),
                cache.snapshot(),
                None
            ),
            "an entry larger than the whole budget is refused, not admitted-then-evicted"
        );
    }

    #[test]
    fn eviction_count_excludes_replacements_rejections_and_observation() {
        let cache = ReprCache::new(Arc::new(Lru::with_bound(CacheBound::new(2, 16))));
        assert_eq!(cache.evictions(), 0);
        for _ in 0..2 {
            assert!(cache.store(key(1), "a".into(), repr(8), cache.snapshot(), None));
        }
        assert!(!cache.store(key(2), "b".into(), repr(17), cache.snapshot(), None));
        assert!(cache.get(&key(1), None).is_some());
        assert!(cache.get(&key(2), None).is_none());
        assert_eq!(cache.rows().len(), 1);
        assert_eq!(cache.evictions(), 0);
        // One large candidate requires two victims in a single store.
        assert!(cache.store(key(2), "b".into(), repr(8), cache.snapshot(), None));
        assert!(cache.store(key(3), "c".into(), repr(16), cache.snapshot(), None));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.evictions(), 2);
    }

    #[test]
    fn revalidation_counts_a_discard_once_and_preserves_a_replacement() {
        let cache = ReprCache::default();
        let validated = || {
            repr(8)
                .cacheable_until(Time::from_millis(100))
                .validated_by(crate::OriginValidator {
                    etag: Some("v1".into()),
                    last_modified: None,
                })
        };
        let later = Some(Time::from_millis(100));
        assert!(cache.store(key(1), "a".into(), validated(), cache.snapshot(), None));
        let key = key(1);
        let mut miss = Miss::default();
        assert!(cache
            .get_or_offer(&key, later, true, None, &mut miss, Admit::ANYWHERE)
            .is_none());
        assert!(miss.offer.is_some());
        assert_eq!(cache.evictions(), 0, "offering retains the entry");
        cache.discard(&key, &miss.offer);
        cache.discard(&key, &miss.offer);
        assert_eq!(cache.evictions(), 1);
        drop(miss);
        let mut miss = Miss::default();
        assert!(cache.store(key, "a".into(), validated(), cache.snapshot(), None));
        assert!(cache
            .get_or_offer(&key, later, true, None, &mut miss, Admit::ANYWHERE)
            .is_none());
        assert!(cache.store(key, "a".into(), repr(8), cache.snapshot(), None));
        cache.discard(&key, &miss.offer);
        assert!(cache.probe(&key, later), "a newer entry survives");
        assert_eq!(cache.evictions(), 1, "replacement is not an eviction");
    }

    #[test]
    fn expiry_counts_only_when_the_entry_is_removed() {
        let cache = ReprCache::default();
        let repr = repr(8).cacheable_until(Time::from_millis(100));
        assert!(cache.store(key(1), "a".into(), repr, cache.snapshot(), None));
        let now = Some(Time::from_millis(100));
        assert!(!cache.probe(&key(1), now));
        assert_eq!(cache.rows_at(now)[0].state, EntryState::Expired);
        assert_eq!(cache.evictions(), 0);
        assert!(cache.get_body(&key(1), now).is_none());
        assert_eq!(cache.evictions(), 1);
        assert!(cache.get(&key(1), now).is_none());
        assert_eq!(cache.evictions(), 1);
    }

    #[test]
    fn lru_evicts_the_least_recently_served() {
        let cache = ReprCache::new(Arc::new(Lru::with_bound(CacheBound::new(2, 1 << 20))));
        cache.store(key(1), "a".into(), repr(8), cache.snapshot(), None);
        cache.store(key(2), "b".into(), repr(8), cache.snapshot(), None);
        // Serving 1 makes 2 the least recently used.
        assert!(cache.get(&key(1), None).is_some());
        cache.store(key(3), "c".into(), repr(8), cache.snapshot(), None);
        assert!(cache.probe(&key(1), None), "recently served survives");
        assert!(
            !cache.probe(&key(2), None),
            "least recently served is evicted"
        );
    }

    #[test]
    fn fifo_evicts_the_oldest_however_recently_served() {
        let cache = ReprCache::new(Arc::new(Fifo::with_bound(CacheBound::new(2, 1 << 20))));
        cache.store(key(1), "a".into(), repr(8), cache.snapshot(), None);
        cache.store(key(2), "b".into(), repr(8), cache.snapshot(), None);
        assert!(cache.get(&key(1), None).is_some());
        cache.store(key(3), "c".into(), repr(8), cache.snapshot(), None);
        assert!(
            !cache.probe(&key(1), None),
            "oldest goes, hits notwithstanding"
        );
        assert!(cache.probe(&key(2), None));
    }

    #[test]
    fn cost_aware_keeps_the_expensive_and_compact() {
        let cache = ReprCache::new(Arc::new(CostAware::with_bound(CacheBound::new(2, 1 << 20))));
        // Cheap and large versus expensive and small.
        cache.store(key(1), "cheap".into(), repr(64), cache.snapshot(), Some(1));
        cache.store(key(2), "dear".into(), repr(8), cache.snapshot(), Some(900));
        cache.store(key(3), "new".into(), repr(8), cache.snapshot(), Some(500));
        assert!(
            !cache.probe(&key(1), None),
            "cheap-per-byte is evicted first"
        );
        assert!(cache.probe(&key(2), None));
    }

    #[test]
    fn cost_aware_old_popularity_outlives_a_shift() {
        let cache = ReprCache::new(Arc::new(CostAware::with_bound(CacheBound::new(2, 1024))));
        cache.store(key(1), "old".into(), repr(8), cache.snapshot(), Some(1));
        for _ in 0..100 {
            assert!(cache.get(&key(1), None).is_some());
        }
        cache.store(key(2), "current".into(), repr(8), cache.snapshot(), Some(1));
        for _ in 0..20 {
            assert!(cache.get(&key(2), None).is_some());
        }
        cache.store(key(3), "new".into(), repr(8), cache.snapshot(), Some(1));
        assert!(
            cache.probe(&key(1), None),
            "old popularity remains resident"
        );
        assert!(
            !cache.probe(&key(3), None),
            "new entries cannot displace it"
        );
    }

    #[test]
    fn decaying_cost_can_evict_a_once_hot_entry() {
        let cache = ReprCache::new(Arc::new(DecayingCostAware::new(
            CacheBound::new(2, 1024),
            10,
        )));
        cache.store(key(1), "old".into(), repr(8), cache.snapshot(), Some(1));
        for _ in 0..40 {
            assert!(cache.get(&key(1), None).is_some());
        }
        // Misses also advance the request clock, even if they are not stored.
        for _ in 0..100 {
            assert!(cache.get(&key(4), None).is_none());
        }
        cache.store(key(2), "current".into(), repr(8), cache.snapshot(), Some(1));
        cache.store(key(3), "new".into(), repr(8), cache.snapshot(), Some(1));
        assert!(!cache.probe(&key(1), None));
        assert!(cache.probe(&key(2), None));
        assert!(cache.probe(&key(3), None));
    }

    #[test]
    fn recency_displaces_a_once_hot_entry_before_its_count_decays() {
        let cache = ReprCache::new(Arc::new(DecayingCostAware::new(
            CacheBound::new(1, 1024),
            1000,
        )));
        cache.store(key(1), "old".into(), repr(8), cache.snapshot(), Some(1));
        for _ in 0..10 {
            assert!(cache.get(&key(1), None).is_some());
        }
        for _ in 0..30 {
            assert!(cache.get(&key(2), None).is_none());
        }

        cache.store(key(2), "new".into(), repr(8), cache.snapshot(), Some(1));
        assert!(
            cache.probe(&key(2), None),
            "recent use wins before one half-life"
        );
    }

    #[test]
    fn decay_counts_belong_to_each_cache_and_partition() {
        let bound = CacheBound::new(2, 1024);
        let policy: Arc<dyn CachePolicy> = Arc::new(
            Partitioned::new(Arc::new(Lru::with_bound(bound)))
                .partition("urn:decay:", Arc::new(DecayingCostAware::new(bound, 5))),
        );
        let first = ReprCache::new(policy.clone());
        let second = ReprCache::new(policy);
        for cache in [&first, &second] {
            cache.store(
                key(1),
                "urn:decay:old".into(),
                repr(8),
                cache.snapshot(),
                Some(1),
            );
        }
        for _ in 0..30 {
            assert!(first.get(&key(1), None).is_some());
        }
        for _ in 0..100 {
            assert!(first.get(&key(4), None).is_none());
        }
        for cache in [&first, &second] {
            cache.store(
                key(2),
                "urn:decay:new".into(),
                repr(8),
                cache.snapshot(),
                Some(1),
            );
            cache.store(
                key(3),
                "urn:decay:newer".into(),
                repr(8),
                cache.snapshot(),
                Some(1),
            );
            assert!(!cache.probe(&key(1), None));
        }
    }

    #[test]
    fn decaying_policy_without_cost_uses_lru() {
        let cache = ReprCache::new(Arc::new(DecayingCostAware::new(
            CacheBound::new(2, 1024),
            10,
        )));
        cache.store(key(1), "a".into(), repr(8), cache.snapshot(), None);
        cache.store(key(2), "b".into(), repr(8), cache.snapshot(), None);
        assert!(cache.get(&key(1), None).is_some());
        cache.store(key(3), "c".into(), repr(8), cache.snapshot(), None);
        assert!(cache.probe(&key(1), None));
        assert!(!cache.probe(&key(2), None));
        assert!(cache.probe(&key(3), None));
    }

    #[test]
    fn serving_hits_does_not_query_policy_for_decay() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct CountingPolicy(AtomicUsize);
        impl CachePolicy for CountingPolicy {
            fn decay_half_life(&self, _: &str) -> Option<u64> {
                self.0.fetch_add(1, Ordering::Relaxed);
                None
            }
            fn victim(&self, resident: &[EntryFacts<'_>]) -> Option<usize> {
                Lru::default().victim(resident)
            }
        }
        let child = Arc::new(CountingPolicy(AtomicUsize::new(0)));
        let policy =
            Partitioned::new(Arc::new(Lru::default())).partition("urn:test:", child.clone());
        let cache = ReprCache::new(Arc::new(policy));
        cache.store(
            key(1),
            "urn:test:one".into(),
            repr(8),
            cache.snapshot(),
            Some(1),
        );
        let after_store = child.0.load(Ordering::Relaxed);
        assert_eq!(after_store, 1);
        for _ in 0..5 {
            assert!(cache.get(&key(1), None).is_some());
        }
        assert_eq!(child.0.load(Ordering::Relaxed), after_store);
    }

    #[test]
    fn cost_aware_without_a_clock_falls_back_to_recency() {
        let cache = ReprCache::new(Arc::new(CostAware::with_bound(CacheBound::new(2, 1 << 20))));
        cache.store(key(1), "a".into(), repr(8), cache.snapshot(), None);
        cache.store(key(2), "b".into(), repr(8), cache.snapshot(), None);
        assert!(cache.get(&key(1), None).is_some());
        cache.store(key(3), "c".into(), repr(8), cache.snapshot(), None);
        assert!(
            cache.probe(&key(1), None),
            "unmeasured cost is not zero cost"
        );
        assert!(!cache.probe(&key(2), None));
    }

    #[test]
    fn a_cut_invalidates_and_the_lookup_evicts() {
        let cache = ReprCache::default();
        assert!(cache.store(
            key(1),
            "a".into(),
            threaded(8, "urn:data:state"),
            cache.snapshot(),
            None
        ));
        cache.cut(Thread::new("urn:data:state"));
        assert!(!cache.probe(&key(1), None), "a cut entry is not served");
        assert_eq!(cache.len(), 1, "the probe does not evict");
        assert_eq!(cache.evictions(), 0);
        assert!(cache.get(&key(1), None).is_none());
        assert_eq!(
            cache.len(),
            0,
            "the serving path evicts what it found stale"
        );
        assert_eq!(cache.evictions(), 1);
    }

    #[test]
    fn the_rows_say_which_entries_a_cut_has_made_stale_without_evicting_them() {
        let cache = ReprCache::default();
        assert!(cache.store(
            key(1),
            "urn:test:a".into(),
            threaded(8, "urn:data:state"),
            cache.snapshot(),
            None
        ));
        assert!(cache.store(
            key(2),
            "urn:test:b".into(),
            threaded(8, "urn:data:other"),
            cache.snapshot(),
            None
        ));
        let deadline = Representation::new(ReprType::new("text/plain"), b"x".to_vec())
            .cacheable_until(Time::from_millis(100));
        assert!(cache.store(
            key(3),
            "urn:test:c".into(),
            deadline,
            cache.snapshot(),
            None
        ));
        cache.cut(Thread::new("urn:data:state"));
        let mut rows = cache.rows_at(Some(Time::from_millis(100)));
        rows.sort_by(|a, b| a.target.cmp(&b.target));
        let states: Vec<(&str, EntryState)> =
            rows.iter().map(|r| (r.target.as_str(), r.state)).collect();
        assert_eq!(
            states,
            [
                ("urn:test:a", EntryState::Cut),
                ("urn:test:b", EntryState::Live),
                ("urn:test:c", EntryState::Expired),
            ]
        );
        assert_eq!(cache.len(), 3, "reading the rows evicts nothing");
    }

    #[test]
    fn generations_are_swept_once_nothing_pins_them() {
        let cache = ReprCache::new(Arc::new(Lru::with_bound(CacheBound::new(4, 1 << 20))));
        // One live entry pinning one thread, at a generation worth remembering.
        // (A thread that has never been cut is absent from the map entirely — the
        // map holds cut history, so there is nothing to sweep for one.)
        cache.cut(Thread::new("urn:data:pinned"));
        assert!(cache.store(
            key(1),
            "a".into(),
            threaded(8, "urn:data:pinned"),
            cache.snapshot(),
            None
        ));
        // …and a flood of caller-named threads nothing depends on.
        for n in 0..2100 {
            cache.cut(Thread::new(format!("urn:data:flood:{n}")));
        }
        assert!(
            cache.generation_rows().len() > 2000,
            "the sweep is driven by a store, not by the cut itself"
        );
        assert!(cache.store(key(2), "b".into(), repr(8), cache.snapshot(), None));
        let rows = cache.generation_rows();
        assert_eq!(rows.len(), 1, "only pinned threads survive the sweep");
        assert_eq!(rows[0], ("urn:data:pinned".to_string(), 1));
        // …and the entry that pins it is still valid, which is what makes it safe.
        assert!(cache.probe(&key(1), None));
    }

    /// Two caches in one process that cut the same names must each still forget them
    /// (ledger #4581). Interned handles are process-wide, so a last-cut table that held
    /// them strongly kept every name the OTHER cache had cut alive, and neither sweep
    /// could ever forget one: the exhaustion the sweep exists to stop.
    #[test]
    fn a_sweep_is_not_held_up_by_another_cache_cutting_the_same_names() {
        let a = ReprCache::new(Arc::new(Lru::with_bound(CacheBound::new(4, 1 << 20))));
        let b = ReprCache::new(Arc::new(Lru::with_bound(CacheBound::new(4, 1 << 20))));
        for n in 0..2100 {
            let name = format!("urn:data:shared-flood:{n}");
            a.cut(Thread::new(name.clone()));
            b.cut(Thread::new(name));
        }
        assert!(a.store(key(1), "a".into(), repr(8), a.snapshot(), None));
        assert!(b.store(key(1), "b".into(), repr(8), b.snapshot(), None));
        assert!(
            a.generation_rows().is_empty() && b.generation_rows().is_empty(),
            "each sweep forgets what no set holds: {} and {} kept",
            a.generation_rows().len(),
            b.generation_rows().len()
        );
    }

    #[test]
    fn pinned_threads_above_the_watermark_do_not_rescan_every_store() {
        // Ledger #707: 100 entries each pinning 20 cut threads keep 2000 generations,
        // above the 1024 watermark, and no sweep can drop any of them. Before the fix
        // every store after that repeated the full scan.
        let cache = ReprCache::new(Arc::new(Lru::with_bound(CacheBound::new(256, 1 << 20))));
        for e in 0..100u8 {
            let mut answer = repr(8);
            for t in 0..20 {
                let thread = format!("urn:data:{e}:{t}");
                cache.cut(Thread::new(thread.clone()));
                answer = answer.depends_on(thread);
            }
            assert!(cache.store(key(e), "a".into(), answer, cache.snapshot(), None));
        }
        assert_eq!(
            cache.generation_rows().len(),
            2000,
            "every pinned thread is kept"
        );
        let before = cache.state.lock().unwrap().sweeps;
        for n in 0..50u8 {
            assert!(cache.store(
                key(200 + n % 4),
                "b".into(),
                repr(8),
                cache.snapshot(),
                None
            ));
        }
        assert_eq!(
            cache.state.lock().unwrap().sweeps,
            before,
            "stores that add no generation must not rescan"
        );
        // The map still sweeps once it doubles past what the last sweep kept.
        for n in 0..4100 {
            cache.cut(Thread::new(format!("urn:data:flood:{n}")));
        }
        assert!(cache.store(key(250), "c".into(), repr(8), cache.snapshot(), None));
        assert_eq!(cache.state.lock().unwrap().sweeps, before + 1);
        assert_eq!(
            cache.generation_rows().len(),
            2000,
            "only pinned threads survive"
        );
        for e in 0..100u8 {
            assert!(
                cache.probe(&key(e), None),
                "a kept pin keeps its entry valid"
            );
        }
    }

    #[test]
    fn a_policy_declining_to_name_a_victim_leaves_the_cache_over_its_bound() {
        // The escape hatch is explicit, never accidental: a policy that wants an
        // unbounded cache has to say so here.
        struct KeepEverything;
        impl CachePolicy for KeepEverything {
            fn capacity(&self) -> CacheBound {
                CacheBound::new(1, 1)
            }
            fn admit(&self, _candidate: &EntryFacts<'_>) -> bool {
                true
            }
            fn victim(&self, _resident: &[EntryFacts<'_>]) -> Option<usize> {
                None
            }
        }
        let cache = ReprCache::new(Arc::new(KeepEverything));
        for n in 0..5u8 {
            assert!(cache.store(key(n), "a".into(), repr(8), cache.snapshot(), None));
        }
        assert_eq!(cache.len(), 5);
    }

    #[test]
    fn a_deadline_is_honored_and_a_clockless_kernel_assumes_the_worst() {
        let cache = ReprCache::default();
        let repr = Representation::new(ReprType::new("text/plain"), b"x".to_vec())
            .cacheable_until(Time::from_millis(100));
        assert!(cache.store(key(1), "a".into(), repr, cache.snapshot(), None));
        assert!(cache.probe(&key(1), Some(Time::from_millis(99))));
        assert!(!cache.probe(&key(1), Some(Time::from_millis(100))));
        assert!(
            !cache.probe(&key(1), None),
            "no clock ⇒ cannot claim unexpired"
        );
    }
}
