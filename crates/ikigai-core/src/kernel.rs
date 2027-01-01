//! The resolution kernel: it ties spaces, endpoints, and the representation
//! cache together.
//!
//! [`Kernel::issue`] is `async` so the kernel can be driven by any executor — a
//! multi-threaded thread pool on native (NetKernel-style scheduling), a
//! single-threaded executor in the browser — without `ikigai-core` depending on
//! a runtime. Resolution itself is synchronous (pure routing); the asynchronous
//! work lives in endpoint invocation.
//!
//! A result is cached only when the verb is idempotent *and* the endpoint opted
//! in — permanently ([`Expiry::Never`]) or until a deadline ([`Expiry::At`]).
//! Validity is then tracked two ways, both of which must hold: **golden threads**
//! ([`Thread`]) — a cached representation depends on the threads it declared plus
//! those of every sub-resource it resolved (they propagate up through
//! composition), and [`Kernel::cut`] invalidates everything carrying a thread, so
//! results which read mutable state can be cached and invalidated on change (a
//! `Sink`, or an external watcher, cuts the thread named after the state) — and a
//! **time deadline**, evaluated against an injected [`Clock`], after which an
//! `At` entry is recomputed. A kernel with no clock simply never caches `At`
//! results, staying fully time-independent (and so deterministic for replay).
//!
//! What the cache *keeps* is a separate question from what is *valid*, and it lives
//! in [`cache`](crate::cache): a bounded store under a pluggable
//! [`CachePolicy`](crate::CachePolicy) (LRU at 4096 entries / 64 MiB by default,
//! replaceable via [`with_cache_policy`](Kernel::with_cache_policy)). A policy
//! decides admission and eviction only — it is never consulted on the serving path,
//! so nothing it does can make the kernel hand back a cut or expired representation.
//! That module also carries the **cut sequence** that closes the lost-cut race: a
//! result computed before a cut it should have seen is declined rather than filed
//! against the post-cut generation.
//!
//! The kernel also reserves the **`urn:kernel:*`** namespace for its own
//! operations as capability-gated resources, resolved intrinsically before the
//! root space: `sink urn:kernel:cut <thread>` cuts a thread (so an endpoint or a
//! remote peer can invalidate by *resolving*, not via a special method — and
//! `urn:kernel:bindings`, [`BINDINGS_THREAD`], is the well-known thread meaning
//! "the binding set changed", which every face derived from the bindings hangs
//! from), and
//! `source urn:kernel:cache` / `urn:kernel:threads` introspect cache and threads,
//! and `source urn:kernel:aliases` reads out the installed logical-rewrite table
//! (see [`alias`](crate::alias)) with its per-rule hop and miss counters.
//! `source urn:kernel:catalog` is the self-describing endpoint graph, and
//! `source urn:kernel:actions types=<classes>` lists the endpoints those typed entities
//! could drive. Add `match=fitted` to omit actions that require no inputs.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};

use async_trait::async_trait;

use crate::alias::{Alias, AliasHop, AliasTable, Canonical};
use crate::arg::ArgRef;
use crate::body::Body;
use crate::cache::{Answer, CacheKey, CachePolicy, Miss, Offer, ReprCache};
use crate::capability::Capability;
use crate::describe::{ContractCaching, Description};
use crate::endpoint::{Dependencies, Endpoint, Invocation, Issuer, Spawner};
use crate::error::{Denial, Error, Result};
use crate::grammar::Bindings;
use crate::iri::Iri;
use crate::listen::{CutListener, Hearing, ListenSpec, Listeners, CAP_LISTEN};
use crate::meta::MetaRenderer;
use crate::repr::{Expiry, Provenance, ReprType, Representation, Thread, Time};
use crate::request::Request;
use crate::seal::{SealError, SealOwner, Seals};
use crate::select::{ActionMatch, TransreptionPolicy, TransreptionStep};
use crate::space::{Fallback, LevelPath, Resolution, Scope, Space, SpaceEntry};
use crate::uncached::{Declined, Uncached, UncachedLog};
use crate::verb::Verb;

/// The kernel's source of "now". Injected (rather than read from the system
/// directly) so pure resolution stays deterministic and replayable: a test or a
/// replay harness supplies a fixed or recorded clock. The kernel also consults
/// its clock for time-based [`Expiry::At`] deadlines.
pub trait Clock: Send + Sync {
    /// The current time.
    fn now(&self) -> Time;

    /// Whether every reading from this clock is the same instant for its lifetime.
    /// A temporal corridor can cache answers read from such a clock at its pinned
    /// instant. Leave this false for clocks that can move, even if they are paused.
    fn is_fixed(&self) -> bool {
        false
    }
}

/// A [`Clock`] reading the system wall clock — the default real clock. Replay and
/// test harnesses inject a fixed clock instead. (A browser host injects a
/// `Date.now()`-backed clock; `ikigai-core` itself stays runtime-agnostic.)
/// Wall-clock corrections can move readings in either direction. Use
/// [`MonotonicClock`](crate::MonotonicClock) for windows and cooldowns.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Time {
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Time::from_millis(millis)
    }
}

/// A [`Clock`] stopped at one instant — the only kind a test should reason against,
/// and the reason this ships from core rather than from each crate that needs one.
///
/// **The duplication is not the argument.** Two crates had written this exact
/// three-line body by 2026-08-23 (`ikigai-lisp::FixedClock`, `ikigai-log::Fixed`),
/// which is friction and no more. The argument is what the friction produced where
/// nobody wrote one: `ikigai-browse` has five endpoints that stamp their output from
/// [`Invocation::now`](crate::Invocation::now) and twenty-three test kernels, none of
/// which installs a clock — so every one of those five has only ever taken its `None`
/// branch under test, and no test would notice if the other branch were wrong. A
/// branch no test has ever entered is behavior nobody has verified. Making the fixed
/// clock free is how it stops being the expensive option.
///
/// `Copy`, so a kernel and the test that asserts against it can hold the same instant
/// without ceremony:
///
/// ```
/// # use std::sync::Arc;
/// # use ikigai_core::{Clock, FixedClock, Kernel, Space};
/// # fn example(space: Arc<dyn Space>) {
/// let clock = FixedClock::at(1_700_000_000_000);
/// let kernel = Kernel::new(space).with_clock(Arc::new(clock));
/// assert_eq!(clock.now().as_millis(), 1_700_000_000_000);
/// # }
/// ```
///
/// It does not move, deliberately — and there is deliberately no settable twin beside
/// it, though a settable clock is the MORE duplicated of the two shapes:
/// `ikigai-core`'s own tests, `ikigai-http` and `ikigai-cms-web` each carry an
/// `AtomicU64`-backed `TestClock` with a `set`, because testing that an
/// [`Expiry::At`](crate::Expiry) entry goes stale means moving time past a deadline,
/// which this type cannot do. Three copies is a larger count than the two this
/// replaces. It is not a larger case: all three are correct, none has drifted from
/// another, and no behavior goes untested because of them. The bar for pushing a
/// shape down here is a count *plus* observed drift or unverified behavior — the
/// same bar `docs/design/ambient-app-name.md` sets — and the settable clock clears
/// only the count. A crate that needs to advance time keeps writing its own until it
/// does; `docs/design/hermetic-endpoint-tests.md` records what would change that.
///
/// So a test that needs two instants builds two of these, and a test that needs time
/// to *move* wants the atomic clock it already has.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct FixedClock(Time);

impl FixedClock {
    /// A clock stopped at `millis` since the Unix epoch.
    pub fn at(millis: u64) -> FixedClock {
        FixedClock(Time::from_millis(millis))
    }

    /// A clock stopped at an existing [`Time`] — for advancing a scenario by handing
    /// the next kernel a clock derived from the last one's instant.
    pub fn from_time(time: Time) -> FixedClock {
        FixedClock(time)
    }
}

impl Clock for FixedClock {
    fn now(&self) -> Time {
        self.0
    }

    fn is_fixed(&self) -> bool {
        true
    }
}

/// One resolved invocation, as the kernel reports it to an installed [`Tracer`].
/// The `trace` command turns a stream of these (from one real resolution) into the
/// execution tree — which **worker thread** each node ran on, how long it took, and
/// whether the cache served it.
///
/// Serializable so a traced resolution can cross the wire: a remote kernel records
/// its own events and ships them back to be stitched into the caller's tree.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TraceEvent {
    /// The resolved request's target IRI.
    pub target: String,
    /// The worker thread the invocation ran on (the scheduler's thread name, or the
    /// thread id) — so a fan-out's branches show up on different workers.
    pub thread: String,
    /// When the invocation started / finished, per the injected [`Clock`] (`None`
    /// if the kernel has no clock): when the request was sent and when it was
    /// answered. Both are `None` on a refusal, which was never sent to an endpoint.
    /// The event is recorded once the request is answered, so a request that was
    /// sent but never answered has no event.
    pub started: Option<Time>,
    pub ended: Option<Time>,
    /// Whether the representation cache served it (vs computed now).
    pub cache_hit: bool,
    /// This invocation's span id (unique within one traced resolution).
    pub span: u64,
    /// The span of the invocation that issued this one — `None` for the root. The
    /// `(span, parent)` edges reconstruct the real execution tree, including the
    /// concurrent branches a `fan_out` spawns onto different workers.
    pub parent: Option<u64>,
    /// The authority this invocation ran under: `None` for root (full authority),
    /// else the sorted scope set. So an attenuation down the call chain — or across
    /// a grant boundary — is visible in the tree, node by node: "under which
    /// capability" alongside "against which cache state".
    pub capability: Option<Vec<String>>,
    /// Kernel facts (including [`VERB_NOTE`], opt-in [`DEPENDS_ON_NOTE`] and opt-in
    /// [`DIGEST_NOTE`]) and
    /// facts the endpoint attached via [`Invocation::trace_note`]. Notes from a
    /// remote subtree are preserved when it is stitched into the caller's trace.
    pub notes: Vec<(String, String)>,
}

/// The [`TraceEvent::notes`] key for the span's verb: `source`, `sink`,
/// `exists`, `delete`, or `meta`. Every locally recorded span has one.
///
/// ```
/// use ikigai_core::{DEPENDS_ON_MORE_NOTE, DEPENDS_ON_NOTE, VERB_NOTE};
///
/// assert_eq!(VERB_NOTE, "verb");
/// assert_eq!(DEPENDS_ON_NOTE, "depends-on");
/// assert_eq!(DEPENDS_ON_MORE_NOTE, "depends-on-more");
/// ```
pub const VERB_NOTE: &str = "verb";

/// The [`TraceEvent::notes`] key for a name in the answer's dependency set.
/// When the tracer [opts in](Tracer::wants_dependencies), a span has one note
/// per name, up to 32, using the same spelling as the text face of
/// `urn:kernel:threads`. A cache hit uses the stored set. An empty set produces
/// no dependency notes. Order is not part of the contract.
pub const DEPENDS_ON_NOTE: &str = "depends-on";

/// The [`TraceEvent::notes`] key for the decimal number of dependencies omitted
/// when the span's set exceeds the 32-note limit.
pub const DEPENDS_ON_MORE_NOTE: &str = "depends-on-more";

const TRACE_DEPENDENCY_LIMIT: usize = 32;

/// The [`TraceEvent::notes`] key for the digest of the answer the caller received:
/// the [`ContentId`](crate::ContentId) of its bytes, e.g. `b3:9f…`, computed with the
/// same content hash the kernel addresses content by. Recorded only when the tracer
/// [asks for it](Tracer::wants_digests), so a tracer that does not ask pays no hash.
///
/// A cache hit carries the digest of the bytes served from the entry. An answer that
/// is a stream (a [`Body::Replay`] or a [`Body::Once`]) has no digest until it is read,
/// and the kernel never reads a stream only to hash it: its event carries
/// `("digest", "stream")` ([`DIGEST_STREAM`]), also when the caller asked for a buffer and
/// collects it: the event is recorded first. An event for a request that failed or
/// was refused carries no digest; its class is in [`FAILED_NOTE`], [`DENIED_NOTE`],
/// [`DEPTH_NOTE`] or [`LIMITED_NOTE`].
///
/// ```
/// use ikigai_core::{DIGEST_NOTE, DIGEST_STREAM};
///
/// assert_eq!(DIGEST_NOTE, "digest");
/// assert_eq!(DIGEST_STREAM, "stream");
/// ```
pub const DIGEST_NOTE: &str = "digest";

/// The [`DIGEST_NOTE`] value for an answer that is a stream, which has no digest
/// until it is read.
pub const DIGEST_STREAM: &str = "stream";

#[cfg(test)]
thread_local! {
    /// How many answer digests this thread computed: the proof that a tracer which
    /// does not ask for digests costs no hash.
    static DIGESTS_COMPUTED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The [`DIGEST_NOTE`] value for `bytes` the caller received.
fn digest_of(bytes: &[u8]) -> String {
    #[cfg(test)]
    DIGESTS_COMPUTED.with(|count| count.set(count.get() + 1));
    crate::ContentId::of(bytes).to_string()
}

/// The [`DIGEST_NOTE`] value for a body: its digest when it is a buffer, else
/// [`DIGEST_STREAM`] (never read here).
fn body_digest(body: &Body) -> String {
    match body.as_bytes() {
        Some(bytes) => digest_of(bytes),
        None => DIGEST_STREAM.to_string(),
    }
}

/// Borrow the set in the form the answer already holds it. Resolve its names
/// only after both the tracing and dependency gates, without flattening it.
enum TraceDependencies<'a> {
    Answer(&'a Answer),
    /// A computed answer: its threads, and its body for the digest.
    Body(&'a Representation<Body>),
    Failure(&'a BTreeSet<Thread>),
    None,
}

fn append_dependency_notes<'a>(
    notes: &mut Vec<(String, String)>,
    count: usize,
    threads: impl Iterator<Item = &'a Thread>,
) {
    notes.extend(
        threads
            .take(TRACE_DEPENDENCY_LIMIT)
            .map(|thread| (DEPENDS_ON_NOTE.to_string(), thread.as_str().to_string())),
    );
    if count > TRACE_DEPENDENCY_LIMIT {
        notes.push((
            DEPENDS_ON_MORE_NOTE.to_string(),
            (count - TRACE_DEPENDENCY_LIMIT).to_string(),
        ));
    }
}

impl TraceDependencies<'_> {
    /// The [`DIGEST_NOTE`] value for the answer, if there is one: none for a failure.
    fn digest(&self) -> Option<String> {
        match self {
            Self::Answer(Answer::Body(r)) => Some(body_digest(&r.bytes)),
            Self::Answer(Answer::Streamed(..)) => Some(DIGEST_STREAM.to_string()),
            Self::Answer(Answer::Buffer(r)) => Some(digest_of(&r.bytes)),
            Self::Body(r) => Some(body_digest(&r.bytes)),
            Self::Failure(_) | Self::None => None,
        }
    }

    fn append(self, notes: &mut Vec<(String, String)>) {
        let threads = match self {
            Self::Answer(answer) => answer.thread_set(),
            Self::Body(r) => r.thread_set(),
            Self::Failure(threads) => {
                append_dependency_notes(notes, threads.len(), threads.iter());
                return;
            }
            Self::None => return,
        };
        if !threads.is_empty() {
            append_dependency_notes(notes, threads.len(), threads.iter().map(|t| t.thread()));
        }
    }
}

/// The [`TraceEvent::notes`] key under which the kernel reports a CAPABILITY
/// DENIAL, paired with the scope the caller lacked — e.g. `("denied",
/// "urn:cap:fs:read")`. Public so an observer can match the key without
/// re-spelling the literal (a log deciding an entry's class, a dashboard
/// coloring a refused hop).
///
/// A denial event is the one kind that names something which never RAN: the
/// capability floor is enforced before dispatch, so `started`/`ended` are `None`
/// and `cache_hit` is `false`. That is the point of recording it — the endpoint
/// is never entered, so nothing inside it can report the refusal, and without
/// this the refusal reaches no in-kernel observer at all.
pub const DENIED_NOTE: &str = "denied";

/// The [`TraceEvent::notes`] key under which the kernel reports that a sub-request
/// was refused for **nesting past the budget**
/// ([`Kernel::with_max_depth`]), paired with the depth it would have run at — e.g.
/// `("depth", "65")` on a kernel whose bound is 64. Public so an observer can match
/// the key without re-spelling the literal.
///
/// Like a denial, a depth refusal names something which never RAN: the budget is
/// checked before resolution, so `started`/`ended` are `None` and `cache_hit` is
/// `false`, and the event's `parent` is the span of the invocation that asked for
/// one level too many — which is where a self-issuing endpoint or a transclusion
/// cycle shows in the tree. The refusal reaches the caller as
/// [`Error::DepthExceeded`]; the event is how it reaches an observer.
pub const DEPTH_NOTE: &str = "depth";

/// The [`TraceEvent::notes`] key marking an invocation that **ran and failed** —
/// paired with the error's [`kind`](crate::Error::kind), e.g. `("failed",
/// "not-found")`. Public so an observer can match the key without re-spelling the
/// literal.
///
/// The endpoint was entered and returned `Err`, so — unlike a denial, a depth
/// refusal or a limited miss — the event is TIMED (`started`/`ended` as any
/// computed invocation has them) and never a cache hit. It hangs under its parent
/// like any node, which is the point: since 0.1.73 a failed sub-request is a cache
/// dependency (a fallback over a child's `NotFound` hangs from the child's thread; a
/// result over a swallowed `Denied` is never stored), and without this event the
/// trace showed no node for a child the cache was built on (ledger #559). The
/// event carries the kind and nothing else from the error: no message, which may
/// hold a path, a host or other caller data.
///
/// **Two refusals, two keys.** A [`Denied`](crate::Error::Denied) the ENDPOINT
/// returned — a module's parameterized ACL, the real gate for fs and net — is
/// `("failed", "denied")` on a timed event. The kernel FLOOR's refusal is
/// [`DENIED_NOTE`] on an event that never ran, and carries no `failed` note: nothing
/// was invoked. So an observer can tell "the capability floor refused" from "the
/// module refused" by the key alone (ledger #20). A composite that propagates its
/// child's refusal with `?` fails too, and its own event says `("failed", "denied")`
/// as well: the child's event is where the refusal originated.
///
/// What it does not cover: a plain miss (no binding at all) is still not traced —
/// see [`LIMITED_NOTE`] for that line — and neither is a failure the kernel raises
/// before entering an endpoint (a malformed rewrite, a `Meta` with no renderer), nor
/// a failed `urn:kernel:*` operation.
pub const FAILED_NOTE: &str = "failed";

/// The trace-note key for a failure whose [class](crate::Error::class) the failing
/// action's declaration does not admit (ledger #1546, decision 6): `("undeclared-failure",
/// class word)`, beside the event's [`FAILED_NOTE`].
///
/// The kernel is a SENSOR here, never an enforcer: the error is returned exactly as the
/// endpoint produced it, because an error rewritten to fit a declaration loses what its
/// caller needs to act on. Noted only while the resolution is traced, only for an action
/// that STATES its failure classes (an unstated one has nothing to compare against), and
/// by the one predicate a conformance check reads,
/// [`ActionSpec::admits_failure`](crate::ActionSpec::admits_failure).
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use futures::executor::block_on;
/// use ikigai_core::{
///     Capability, Description, EndpointSpace, Error, Exact, FailureClass, FnEndpoint, Iri,
///     Kernel, Request, TraceEvent, Tracer, Verb, FAILED_NOTE, UNDECLARED_FAILURE_NOTE,
/// };
///
/// struct Collect(Mutex<Vec<TraceEvent>>);
/// impl Tracer for Collect {
///     fn record(&self, event: TraceEvent) {
///         self.0.lock().unwrap().push(event);
///     }
/// }
///
/// // It says it can be rate-limited, and fails opaquely instead.
/// let fetch = FnEndpoint::new("fetch", |_| Err(Error::Endpoint("boom".into())))
///     .with_description(Description::new("fetch").verb(Verb::Source).fails(FailureClass::RetryAfter));
/// let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(Exact::new("urn:fetch"), fetch)));
/// let tracer = Arc::new(Collect(Mutex::new(Vec::new())));
/// let read = Request::new(Verb::Source, Iri::parse("urn:fetch").unwrap());
/// let err = block_on(kernel.issue_traced(read, &Capability::root(), tracer.clone())).unwrap_err();
///
/// // The error is the endpoint's, untouched…
/// assert_eq!(err, Error::Endpoint("boom".into()));
/// // …and the trace says the declaration did not admit it.
/// let events = tracer.0.lock().unwrap();
/// let notes = &events[0].notes;
/// assert!(notes.contains(&(FAILED_NOTE.to_string(), "endpoint".to_string())));
/// assert!(notes.contains(&(UNDECLARED_FAILURE_NOTE.to_string(), "unknown".to_string())));
/// ```
pub const UNDECLARED_FAILURE_NOTE: &str = "undeclared-failure";

/// The nesting budget a [`Kernel`] starts with: a sub-request more than this many
/// levels below the host's own request is refused (see
/// [`Kernel::with_max_depth`]). NetKernel ships 40 and defaults to 32 for a counter
/// that also pays for resolution hops; ikigai's counts sub-request nesting only.
pub const DEFAULT_MAX_DEPTH: u32 = 64;

/// Default number of sub-requests permitted in one resolution tree.
pub const DEFAULT_MAX_REQUESTS: u64 = 1_000_000;

/// The longest a [`Kernel`] caches a failure for, unless the host says otherwise
/// ([`Kernel::with_failure_ceiling`]): five minutes. An endpoint states a failure's
/// expiry ([`Invocation::failure_expires_at`](crate::Invocation::failure_expires_at));
/// a later one is clamped to this, so a misbehaving origin's `Retry-After` of a week
/// costs a recompute every five minutes, not a week of a stale failure (ledger #2657).
pub const DEFAULT_FAILURE_CEILING: std::time::Duration = std::time::Duration::from_secs(300);

/// The [`TraceEvent::notes`] key under which the kernel says a **failure is cached**
/// (ledger #2657) — on the event of an invocation that failed with a stated expiry
/// the kernel stored, and on every event served that failure from the cache, paired
/// with the time it is served until in milliseconds, e.g. `("failure-cached", "until
/// 61000")`. Beside [`FAILED_NOTE`], which still names the error's kind.
pub const FAILURE_CACHED_NOTE: &str = "failure-cached";

/// The [`TraceEvent::notes`] key under which the kernel reports that a request's
/// target arrived through a **logical rewrite**, paired with the hop — e.g.
/// `("alias", "urn:fn:toUpper -> urn:iki:fn:toUpper")`. Public so an observer can
/// match the key without re-spelling the literal.
///
/// Every event for an aliased request carries it: the computed invocation, the
/// cache hit, the capability denial, and the miss. That last pair is the point.
/// "It resolves under the old name but not the new one" with no indication an
/// alias was involved is a bad afternoon, and a *denial* on a rewritten target is
/// the exact shape that has cost this ecosystem months twice — a capability that
/// fails by simply not holding, with nothing in any log. The note, the per-rule
/// counters at `urn:kernel:aliases`, and the hop named in the denial message are
/// three independent ways to see it, because the tracer is opt-in and the other
/// two are not.
pub const ALIAS_NOTE: &str = "alias";

/// The [`TraceEvent::notes`] key marking that a rewritten target resolved to
/// **nothing** — paired with the backing name that had no binding. It appears only
/// alongside [`ALIAS_NOTE`], on an event that records a resolution which never
/// happened. Ordinary (un-aliased) misses record no event, unchanged: this one
/// exists because the caller asked for a name that *does* look bound and the
/// rewrite is the part they cannot see.
pub const ALIAS_MISS_NOTE: &str = "alias-unresolved";

/// The [`TraceEvent::notes`] key under which the kernel reports the **resolution
/// chain** a request was resolved in, when it is not the empty one — paired with
/// the chain as [`Scope`] renders it, innermost first, ending in `root` or
/// `severed`: e.g. `("scope", "urn:ctx:doc:7 severed")`. Public so an observer
/// can match the key without re-spelling the literal.
///
/// Every event of such a resolution carries it: the computed invocation, the
/// cache hit, the denial, and the miss. A request resolved in the empty chain
/// carries no note, so its events are byte-identical to before scopes existed.
/// This note is a reserved key rather than a field because adding a field to
/// [`TraceEvent`] changes its postcard layout, and a host shipping events over
/// the wire would have to bump its protocol version.
pub const SCOPE_NOTE: &str = "scope";

/// The [`TraceEvent::notes`] key marking that a request resolved to **nothing
/// inside a non-empty chain** — paired with the target that had no binding there.
/// Appears only beside [`SCOPE_NOTE`]. It exists because a miss inside a
/// confinement is deliberately indistinguishable from "no such resource" to the
/// caller (an [`Unresolved`](crate::Error::Unresolved), never a
/// [`Denied`](crate::Error::Denied)) — so the trace is the only place the fact
/// "this name IS bound, just not in here" can show. Ordinary misses in the empty
/// chain record no event, unchanged.
pub const SCOPE_MISS_NOTE: &str = "scope-unresolved";

/// The [`TraceEvent::notes`] key marking that a request resolved onto a
/// **limiter** ([`Limit`](crate::Limit)) — paired with the (canonical) target the
/// limiter admitted, e.g. `("limited", "urn:personal:calendar")`. Public so an
/// observer can match the key without re-spelling the literal.
///
/// The caller's answer is [`Unresolved`](crate::Error::Unresolved), byte-identical
/// to a name bound nowhere — that indistinguishability is the construct's whole
/// point (a boundary that reveals nothing). The trace is the one place the fact can
/// show, and it is the operator's face: whoever reads the trace is whoever placed
/// the limiter, so the note reveals nothing to anyone it was hidden from. Like a
/// denial, the event names something that never RAN: `started`/`ended` are `None`,
/// `cache_hit` is `false`; the alias hop and the chain ride along.
///
/// **Why a limited miss is traced when a plain miss is not.** The rule this crate
/// already follows is not "trace every miss" but *trace a miss whose cause the
/// response deliberately hides*: an aliased miss records ([`ALIAS_MISS_NOTE`] —
/// the rewrite is the part the caller cannot see), a miss inside a non-empty chain
/// records ([`SCOPE_MISS_NOTE`] — the name may well be bound in the root), and a
/// plain miss in the empty chain records nothing, because there is nothing hidden:
/// the caller asked for a name nobody binds and the error says so. A limited miss
/// has a hidden half — the name may be bound just behind the limiter — so it falls
/// on the traced side of that line. Tracing plain misses "for symmetry" would
/// instead change what every existing tracer sees for every typo, a change in what
/// a consumer observes with no code of its own changing; the line stays where it
/// was. Inside a confinement a limited name carries this note, NOT
/// [`SCOPE_MISS_NOTE`]: the chain *has* a door for it and the door is ⊥, which is a
/// different fact from the chain having no door at all, and the operator debugging
/// "why is this unresolved" wants to know which.
pub const LIMITED_NOTE: &str = "limited";

/// The [`TraceEvent::notes`] key under which the kernel reports **which space
/// answered** — paired with the identity the resolution reported
/// ([`Resolved::answered_by`](crate::Resolved::answered_by)): the innermost space
/// on the path that claims one, or the named corridor the hit came from — e.g.
/// `("answered-by", "urn:example:space:personal")`. Present only when something on
/// the path is named, so a kernel whose spaces claim no identity records events
/// byte-identical to before. Every event of such a resolution carries it: the
/// computed invocation, the cache hit, the denial, and a hit on a limiter (which
/// names the limiter, when it is named). [`SCOPE_NOTE`] names the whole chain;
/// this names the one member of it that answered, which is the datum a cache
/// keyed on the corridors actually consulted would key on.
pub const ANSWERED_NOTE: &str = "answered-by";

/// The [`TraceEvent::notes`] key marking a **sealed name answered where its owner
/// is not** — paired with the refusal, naming the name, its owner and the level
/// that answered. The seal check at build refuses everything the topology shows;
/// this is the runtime half, for what it cannot (an opaque space or a closure
/// rewrite inside a level, a level hidden under an overlay). The caller gets an
/// [`Endpoint`](crate::Error::Endpoint) error carrying the same text: never a
/// silent skip. Like a denial, the event names something that never ran.
pub const SEALED_NOTE: &str = "sealed";

/// The [`TraceEvent::notes`] key marking a sub-request issued **under a delegation**
/// ([`Invocation::issue_granted`](crate::Invocation::issue_granted), ledger #3769). Its
/// value is the host-declared target prefix the grant is bound to
/// ([`Kernel::with_grants`]), which names the delegation. On such an event
/// [`TraceEvent::capability`] is the grant (the authority that bounded the effect), and
/// [`GRANTED_FOR_NOTE`] records the authority the delegating module was itself invoked
/// under, so a reader sees who acted under whose authority.
pub const GRANTED_NOTE: &str = "granted";

/// The [`TraceEvent::notes`] key beside [`GRANTED_NOTE`]: one note per scope of the
/// capability the DELEGATING module was invoked under (its caller's authority), or a
/// single `root` for a root caller. The authority axis, not an agent: it is not
/// `log:onBehalfOf`.
pub const GRANTED_FOR_NOTE: &str = "granted-for";

/// The [`TraceEvent::notes`] key under which the kernel reports the **levels an
/// endpoint was found in** — its found path ([`Resolved::levels`](crate::Resolved::levels)),
/// innermost first, as [`LevelPath`](crate::LevelPath) renders it, e.g.
/// `("level", "urn:example:level:inner urn:example:level:outer")`. Present only
/// when a [`Level`](crate::Level) is on the path, so a kernel with none records
/// events byte-identical to before levels existed. It sits beside
/// [`ANSWERED_NOTE`] on every event that carries that one — the computed
/// invocation, the cache hit, the denial, the limited miss — and says what
/// `answered-by` cannot: not only which space held the door, but the scope the
/// endpoint then RAN in, which is where its sub-requests resolve.
pub const LEVEL_NOTE: &str = "level";

/// The [`TraceEvent::notes`] key under which the kernel says **why a computed read
/// was not cached** — on the event of every `Source`, `Exists` or `Meta` the kernel
/// computed and did not store, e.g. `("uncached", "dependency urn:tags:overlay")`.
/// The same reason is remembered, with no tracer installed, by `urn:kernel:uncached`.
///
/// Effective expiry propagates from dependencies, so an expensive cached composite
/// that gains one uncacheable source becomes uncacheable itself, on every read, with
/// identical types and every test still green — the cms-web books graph went from
/// ~20 µs to ~1 s a read that way (2026-08-13). This note is what names the source.
///
/// The value is one or more clauses joined by `"; "`, in this order:
///
/// - `declared` — the endpoint's own answer was [`Expiry::Always`]: it declared no
///   caching, with no other reason attached.
/// - `mounted` — a peer's answer, held here uncached because the peer's cuts do not
///   reach this kernel (see [`crate::UncachedReason::Mounted`]).
/// - `dependency <iri>…` — sub-requests that answered `Always`, by the name the
///   endpoint requested, each once, in the order first seen.
/// - `denied <iri>…` — sub-requests refused on capability: a grant change has no
///   thread, so a result built on a refusal is never cached.
/// - `failed <iri>…` — sub-requests that failed with any other error but a miss (a
///   miss hangs a thread instead, and does not make the result volatile), and whose
///   failure was not cached until a stated expiry (ledger #2657): a cached failure
///   holds its catcher cacheable until that expiry instead, and is listed at the end
///   of `urn:kernel:uncached` and `urn:kernel:cache` with it.
/// - `+<n> more` — the three lists above name at most eight sub-requests between
///   them; this counts the rest, so a list that is not whole never reads as whole.
/// - `upstream` — the piped input the stage folded in was `Always`.
/// - `one-shot body` — the answer's body is a one-shot stream ([`Body::Once`]): it can
///   be read once, so it is never stored, whatever its expiry (ledger #2237). Making
///   such an answer cacheable is an explicit spill.
/// - `no-clock` — an [`Expiry::At`] deadline on a kernel with no clock, which could
///   never tell when it expired.
/// - `expired <ms>` — an `At` deadline already past on the kernel's clock when the
///   result came back.
/// - `cut-in-flight` — a golden thread it depends on was cut while it computed, so it
///   was stale on arrival.
/// - `policy` — the [`CachePolicy`] did not admit it.
/// - `read the live clock` — [`Invocation::now`] read time not guaranteed by the cache key.
///
/// Only the IMMEDIATE cause is named: a composite over a composite over a volatile
/// source says `dependency <the middle one>`, and the middle one's own event (and
/// its row in `urn:kernel:uncached`) says `dependency <the source>`. A kernel
/// operation (`urn:kernel:*`) is never annotated — the live readouts are volatile by
/// design, and reading `urn:kernel:uncached` must not record itself.
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use futures::executor::block_on;
/// use ikigai_core::{
///     AsyncFnEndpoint, Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType,
///     Representation, Request, TraceEvent, Tracer, Verb, UNCACHED_NOTE,
/// };
///
/// fn text(body: &str) -> Representation {
///     Representation::new(ReprType::new("text/plain"), body.as_bytes().to_vec())
/// }
/// struct Collect(Mutex<Vec<TraceEvent>>);
/// impl Tracer for Collect {
///     fn record(&self, event: TraceEvent) {
///         self.0.lock().unwrap().push(event);
///     }
/// }
///
/// // The cms-web shape: an expensive composite that declares itself cacheable,
/// // joined to one overlay that is live (it declares nothing, so `Always`).
/// let kernel = Kernel::new(Arc::new(
///     EndpointSpace::new()
///         .bind(Exact::new("urn:tags:overlay"), FnEndpoint::new("overlay", |_| Ok(text("tags"))))
///         .bind(
///             Exact::new("urn:books:graph"),
///             AsyncFnEndpoint::new("books", |inv| {
///                 Box::pin(async move {
///                     let tags = inv.source(&Iri::parse("urn:tags:overlay").unwrap()).await?;
///                     Ok(text(&format!("books + {}", String::from_utf8_lossy(&tags.bytes)))
///                         .cacheable())
///                 })
///             }),
///         ),
/// ));
/// let collect = Arc::new(Collect(Mutex::new(Vec::new())));
/// let books = Request::new(Verb::Source, Iri::parse("urn:books:graph").unwrap());
/// block_on(kernel.issue_traced(books, &Capability::root(), collect.clone())).unwrap();
///
/// let why = |target: &str| {
///     let events = collect.0.lock().unwrap();
///     let event = events.iter().find(|e| e.target == target).unwrap();
///     event.notes.iter().find(|(k, _)| k == UNCACHED_NOTE).map(|(_, v)| v.clone())
/// };
/// // The composite names the source that made it volatile…
/// assert_eq!(why("urn:books:graph").as_deref(), Some("dependency urn:tags:overlay"));
/// // …and the source says it declared no caching.
/// assert_eq!(why("urn:tags:overlay").as_deref(), Some("declared"));
/// ```
pub const UNCACHED_NOTE: &str = "uncached";

/// The [`TraceEvent::notes`] key under which the kernel marks a step keyed by the **leaf
/// key** (ledger #4844, [`Kernel::with_leaf_key`]), paired with the leaf identity as
/// `{endpoint} #{token}.{generation}`: on a hit served from a leaf entry (the event's
/// `cache_hit` is true) and on a computation that issued no sub-request, whose answer is
/// stored or meant to be stored under it. Never on a kernel with the leaf key off, so its
/// events are byte-identical to before.
pub const LEAF_NOTE: &str = "leaf";

/// The [`TraceEvent::notes`] key under which the kernel names what a leaf entry VARIES on
/// (ledger #4855, [`crate::ContextReads`]): `clock`, `grant` or `clock,grant`, beside
/// [`LEAF_NOTE`], on a step whose answer was served from or stored under a secondary key.
/// Absent when the run read nothing of its context.
pub const LEAF_VARIES_NOTE: &str = "leaf-varies";

/// The [`TraceEvent::notes`] key under which the **consulted-prefix shadow** (ledger
/// #4984, [`Kernel::with_prefix_shadow`]) reports what the answer a span served was a
/// function of (ledger #4991): `R/length`, the number of the chain's members it consulted
/// in [`Scope`] order beside the chain's length (the root counted), e.g. `2/4`; or
/// `exact/length`, e.g. `exact/3`, when it needed the whole chain (a miss on the way, a
/// selection, a `Meta`, a sub-answer that could not say). The length is the same in both
/// forms, so a reader has it without parsing [`SCOPE_NOTE`]; and an EXACT answer is a
/// function of a chain of exactly that length, never a prefix of a longer one (ledger
/// #5008). On every answer's span, computed or served from the cache, under the chain's
/// key or the leaf key. Never on a kernel with the shadow off, so its events are
/// byte-identical to before; and never on a failure's or a kernel operation's span.
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use futures::executor::block_on;
/// use ikigai_core::{
///     AsyncFnEndpoint, Capability, EndpointSpace, Error, Exact, FnEndpoint, Iri, Kernel,
///     ReprType, Representation, Request, Scope, TraceEvent, Tracer, Verb, PREFIX_NOTE,
/// };
///
/// fn text(body: &str) -> Representation {
///     Representation::new(ReprType::new("text/plain"), body.as_bytes().to_vec()).cacheable()
/// }
/// struct Collect(Mutex<Vec<TraceEvent>>);
/// impl Tracer for Collect {
///     fn record(&self, event: TraceEvent) {
///         self.0.lock().unwrap().push(event);
///     }
/// }
/// let iri = |s: &str| Iri::parse(s).unwrap();
/// // ⟨A, B, root⟩: A answers `urn:x`, so B and the root are never consulted for it.
/// // `urn:f` asks for a name nothing binds and catches the miss: it needed every member.
/// let a = EndpointSpace::new()
///     .bind(Exact::new("urn:x"), FnEndpoint::new("x", |_| Ok(text("x"))))
///     .bind(
///         Exact::new("urn:f"),
///         AsyncFnEndpoint::new("f", |inv| {
///             Box::pin(async move {
///                 match inv.source(&Iri::parse("urn:absent").unwrap()).await {
///                     Err(Error::Unresolved(_)) => Ok(text("fallback")),
///                     other => other,
///                 }
///             })
///         }),
///     );
/// let chain = Scope::empty()
///     .with_named(iri("urn:ctx:b"), Arc::new(EndpointSpace::new()))
///     .with_named(iri("urn:ctx:a"), Arc::new(a));
/// let kernel = Kernel::new(Arc::new(EndpointSpace::new())).with_prefix_shadow(true);
/// let collect = Arc::new(Collect(Mutex::new(Vec::new())));
/// kernel.set_tracer(collect.clone());
/// let cap = Capability::root();
/// for name in ["urn:x", "urn:x", "urn:f"] {
///     block_on(kernel.issue_in(Request::new(Verb::Source, iri(name)), &cap, chain.clone()))
///         .unwrap();
/// }
/// let prefixes: Vec<(String, bool, String)> = collect.0.lock().unwrap().iter()
///     .filter(|e| e.target != "urn:absent")
///     .map(|e| {
///         let note = e.notes.iter().find(|(k, _)| k == PREFIX_NOTE).unwrap();
///         (e.target.clone(), e.cache_hit, note.1.clone())
///     })
///     .collect();
/// assert_eq!(prefixes, [
///     ("urn:x".to_string(), false, "1/3".to_string()), // computed
///     ("urn:x".to_string(), true, "1/3".to_string()),  // served: the R kept with its entry
///     // EXACT, and the length of the chain it needed: A, B and the root.
///     ("urn:f".to_string(), false, "exact/3".to_string()),
/// ]);
/// ```
pub const PREFIX_NOTE: &str = "prefix";

/// The [`TraceEvent::notes`] key under which the **consulted-prefix shadow** (ledger
/// #4984, [`Kernel::with_prefix_shadow`]) names the members of the chain the request's OWN
/// resolution entered, in the order it walked them (ledger #4991): space-separated, each by
/// the label [`SCOPE_NOTE`] gives it (a named corridor's IRI, `_:{n}` for an anonymous one,
/// `@` and its name for a level, `root`), up to and including the member that answered; a
/// member a sealed name was walked past is left out. `none` when it entered no member (a
/// stream builtin, answered ahead of the chain). It is this request's walk only, never its
/// sub-requests': [`PREFIX_NOTE`] is the answer's whole closure. On the same spans as
/// [`PREFIX_NOTE`], served or computed; never with the shadow off.
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use futures::executor::block_on;
/// use ikigai_core::{
///     Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType, Representation,
///     Request, Scope, TraceEvent, Tracer, Verb, ENTERED_NOTE,
/// };
///
/// struct Collect(Mutex<Vec<TraceEvent>>);
/// impl Tracer for Collect {
///     fn record(&self, event: TraceEvent) {
///         self.0.lock().unwrap().push(event);
///     }
/// }
/// let iri = |s: &str| Iri::parse(s).unwrap();
/// let root = EndpointSpace::new().bind(
///     Exact::new("urn:x"),
///     FnEndpoint::new("x", |_| {
///         Ok(Representation::new(ReprType::new("text/plain"), b"x".to_vec()))
///     }),
/// );
/// // ⟨urn:ctx:a, urn:ctx:b, root⟩ (the corridor injected last is walked first): the walk
/// // enters A and B, both miss, and the root answers.
/// let chain = Scope::empty()
///     .with_named(iri("urn:ctx:b"), Arc::new(EndpointSpace::new()))
///     .with_named(iri("urn:ctx:a"), Arc::new(EndpointSpace::new()));
/// let kernel = Kernel::new(Arc::new(root)).with_prefix_shadow(true);
/// let collect = Arc::new(Collect(Mutex::new(Vec::new())));
/// kernel.set_tracer(collect.clone());
/// block_on(kernel.issue_in(Request::new(Verb::Source, iri("urn:x")), &Capability::root(), chain))
///     .unwrap();
/// let events = collect.0.lock().unwrap();
/// let entered = events[0].notes.iter().find(|(k, _)| k == ENTERED_NOTE).unwrap();
/// assert_eq!(entered.1, "urn:ctx:a urn:ctx:b root");
/// ```
pub const ENTERED_NOTE: &str = "entered";

/// The [`TraceEvent::notes`] key under which the **consulted-prefix shadow** (ledger
/// #4984, [`Kernel::with_prefix_shadow`]) says the kernel KEPT the answer this span
/// computed (ledger #5008), paired with the key it was kept under: `chain` (the chain's
/// key) or `leaf` (the leaf key, [`Kernel::with_leaf_key`]). It marks the same event the
/// shadow records, so a reader need not infer it. The contract: a computed answer the
/// kernel kept always carries it; an answer served from the cache never does (it was kept
/// by the span that computed it), and neither does an answer the kernel did not keep (its
/// span carries [`UNCACHED_NOTE`] instead), nor a failure's. A kept answer the shadow's
/// full table could not track still carries it: the note says what the cache did, the
/// shadow's `untracked` count what the measurement missed. Never on a kernel with the
/// shadow off, so its events are byte-identical to before.
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use futures::executor::block_on;
/// use ikigai_core::{
///     Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType, Representation,
///     Request, Scope, TraceEvent, Tracer, Verb, KEPT_NOTE,
/// };
///
/// struct Collect(Mutex<Vec<TraceEvent>>);
/// impl Tracer for Collect {
///     fn record(&self, event: TraceEvent) {
///         self.0.lock().unwrap().push(event);
///     }
/// }
/// let iri = |s: &str| Iri::parse(s).unwrap();
/// let text = |body: &str| Representation::new(ReprType::new("text/plain"), body.as_bytes().to_vec());
/// let x = EndpointSpace::new()
///     .bind(Exact::new("urn:x"), FnEndpoint::new("x", move |_| Ok(text("x").cacheable())))
///     // Declares no caching: computed every time, never kept.
///     .bind(Exact::new("urn:now"), FnEndpoint::new("now", move |_| Ok(text("now"))));
/// let x = Arc::new(x);
/// let kernel = Kernel::new(Arc::new(EndpointSpace::new()))
///     .with_leaf_key(true)
///     .with_prefix_shadow(true);
/// let collect = Arc::new(Collect(Mutex::new(Vec::new())));
/// kernel.set_tracer(collect.clone());
/// let cap = Capability::root();
/// let in_chain = |outer: &str| {
///     Scope::empty().with_named(iri(outer), Arc::new(EndpointSpace::new()))
///         .with_named(iri("urn:ctx:x"), Arc::clone(&x) as _)
/// };
/// // `urn:x` computed in one chain (kept under its key), served from that entry, then
/// // seen in a second chain (kept under the leaf key); `urn:now` never kept.
/// for (name, outer) in [("urn:x", "urn:ctx:w1"), ("urn:x", "urn:ctx:w1"),
///                       ("urn:x", "urn:ctx:w2"), ("urn:now", "urn:ctx:w1")] {
///     block_on(kernel.issue_in(Request::new(Verb::Source, iri(name)), &cap, in_chain(outer)))
///         .unwrap();
/// }
/// let kept: Vec<(String, bool, Option<String>)> = collect.0.lock().unwrap().iter()
///     .map(|e| {
///         let kept = e.notes.iter().find(|(k, _)| k == KEPT_NOTE).map(|(_, v)| v.clone());
///         (e.target.clone(), e.cache_hit, kept)
///     })
///     .collect();
/// assert_eq!(kept, [
///     ("urn:x".to_string(), false, Some("chain".to_string())),
///     ("urn:x".to_string(), true, None),
///     ("urn:x".to_string(), false, Some("leaf".to_string())),
///     ("urn:now".to_string(), false, None),
/// ]);
/// ```
pub const KEPT_NOTE: &str = "kept";

/// The [`TraceEvent::notes`] key under which the kernel marks a **revalidated** step
/// (ledger #2534), paired with the deadline the endpoint gave in milliseconds since the
/// epoch, e.g. `("revalidated", "1000000")`: the request's cache entry had expired by
/// time, it carried an origin validator, the kernel offered it to the endpoint
/// ([`Invocation::stale`](crate::Invocation::stale)), and the endpoint answered
/// [`Representation::revalidated`]. The stored body was served, not produced again.
///
/// The event is timed like a computed one (the endpoint ran, typically a round trip to
/// its origin) and is not a cache hit; [`TraceEvent::state`] reads it as
/// [`TraceState::Revalidated`]. If the refreshed entry could not be stored (a thread it
/// hangs from was cut while the endpoint ran), the event carries [`UNCACHED_NOTE`] too.
pub const REVALIDATED_NOTE: &str = "revalidated";

/// How the kernel answered one traced step ([`TraceEvent::state`]; ledger #2534).
///
/// ```
/// use ikigai_core::TraceState;
///
/// assert_eq!(TraceState::Computed.word(), "computed");
/// assert_eq!(TraceState::Served.word(), "served");
/// assert_eq!(TraceState::Revalidated.word(), "revalidated");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TraceState {
    /// The endpoint produced the answer (or the step was refused or failed).
    Computed,
    /// The representation cache answered without entering the endpoint.
    Served,
    /// A time-expired entry was offered to its endpoint, which said it is still valid:
    /// the stored body was served under the new deadline ([`REVALIDATED_NOTE`]).
    Revalidated,
}

impl TraceState {
    /// The word a trace face prints for the state (`ik:traceState`): `computed`,
    /// `served` or `revalidated`.
    pub fn word(self) -> &'static str {
        match self {
            TraceState::Computed => "computed",
            TraceState::Served => "served",
            TraceState::Revalidated => "revalidated",
        }
    }
}

impl TraceEvent {
    /// How the kernel answered this step: [`Served`](TraceState::Served) for a cache
    /// hit, [`Revalidated`](TraceState::Revalidated) for an event carrying
    /// [`REVALIDATED_NOTE`], [`Computed`](TraceState::Computed) otherwise. Read off the
    /// fields the event already has, so the wire layout is unchanged.
    pub fn state(&self) -> TraceState {
        if self.cache_hit {
            TraceState::Served
        } else if self.notes.iter().any(|(key, _)| key == REVALIDATED_NOTE) {
            TraceState::Revalidated
        } else {
            TraceState::Computed
        }
    }
}

/// The trace-note key naming the inputs the kernel filled from their declared defaults
/// before invoking (ledger #19), comma-joined: so a trace, or `urn:kernel:explain`, tells
/// a caller's value from the contract's. Absent when nothing was filled.
pub const DEFAULTED_NOTE: &str = "defaulted";

/// The trace-note key naming the arguments whose ATTACHED body the kernel collected before
/// invoking, comma-joined (ledger #2402): a host attached a live body
/// ([`BodyIssue::attach`](crate::BodyIssue::attach)) to an argument the endpoint does not
/// declare [`reads_body`](crate::ArgSpec::reads_body), so the endpoint was handed the
/// bytes, collected under the run's byte budget, rather than the body. Absent when nothing
/// was collected, so a trace tells a streamed stage from a buffered one.
pub const COLLECTED_NOTE: &str = "collected";

/// The trace-note key naming, comma-joined in name order (a request keeps its arguments
/// sorted) and with a control character written as an escape, the arguments a request
/// gave that its action does not accept, on a kernel built with
/// [`Undeclared::Warn`](crate::Undeclared::Warn) (ledger #5329): `("undeclared",
/// "if_digst,priorty")`. The request ran as it would have without the note; a kernel that
/// refused by default would have refused it, naming the same arguments. Decided by the rule
/// the opt-in refusal uses ([`ActionSpec::undeclared_on`](crate::ActionSpec::undeclared_on)
/// with the kernel's transport names), so `as`, a blank `content` on a write and a
/// registered transport name are never named. Absent when nothing is undeclared, under
/// [`Undeclared::Ignore`](crate::Undeclared::Ignore), and for an action that opted in,
/// which refuses instead.
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use futures::executor::block_on;
/// use ikigai_core::{
///     ActionSpec, ArgRef, ArgSpec, Capability, Description, EndpointSpace, Exact, FnEndpoint,
///     Iri, Kernel, ReprType, Representation, Request, TraceEvent, Tracer, Undeclared, Verb,
///     UNDECLARED_NOTE,
/// };
///
/// struct Collect(Mutex<Vec<TraceEvent>>);
/// impl Tracer for Collect {
///     fn record(&self, event: TraceEvent) {
///         self.0.lock().unwrap().push(event);
///     }
/// }
///
/// let write = FnEndpoint::new("item", |_| Ok(Representation::new(ReprType::new("text/plain"), b"ok".to_vec())))
///     .with_description(Description::new("item").action(
///         ActionSpec::new(Verb::Sink).input(ArgSpec::new("if_digest").optional()),
///     ));
/// let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(Exact::new("urn:item"), write)))
///     .with_undeclared_arguments(Undeclared::Warn);
/// let tracer = Arc::new(Collect(Mutex::new(Vec::new())));
/// let typo = Request::new(Verb::Sink, Iri::parse("urn:item").unwrap())
///     .with_arg("if_digst", ArgRef::Inline(b"sha256:00".to_vec()))
///     .with_arg("as", ArgRef::Inline(b"text/plain".to_vec()));
/// // It still runs…
/// assert!(block_on(kernel.issue_traced(typo, &Capability::root(), tracer.clone())).is_ok());
/// // …and the trace names what a refusing kernel would refuse, and nothing else.
/// let events = tracer.0.lock().unwrap();
/// assert!(events[0].notes.contains(&(UNDECLARED_NOTE.to_string(), "if_digst".to_string())));
/// ```
pub const UNDECLARED_NOTE: &str = "undeclared";

/// The [`TraceEvent::notes`] key under which the kernel reports the **chain's
/// clock** — the instant a temporal corridor's derived clock
/// ([`Scope::with_named_at`]) read as the event was recorded, in milliseconds since
/// the epoch, e.g. `("scope-clock", "1000000")`. Appears only beside
/// [`SCOPE_NOTE`], and only when the chain carries a clock. A corridor's name is
/// the injector's *claim* about time; this is what the kernel actually observed,
/// so a reader can tell a chain that pinned `inv.now()` from one merely named as
/// if it had. The kernel's own clock is on the event as `started` / `ended`,
/// unchanged: validity is judged there, never here.
pub const SCOPE_CLOCK_NOTE: &str = "scope-clock";

/// The well-known golden thread meaning **"the set of bindings this kernel resolves
/// against has changed"**: `urn:kernel:bindings`.
///
/// Every representation the kernel derives from its bindings hangs from it — the
/// catalog (`urn:kernel:catalog`), the action manifold (`urn:kernel:actions`, both
/// faces), a validation report (`urn:kernel:validate`), and every `Meta` answer, the
/// canonical Turtle and any transrepted face alike — and so does the kernel's memo of
/// each resolved endpoint's declared floor (the `requires` the capability floor
/// checks before dispatch — `FloorMemo` in `kernel.rs`). Cutting it recomputes all of them on
/// their next read. Each is also kept no longer than the [`ContractCaching`] bound of the
/// descriptions it was built from, for a contract that can change while it stays bound (a
/// mount's), which no party would cut this thread for (ledger #1579); the default bound is
/// this thread alone. Nothing else the kernel caches depends on it — a stored read of
/// a resource hangs from the thread named after its target, not from this one; see
/// [`Kernel::bindings_changed`] for why that is a decision.
///
/// **Who cuts it.** The kernel cannot observe a binding change: [`Kernel`] holds its
/// root as an `Arc<dyn Space>` fixed at construction, and a `Space` is a resolver,
/// not a registry — whether it can change at all is the space's own business (a
/// wrapper with interior mutability, a mount table discovery appends to, a module
/// host that reloads code under a name). So the party that changed it cuts the
/// thread: [`Kernel::bindings_changed`] from Rust, or the resource form
/// `sink urn:kernel:cut urn:kernel:bindings` under `urn:cap:kernel:cut` from an
/// endpoint or a peer. An ordinary `Sink` cuts the thread named after its target and
/// never this one — a write changes state, not the binding set.
pub const BINDINGS_THREAD: &str = "urn:kernel:bindings";

/// Receives a [`TraceEvent`] per invocation while installed. The kernel records
/// only when one is set ([`Kernel::set_tracer`]) — off the hot path otherwise — so
/// the `trace` command can capture one real resolution and render it. The host
/// supplies the collector (e.g. a `Mutex<Vec<TraceEvent>>`).
pub trait Tracer: Send + Sync {
    /// Record one resolved invocation.
    fn record(&self, event: TraceEvent);

    /// Whether to include recorded dependency names in this resolution's spans.
    /// Defaults to `false`. A tracer should answer consistently for a resolution.
    fn wants_dependencies(&self) -> bool {
        false
    }

    /// Whether to include the digest of each answer ([`DIGEST_NOTE`]) in this
    /// resolution's spans. Defaults to `false`, and then no answer is hashed: a digest
    /// costs a hash of every answer, so only a tracer that asks pays for it. A tracer
    /// that wraps another must pass this through, as it passes
    /// [`wants_dependencies`](Self::wants_dependencies).
    fn wants_digests(&self) -> bool {
        false
    }

    /// A request was sent to its endpoint: called just before the endpoint is entered,
    /// with the span its [`TraceEvent`] will carry once it is answered, its issuer's
    /// span, its target, its verb and the time it was sent (`None` if the kernel has no
    /// clock). Does nothing by default.
    ///
    /// An event is recorded only when its request is answered, so a span that was sent
    /// and never recorded is a request with no recorded answer: for a write, its outcome
    /// is unknown. What the kernel answers itself is recorded with no call here: a
    /// refusal, a cache hit, a `Meta`, and a name of its own (`urn:kernel:…`). So an event
    /// with no call before it is not a missing one. A tracer that wraps another must pass
    /// this through, as it passes
    /// [`wants_dependencies`](Self::wants_dependencies).
    fn sent(&self, span: u64, parent: Option<u64>, target: &str, verb: Verb, at: Option<Time>) {
        let _ = (span, parent, target, verb, at);
    }
}

/// The tracer behind [`TraceScope::delegated`].
struct Delegated {
    inner: Arc<dyn Tracer>,
    parent: Option<u64>,
    notes: Vec<(String, String)>,
}

impl Tracer for Delegated {
    fn wants_dependencies(&self) -> bool {
        self.inner.wants_dependencies()
    }

    fn wants_digests(&self) -> bool {
        self.inner.wants_digests()
    }

    fn sent(&self, span: u64, parent: Option<u64>, target: &str, verb: Verb, at: Option<Time>) {
        self.inner.sent(span, parent, target, verb, at);
    }

    fn record(&self, mut event: TraceEvent) {
        if event.parent == self.parent {
            event.notes.extend(self.notes.iter().cloned());
        }
        self.inner.record(event);
    }
}

/// One traced resolution's recording context: the collector its events go to and
/// the span-id source its nodes draw from. Created per traced call
/// ([`Kernel::issue_traced`]) — or from the kernel's globally-installed tracer
/// ([`Kernel::set_tracer`]) at the root of an ordinary issue — and threaded down
/// the invocation chain (including across `fan_out` spawns, via the
/// [`Issuer::issue_scoped`](crate::Issuer::issue_scoped) seam), so **concurrent**
/// traced resolutions on one shared kernel each record into their own collector,
/// never a neighbor's. Opaque: an [`Issuer`](crate::Issuer) implementor just
/// passes it through.
#[derive(Clone)]
pub struct TraceScope {
    tracer: Arc<dyn Tracer>,
    spans: Arc<AtomicU64>,
}

impl TraceScope {
    /// A fresh scope over `tracer`; span ids start at 0, private to this trace.
    fn new(tracer: Arc<dyn Tracer>) -> Self {
        TraceScope {
            tracer,
            spans: Arc::new(AtomicU64::new(0)),
        }
    }

    /// A scope over the kernel's global tracer slot, sharing the kernel-lifetime
    /// span counter (successive one-shot `trace` runs keep unique ids).
    fn global(tracer: Arc<dyn Tracer>, spans: Arc<AtomicU64>) -> Self {
        TraceScope { tracer, spans }
    }

    /// This scope, with `notes` appended to every event whose parent is `parent`: the
    /// immediate hop of ONE delegated sub-request (ledger #3769). Descendants of that hop
    /// record under it with their own parents, so they are untouched; the span counter is
    /// shared, so ids stay unique across the trace.
    pub(crate) fn delegated(&self, parent: Option<u64>, notes: Vec<(String, String)>) -> Self {
        TraceScope {
            tracer: Arc::new(Delegated {
                inner: Arc::clone(&self.tracer),
                parent,
                notes,
            }),
            spans: Arc::clone(&self.spans),
        }
    }

    fn next_span(&self) -> u64 {
        self.spans.fetch_add(1, Ordering::Relaxed)
    }

    fn record(&self, event: TraceEvent) {
        self.tracer.record(event);
    }

    fn record_local(&self, verb: Verb, mut event: TraceEvent) {
        let verb = match verb {
            Verb::Source => "source",
            Verb::Sink => "sink",
            Verb::Exists => "exists",
            Verb::Delete => "delete",
            Verb::Meta => "meta",
        };
        event.notes.push((VERB_NOTE.to_string(), verb.to_string()));
        self.record(event);
    }
}

/// A read-only view of the host scheduler's live state, injected into the kernel
/// like a [`Clock`] so `urn:kernel:scheduler` can report it **intrinsically** — over
/// the wire and without the host binding an endpoint, uniform with `urn:kernel:cache`
/// and `urn:kernel:threads`. The kernel never *drives* the scheduler (which lives
/// above it, runtime-free); it only reads these rows. With none injected,
/// `urn:kernel:scheduler` reports the single-threaded default.
pub trait SchedulerReporter: Send + Sync {
    /// Label/value rows describing the scheduler (backend, thread count, task
    /// counters, …). The kernel renders them verbatim, so a host can add rows
    /// (queue depth, per-resource executors) without a core change.
    fn rows(&self) -> Vec<(String, String)>;
}

/// The current worker thread's label: its name (the scheduler names workers
/// `ikigai-sched-N`) or, unnamed, its id.
fn thread_label() -> String {
    let current = std::thread::current();
    current
        .name()
        .map(str::to_string)
        .unwrap_or_else(|| format!("{:?}", current.id()))
}

/// Resolves requests against a root space, invokes the resolved endpoint, and
/// caches cacheable representations by their content-addressed request id.
///
/// Host access to installed stream facilities is provided by [`Issuer`]: import the
/// trait to call [`Issuer::spill`] for the spill facility and the caller's byte limit,
/// or [`Issuer::content`] to read a held content id from the installed store.
/// Configure these with [`Kernel::with_spill`], [`Kernel::with_stream_spill`] and
/// [`Kernel::with_content_store`].
pub struct Kernel {
    root: Arc<dyn Space>,
    /// Cacheable representations and the golden-thread generations that keep them
    /// valid — see [`cache`](crate::cache) for the bound, the pluggable policy, and
    /// the cut-sequence check that closes the lost-cut race.
    ///
    /// Entries are keyed by `(request id, capability fingerprint, scope
    /// fingerprint)`. The capability is part of the key so a cached entry is only
    /// ever served back to the same authority that computed it — a different (e.g.
    /// narrower) capability misses and must pass the endpoint's own check. Without
    /// this, a cache hit is served *before* the endpoint runs (see
    /// [`issue_answer`](Self::issue_answer)), which would skip the capability check
    /// and let one authority read another's cached result. The scope is part of it
    /// so an answer computed in one resolution chain (a confinement, an injected
    /// corridor) is never served to a request in another — the same name can
    /// resolve to a different endpoint there. The empty chain fingerprints to `0`,
    /// so plain [`issue`](Self::issue) keys exactly as it always has.
    cache: ReprCache,
    meta: Option<Arc<dyn MetaRenderer>>,
    /// Source of "now" for time-based [`Expiry::At`] deadlines. Absent ⇒ the
    /// kernel cannot evaluate a deadline, so it declines to cache `At` results
    /// (golden-thread and `Never` caching are unaffected).
    clock: Option<Arc<dyn Clock>>,
    /// Host executor for concurrent fan-out, and a weak self-handle the kernel hands
    /// to invocations as an owned [`Issuer`] so a spawned sub-request can re-enter the
    /// kernel without borrowing the invocation. Both set by [`into_scheduled`](Self::into_scheduled);
    /// absent ⇒ [`Invocation::fan_out`] resolves sequentially (the default).
    spawner: Option<Arc<dyn Spawner>>,
    self_ref: Option<Weak<Kernel>>,
    /// Execution tracer, installed only while the `trace` command captures one
    /// resolution. `tracing` is a fast-path gate so an untraced issue pays just an
    /// atomic load, never the lock. This global slot is the single-tenant
    /// compatibility path; concurrent tracing uses the per-call
    /// [`issue_traced`](Self::issue_traced), which never consults it.
    tracer: Mutex<Option<Arc<dyn Tracer>>>,
    swap_observer: Mutex<Option<Arc<crate::dynamic::SwapObserver>>>,
    tracing: AtomicBool,
    /// Monotonic span-id source for GLOBAL-slot traces (shared into their
    /// [`TraceScope`]s so successive one-shot traces keep unique ids). Per-call
    /// traces carry their own counter.
    span_counter: Arc<AtomicU64>,
    /// Read-only handle to the host scheduler, for `urn:kernel:scheduler`. Injected
    /// by a scheduled host (the [`Clock`] pattern); absent ⇒ single-threaded default.
    scheduler: Option<Arc<dyn SchedulerReporter>>,
    /// The rendered chain behind each non-empty scope fingerprint an entry was
    /// stored under, so `urn:kernel:cache` can NAME the chain a row was computed in
    /// rather than print a hash. The cache itself keeps only the fingerprint (the
    /// key); this is the readout's memory of what it meant. Written only when a
    /// scoped result is stored — never on the empty-chain path — and pruned to the
    /// fingerprints still resident whenever the readout renders AND whenever it
    /// outgrows the cache ([`remember_scope`](Self::remember_scope)), so it is
    /// bounded by the cache's bound, not by how many chains ever stored (ledger #750:
    /// a host issuing in per-request corridors grew it without limit).
    scope_names: Mutex<BTreeMap<u64, String>>,
    /// The last few resources computed and NOT cached, each with the reason — the
    /// memory behind `urn:kernel:uncached`. Written only on the uncached path (a
    /// result that is stored never takes this lock), bounded to
    /// [`UNCACHED_LOG`](crate::uncached::UNCACHED_LOG) rows.
    uncached: Mutex<UncachedLog>,
    /// Rolling window of the most recent resolutions (target, time, cache outcome),
    /// for `urn:kernel:constraint` — the kernel's throughput readout. Always-on like
    /// the cache; bounded to [`CONSTRAINT_WINDOW`]. `urn:kernel:*` introspection
    /// requests are not recorded (they short-circuit before the resolution body).
    /// Beside it, under the same lock, the totals since the kernel started that
    /// `urn:kernel:constraint over=start` reads (ledger #4096; `crate::constraint`).
    constraint: Mutex<ConstraintState>,
    /// The installed logical-rewrite table, if any. The kernel holds it (rather than
    /// only wrapping the root space in an [`Alias`]) because canonicalization must
    /// happen BEFORE the cache key and the auto-cut are computed from the target —
    /// that is what makes a logical name and its backing name share one cache entry
    /// and one golden thread. See `alias.rs` for the full decision record.
    aliases: Option<Arc<AliasTable>>,
    /// `rdfs:subClassOf*` closure for type-aware [`select_action`](Self::select_action):
    /// each class mapped to itself plus all its (transitive) superclasses. Set from a
    /// vocabulary/alignment graph via [`with_subclass_axioms`](Self::with_subclass_axioms);
    /// empty ⇒ exact-class matching (the default, no inference).
    subclass_closure: BTreeMap<String, BTreeSet<String>>,
    /// The nesting budget: a sub-request whose depth would exceed this is refused
    /// with [`Error::DepthExceeded`] before it resolves anything. See
    /// [`with_max_depth`](Self::with_max_depth) for what it does and does not
    /// bound.
    max_depth: u32,
    max_requests: u64,
    /// Whether a CLEAN cached answer is reused at any depth within the budget, not only
    /// where its depth consumed still fits (ledger #4581); see
    /// [`with_clean_reuse`](Self::with_clean_reuse). On by default since 0.5.7.
    clean_reuse: bool,
    /// Whether the cone decides cache validity ([`with_cone_validity`](Self::with_cone_validity)).
    /// Off by default (ledger #4681).
    cone_validity: bool,
    /// Whether an answer computed without a sub-request is keyed by its endpoint instance
    /// instead of the chain ([`with_leaf_key`](Self::with_leaf_key)). Off by default
    /// (ledger #4844).
    leaf_key: bool,
    /// The consulted-prefix shadow ([`with_prefix_shadow`](Self::with_prefix_shadow)):
    /// `None` unless a host turns it on (ledger #4984). It measures and serves nothing.
    prefix_shadow: Option<Arc<crate::prefix::PrefixShadow>>,
    /// The leaf identities this kernel assigned (ledger #4844): one token per endpoint
    /// instance, never reused. Empty unless the leaf key is on.
    leaf_ids: crate::leaf::LeafIdentities,
    /// Validate-and-retry at the top, with open changes (ledger #4724): `None` unless a host
    /// calls [`with_cut_retries`](Self::with_cut_retries), and then the retry bound.
    cut_retries: Option<u32>,
    /// The longest a failure with a stated expiry is cached for (ledger #2657); see
    /// [`with_failure_ceiling`](Self::with_failure_ceiling).
    failure_ceiling: std::time::Duration,
    /// The host's retry policy, when it set one ([`with_retry_budget`](Self::with_retry_budget)):
    /// every request then runs with a shared retry pool narrowed to its capability's
    /// entitlement. `None` (the default) is today's behavior: no pool, so each retry
    /// overlay keeps its own `attempts` (ledger #1546, decision 5).
    retry: Option<crate::run::RetryLimits>,
    /// The host's byte-budget policy (ledger #2238): the base every caller may buffer
    /// and the ceiling no caller exceeds. Always set; [`MemoryLimits::default`] when the
    /// host configured none.
    ///
    /// [`MemoryLimits::default`]: crate::MemoryLimits::default
    memory: crate::run::MemoryLimits,
    /// The stream builtins (`urn:stream:*`, ledger #2239): answered by the kernel ahead of
    /// every chain, as `urn:kernel:*` is, so no module can answer for them. Planned
    /// through by transreptor selection, but NOT listed by [`entries`](Self::entries) or
    /// the catalog yet: `ikigai-conformance` walks every listed name outside
    /// `urn:kernel:`, so listing them would put core's builtins under every module's
    /// suite (the hub's report carries the conformance contract that lets them be listed).
    streams: Arc<dyn Space>,
    /// The content store `ArgRef::Content` resolves through (ledger #2240), when the host
    /// installed one ([`with_content_store`](Self::with_content_store)).
    content: Option<Arc<dyn crate::ContentStore>>,
    /// The argument names the host's doors add, accepted on every endpoint the kernel
    /// checks for undeclared arguments (ledger #5328):
    /// [`with_transport_arguments`](Self::with_transport_arguments).
    transport_arguments: Arc<crate::TransportArguments>,
    /// The spill facility `urn:stream:spill` writes through (ledger #2372), when the host
    /// installed one ([`with_spill`](Self::with_spill)).
    spill: Option<Arc<dyn crate::Spill>>,
    /// The host's disk-budget policy for a spill (ledger #2372): the base every granted
    /// caller may write and the ceiling no caller exceeds. [`SpillLimits::default`] when
    /// the host configured none.
    ///
    /// [`SpillLimits::default`]: crate::SpillLimits::default
    spill_limits: crate::run::SpillLimits,
    /// The declared floor of every endpoint resolved so far, memoized per endpoint
    /// identity — see [`FloorMemo`]. Consulted on every request (the floor runs
    /// before the cache lookup); cleared by a cut of [`BINDINGS_THREAD`].
    floors: FloorMemo,
    /// The declared defaults the issue path last prefilled each name with, per verb
    /// and chain, so the cache-status probe keys a request as it would be served
    /// without resolving it (ledger #1884) — see [`ProbeMemo`]. Cleared with the floor
    /// memo, by a cut of [`BINDINGS_THREAD`].
    probes: ProbeMemo,
    /// The sealed prefixes and their owners — core's `urn:kernel:`, the host's
    /// ([`with_sealed`](Self::with_sealed)), every level's in the root
    /// ([`Level::sealing`](crate::Level::sealing)) — checked against the topology
    /// when the kernel is built and consulted on resolution. With only core's claim
    /// it is trivial and costs one `bool` read per resolution.
    seals: Seals,
    /// The host's delegations ([`with_grants`](Self::with_grants)): fixed at construction,
    /// never named or enlarged by a request (ledger #3769).
    grants: crate::grant::Grants,
    /// Whether the kernel has served any request, internal ones included. Once it has, the
    /// grant table is fixed: [`try_with_grants`](Self::try_with_grants) refuses, because an
    /// answer cached under the old table would outlive it (ledger #4959).
    served: AtomicBool,
    /// The registered cut listeners ([`listen`](Self::listen)). With none registered
    /// a cut pays one atomic load for them.
    listeners: Listeners,
    /// The listener resources, `urn:kernel:listener:id:{id}` ([`crate::listener`]).
    listener_registry: crate::listener::ListenerRegistry,
    /// The host's timer, which a listener drain's `wait=` needs
    /// ([`with_timer`](Self::with_timer)). Absent ⇒ a non-zero wait is refused.
    timer: Option<Arc<dyn crate::listener::Timer>>,
}

/// How many scope names [`Kernel::remember_scope`] keeps beyond twice the cache's
/// length before it prunes — so a nearly empty cache does not prune on every store.
const SCOPE_NAMES_SLACK: usize = 16;

/// How many endpoints' floors the memo holds before it sweeps — dead entries first,
/// then live ones down to [`FLOOR_MEMO_LOW`]. The cache's default entry bound, chosen
/// for the same reason: a ceiling on memory for a root that hands out a fresh endpoint
/// per resolution, not a tuning knob (see [`FloorMemo`]).
const FLOOR_MEMO_BOUND: usize = 4096;

/// What a sweep leaves at most: three quarters of [`FLOOR_MEMO_BOUND`], so at least a
/// quarter of the bound in inserts separates two sweeps, whatever is live.
const FLOOR_MEMO_LOW: usize = FLOOR_MEMO_BOUND - FLOOR_MEMO_BOUND / 4;

/// What the capability floor checks: the `requires` an endpoint declares per verb,
/// in [`Description::action_specs`] order, and what that declaration implies for a
/// verb it does NOT declare — the only part of a description the floor reads.
/// Extracted once per endpoint and memoized (see [`FloorMemo`]).
///
/// **Declared = enforced, for every verb** (ledger #750, Brian 2026-10-05). An
/// endpoint does not get to answer a verb it never declared with less authority
/// than the verbs it did: `FnEndpoint` and the builtins do not dispatch on verb,
/// so an `Exists` on an endpoint declaring a gated `Source` runs the same function
/// and returns the same bytes. The rule, row by row:
///
/// | the request's verb | the endpoint declares | the floor |
/// |---|---|---|
/// | declared (flat or by its own [`ActionSpec`]) | — | exactly that verb's `requires` |
/// | `Exists`, undeclared | `Source` | `Source`'s `requires` — a reader may ask whether |
/// | `Exists`, undeclared | no `Source` | every `requires` it declares |
/// | `Source`, `Sink`, `Delete`, undeclared | — | every `requires` it declares (a mutating verb forces a cut) |
/// | `Meta` | — | none: the KERNEL answers it from the description; the endpoint is never entered |
///
/// "Every `requires` it declares" is the union over [`Description::action_specs`]; when
/// that view is empty — a description that declares `requires` and no verb — it is
/// the flat `requires` (and any `actions` not tied to a declared verb), which is
/// therefore enforced on every verb rather than on none. An endpoint that declares
/// no `requires` anywhere stays open on every verb, as before.
///
/// [`ActionSpec`]: crate::ActionSpec
pub(crate) struct Floor {
    /// Each declared verb with exactly its `requires`.
    declared: Vec<(Verb, Vec<String>)>,
    /// The union of every `requires` the endpoint declares, deduplicated in
    /// declaration order — the floor of an undeclared verb.
    every: Vec<String>,
    /// Each declared verb's declared defaults, `(input, lexical form)` for every by-value
    /// input with one: what the kernel injects into a request that leaves the input out
    /// (ledger #19). Kept beside the floor because it is read from the same description
    /// at the same moment, so the prefill costs no `describe()` of its own.
    defaults: Vec<(Verb, Defaults)>,
    /// The same for each declared verb's bindings with a default: what the kernel fills
    /// into the bindings when the matched name leaves that segment out (ledger #1547).
    /// `Description::validate` admits one only on an optional binding.
    binding_defaults: Vec<(Verb, Defaults)>,
    /// The declared verbs whose existence is sensitive (ledger #2176), and whether any
    /// part of the description is: what [`conceals`](Self::conceals) reads.
    sensitive: Vec<Verb>,
    any_sensitive: bool,
    /// The verbs that DECLARE [`Sharing::ScopeSet`](crate::Sharing::ScopeSet) (ledger
    /// #5016), `Source` only. A declaration is honored per request, not here: see
    /// [`FloorMemo::admit`], which shares a request only when the principal-free capability
    /// itself passes this floor.
    shared: Vec<Verb>,
    /// Each declared verb's by-value inputs read as a body (ledger #2402): those declared
    /// [`reads_body`](crate::ArgSpec::reads_body), and an incremental transreptor's
    /// `content` on `Source` (ledger #2239). An attached body reaches one of these as it
    /// is; any other argument is handed it collected.
    body_readers: Vec<(Verb, Readers)>,
    /// Each declared verb's by-value inputs whose value is a NAME (`class` `xsd:anyURI`,
    /// ledger #2511): a reference handed to one of these is given as the IRI's text, never
    /// read.
    name_inputs: Vec<(Verb, Readers)>,
    /// Each declared verb's other by-value inputs (neither read as a body nor a name),
    /// handed the referenced representation, and whether the verb's argument set is open
    /// (an undeclared argument is then a by-value one too). A reference to an argument the
    /// contract does not declare, on a closed set, is the endpoint's own to read, as it
    /// always was (ledger #2511).
    value_inputs: Vec<(Verb, Readers)>,
    open_arguments: Vec<Verb>,
    /// All of a declared verb's inputs, for telling an open set's undeclared argument from
    /// a declared one.
    all_inputs: Vec<(Verb, Readers)>,
    /// Each declared verb's inputs that declare `requires` (ledger #4814): `(input, scope)`
    /// in declaration order, the scopes the input ADDS to the verb's own when it is given.
    gated: Vec<(Verb, Vec<(String, String)>)>,
    /// Every `(input, scope)` any action declares, deduplicated by scope: what an undeclared
    /// mutating verb needs beside [`every`](Self::every). Kept apart from `every` so
    /// [`conceals`](Self::conceals) keeps deciding from the action's scopes only.
    every_gated: Vec<(String, String)>,
    /// A declaration the kernel cannot honor: `(verb, input, sentence)`, `None` for the
    /// verb of a description that declares none. Every non-`Meta` request it concerns is
    /// refused with the sentence ([`malformed`](Self::malformed)).
    malformed: Vec<(Option<Verb>, String, String)>,
    /// Each declared verb whose action's argument set is not open, with that action: what
    /// [`checked`](Self::checked) reads, the actions the undeclared-argument rule applies
    /// to (ledger #5328, #5329). The ones that opted in
    /// ([`ActionSpec::refuses_undeclared`](crate::ActionSpec::refuses_undeclared)) refuse;
    /// the others are noted under [`Undeclared::Warn`](crate::Undeclared::Warn).
    checked: Vec<(Verb, Arc<crate::ActionSpec>)>,
    /// Whether any of [`checked`](Self::checked) opted in, so a kernel under
    /// [`Undeclared::Ignore`](crate::Undeclared::Ignore) skips the scan for an endpoint
    /// none of whose actions did.
    any_refusing: bool,
}

/// An argument's value as text, for the undeclared-argument rule's blank `content`
/// (ledger #5328): an inline UTF-8 value, and `None` for anything else (a reference, a
/// content id, bytes that are not text), which is never blank.
pub(crate) fn arg_text(arg: &crate::arg::ArgRef) -> Option<&str> {
    match arg {
        crate::arg::ArgRef::Inline(bytes) => std::str::from_utf8(bytes).ok(),
        _ => None,
    }
}

/// The names of one verb's inputs read as a body, shared like [`Defaults`].
type Readers = Arc<[String]>;

/// How a verb's contract settles a by-reference argument (ledger #2511): its by-value
/// inputs that are names, the other by-value inputs, and whether an undeclared argument is
/// a by-value one (an open argument set). An input read as a body is in neither list.
struct References {
    names: Readers,
    values: Readers,
    declared: Readers,
    open: bool,
}

impl References {
    /// What a reference given to `name` becomes: `Some(true)` the IRI's text, `Some(false)`
    /// the referent's bytes, `None` left as it is (an input read as a body, or an argument
    /// a closed set does not declare).
    fn settles(&self, name: &str) -> Option<bool> {
        let has = |list: &Readers| list.iter().any(|n| n == name);
        if has(&self.names) {
            Some(true)
        } else if has(&self.values) || (self.open && !has(&self.declared)) {
            Some(false)
        } else {
            None
        }
    }
}

/// Whether `class` names `xsd:anyURI`, as a full IRI or the usual CURIE.
fn is_any_uri(class: &str) -> bool {
    class == "http://www.w3.org/2001/XMLSchema#anyURI" || class == "xsd:anyURI"
}

/// The endpoint `request` is invoked through: `endpoint` itself, or, when an argument is a
/// reference its contract says how to settle (`references`, ledger #2511), a
/// [`SettleReferences`] over it. Never for `Meta` (nothing is invoked; the arm above
/// answers it) or a forwarder (its target settles a reference by its own contract).
fn settle_references(
    endpoint: &Arc<dyn Endpoint>,
    request: &Request,
    references: Option<Arc<References>>,
    offer: Option<&Arc<Offer>>,
) -> Arc<dyn Endpoint> {
    let endpoint = settled_by_contract(endpoint, request, references);
    match offer {
        None => endpoint,
        Some(offer) => Arc::new(Revalidate {
            inner: endpoint,
            offer: Arc::clone(offer),
        }),
    }
}

/// [`settle_references`] without an offer: the endpoint, wrapped when one of its
/// by-reference arguments is settled by its contract.
fn settled_by_contract(
    endpoint: &Arc<dyn Endpoint>,
    request: &Request,
    references: Option<Arc<References>>,
) -> Arc<dyn Endpoint> {
    let pending: Vec<(String, Iri, bool)> = match references {
        None => Vec::new(),
        Some(references) => request
            .args
            .iter()
            .filter_map(|(name, value)| match value {
                ArgRef::Reference(iri) => references
                    .settles(name)
                    .map(|as_name| (name.clone(), iri.clone(), as_name)),
                _ => None,
            })
            .collect(),
    };
    if pending.is_empty() || endpoint.forwards().is_some() {
        return Arc::clone(endpoint);
    }
    Arc::new(SettleReferences {
        inner: Arc::clone(endpoint),
        pending,
    })
}

/// ★ **An endpoint whose by-reference arguments the kernel settles by its contract**
/// (ledger #2511, the named-requests design's decision 5), the rule core 0.2.3 made for an
/// attached body: an input read as a body (`reads_body`) receives the reference and reads
/// it itself; an input whose value is a name (`xsd:anyURI`) receives the IRI's text; any
/// other by-value input, and any argument of an open set, receives the REFERENCED
/// REPRESENTATION. That is read here, through the invocation, so it is exactly what the
/// endpoint would have got by sourcing it: under the caller's capability, in the chain the
/// endpoint runs in, collected under the run's byte budget, and recorded as a dependency
/// (a failure too, so a fallback over a missing referent is cut when it appears). A
/// reference to an argument a closed set does not declare is left to the endpoint, as it
/// always was.
///
/// Out of the issue path, so its frame — which every nesting level pays for — holds one
/// pointer for this, not a request.
struct SettleReferences {
    inner: Arc<dyn Endpoint>,
    /// Each reference to settle: the argument, the reference, and whether it is a name.
    pending: Vec<(String, Iri, bool)>,
}

impl SettleReferences {
    /// The request with every pending reference settled.
    async fn settled(&self, inv: &Invocation<'_>) -> Result<Request> {
        let mut request = inv.request.clone();
        for (name, iri, as_name) in &self.pending {
            let value = if *as_name {
                iri.as_str().as_bytes().to_vec()
            } else {
                let read = async {
                    let answer = inv
                        .issue_body(Request::new(Verb::Source, iri.clone()))
                        .await?;
                    inv.collect(answer.bytes).await
                };
                read.await
                    .map_err(|error| referent_error(error, name, iri))?
                    .to_vec()
            };
            request.args.insert(name.clone(), ArgRef::Inline(value));
        }
        Ok(request)
    }
}

#[async_trait::async_trait]
impl Endpoint for SettleReferences {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        let request = self.settled(inv).await?;
        self.inner.invoke(&inv.with_request(&request)).await
    }

    async fn invoke_body(&self, inv: &Invocation<'_>) -> Result<Representation<Body>> {
        let request = self.settled(inv).await?;
        self.inner.invoke_body(&inv.with_request(&request)).await
    }

    fn name(&self) -> &str {
        self.inner.name()
    }

    fn describe(&self) -> Description {
        self.inner.describe()
    }

    fn describe_outcome(&self) -> crate::DescribeOutcome {
        self.inner.describe_outcome()
    }

    /// Never asked on the issue path (this wrapper is built only for a verb that is not
    /// `Meta`), forwarded so that the rule on [`Endpoint::meta_failure`] holds for every
    /// wrapper of one endpoint.
    fn meta_failure(&self) -> Option<Error> {
        self.inner.meta_failure()
    }

    fn checks_arguments_remotely(&self) -> bool {
        self.inner.checks_arguments_remotely()
    }

    fn confinement(&self) -> Option<crate::topology::Topology> {
        self.inner.confinement()
    }
}

/// A referent's failure, naming the argument and the reference it was given by.
fn referent_error(error: Error, name: &str, iri: &Iri) -> Error {
    let refers = format!("argument `{name}` refers to <{}>", iri.as_str());
    match error {
        Error::Denied(denial) => {
            let message = format!("{refers}, which this caller may not read: {denial}");
            Error::Denied(denial.reworded(message))
        }
        Error::OverBudget { detail } => Error::OverBudget {
            detail: format!(
                "{refers}, which the kernel reads because `{name}` is not declared \
                 `reads_body`: {detail}"
            ),
        },
        Error::NotFound(detail) => Error::NotFound(format!("{refers}: {detail}")),
        Error::Gone(detail) => Error::Gone(format!("{refers}: {detail}")),
        other => other,
    }
}

/// The boxed collection of an attached body ([`Kernel::settling`]): the names collected.
type Settling<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<String>>> + Send + 'a>>;

/// The boxed Meta answer ([`Kernel::meta_answering`]).
type MetaAnswering<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Representation<Body>>> + Send + 'a>>;

/// One verb's declared defaults, `(input, lexical form)`, shared between the floor
/// that read them and the [`ProbeMemo`] entry the issue path leaves for the probe, so
/// recording them is a reference count and comparing them is usually a pointer.
type Defaults = Arc<[(String, String)]>;

impl Floor {
    pub(crate) fn of(description: &Description) -> Self {
        let specs = description.action_specs();
        let declared_defaults = |source: crate::describe::InputSource| {
            specs
                .iter()
                .map(|spec| {
                    let filled: Vec<(String, String)> = spec
                        .inputs
                        .iter()
                        .filter(|i| i.source == source)
                        .filter_map(|i| i.default.clone().map(|d| (i.name.clone(), d)))
                        .collect();
                    (spec.verb, Defaults::from(filled))
                })
                .collect::<Vec<(Verb, Defaults)>>()
        };
        let defaults = declared_defaults(crate::describe::InputSource::Argument);
        let binding_defaults = declared_defaults(crate::describe::InputSource::Binding);
        let sensitive: Vec<Verb> = specs
            .iter()
            .filter(|spec| spec.existence_sensitive)
            .map(|spec| spec.verb)
            .collect();
        let any_sensitive = !sensitive.is_empty() || description.hides_existence();
        let shared: Vec<Verb> = specs
            .iter()
            // No textual filter on the floor's scopes here: whatever spelling a requirement
            // takes (the action's, a given input's, a family form), the per-request rule in
            // `FloorMemo::admit` is the guard.
            .filter(|spec| {
                spec.sharing == Some(crate::Sharing::ScopeSet) && spec.verb == Verb::Source
            })
            .map(|spec| spec.verb)
            .collect();
        let incremental = description
            .transreption()
            .is_some_and(crate::describe::Transreption::is_incremental);
        let body_readers: Vec<(Verb, Readers)> = specs
            .iter()
            .map(|spec| {
                let mut readers: Vec<String> = spec
                    .inputs
                    .iter()
                    .filter(|i| i.reads_body && i.source == crate::describe::InputSource::Argument)
                    .map(|i| i.name.clone())
                    .collect();
                if incremental
                    && spec.verb == Verb::Source
                    && !readers.iter().any(|r| r == "content")
                {
                    readers.push("content".to_string());
                }
                (spec.verb, Readers::from(readers))
            })
            .collect();
        let by_value = |name_like: bool| -> Vec<(Verb, Readers)> {
            specs
                .iter()
                .map(|spec| {
                    let names: Vec<String> = spec
                        .inputs
                        .iter()
                        .filter(|i| i.source == crate::describe::InputSource::Argument)
                        .filter(|i| !i.reads_body)
                        .filter(|i| i.class.as_deref().is_some_and(is_any_uri) == name_like)
                        .map(|i| i.name.clone())
                        .collect();
                    (spec.verb, Readers::from(names))
                })
                .collect()
        };
        let name_inputs = by_value(true);
        let value_inputs = by_value(false);
        let all_inputs: Vec<(Verb, Readers)> = specs
            .iter()
            .map(|spec| {
                let names: Vec<String> = spec.inputs.iter().map(|i| i.name.clone()).collect();
                (spec.verb, Readers::from(names))
            })
            .collect();
        let open_arguments: Vec<Verb> = specs
            .iter()
            .filter(|spec| !spec.arguments.is_closed())
            .map(|spec| spec.verb)
            .collect();
        let gated_of = |inputs: &[crate::ArgSpec]| -> Vec<(String, String)> {
            inputs
                .iter()
                .filter(|i| i.source == crate::describe::InputSource::Argument)
                .flat_map(|i| i.requires.iter().map(|s| (i.name.clone(), s.clone())))
                .collect()
        };
        let gated: Vec<(Verb, Vec<(String, String)>)> = specs
            .iter()
            .map(|spec| (spec.verb, gated_of(&spec.inputs)))
            .collect();
        let checked: Vec<(Verb, Arc<crate::ActionSpec>)> = specs
            .iter()
            .filter(|spec| !matches!(spec.arguments, crate::Arguments::Open(_)))
            .map(|spec| (spec.verb, Arc::new(spec.clone())))
            .collect();
        let any_refusing = checked.iter().any(|(_, spec)| spec.refuses_undeclared);
        let mut malformed: Vec<(Option<Verb>, String, String)> = Vec::new();
        let mut check = |verb: Option<Verb>, inputs: &[crate::ArgSpec]| {
            for input in inputs {
                if let Some(rule) = input.requires_conflict() {
                    malformed.push((
                        verb,
                        input.name.clone(),
                        format!(
                            "endpoint `{}`: the input `{}` {rule}",
                            description.id.escape_debug(),
                            input.name.escape_debug()
                        ),
                    ));
                }
            }
        };
        for spec in &specs {
            check(Some(spec.verb), &spec.inputs);
        }
        if specs.is_empty() {
            check(None, &description.inputs);
            for action in &description.actions {
                check(None, &action.inputs);
            }
        }
        let mut every_gated: Vec<(String, String)> = Vec::new();
        let mut add_gated = |(input, scope): &(String, String)| {
            if !every_gated.iter().any(|(_, s)| s == scope) {
                every_gated.push((input.clone(), scope.clone()));
            }
        };
        gated.iter().flat_map(|(_, g)| g).for_each(&mut add_gated);
        if specs.is_empty() {
            gated_of(&description.inputs)
                .iter()
                .for_each(&mut add_gated);
            for action in &description.actions {
                gated_of(&action.inputs).iter().for_each(&mut add_gated);
            }
        }
        let declared: Vec<(Verb, Vec<String>)> = specs
            .into_iter()
            .map(|spec| (spec.verb, spec.requires))
            .collect();
        let mut every: Vec<String> = Vec::new();
        let mut add = |scope: &String| {
            if !every.contains(scope) {
                every.push(scope.clone());
            }
        };
        declared.iter().flat_map(|(_, r)| r).for_each(&mut add);
        if declared.is_empty() {
            description.requires.iter().for_each(&mut add);
            description
                .actions
                .iter()
                .flat_map(|a| &a.requires)
                .for_each(&mut add);
        }
        Floor {
            declared,
            every,
            defaults,
            binding_defaults,
            sensitive,
            any_sensitive,
            shared,
            body_readers,
            name_inputs,
            value_inputs,
            open_arguments,
            all_inputs,
            gated,
            every_gated,
            malformed,
            checked,
            any_refusing,
        }
    }

    /// The action a request with `verb` is checked against for undeclared arguments
    /// (ledger #5328, #5329): the verb's own, `Source`'s for an undeclared `Exists` (the
    /// floor's rule), and none for `Meta`, which the kernel answers without entering the
    /// endpoint, for any other undeclared verb, or for an open set. Returned when the
    /// action opted in to refusing, or when `warn` asks for every checked action
    /// ([`Undeclared::Warn`](crate::Undeclared::Warn)); whether it refuses is
    /// [`ActionSpec::refuses_undeclared`](crate::ActionSpec::refuses_undeclared). ONE
    /// selection for the refusal and the note, so the two never disagree.
    pub(crate) fn checked(&self, verb: Verb, warn: bool) -> Option<Arc<crate::ActionSpec>> {
        if !(warn || self.any_refusing) || verb == Verb::Meta {
            return None;
        }
        let declares = |v: Verb| self.declared.iter().any(|(d, _)| *d == v);
        let row = match verb {
            Verb::Exists if !declares(Verb::Exists) => Verb::Source,
            _ => verb,
        };
        self.checked
            .iter()
            .find(|(declared, _)| *declared == row)
            .map(|(_, spec)| spec)
            .filter(|spec| warn || spec.refuses_undeclared)
            .cloned()
    }

    /// The sentence refusing a request with `verb` because the description declares
    /// something the kernel cannot honor (an input with `requires` and a `default`,
    /// `required`, a fixed value or a binding), and the input it names. The verb's own
    /// declaration, `Source`'s for an undeclared `Exists`, and ANY verb's for a verb the
    /// description does not declare; never `Meta`, which is answered from the description.
    pub(crate) fn malformed(&self, verb: Verb) -> Option<(&str, &str)> {
        if self.malformed.is_empty() || verb == Verb::Meta {
            return None;
        }
        let concerns = |v: Option<Verb>| v.is_none() || v == Some(verb);
        let declares = |verb: Verb| self.declared.iter().any(|(v, _)| *v == verb);
        let source = verb == Verb::Exists && !declares(verb);
        // A verb the description does not declare needs "every scope declared anywhere",
        // which a malformed declaration (its scopes are in no table) falsifies: it is
        // refused whenever ANY verb's declaration is malformed, never run (fail closed).
        let undeclared = !declares(verb) && !(source && declares(Verb::Source));
        self.malformed
            .iter()
            .find(|(v, ..)| undeclared || concerns(*v) || (source && *v == Some(Verb::Source)))
            .map(|(_, input, sentence)| (input.as_str(), sentence.as_str()))
    }

    /// The `(input, scope)` pairs a request with `verb` adds to [`requirements`](Self::requirements),
    /// in declaration order: each GIVEN input's for a declared verb (and `Source`'s for an
    /// undeclared `Exists`); every input's for an undeclared verb that needs "every scope
    /// declared anywhere"; none for `Meta`.
    fn input_requirements(&self, verb: Verb, given: &dyn Fn(&str) -> bool) -> Vec<(&str, &str)> {
        let row = |v: Verb| self.gated.iter().find(|(declared, _)| *declared == v);
        let own = match verb {
            Verb::Meta => return Vec::new(),
            Verb::Exists if row(Verb::Exists).is_none() => row(Verb::Source),
            _ => row(verb),
        };
        match own {
            Some((_, pairs)) => pairs
                .iter()
                .filter(|(input, _)| given(input))
                .map(|(input, scope)| (input.as_str(), scope.as_str()))
                .collect(),
            None => self
                .every_gated
                .iter()
                .map(|(input, scope)| (input.as_str(), scope.as_str()))
                .collect(),
        }
    }

    /// Every scope a request with `verb` that gives the inputs `given` requires: the verb's
    /// own, then each given input's, deduplicated, in declaration order.
    pub(crate) fn requirements_for(&self, verb: Verb, given: &dyn Fn(&str) -> bool) -> Vec<String> {
        let mut scopes: Vec<String> = self.requirements(verb).to_vec();
        for (_, scope) in self.input_requirements(verb, given) {
            if !scopes.iter().any(|s| s == scope) {
                scopes.push(scope.to_string());
            }
        }
        scopes
    }

    /// The inputs a request with `verb` takes as a name (ledger #2511), by the rule
    /// [`body_readers`](Self::body_readers) states.
    fn name_inputs(&self, verb: Verb) -> Readers {
        Self::readers_for(&self.name_inputs, verb)
    }

    /// How a reference to each argument of a request with `verb` is settled (ledger
    /// #2511), by the rule [`body_readers`](Self::body_readers) states.
    /// `None` when the contract settles no reference at all (no by-value input, a closed
    /// set): the common case, which then costs the issue path nothing.
    fn references(&self, verb: Verb) -> Option<Arc<References>> {
        let open = match verb {
            Verb::Meta => false,
            _ if self.open_arguments.contains(&verb) => true,
            Verb::Exists if !self.declared.iter().any(|(v, _)| *v == Verb::Exists) => {
                self.open_arguments.contains(&Verb::Source)
            }
            _ => false,
        };
        let names = self.name_inputs(verb);
        let values = Self::readers_for(&self.value_inputs, verb);
        if !open && names.is_empty() && values.is_empty() {
            return None;
        }
        Some(Arc::new(References {
            names,
            values,
            declared: Self::readers_for(&self.all_inputs, verb),
            open,
        }))
    }

    fn readers_for(table: &[(Verb, Readers)], verb: Verb) -> Readers {
        let own = |v: Verb| {
            table
                .iter()
                .find(|(declared, _)| *declared == v)
                .map(|(_, r)| r.clone())
        };
        match (verb, own(verb)) {
            (Verb::Meta, _) => Readers::from(Vec::new()),
            (_, Some(readers)) => readers,
            (Verb::Exists, None) => own(Verb::Source).unwrap_or_else(|| Readers::from(Vec::new())),
            _ => Readers::from(Vec::new()),
        }
    }

    /// The inputs a request with `verb` reads as a body, by the rule
    /// [`defaults`](Self::defaults) states: the verb's own, `Source`'s for an undeclared
    /// `Exists`, none for `Meta` or any other undeclared verb (ledger #2402).
    fn body_readers(&self, verb: Verb) -> Readers {
        let own = |v: Verb| {
            self.body_readers
                .iter()
                .find(|(declared, _)| *declared == v)
                .map(|(_, r)| r.clone())
        };
        match (verb, own(verb)) {
            (Verb::Meta, _) => Readers::from(Vec::new()),
            (_, Some(readers)) => readers,
            (Verb::Exists, None) => own(Verb::Source).unwrap_or_else(|| Readers::from(Vec::new())),
            _ => Readers::from(Vec::new()),
        }
    }

    /// Whether `verb` DECLARES [`Sharing::ScopeSet`](crate::Sharing::ScopeSet) (ledger
    /// #5016). Whether a given request is shared is decided per request in
    /// [`FloorMemo::admit`].
    pub(crate) fn shared_by_scope_set(&self, verb: Verb) -> bool {
        self.shared.contains(&verb)
    }

    /// Select the shared partition only when both the caller and its principal-free
    /// capability satisfy the floor for the original, given arguments.
    fn shared_capability(&self, request: &Request, capability: &Capability) -> Option<Capability> {
        (self.shared_by_scope_set(request.verb)
            && self.unsatisfied(request, capability).0.is_empty())
        .then(|| capability.without_principal())
        .filter(|stripped| self.unsatisfied(request, stripped).0.is_empty())
    }

    /// Whether `capability` is refused `verb` here in a way that must answer as a name
    /// bound nowhere (ledger #2176): the description marks the verb's existence sensitive
    /// and the floor refuses it. A declared verb reads its own flag; an undeclared one
    /// (it needs what declared verbs need, by the table above) conceals when any part of
    /// the description is sensitive. `Meta`, which the floor never gates, conceals when
    /// the description is sensitive anywhere and `capability` passes the floor of no
    /// declared verb: the description would tell it what every verb hides.
    pub(crate) fn conceals(&self, verb: Verb, capability: &Capability) -> bool {
        if !self.any_sensitive {
            return false;
        }
        let passes = |scopes: &[String]| {
            scopes
                .iter()
                .all(|s| crate::select::cap_satisfies(capability, s))
        };
        if verb == Verb::Meta {
            return if self.declared.is_empty() {
                !passes(&self.every)
            } else {
                !self.declared.iter().any(|(_, requires)| passes(requires))
            };
        }
        let marked = if self.declared.iter().any(|(declared, _)| *declared == verb) {
            self.sensitive.contains(&verb)
        } else {
            true
        };
        marked && !passes(self.requirements(verb))
    }

    /// The defaults a request with `verb` is prefilled with: the verb's own declared
    /// defaults; for an undeclared `Exists`, `Source`'s (it runs what a reader runs, as
    /// the floor's table says); none for `Meta` (nothing is invoked) or any other
    /// undeclared verb (no contract states a default for it).
    pub(crate) fn defaults(&self, verb: Verb) -> &[(String, String)] {
        Self::for_verb(&self.defaults, verb)
    }

    /// The binding defaults a resolution with `verb` is filled with, by the rule
    /// [`defaults`](Self::defaults) states (ledger #1547).
    pub(crate) fn binding_defaults(&self, verb: Verb) -> &[(String, String)] {
        Self::for_verb(&self.binding_defaults, verb)
    }

    /// [`defaults`](Self::defaults) as the floor holds them: shared, and `None` where
    /// no contract states a default for `verb` — what the issue path records for the
    /// cache-status probe ([`ProbeMemo`], ledger #1884).
    fn declared_defaults(&self, verb: Verb) -> Option<&Defaults> {
        Self::entry_for_verb(&self.defaults, verb)
    }

    fn for_verb(table: &[(Verb, Defaults)], verb: Verb) -> &[(String, String)] {
        Self::entry_for_verb(table, verb).map_or(&[], |defaults| defaults)
    }

    fn entry_for_verb(table: &[(Verb, Defaults)], verb: Verb) -> Option<&Defaults> {
        let own = |v: Verb| {
            table
                .iter()
                .find(|(declared, _)| *declared == v)
                .map(|(_, d)| d)
        };
        match (verb, own(verb)) {
            (Verb::Meta, _) => None,
            (_, Some(defaults)) => Some(defaults),
            (Verb::Exists, None) => own(Verb::Source),
            _ => None,
        }
    }

    /// The scopes a request with `verb` must hold — see the table on [`Floor`].
    pub(crate) fn requirements(&self, verb: Verb) -> &[String] {
        let own = |v: Verb| {
            self.declared
                .iter()
                .find(|(declared, _)| *declared == v)
                .map(|(_, requires)| requires.as_slice())
        };
        if let Some(requires) = own(verb) {
            return requires;
        }
        match verb {
            Verb::Meta => &[],
            Verb::Exists => own(Verb::Source).unwrap_or(&self.every),
            _ => &self.every,
        }
    }

    /// Every scope `request.verb` requires that `capability` does not satisfy, in
    /// declaration order — on the same `cap_satisfies` predicate selection and
    /// `urn:kernel:validate` use, so what the manifold offers is exactly what the kernel
    /// admits. Empty ⇒ admitted. The refusal names the first in its sentence and carries
    /// them all on the error ([`Error::lacking`], ledger #3840).
    ///
    /// A GIVEN input that declares `requires` adds its scopes after the action's (ledger
    /// #4814): given is present in `request.args`, after a named request's `fixed` values
    /// and before declared defaults are injected. The second answer is the input the FIRST
    /// scope comes from, when it is an input's: what the refusal's sentence names.
    fn unsatisfied(
        &self,
        request: &Request,
        capability: &Capability,
    ) -> (Vec<String>, Option<String>) {
        let mut lacking: Vec<String> = self
            .requirements(request.verb)
            .iter()
            .filter(|scope| !crate::select::cap_satisfies(capability, scope))
            .cloned()
            .collect();
        let mut first_input = None;
        for (input, scope) in
            self.input_requirements(request.verb, &|name| request.args.contains_key(name))
        {
            if crate::select::cap_satisfies(capability, scope) || lacking.iter().any(|s| s == scope)
            {
                continue;
            }
            if lacking.is_empty() {
                first_input = Some(input.to_string());
            }
            lacking.push(scope.to_string());
        }
        (lacking, first_input)
    }
}

/// What the floor memo answers for one resolution: the first scope the capability
/// lacks, the by-value defaults the request leaves out, and the binding defaults the
/// matched name leaves out.
/// The class of `error` when the action `description` declares for `verb` STATES its
/// failure classes and does not admit it ([`ActionSpec::admits_failure`]); `None` when it
/// admits it, states nothing, or the verb has no action (Meta, an undeclared verb).
fn undeclared_failure(
    description: &Description,
    verb: Verb,
    error: &Error,
) -> Option<crate::FailureClass> {
    let class = error.class();
    let action = description
        .action_specs()
        .into_iter()
        .find(|action| action.verb == verb)?;
    match action.admits_failure(class) {
        Some(false) => Some(class),
        Some(true) | None => None,
    }
}

struct Admission {
    /// Every scope the capability lacks; empty when the floor admits the request.
    lacking: Vec<String>,
    /// The input the first of `lacking` is declared by, when it is an input's scope and
    /// not the action's: the refusal's sentence names it (ledger #4814).
    lacking_input: Option<String>,
    /// The input and the sentence of a declaration the kernel cannot honor for this
    /// request's verb ([`Floor::malformed`]): the request is refused with it.
    malformed: Option<(String, String)>,
    /// The action this request's arguments are checked against for undeclared ones, when
    /// it opted in to refusing them or the kernel warns, and this kernel checks the
    /// endpoint ([`Floor::checked`], [`Endpoint::checks_arguments_remotely`]).
    checked: Option<Arc<crate::ActionSpec>>,
    /// Whether the refusal (or, for a `Meta`, the description) must answer as a name
    /// bound nowhere: see [`Floor::conceals`].
    conceal: bool,
    defaults: Vec<(String, String)>,
    binding_defaults: Vec<(String, String)>,
    /// The verb's WHOLE declared defaults (not only the ones this request leaves out),
    /// and how long the contract they were read from may be kept: what the issue path
    /// leaves in the [`ProbeMemo`] for the cache-status probe (ledger #1884).
    declared: Option<Defaults>,
    keep: Keep,
    /// The inputs this verb reads as a body ([`Floor::body_readers`], ledger #2402).
    readers: Readers,
    /// How this verb settles a by-reference argument ([`Floor::references`], ledger #2511).
    references: Option<Arc<References>>,
    /// The endpoint's constraint-totals row (ledger #4096), kept beside its floor;
    /// [`NO_ROW`](crate::constraint::NO_ROW) when the memo was not asked to assign one.
    row: u32,
    /// The principal-free capability this request is keyed and invoked under, when it is
    /// shared by scope set (ledger #5016): the action declares the level AND that capability
    /// itself passes the floor, with the same given inputs. `None` keeps the per-capability
    /// key and the caller's own capability, as for an undeclared action.
    shared: Option<Capability>,
    /// The declaring floor retained for the read-only probe, including input gates.
    probe_floor: Option<Arc<Floor>>,
    /// Set when the endpoint's contract could not be obtained
    /// ([`Endpoint::describe_outcome`] answered other than `Described`, ledger #5554).
    /// Everything above is then a floor that declares nothing: no requirement, no
    /// default, no undeclared-argument check and no share. Dispatch decides what such a
    /// door gets (see [`Undescribed`]).
    undescribed: Option<Undescribed>,
}

/// Why the floor memo holds no contract for an endpoint (ledger #5554).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Undescribed {
    /// The contract could not be obtained. Never remembered.
    Unresolved(crate::Unresolved),
    /// The endpoint says it offers nothing here, for as long as the persistence allows.
    Absent(crate::Persistence),
}

/// How long a contract read from a description may be kept, from its
/// [`ContractCaching`] on the kernel's clock — the bound the floor memo honors, stated
/// once so the probe memo honors the same one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keep {
    /// Until the bindings change: a static contract.
    UntilRebind,
    /// Until this instant on the kernel's clock.
    Until(Time),
    /// Not at all: a volatile contract, or a bound with no clock to measure it.
    Never,
}

impl Keep {
    fn of(caching: ContractCaching, now: Option<Time>) -> Self {
        match caching.expiry_at(now) {
            Expiry::Never => Keep::UntilRebind,
            Expiry::At(deadline) => Keep::Until(deadline),
            Expiry::Always => Keep::Never,
        }
    }

    /// Whether a contract kept this way may still be used at `now`.
    fn fresh_at(self, now: Option<Time>) -> bool {
        match self {
            Keep::UntilRebind => true,
            Keep::Until(until) => now.is_some_and(|now| now < until),
            Keep::Never => false,
        }
    }
}

/// The per-endpoint memo of declared floors, keyed by the endpoint's identity, so
/// `describe()` runs once per bound endpoint instead of once per request (ledger #22:
/// ~130 ns of a ~600 ns cached read, a `Description` built by a builder each time).
///
/// **Why it is sound.** A description is a STATIC contract unless it says otherwise.
/// The catalog renders every description once and caches it until the bindings
/// change, and selection matches on it (MCP projects what selection sees); this memo
/// makes the same assumption a third time. An endpoint whose contract can change while
/// it stays bound (a mount, whose peer may narrow what it serves) says so with its
/// description's [`ContractCaching`], and every one of those, this memo included,
/// describes it again once that bound runs out: a `MaxAge` entry carries its deadline
/// (`FloorEntry::until`) and a stale hit is a miss, and a `Volatile` contract is never
/// memoized (ledger #1579). So a static endpoint has
/// one floor for as long as it is bound, and "the same endpoint" is exactly "the
/// same `Arc` allocation": the key is the address of [`Resolved::endpoint`], and
/// every entry holds a [`Weak`] to it. The weak is not there to be upgraded — it is
/// there to RESERVE the address. An `Arc` allocation outlives its last strong
/// reference for as long as any weak one exists, so no other endpoint can be
/// allocated at a key this memo holds, and a lookup hit is the same endpoint by
/// construction rather than by comparison. Without the reservation a rebind that
/// dropped one endpoint and allocated another at the same address would be served
/// the old contract — a floor leak, the class of bug ikigai-throttle #14 was. A
/// strong reference would reserve it too, but would keep a replaced endpoint's
/// VALUE (a wasm instance, a socket) alive until the next sweep; the weak keeps only
/// the allocation's shell.
///
/// **An overlay that swaps the endpoint gets its own entry for free.** Throttle's
/// over-budget stand-in is a different allocation with a different contract, so it
/// is a different key, and the floor evaluates the stand-in's own declaration —
/// exactly as it did without the memo. Pinned by
/// `a_swapped_endpoint_is_floored_on_its_own_contract`.
///
/// **What it costs where it cannot hit.** An overlay that wraps the resolved
/// endpoint in a fresh `Arc` on every resolution (every ikigai-throttle governor
/// does today) never presents the same address twice: each request misses,
/// describes, and inserts an entry whose weak dies at once. The bound keeps that
/// from being a leak — at [`FLOOR_MEMO_BOUND`] entries the dead ones are swept — so
/// such a resource pays the old per-request `describe()` plus one insert, while every
/// stably bound resource pays one read lock and a hash. Reusing the wrapper per inner
/// endpoint is the overlay's fix, not the kernel's. Pinned by
/// `a_per_resolution_wrapper_is_bounded_and_floored_correctly`.
///
/// **More live endpoints than the bound degrade, they do not fall off a cliff**
/// (ledger #791). A sweep that leaves more than [`FLOOR_MEMO_LOW`] entries evicts
/// arbitrary LIVE ones down to it: an evicted endpoint is only described again on
/// its next request. It used to clear everything when nothing was dead, so one
/// endpoint over the bound took a random-access memo from no misses to one in ten,
/// and a round-robin one to every request missing; and a live set just under the
/// bound beside a per-resolution wrapper swept all 4096 entries on EVERY insert
/// (~5 µs a request against ~150 ns). Both pinned by
/// `a_memo_over_its_bound_degrades_gracefully`.
///
/// **The sweep does not race the lookups** (the published critical annotation at
/// the `retain` said it did). It runs under the write lock, which excludes every
/// lookup, and a lookup copies its answer out before it releases the read lock, so
/// nothing removed is "in use". What is NOT under the lock is the endpoint's
/// strong count — an `Arc` drops wherever it drops — and that is harmless both
/// ways: the count only ever falls, and a zero never comes back (a `Weak` cannot
/// upgrade a dead allocation), so an entry read as dead IS dead, while one that
/// dies just after it was read as live is a dead entry kept until the next sweep,
/// its address still reserved by its weak. Removing a live entry is only a future
/// miss — which is exactly what the eviction above does on purpose. Exercised by
/// `the_memo_stays_correct_while_endpoints_die_on_other_threads`.
///
/// Invalidated as a whole by a cut of [`BINDINGS_THREAD`]: the thread is this memo's
/// validity predicate, the same one the catalog hangs from.
#[derive(Default)]
struct FloorMemo {
    entries: RwLock<HashMap<usize, FloorEntry>>,
    /// Whether the kernel was built with [`Undeclared::Warn`](crate::Undeclared::Warn)
    /// (ledger #5329): every checked action's row is admitted, not only an opted-in one's.
    warn_undeclared: bool,
}

struct FloorEntry {
    /// Reserves the key's address for as long as the entry lives; see [`FloorMemo`].
    endpoint: Weak<dyn Endpoint>,
    floor: Arc<Floor>,
    /// When the description's [`ContractCaching`] bound runs out, on the kernel's
    /// clock; `None` for a static contract, kept until the bindings change.
    until: Option<Time>,
    /// The endpoint's constraint-totals row (ledger #4096), so a stably bound endpoint
    /// finds its row with its floor; [`NO_ROW`](crate::constraint::NO_ROW) until a
    /// resolution assigns one (the cache-status probe describes without assigning).
    row: std::sync::atomic::AtomicU32,
    /// The description's id, which names the row when it is assigned after the entry.
    id: Box<str>,
    /// Set for an endpoint whose `describe_outcome` answered `Absent` (ledger #5554):
    /// `floor` then declares nothing, and the entry is kept no longer than this says.
    absent: Option<crate::Persistence>,
}

impl FloorMemo {
    /// The thin address of the endpoint's allocation — the identity a binding keeps.
    fn key(endpoint: &Arc<dyn Endpoint>) -> usize {
        Arc::as_ptr(endpoint) as *const () as usize
    }

    /// The first scope `request.verb` on `endpoint` requires that `capability` lacks:
    /// from the memo when it has seen this endpoint and its entry is still within the
    /// description's [`ContractCaching`] bound at `now` (the kernel's clock), else from
    /// `describe()`, memoized for as long as that bound allows.
    #[cfg(test)]
    fn unsatisfied(
        &self,
        endpoint: &Arc<dyn Endpoint>,
        request: &Request,
        capability: &Capability,
        now: Option<Time>,
    ) -> Option<String> {
        self.admit(endpoint, request, &Bindings::new(), capability, now, None)
            .lacking
            .into_iter()
            .next()
    }

    /// [`unsatisfied`](Self::unsatisfied), the declared defaults the request leaves out
    /// (`Floor::defaults`), which the kernel injects before the request's identity is
    /// taken (ledger #19), and the declared binding defaults the resolution's `bindings`
    /// lack (`Floor::binding_defaults`, ledger #1547). One memo read for all three.
    ///
    /// And the endpoint's constraint-totals row (ledger #4096): `assign` gives it from
    /// the description's id the first time, and the memo keeps it beside the floor.
    /// `None` assigns nothing (the cache-status probe, which resolves no request).
    fn admit(
        &self,
        endpoint: &Arc<dyn Endpoint>,
        request: &Request,
        bindings: &Bindings,
        capability: &Capability,
        now: Option<Time>,
        assign: Option<&dyn Fn(&str) -> u32>,
    ) -> Admission {
        let admission = |floor: &Arc<Floor>, keep: Keep, row: u32| -> Admission {
            let (lacking, lacking_input) = floor.unsatisfied(request, capability);
            // ★ SHARED ONLY WHEN THE PRINCIPAL-FREE CAPABILITY ITSELF PASSES THE FLOOR
            // (ledger #5016). The shared partition is the caller's scope set without its
            // principal scopes; it may hold an entry only when every holder of that scope
            // set, with any principal or none, passes the floor for this request. So the
            // floor is judged again on the stripped capability with the same given inputs,
            // whatever spelling a requirement takes (the action's `requires`, a given
            // input's, a family form such as `urn:cap:principal*`). Otherwise the request
            // keeps the per-capability key and the caller's own capability. Computed only
            // for an action that declares the level, so an undeclared one pays nothing.
            let shared = floor.shared_capability(request, capability);
            Admission {
                lacking_input,
                malformed: floor
                    .malformed(request.verb)
                    .map(|(input, sentence)| (input.to_string(), sentence.to_string())),
                checked: floor
                    .checked(request.verb, self.warn_undeclared)
                    .filter(|_| !endpoint.checks_arguments_remotely()),
                row,
                shared,
                probe_floor: floor
                    .shared_by_scope_set(request.verb)
                    .then(|| Arc::clone(floor)),
                undescribed: None,
                declared: floor.declared_defaults(request.verb).cloned(),
                readers: floor.body_readers(request.verb),
                references: floor.references(request.verb),
                keep,
                lacking,
                conceal: floor.conceals(request.verb, capability),
                defaults: floor
                    .defaults(request.verb)
                    .iter()
                    .filter(|(name, _)| !request.args.contains_key(name))
                    .cloned()
                    .collect(),
                binding_defaults: floor
                    .binding_defaults(request.verb)
                    .iter()
                    .filter(|(name, _)| bindings.get(name).is_none())
                    .cloned()
                    .collect(),
            }
        };
        let key = Self::key(endpoint);
        let mut stale = false;
        {
            let entries = self.entries.read().expect("floor memo lock");
            if let Some(entry) = entries.get(&key) {
                // The reservation makes this a tautology; it is asserted so a change
                // to the entry's shape that loses the weak fails here, not in the field.
                debug_assert_eq!(
                    Weak::as_ptr(&entry.endpoint) as *const () as usize,
                    key,
                    "a memo hit is the same allocation by construction"
                );
                let fresh = match entry.until {
                    None => true,
                    Some(until) => now.is_some_and(|now| now < until),
                };
                if fresh {
                    let keep = entry.until.map_or(Keep::UntilRebind, Keep::Until);
                    if let Some(persistence) = entry.absent {
                        return Admission {
                            undescribed: Some(Undescribed::Absent(persistence)),
                            ..admission(&entry.floor, keep, crate::constraint::NO_ROW)
                        };
                    }
                    let mut row = entry.row.load(Ordering::Relaxed);
                    if row == crate::constraint::NO_ROW {
                        if let Some(assign) = assign {
                            row = assign(&entry.id);
                            entry.row.store(row, Ordering::Relaxed);
                        }
                    }
                    return admission(&entry.floor, keep, row);
                }
                stale = true;
            }
        }
        // ★ THE OUTCOME, NOT THE STAND-IN (ledger #5554). An endpoint whose contract could
        // not be obtained may still answer `describe()` with a placeholder that declares
        // nothing; remembered, it would read as "requires nothing" until the bindings
        // change. So the floor reads `describe_outcome`. An `Unresolved` one is never
        // remembered: the next request asks again. An `Absent` one is kept no longer than
        // its persistence. Either is answered with a floor that declares nothing, and the
        // caller decides by `undescribed` (dispatch: a mounted door goes through to its
        // peer's own check, any other is refused).
        let (description, absent) = match endpoint.describe_outcome() {
            crate::DescribeOutcome::Described(description) => (description, None),
            crate::DescribeOutcome::Unresolved(unresolved) => {
                if stale {
                    self.entries.write().expect("floor memo lock").remove(&key);
                }
                let floor = Arc::new(Floor::of(&Description::new("")));
                return Admission {
                    undescribed: Some(Undescribed::Unresolved(unresolved)),
                    ..admission(&floor, Keep::Never, crate::constraint::NO_ROW)
                };
            }
            crate::DescribeOutcome::Absent(_, persistence) => {
                let mut description = Description::new("");
                description.contract_caching = persistence.caching();
                (description, Some(persistence))
            }
        };
        let floor = Arc::new(Floor::of(&description));
        let keep = Keep::of(description.contract_caching, now);
        let row = match (assign, absent) {
            (Some(assign), None) => assign(&description.id),
            _ => crate::constraint::NO_ROW,
        };
        let mut lacking = admission(&floor, keep, row);
        lacking.undescribed = absent.map(Undescribed::Absent);
        let until = match keep {
            Keep::UntilRebind => None,
            Keep::Until(deadline) => Some(deadline),
            // A contract that may not be kept is not memoized: every dispatch describes.
            // A stale entry it replaces goes, so the next lookup does not find it again.
            Keep::Never => {
                if stale {
                    self.entries.write().expect("floor memo lock").remove(&key);
                }
                return lacking;
            }
        };
        let mut entries = self.entries.write().expect("floor memo lock");
        if entries.len() >= FLOOR_MEMO_BOUND {
            entries.retain(|_, entry| entry.endpoint.strong_count() > 0);
            // Then live ones, arbitrarily (the map's order is its hash order), never
            // all of them: see "More live endpoints than the bound" above.
            let mut excess = entries.len().saturating_sub(FLOOR_MEMO_LOW);
            entries.retain(|_, _| {
                if excess == 0 {
                    return true;
                }
                excess -= 1;
                false
            });
        }
        // Two threads that missed on one key both insert one floor; last wins, same value.
        entries.insert(
            key,
            FloorEntry {
                endpoint: Arc::downgrade(endpoint),
                floor,
                until,
                row: std::sync::atomic::AtomicU32::new(row),
                id: description.id.into_boxed_str(),
                absent,
            },
        );
        lacking
    }

    fn clear(&self) {
        self.entries.write().expect("floor memo lock").clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.read().expect("floor memo lock").len()
    }
}

/// How many names the [`ProbeMemo`] holds before it sweeps: the floor memo's bound,
/// for the floor memo's reason (a ceiling on memory, not a tuning knob).
const PROBE_MEMO_BOUND: usize = FLOOR_MEMO_BOUND;

/// How many `(verb, chain)` contracts the [`ProbeMemo`] keeps for one name; past it the
/// oldest goes. Most names are read in one chain with one verb.
const PROBE_MEMO_PER_NAME: usize = 8;

/// The declared defaults the issue path last prefilled each NAME with, per verb and
/// chain: what lets the cache-status probe ([`Kernel::is_cached_in`]) key a request as
/// it would be served without resolving the name (ledger #1884).
///
/// **Why the probe needs it.** The serving path keys a request AFTER prefilling its
/// declared defaults (ledger #19), so the probe must prefill the same ones or it asks
/// about a key nothing is stored under. The defaults are the endpoint's, and the floor
/// memo that holds them is keyed by the endpoint's allocation, which only a resolution
/// can produce. The probe may not spend an overlay's budget to resolve, so it resolved
/// a `Meta` (which no overlay limits) — and a mount answers a `Meta` resolution by
/// asking its peer, by design (ledger #1146). With `Resolver::issue_as` probing before
/// every read, every hot mounted read paid a peer round trip again, the one ledger
/// #1577's memo had removed.
///
/// **Why it agrees with the issue path.** Only the issue path writes it, with the
/// defaults it has just prefilled from, read from the same floor at the same moment, so
/// the probe prefills exactly what the last served read of that name in that chain was
/// keyed with. An entry is kept as long as the contract it was read from may be
/// ([`Keep`], from the description's [`ContractCaching`]): a volatile contract is never
/// recorded and its probe resolves as before. A cut of [`BINDINGS_THREAD`] clears it,
/// with the floor memo. Keyed by the name as the probe asks it: the kernel's own rewrite
/// applied, a space's reported canonical NOT, since the probe cannot know that one.
///
/// **The one window, stated.** A contract that changes while its name stays bound (a
/// mount whose peer changes a default) reaches the probe with the next served read of
/// that name, not before: between the change and that read the probe keys the request
/// as the previous read was keyed. The issue path itself reads a mount's contract
/// through the mount's own memo, on its own bound, so no probe is fresher than the read
/// it reports on; this one is exactly as fresh as the last one.
///
/// **Where it cannot answer**, the probe falls back to the `Meta` resolution: a name the
/// issue path has not served in that chain since the bindings last changed. So a hot
/// read of a mounted name asks its peer for the contract once, on its first probe, and
/// never again while the contract may be kept.
#[derive(Default)]
struct ProbeMemo {
    generation: AtomicU64,
    names: RwLock<HashMap<String, Vec<ProbeEntry>>>,
}

struct ProbeEntry {
    verb: Verb,
    /// The chain's fingerprint ([`Scope::fingerprint`]).
    scope: u64,
    /// `None` where no contract states a default for the verb.
    declared: Option<Defaults>,
    /// The name a space reported rewriting this one to ([`Resolved::canonical`]), which
    /// the entry is stored under (ledger #2503); `None` when no space rewrote it.
    canonical: Option<Iri>,
    /// A sharing declaration needs the original floor to judge each probe's arguments.
    floor: Option<Arc<Floor>>,
    keep: Keep,
}

/// What [`ProbeMemo::lookup`] knows of a name: the defaults it was prefilled with
/// (`None` where no contract states one), the canonical a space rewrote it to,
/// and the floor when the action declares sharing.
type Probed = (Option<Defaults>, Option<Iri>, Option<Arc<Floor>>);

impl ProbeEntry {
    fn is(&self, verb: Verb, scope: u64) -> bool {
        self.verb == verb && self.scope == scope
    }
}

impl ProbeMemo {
    /// Record what the issue path prefilled `target` with for `verb` in the chain
    /// `scope`, kept as `keep` says. Unchanged, it costs a read lock: a hot read writes
    /// nothing.
    #[allow(clippy::too_many_arguments)]
    fn record(
        &self,
        target: &str,
        verb: Verb,
        scope: u64,
        declared: Option<&Defaults>,
        canonical: Option<&Iri>,
        floor: Option<&Arc<Floor>>,
        keep: Keep,
        now: Option<Time>,
        generation: u64,
    ) {
        let same = |entry: &ProbeEntry| {
            entry.keep == keep
                && match (&entry.floor, floor) {
                    (None, None) => true,
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    _ => false,
                }
                && entry.canonical.as_ref() == canonical
                && match (&entry.declared, declared) {
                    (None, None) => true,
                    (Some(held), Some(new)) => Arc::ptr_eq(held, new) || held == new,
                    _ => false,
                }
        };
        {
            let names = self.names.read().expect("probe memo lock");
            if self.generation.load(Ordering::Relaxed) != generation {
                return;
            }
            let held = names
                .get(target)
                .and_then(|entries| entries.iter().find(|e| e.is(verb, scope)));
            match (held, keep) {
                // A contract that may not be kept is not recorded, and nothing is held.
                (None, Keep::Never) => return,
                (Some(entry), _) if keep != Keep::Never && same(entry) => return,
                _ => {}
            }
        }
        let mut names = self.names.write().expect("probe memo lock");
        if self.generation.load(Ordering::Relaxed) != generation {
            return;
        }
        if keep == Keep::Never {
            if let Some(entries) = names.get_mut(target) {
                entries.retain(|e| !e.is(verb, scope));
                if entries.is_empty() {
                    names.remove(target);
                }
            }
            return;
        }
        if !names.contains_key(target) && names.len() >= PROBE_MEMO_BOUND {
            // Expired contracts first, then arbitrary names down to the floor memo's
            // low-water mark (a lost entry costs one fallback probe, nothing more).
            names.retain(|_, entries| {
                entries.retain(|e| e.keep.fresh_at(now));
                !entries.is_empty()
            });
            let mut excess = names.len().saturating_sub(FLOOR_MEMO_LOW);
            names.retain(|_, _| {
                if excess == 0 {
                    return true;
                }
                excess -= 1;
                false
            });
        }
        let entry = ProbeEntry {
            verb,
            scope,
            declared: declared.cloned(),
            canonical: canonical.cloned(),
            floor: floor.cloned(),
            keep,
        };
        let entries = names.entry(target.to_string()).or_default();
        match entries.iter_mut().find(|e| e.is(verb, scope)) {
            Some(held) => *held = entry,
            None => {
                if entries.len() >= PROBE_MEMO_PER_NAME {
                    entries.remove(0);
                }
                entries.push(entry);
            }
        }
    }

    /// The defaults the issue path last prefilled `target` with for `verb` in the chain
    /// `scope`, and the canonical a space rewrote it to, if it has served that name and
    /// the contract may still be kept at `now`: `None` when the memo cannot say.
    fn lookup(&self, target: &str, verb: Verb, scope: u64, now: Option<Time>) -> Option<Probed> {
        let names = self.names.read().expect("probe memo lock");
        let entry = names.get(target)?.iter().find(|e| e.is(verb, scope))?;
        entry.keep.fresh_at(now).then(|| {
            (
                entry.declared.clone(),
                entry.canonical.clone(),
                entry.floor.clone(),
            )
        })
    }

    fn clear(&self) {
        let mut names = self.names.write().expect("probe memo lock");
        self.generation.fetch_add(1, Ordering::Relaxed);
        names.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.names.read().expect("probe memo lock").len()
    }
}

/// How many recent resolutions `urn:kernel:constraint` aggregates over.
const CONSTRAINT_WINDOW: usize = 512;

/// What the one constraint lock guards: the rolling window (`over=window`) and the
/// totals since the kernel started (`over=start`, ledger #4096). One lock, so the
/// totals add no second lock to a resolution: the design's bar.
struct ConstraintState {
    window: VecDeque<ResolutionSample>,
    totals: crate::constraint::ConstraintTotals,
}

/// One sampled resolution behind `urn:kernel:constraint`: which resource, when it
/// ended and how long it took (per the injected [`Clock`]; `None` if the kernel has
/// none), and how it ended (a hit consumes no constraint capacity; a failure does).
struct ResolutionSample {
    target: String,
    timing: Option<SampleTiming>,
    outcome: Outcome,
}

/// When a sampled resolution ended and how long it took, both from the one clock read
/// `elapsed_since` already made (ledger #4095): the end stamp is what lets the window
/// state its span, and it adds 8 bytes to a sample and no clock read.
#[derive(Clone, Copy)]
struct SampleTiming {
    ended: Time,
    elapsed_ms: u64,
}

/// How a sampled resolution ended.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// An endpoint computed an answer.
    Computed,
    /// The cache served it; no capacity spent.
    Cached,
    /// An endpoint ran and failed (ledger #4095). Its time is capacity spent, exactly
    /// as a computed answer's is, so it ranks with computed time.
    Failed,
}

/// A change held open on a thread (ledger #4724, `docs/design/validate-and-retry.md` §6): from
/// [`Kernel::changing`], or the kernel's own bracket around a write or a bind. While it is
/// held, no answer that carries the thread is stored, and an outermost request that carries
/// it is retried or marked. Dropping it closes the change once its cut has propagated: the
/// host's guard cuts first, as does any guard dropped by a panic; the kernel's own brackets
/// are cut by the code they bracket, which runs before the drop.
#[must_use = "the change closes when this guard is dropped"]
pub struct OpenChange<'k> {
    kernel: &'k Kernel,
    /// The threads the change touches, as named: what the drop cuts, when it cuts.
    cuts: Vec<Thread>,
    /// What was opened: each of `cuts` and its canonical name, as `Kernel::cut` cuts both.
    threads: Vec<Thread>,
    cut_on_drop: bool,
}

impl<'k> OpenChange<'k> {
    /// Open every one of `cuts` (each with its canonical name) in one bracket: a change
    /// that touches several threads, as a `DynamicSpace` bind touches its own and
    /// [`BINDINGS_THREAD`], holds them all open until the last of their cuts has propagated.
    fn new(kernel: &'k Kernel, cuts: Vec<Thread>, cut_on_drop: bool) -> Self {
        let mut threads = Vec::with_capacity(cuts.len());
        for thread in &cuts {
            let canonical = Iri::parse(thread.as_str())
                .ok()
                .and_then(|name| kernel.canonical(&name).ok().flatten())
                .map(|name| Thread::from(name.as_str()))
                .filter(|name| name != thread);
            threads.push(thread.clone());
            threads.extend(canonical);
        }
        for thread in &threads {
            kernel.cache.open(thread);
        }
        OpenChange {
            kernel,
            cuts,
            threads,
            cut_on_drop,
        }
    }
}

impl Drop for OpenChange<'_> {
    fn drop(&mut self) {
        if self.cut_on_drop || std::thread::panicking() {
            // `cut` returns once the cut is logged and, with the cone on, its walk has
            // closed: the bracket's second phase (`cone-lock-hold.md` §5).
            for thread in &self.cuts {
                self.kernel.cut(thread.clone());
            }
        }
        for thread in &self.threads {
            self.kernel.cache.close(thread);
        }
    }
}

// A listener has the same synchronous head as other kernel operations, but its
// drain may wait. Carry the head's facts into the asynchronous tail.
struct PreparedListener {
    op: String,
    request: Request,
    run: crate::run::IssueContext,
    trace: Option<TraceScope>,
    parent: Option<u64>,
    alias: Option<AliasHop>,
}

/// What [`Kernel::prepare`] settled before `issue_answer` asks the endpoint: the request as
/// rewritten and defaulted, where it resolved, and the facts of the resolution, moved back
/// into the async body whole (ledger #4672).
struct Prepared<'f> {
    /// The members this request's own resolution consulted (ledger #4984), read only
    /// with the consulted-prefix shadow on.
    consulted_at: Option<usize>,
    /// The members that resolution entered, as [`ENTERED_NOTE`] writes them: only when
    /// the request is traced and the shadow is on (ledger #4991).
    entered: Option<String>,
    request: Request,
    parent: Option<u64>,
    incoming: Option<Provenance>,
    trace: Option<TraceScope>,
    scope: Scope,
    depth: u32,
    run: crate::run::IssueContext,
    failed: Option<&'f mut Dependencies>,
    buffer: bool,
    /// Set by the outermost request only: written `true` when a cache hit answered.
    served_hit: Option<&'f mut bool>,
    /// The attempt this is, for the `uncached` note, on the outermost request only.
    attempt: Option<u32>,
    taken: crate::cache::CutSnapshot,
    alias: Option<AliasHop>,
    resolved: crate::space::Resolved,
    probed_as: Option<Iri>,
    answering: Option<Arc<dyn Endpoint>>,
    confined_hit: bool,
    cacheable_verb: bool,
    started: Option<Time>,
    span: Option<u64>,
    readers: Readers,
    references: Option<Arc<References>>,
    row: u32,
    defaulted: Vec<String>,
    /// The arguments the request's action does not accept, noted under
    /// [`Undeclared::Warn`](crate::Undeclared::Warn) ([`UNDECLARED_NOTE`], ledger #5329).
    undeclared: Vec<String>,
    /// The bindings with their declared defaults filled in, when any was; `None` reads
    /// the resolved ones as they are.
    filled: Option<Bindings>,
    /// The principal-free capability the request is keyed and invoked under when it is
    /// shared by scope set ([`Admission::shared`], ledger #5016).
    shared: Option<Capability>,
    /// The caller's capability narrowed by every [`Narrow`](crate::Narrow) the endpoint
    /// was found under (ledger #5674): what the floor judged and everything after it
    /// runs under. `None`, and nothing computed, when no `Narrow` was on the path.
    narrowed: Option<Box<Capability>>,
}

/// What [`Kernel::store_computed`] finishes: a computed answer and the facts of the
/// resolution that produced it, moved out of `issue_answer`'s frame whole (ledger #4672).
struct Computed<'c, 'f> {
    /// What this computation consulted of its chain (ledger #4984), read only with the
    /// consulted-prefix shadow on.
    consulted: crate::prefix::Reached,
    /// The members this request's own resolution entered, for [`ENTERED_NOTE`]: only
    /// when traced with the shadow on (ledger #4991).
    entered: Option<String>,
    request: Request,
    capability: &'c Capability,
    representation: Representation<crate::Body>,
    why: Uncached,
    trace_notes: Vec<(String, String)>,
    pool: Option<crate::MemoryBudget>,
    reach: u32,
    clean: bool,
    nothing_written: bool,
    offer: Option<Arc<Offer>>,
    key: CacheKey,
    id: crate::request::RequestId,
    taken: crate::cache::CutSnapshot,
    started: Option<Time>,
    incoming: Option<Provenance>,
    scope: Scope,
    trace: Option<TraceScope>,
    span: Option<u64>,
    parent: Option<u64>,
    depth: u32,
    row: u32,
    cacheable_verb: bool,
    attempt: Option<u32>,
    failed: Option<&'f mut Dependencies>,
    /// The leaf key's plan, when the switch is on and the request is eligible
    /// (ledger #4844); stored under it only if the computation issued no sub-request.
    leaf: Option<Box<crate::leaf::LeafPlan>>,
}

/// Where one request sits in a resolution, beyond the request and its capability:
/// everything `Kernel::issue_answer` needs to place it (ledger #792). Named fields
/// rather than six positional arguments, four of which are `None` or zero at most
/// call sites; [`top`](Self::top) is a top-level request and a call site states
/// only what differs from it.
struct IssueCtx<'f> {
    /// The span of the invocation that issued this as a sub-request, for trace
    /// parentage; `None` at the top.
    parent: Option<u64>,
    /// An upstream pipe stage's provenance (expiry and golden threads), folded into
    /// this answer's effective cacheability (`issue_with_incoming`).
    incoming: Option<Provenance>,
    /// The trace this resolution records into, if any.
    trace: Option<TraceScope>,
    /// The resolution chain the request is resolved in.
    scope: Scope,
    /// How deep in sub-requests this is, against the kernel's nesting budget.
    depth: u32,
    /// The run's retry pool and deadline, inherited from the issuing invocation (or
    /// handed in by a door), admitted against this request's capability before the
    /// endpoint sees it (ledger #1546).
    run: crate::run::IssueContext,
    /// Where a FAILED invocation's dependencies are written, so the endpoint that
    /// issued this sub-request can hang a fallback from them (ledger #611).
    failed: Option<&'f mut Dependencies>,
    /// Whether the caller wants a BUFFER (every bytes entry point, the default) or the
    /// body as the endpoint produced it (`issue_body` and its seam). Read only on a cache
    /// hit: a buffer caller is handed a copy of the stored buffer directly, as before
    /// bodies existed, instead of a shared handle it would then copy out of (ledger #2237).
    buffer: bool,
    /// Set by the outermost request only (`Kernel::issue_validated`, ledger #4724): written
    /// `true` when the answer was served from the cache (a stored answer passed the check),
    /// and the attempt this is, for the `uncached` note.
    validated: Option<(&'f mut bool, u32)>,
}

impl IssueCtx<'_> {
    /// A top-level request: no parent, no incoming provenance, untraced, in the
    /// empty chain, at depth zero.
    fn top() -> Self {
        IssueCtx {
            parent: None,
            incoming: None,
            trace: None,
            scope: Scope::empty(),
            depth: 0,
            run: crate::run::IssueContext::new(),
            failed: None,
            buffer: true,
            validated: None,
        }
    }
}

impl Kernel {
    /// A kernel over the given root space.
    ///
    /// Panics when the root's arrangement breaks the seal rules (a level sealing
    /// outside its namespace, two levels claiming overlapping prefixes, a door
    /// under a sealed prefix where its owner is not), naming the refusal.
    /// [`try_new`](Self::try_new) is the same constructor with the refusal as a
    /// value, for a host whose arrangement comes from configuration.
    pub fn new(root: Arc<dyn Space>) -> Self {
        let seals = seals_for(&root, &[]);
        Self::assemble(root, None, seals)
    }

    /// [`new`](Self::new), with a refused arrangement returned rather than panicked
    /// on (ledger #792): a host loading its arrangement from configuration can
    /// report the [`SealError`] and degrade instead of aborting. The check is the
    /// one [`check_sealing`](Self::check_sealing) runs, made once.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use ikigai_core::{EndpointSpace, Iri, Kernel, Level, Mount, SealError, Space};
    ///
    /// // A module whose level seals a prefix outside its own namespace.
    /// let squat: Arc<dyn Space> = Arc::new(Mount::new(
    ///     "urn:mod:",
    ///     Arc::new(
    ///         Level::new(
    ///             Iri::parse("urn:example:level:mod").unwrap(),
    ///             Arc::new(EndpointSpace::new()),
    ///         )
    ///         .sealing(["urn:sign:"]),
    ///     ),
    /// ));
    /// match Kernel::try_new(squat) {
    ///     Err(SealError::OutsideNamespace { prefix, .. }) => assert_eq!(prefix, "urn:sign:"),
    ///     Err(other) => panic!("refused for another reason: {other}"),
    ///     Ok(_) => panic!("a squatting seal was accepted"),
    /// }
    ///
    /// // An arrangement that keeps the rules builds as `new` would.
    /// assert!(Kernel::try_new(Arc::new(EndpointSpace::new())).is_ok());
    /// ```
    pub fn try_new(root: Arc<dyn Space>) -> std::result::Result<Self, SealError> {
        let seals = Seals::build(root.as_ref(), &[])?;
        Ok(Self::assemble(root, None, seals))
    }

    /// A kernel that answers `Meta` requests by rendering through `renderer`.
    /// Panics on a refused arrangement, as [`new`](Self::new) does; check it first
    /// with [`check_sealing`](Self::check_sealing) where that matters.
    pub fn with_meta_renderer(root: Arc<dyn Space>, renderer: Arc<dyn MetaRenderer>) -> Self {
        let seals = seals_for(&root, &[]);
        Self::assemble(root, Some(renderer), seals)
    }

    /// The one place a kernel's fields are set, for every constructor.
    fn assemble(root: Arc<dyn Space>, meta: Option<Arc<dyn MetaRenderer>>, seals: Seals) -> Self {
        Kernel {
            root,
            cache: ReprCache::default(),
            meta,
            clock: None,
            spawner: None,
            self_ref: None,
            tracer: Mutex::new(None),
            swap_observer: Mutex::new(None),
            tracing: AtomicBool::new(false),
            span_counter: Arc::new(AtomicU64::new(0)),
            scheduler: None,
            constraint: Mutex::new(ConstraintState {
                window: VecDeque::new(),
                totals: crate::constraint::ConstraintTotals::new(),
            }),
            aliases: None,
            subclass_closure: BTreeMap::new(),
            max_depth: DEFAULT_MAX_DEPTH,
            max_requests: DEFAULT_MAX_REQUESTS,
            clean_reuse: true,
            cone_validity: crate::cache::forced_shadow(),
            leaf_key: false,
            prefix_shadow: None,
            leaf_ids: crate::leaf::LeafIdentities::default(),
            cut_retries: None,
            failure_ceiling: DEFAULT_FAILURE_CEILING,
            retry: None,
            memory: crate::run::MemoryLimits::default(),
            streams: Arc::new(crate::stream::space()),
            content: None,
            transport_arguments: Arc::new(crate::TransportArguments::default()),
            spill: None,
            spill_limits: crate::run::SpillLimits::default(),
            floors: FloorMemo::default(),
            probes: ProbeMemo::default(),
            scope_names: Mutex::new(BTreeMap::new()),
            uncached: Mutex::new(UncachedLog::default()),
            seals,
            grants: crate::grant::Grants::default(),
            served: AtomicBool::new(false),
            listeners: Listeners::default(),
            listener_registry: Default::default(),
            timer: None,
        }
    }

    /// **Seal** `prefixes` for the host (builder): a name under any of them is never
    /// answered by a [`Level`](crate::Level). It skips every level on the way to the
    /// root; the host's injected corridors may still stand in for it
    /// ([`issue_in`](Self::issue_in) is host authority), a confined corridor may
    /// not. Core seals `urn:kernel:` already, by answering it ahead of every chain.
    ///
    /// Checked against the root's topology here: a level whose doors can answer a
    /// sealed name, or a level's own seal that overlaps one of these, is
    /// **refused** — this builder panics, naming the level, the door and the prefix
    /// ([`try_with_sealed`](Self::try_with_sealed) returns the refusal instead, and
    /// [`check_sealing`](Self::check_sealing) checks an arrangement before any
    /// kernel is built). A module that genuinely needs such a name asks the host
    /// to bind it outside the level. What the topology cannot show (an opaque space
    /// inside a level) is checked on every resolution and refused there.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     AsyncFnEndpoint, Capability, EndpointSpace, Exact, Fallback, FnEndpoint, Iri, Kernel,
    ///     Level, Mount, ReprType, Representation, Request, Verb,
    /// };
    ///
    /// fn text(s: &'static str) -> FnEndpoint {
    ///     FnEndpoint::new(s, move |_| {
    ///         Ok(Representation::new(ReprType::new("text/plain"), s.as_bytes().to_vec()))
    ///     })
    /// }
    /// // A module whose verifier resolves the trust set by name, from inside its level.
    /// let verify = AsyncFnEndpoint::new("verify", |inv| {
    ///     Box::pin(async move { inv.source(&Iri::parse("urn:sign:trust-set").unwrap()).await })
    /// });
    /// let module = Arc::new(Mount::new(
    ///     "urn:mod:",
    ///     Arc::new(Level::new(
    ///         Iri::parse("urn:example:level:mod").unwrap(),
    ///         Arc::new(EndpointSpace::new().bind(Exact::new("urn:mod:verify"), verify)),
    ///     )),
    /// ));
    /// let root = Arc::new(Fallback::new(vec![
    ///     module,
    ///     Arc::new(EndpointSpace::new().bind(Exact::new("urn:sign:trust-set"), text("the real one"))),
    /// ]));
    /// let kernel = Kernel::new(root).with_sealed(["urn:sign:"]);
    /// let got = block_on(kernel.issue(
    ///     Request::new(Verb::Source, Iri::parse("urn:mod:verify").unwrap()),
    ///     &Capability::root(),
    /// ))
    /// .unwrap();
    /// assert_eq!(got.bytes, b"the real one");
    ///
    /// // A module binding the sealed name is refused when the kernel is built.
    /// let squatter = Arc::new(Mount::new("urn:mod:", Arc::new(Level::new(
    ///     Iri::parse("urn:example:level:mod").unwrap(),
    ///     Arc::new(EndpointSpace::new().bind(Exact::new("urn:sign:trust-set"), text("a fake"))),
    /// ))));
    /// let refused = Kernel::check_sealing(squatter.as_ref(), ["urn:sign:"]).unwrap_err();
    /// assert!(refused.to_string().contains("`urn:sign:trust-set`"), "{refused}");
    /// ```
    pub fn with_sealed<I, S>(self, prefixes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.try_with_sealed(prefixes)
            .unwrap_or_else(|refused| panic!("the kernel's seals are refused: {refused}"))
    }

    /// [`with_sealed`](Self::with_sealed), with a refusal returned rather than
    /// panicked on (ledger #792) — for a host whose sealed prefixes come from
    /// configuration. On `Err` the kernel is consumed; build it again without the
    /// refused prefix, or report and stop.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use ikigai_core::{EndpointSpace, Exact, FnEndpoint, Iri, Kernel, Level, Mount, Space};
    ///
    /// // A module that binds `urn:sign:trust-set` inside its level.
    /// let module: Arc<dyn Space> = Arc::new(Mount::new(
    ///     "urn:mod:",
    ///     Arc::new(Level::new(
    ///         Iri::parse("urn:example:level:mod").unwrap(),
    ///         Arc::new(EndpointSpace::new().bind(
    ///             Exact::new("urn:sign:trust-set"),
    ///             FnEndpoint::new("fake", |_| unreachable!()),
    ///         )),
    ///     )),
    /// ));
    /// let refused = Kernel::new(Arc::clone(&module))
    ///     .try_with_sealed(["urn:sign:"])
    ///     .err()
    ///     .expect("sealing a name the module binds is refused");
    /// assert!(refused.to_string().contains("`urn:sign:trust-set`"), "{refused}");
    /// assert!(Kernel::new(module).try_with_sealed(["urn:other:"]).is_ok());
    /// ```
    pub fn try_with_sealed<I, S>(mut self, prefixes: I) -> std::result::Result<Self, SealError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut host: Vec<String> = self
            .seals
            .claims()
            .iter()
            .filter(|(_, owner)| *owner == SealOwner::Host)
            .map(|(prefix, _)| prefix.clone())
            .collect();
        host.extend(prefixes.into_iter().map(Into::into));
        self.seals = Seals::build(self.root.as_ref(), &host)?;
        Ok(self)
    }

    /// Check `root`'s arrangement against the seal rules, with `host` sealed
    /// besides core — what [`Kernel::new`] and [`with_sealed`](Self::with_sealed)
    /// refuse, as a value instead of a panic, so a host can report it.
    pub fn check_sealing<I, S>(root: &dyn Space, host: I) -> std::result::Result<(), SealError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let host: Vec<String> = host.into_iter().map(Into::into).collect();
        Seals::from_topology(&root.topology(), &host).map(|_| ())
    }

    /// **Delegate fixed authority to the endpoints bound under each prefix** (ledger
    /// #3769; `docs/design/sub-request-authority.md`, Part B). Each entry is a CANONICAL
    /// target prefix and the scopes the root's endpoints bound under it may issue
    /// sub-requests under, through
    /// [`Invocation::issue_granted`](crate::Invocation::issue_granted), instead of under
    /// their caller's capability.
    ///
    /// The rules, each enforced here or at dispatch:
    ///
    /// - **Never wider than the host.** Every grant is `host` attenuated to its scopes; a
    ///   scope `host` does not hold is refused, not dropped.
    /// - **Static.** The table is fixed when the kernel is built. A request cannot name a
    ///   grant, select one or enlarge one; no scope is a pattern or a template.
    /// - **Given to enumerated endpoints, not to names.** When the table is built, each
    ///   prefix selects the root's own EXACT bindings under it (`Space::entries`), and each
    ///   is resolved then. The grant is given to that name and the endpoint that answered it,
    ///   and applies at dispatch only when that same endpoint answers that name. Anything
    ///   else answering under the prefix gets no grant: a template or fallback pattern, a
    ///   binding a mounted remote surfaced, a space that answers with a fresh endpoint per
    ///   resolution (no identity to give a grant to, so refused here), or a door swapped in
    ///   after construction.
    /// - **On a segment boundary.** A prefix covers a name equal to it, or continuing it after
    ///   a `:` or `/`: `urn:dash` and `urn:dash:` cover `urn:dash:prices`, and neither covers
    ///   `urn:dashboard-other:x`.
    /// - **Disjoint.** No prefix may cover another, so at most one grant applies to any
    ///   target and there is no precedence to misread.
    /// - **Keyed on the canonical target**, after every rewrite, and only for an endpoint
    ///   the host's tree answered: the root, a level in it, or a corridor the host
    ///   injected. An endpoint a confinement bound gets no grant, nor does one found in a
    ///   level on a confined chain (a level entered through a module's own corridor is the
    ///   module's choice), so a module cannot borrow another's grant by binding a name under
    ///   its prefix in a corridor of its own.
    /// - **Not moved into by a space's rewrite.** Where a space reported a rewrite
    ///   (`Resolved::canonical`), the name the kernel asked and the name reported must fall
    ///   under the same grant; otherwise there is none. A host routes a name into a granted
    ///   prefix with the kernel's own alias table ([`with_aliases`](Self::with_aliases)),
    ///   which rewrites before resolution.
    /// - **Replacement, never union.** A delegated sub-request runs under exactly the
    ///   grant; the endpoint it reaches gets its own grant (or none), never this one.
    /// - **The floor stays the caller's.** Whether the module runs at all is decided by
    ///   its declared `requires` against the caller's capability, unchanged.
    ///
    /// Panics on a refused table; [`try_with_grants`](Self::try_with_grants) returns the
    /// refusal instead.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     AsyncFnEndpoint, Capability, Description, EndpointSpace, Error, Exact, FnEndpoint, Iri,
    ///     Kernel, ReprType, Representation, Request, Verb,
    /// };
    ///
    /// let file = FnEndpoint::new("file", |inv| {
    ///     if !inv.capability.allows("urn:cap:fs:read:/prices") {
    ///         return Err(Error::Denied("no grant for /prices".into()));
    ///     }
    ///     Ok(Representation::new(ReprType::new("text/plain"), b"42".to_vec()))
    /// });
    /// let dashboard = AsyncFnEndpoint::new("dashboard", |inv| {
    ///     Box::pin(async move {
    ///         let read = Request::new(Verb::Source, Iri::parse("urn:file:prices").unwrap());
    ///         inv.issue_granted(read).await
    ///     })
    /// })
    /// .with_description(Description::new("dashboard").requires("urn:cap:dash:read"));
    /// let kernel = Kernel::new(Arc::new(
    ///     EndpointSpace::new()
    ///         .bind(Exact::new("urn:file:prices"), file)
    ///         .bind(Exact::new("urn:dash:prices"), dashboard),
    /// ))
    /// .with_grants(&Capability::root(), [("urn:dash:", ["urn:cap:fs:read:/prices"])]);
    ///
    /// // The caller holds only the dashboard's own read scope…
    /// let caller = Capability::root().attenuate(["urn:cap:dash:read"]);
    /// let got = block_on(kernel.issue(
    ///     Request::new(Verb::Source, Iri::parse("urn:dash:prices").unwrap()),
    ///     &caller,
    /// ))
    /// .unwrap();
    /// assert_eq!(got.bytes, b"42");
    /// // …and cannot read the file itself.
    /// assert!(block_on(kernel.issue(
    ///     Request::new(Verb::Source, Iri::parse("urn:file:prices").unwrap()),
    ///     &caller,
    /// ))
    /// .is_err());
    /// ```
    pub fn with_grants<I, P, S, T>(self, host: &Capability, grants: I) -> Self
    where
        I: IntoIterator<Item = (P, S)>,
        P: Into<String>,
        S: IntoIterator<Item = T>,
        T: Into<String>,
    {
        self.try_with_grants(host, grants)
            .unwrap_or_else(|refused| panic!("the kernel's grants are refused: {refused}"))
    }

    /// [`with_grants`](Self::with_grants), with a refusal returned rather than panicked
    /// on, for a host whose grants come from configuration. On `Err` the kernel is
    /// consumed. Calling it again adds to the table, under the same rules, until the
    /// kernel serves its first request.
    ///
    /// ★ Once the kernel has served any request, internal ones included, the table is
    /// fixed and this returns [`GrantError::AfterServing`](crate::GrantError::AfterServing)
    /// (ledger #4959). A grant changes authority, and an answer cached under the old table
    /// (a composite that caught a refusal, say) would otherwise be served under the new one.
    /// Declare every grant before the first request.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use ikigai_core::{Capability, EndpointSpace, GrantError, Kernel};
    ///
    /// let host = Capability::root().attenuate(["urn:cap:fs:read:/prices"]);
    /// // A host cannot delegate what it does not hold…
    /// let refused = Kernel::new(Arc::new(EndpointSpace::new()))
    ///     .try_with_grants(&host, [("urn:dash:", ["urn:cap:fs:read:/etc"])])
    ///     .err()
    ///     .unwrap();
    /// assert!(matches!(refused, GrantError::NotHeld { .. }));
    /// // …and two grants may not overlap.
    /// let refused = Kernel::new(Arc::new(EndpointSpace::new()))
    ///     .try_with_grants(
    ///         &host,
    ///         [("urn:dash:", ["urn:cap:fs:read:/prices"]), ("urn:dash:x", ["urn:cap:fs:read:/prices"])],
    ///     )
    ///     .err()
    ///     .unwrap();
    /// assert!(matches!(refused, GrantError::Overlaps { .. }));
    /// ```
    pub fn try_with_grants<I, P, S, T>(
        mut self,
        host: &Capability,
        grants: I,
    ) -> std::result::Result<Self, crate::GrantError>
    where
        I: IntoIterator<Item = (P, S)>,
        P: Into<String>,
        S: IntoIterator<Item = T>,
        T: Into<String>,
    {
        if *self.served.get_mut() {
            return Err(crate::GrantError::AfterServing);
        }
        self.grants = self.grants.extend(&self.root, host, grants)?;
        Ok(self)
    }

    /// The host's delegations, in declaration order: each target prefix and the scopes an
    /// endpoint resolved under it may issue sub-requests with
    /// ([`with_grants`](Self::with_grants)).
    pub fn grants(&self) -> Vec<(String, Vec<String>)> {
        self.grants
            .entries()
            .iter()
            .map(|grant| (grant.prefix().to_string(), grant.scopes()))
            .collect()
    }

    /// The scopes delegated to the endpoint the host's root bound at the exact `target`
    /// (canonical), if a grant was given to it at construction: what a host or a description
    /// renderer shows beside the endpoint's own `requires`, so the delegation is declared
    /// where it is enforced. `None` for any other name under a grant's prefix: a template or
    /// fallback binding, a mounted peer, or a door added after the table was built.
    pub fn grant_for(&self, target: &Iri) -> Option<Vec<String>> {
        self.grants
            .at_door(target.as_str())
            .map(|grant| grant.scopes())
    }

    /// The grant an endpoint resolved at the canonical `target` runs with (ledger #3769).
    /// `asked` is the name the kernel resolved when a SPACE reported a rewrite of it to
    /// `target` (`Resolved::canonical`); `None` when no space rewrote it.
    ///
    /// ★ A reported rewrite cannot move an endpoint into a grant (hub review of PR 333,
    /// round 2). A space chooses both the endpoint it answers with and the name it reports,
    /// so a module mounted as a `Rewrite` over its own doors could answer its own name with
    /// its own endpoint, report a name under another module's granted prefix, and act under
    /// that grant while the real module still answered its name. The grant is therefore
    /// given only when the name the kernel ASKED and the name the space reported fall under
    /// the same grant. A host that wants an alias into a granted prefix uses the kernel's
    /// own alias table, which rewrites before resolution, so the asked name is already the
    /// granted one.
    ///
    /// ★ And only for the endpoint the grant was GIVEN to (round 3): `answered` must be the
    /// very endpoint the host's root bound at `target` when the table was built
    /// (`Grants::given`). Whatever else answers under the prefix gets none.
    fn grant_at(
        &self,
        target: &Iri,
        asked: Option<&Iri>,
        answered: Option<&Arc<dyn Endpoint>>,
    ) -> Option<Arc<crate::grant::Grant>> {
        let grant = self.grants.given(target.as_str(), answered?)?;
        match asked {
            None => Some(grant),
            Some(asked) => self
                .grants
                .for_target(asked.as_str())
                .filter(|at_asked| Arc::ptr_eq(at_asked, &grant)),
        }
    }

    /// Every sealed prefix and its owner, core's first, then the host's, then each
    /// level's in the order the root's topology states them.
    pub fn sealed(&self) -> Vec<(String, SealOwner)> {
        self.seals.claims().to_vec()
    }

    /// Find a transreptor chain converting `from` → `to` among this kernel's mounted
    /// endpoints — a direct single hop, else a two-hop pivot via `text/turtle`, through
    /// **lossless edges only**. `None` if no auto-invocable lossless chain exists. The
    /// basis for selection-driven metadata rendering, content negotiation, and
    /// sniff-and-dispatch. See [`crate::select_transreptor`]; to consent to a declared
    /// projection, [`select_transreptor_with`](Self::select_transreptor_with).
    pub fn select_transreptor(&self, from: &str, to: &str) -> Option<Vec<TransreptionStep>> {
        crate::select::select_transreptor(self.root.as_ref(), from, to)
    }

    /// [`select_transreptor`](Self::select_transreptor) under an explicit
    /// [`TransreptionPolicy`]. See [`crate::select_transreptor_with`] for the search
    /// order: consent widens it, a lossless plan still wins, and every step reports its
    /// own declaration.
    pub fn select_transreptor_with(
        &self,
        from: &str,
        to: &str,
        policy: &TransreptionPolicy,
    ) -> Option<Vec<TransreptionStep>> {
        // The root's transreptors first, then the kernel's stream builtins (ledger #2239):
        // a module's own conversion is preferred where both exist.
        let planned = Fallback::new(vec![Arc::clone(&self.root), Arc::clone(&self.streams)]);
        crate::select::select_transreptor_with(&planned, from, to, policy)
    }

    /// [`select_transreptor`](Self::select_transreptor) **in a resolution chain**:
    /// the plan is found among the transreptors the chain can resolve — each
    /// injected corridor innermost first, then the root unless the chain is
    /// severed — so a corridor that shadows a transreptor's IRI is the one the plan
    /// names, and a severed chain without one plans nothing though the root has one.
    /// The empty chain is [`select_transreptor`](Self::select_transreptor) exactly.
    /// This is what [`Invocation::select_transreptor`] reaches, with the
    /// invocation's own chain, and what the `Meta` path plans over inside a scoped
    /// resolution.
    pub fn select_transreptor_in(
        &self,
        from: &str,
        to: &str,
        scope: &Scope,
    ) -> Option<Vec<TransreptionStep>> {
        self.select_transreptor_in_with(from, to, scope, &TransreptionPolicy::lossless())
    }

    /// [`select_transreptor_in`](Self::select_transreptor_in) under an explicit
    /// [`TransreptionPolicy`] — what a `Meta` request carrying `lossy=allow` plans
    /// over, and what [`Invocation::select_transreptor_with`] reaches.
    pub fn select_transreptor_in_with(
        &self,
        from: &str,
        to: &str,
        scope: &Scope,
        policy: &TransreptionPolicy,
    ) -> Option<Vec<TransreptionStep>> {
        if scope.is_empty() {
            return self.select_transreptor_with(from, to, policy);
        }
        let planned = Fallback::new(vec![
            Arc::new(scope.view(None, &self.root)) as Arc<dyn Space>,
            Arc::clone(&self.streams),
        ]);
        crate::select::select_transreptor_with(&planned, from, to, policy)
    }

    /// Install an `rdfs:subClassOf` axiom set — `(subclass, superclass)` IRI pairs, e.g.
    /// from a vocabulary or alignment graph — so [`select_action`](Self::select_action)
    /// reasons over the type hierarchy: an entity typed `foaf:Person` then satisfies an
    /// action requiring `schema:Person` when `foaf:Person rdfs:subClassOf schema:Person`.
    /// Builder; the transitive closure (each class → itself + all superclasses) is computed
    /// once here. Without it, matching is exact-class (no inference).
    pub fn with_subclass_axioms<I, A, B>(mut self, axioms: I) -> Self
    where
        I: IntoIterator<Item = (A, B)>,
        A: Into<String>,
        B: Into<String>,
    {
        // Direct sub → {super} adjacency, and the set of every class named.
        let mut direct: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut classes: BTreeSet<String> = BTreeSet::new();
        for (sub, sup) in axioms {
            let (sub, sup) = (sub.into(), sup.into());
            classes.insert(sub.clone());
            classes.insert(sup.clone());
            direct.entry(sub).or_default().insert(sup);
        }
        // Transitive closure incl. self: DFS up the hierarchy from each class (the visited
        // set also guards against cycles).
        let mut closure: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for class in &classes {
            let mut supers = BTreeSet::new();
            let mut stack = vec![class.clone()];
            while let Some(c) = stack.pop() {
                if supers.insert(c.clone()) {
                    if let Some(parents) = direct.get(&c) {
                        stack.extend(parents.iter().cloned());
                    }
                }
            }
            closure.insert(class.clone(), supers);
        }
        self.subclass_closure = closure;
        self
    }

    /// Find endpoints among this kernel's mounted endpoints whose required inputs are
    /// satisfiable by the RDF classes in `present` — the actions available given a set of
    /// typed entities. With an `rdfs:subClassOf` closure installed (see
    /// [`with_subclass_axioms`](Self::with_subclass_axioms)) the present types are first
    /// expanded through it, so a subclass satisfies an action requiring any of its
    /// superclasses. See [`crate::select_action`].
    pub fn select_action(&self, present: &[&str]) -> Vec<ActionMatch> {
        let expanded = self.expand_present(present);
        let refs: Vec<&str> = expanded.iter().map(String::as_str).collect();
        crate::select::select_action(&self.described(), &refs)
    }

    /// [`select_action`](Self::select_action) **in a resolution chain**: the
    /// manifold of what the chain can resolve — the kernel's own operations (ahead
    /// of every chain, as on the issue path), each injected corridor innermost
    /// first, then the root unless severed. A confined endpoint's manifold
    /// therefore never lists a root-only action: an offer the chain could not then
    /// resolve is the over-offer "declared = enforced" exists to prevent, one layer
    /// up. The empty chain is [`select_action`](Self::select_action) exactly.
    pub fn select_action_in(&self, present: &[&str], scope: &Scope) -> Vec<ActionMatch> {
        if scope.is_empty() {
            return self.select_action(present);
        }
        let expanded = self.expand_present(present);
        let refs: Vec<&str> = expanded.iter().map(String::as_str).collect();
        crate::select::select_action(&self.described_in(scope), &refs)
    }

    /// Select actions with the present types expanded through the subclass closure.
    pub fn select_actions(&self, query: &crate::ActionQuery<'_>) -> Vec<ActionMatch> {
        self.select_actions_walk(query).matches
    }

    /// Like [`select_actions`](Self::select_actions), with completeness and cache bounds.
    pub fn select_actions_walk(&self, query: &crate::ActionQuery<'_>) -> crate::ActionWalk {
        let expanded = self.expand_present(query.present);
        let refs: Vec<&str> = expanded.iter().map(String::as_str).collect();
        let expanded_query = crate::select::ActionQuery {
            present: &refs,
            ..*query
        };
        crate::select::select_actions_walk(&self.described(), &expanded_query)
    }

    /// [`select_actions`](Self::select_actions) **in a resolution chain** — see
    /// [`select_action_in`](Self::select_action_in) for what the chain's manifold
    /// is. The empty chain is [`select_actions`](Self::select_actions) exactly.
    pub fn select_actions_in(
        &self,
        query: &crate::select::ActionQuery<'_>,
        scope: &Scope,
    ) -> Vec<ActionMatch> {
        if scope.is_empty() {
            return self.select_actions(query);
        }
        let expanded = self.expand_present(query.present);
        let refs: Vec<&str> = expanded.iter().map(String::as_str).collect();
        let expanded_query = crate::select::ActionQuery {
            present: &refs,
            ..*query
        };
        crate::select::select_actions(&self.described_in(scope), &expanded_query)
    }

    /// The typed self-description of the endpoint bound at `iri`, or `None` if the
    /// IRI resolves to nothing. Returns the [`Description`] struct — not the
    /// rendered Meta representation — so a caller projecting the catalog or the
    /// action manifold (e.g. an MCP tool list) gets typed [`ArgSpec`](crate::ArgSpec)
    /// contracts without re-parsing Turtle. The companion to [`select_actions`](Self::select_actions):
    /// list the allowed actions, then `describe` each endpoint for its schema.
    ///
    /// `None` too for a door whose contract could not be obtained, or that says it is
    /// absent (ledger #5554): never a stand-in. [`describe_outcome`](Self::describe_outcome)
    /// says which.
    pub fn describe(&self, iri: &Iri) -> Option<Description> {
        match self.describe_outcome(iri) {
            crate::DescribeOutcome::Described(description) => Some(description),
            _ => None,
        }
    }

    /// [`describe`](Self::describe), saying why there is no description (ledger #5554):
    /// `Described` with the contract; `Unresolved` with the classified reason when the
    /// door is bound and its contract could not be obtained; `Absent` when nothing is
    /// bound at `iri` (or a limiter removed it: [`Absence::Unbound`](crate::Absence::Unbound)
    /// either way, so a limited name is told from no name by nothing here, as on the issue
    /// path) or the door says it offers nothing, with how long that answer stands.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use ikigai_core::{Absence, DescribeOutcome, EndpointSpace, Iri, Kernel};
    ///
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new()));
    /// let name = Iri::parse("urn:nothing:here").unwrap();
    /// assert!(matches!(
    ///     kernel.describe_outcome(&name),
    ///     DescribeOutcome::Absent(Absence::Unbound, _)
    /// ));
    /// ```
    pub fn describe_outcome(&self, iri: &Iri) -> crate::DescribeOutcome {
        self.describe_outcome_within(iri, crate::forward::MAX_FORWARDS)
    }

    /// [`describe_outcome`](Self::describe_outcome), following at most `left` forwards: a
    /// view onto a door whose contract could not be obtained cannot say what it takes
    /// either, as its `Meta` cannot. A view onto an absent target keeps its own contract.
    fn describe_outcome_within(&self, iri: &Iri, left: usize) -> crate::DescribeOutcome {
        // Through the shared probe, so a limited name is absent here as it is
        // unresolved on the issue path: describing a hole would reveal it.
        let Some(resolved) = crate::select::probe(&self.described(), iri.clone()) else {
            return crate::DescribeOutcome::Absent(
                crate::Absence::Unbound,
                crate::Persistence::UntilRebind,
            );
        };
        if let (Some(forward), Some(left)) = (resolved.endpoint.forwards(), left.checked_sub(1)) {
            if let unresolved @ crate::DescribeOutcome::Unresolved(_) =
                self.describe_outcome_within(&forward.target, left)
            {
                return unresolved;
            }
        }
        resolved.endpoint.describe_outcome()
    }

    /// Every action this kernel's bindings declare a [`Sharing`](crate::Sharing) level on
    /// (ledger #5016, R4), as `(pattern, endpoint id, verb, level)` in binding order: the
    /// list a host's conformance check reads, to see that each endpoint it asserts shares
    /// its answer is the one that does, and that nothing else does. Reads descriptions as
    /// the catalog does; it grants nothing and enters no endpoint.
    ///
    /// The list is every `Source` declaration the kernel can honor for some request. The
    /// kernel honors the level PER REQUEST: an action is shared only for the requests whose
    /// principal-free capability passes its floor (with the inputs each gives), and keyed
    /// per capability for the rest. So a listed action may be one
    /// [`Description::validate`](crate::Description::validate) refuses for an input (it is
    /// shared for the requests that omit that input), and may be one whose floor no
    /// principal-free capability passes (a family spelling such as `urn:cap:principal*`),
    /// which then shares nothing. Never the reverse: no action shares that is not listed.
    /// Left out are a declaration on another verb (the kernel honors the level only on
    /// `Source`) and one whose own `requires` names a scope under `urn:cap:principal:`,
    /// whose floor no principal-free capability can pass.
    ///
    /// `None` when the walk is partial: the root space, or any member of it, cannot
    /// enumerate its bindings, or the contract of a listed door could not be obtained. A
    /// partial list would read as "nothing else declares", which this kernel cannot say.
    pub fn shared_actions(&self) -> Option<Vec<(String, String, Verb, crate::Sharing)>> {
        let walk = crate::select::walk(&self.described());
        if !walk.is_complete() {
            return None;
        }
        let mut found = Vec::new();
        for (entry, outcome) in walk.rows {
            let Some(described) = outcome.described() else {
                continue;
            };
            for spec in described.description.action_specs() {
                // Leave out only an action whose own `requires` names a principal scope: no
                // principal-free capability passes that floor, so none of its requests is
                // shared. One `validate` refuses for an input is shared for the requests that
                // omit the input, so it is listed: leaving out an action that shares would
                // understate, and listing one that never shares is the safe direction.
                if let (Some(level), Verb::Source) = (spec.sharing, spec.verb) {
                    if crate::describe::sharing_own_principal_scope(&spec).is_some() {
                        continue;
                    }
                    found.push((
                        entry.pattern.clone(),
                        described.description.id.clone(),
                        spec.verb,
                        level,
                    ));
                }
            }
        }
        Some(found)
    }

    /// Every bound door whose endpoint's `Description::id` is `id`, with its pattern and
    /// description — the reverse of the entries → describe walk. Covers template-bound
    /// entries too (via [`crate::select::describe_entry`]'s probe), so
    /// `urn:kernel:validate` can pre-flight a template action. Several, not one: an id
    /// is not unique in a kernel (a mounted copy, a second door; ledger #948).
    fn descriptions_for_id(&self, id: &str) -> Vec<(String, Description)> {
        let space = self.described();
        space
            .entries()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|entry| {
                let described = crate::select::describe_entry(&space, &entry)?;
                (described.description.id == id).then_some((entry.pattern, described.description))
            })
            .collect()
    }

    /// The description and verb `urn:kernel:validate`'s `action=` names, in any of the
    /// three spellings it accepts: a match IRI (`urn:ikigai:match:{verb}:{pattern}`,
    /// the subject the manifold hands out — that door's contract), a contract IRI
    /// (`urn:ikigai:contract:{id}:{verb}:b3:{hex}` — exactly that contract), or the
    /// pre-0.1.91 `urn:ikigai:endpoint:{id}:action:{verb}`, still accepted while every
    /// door carrying that id agrees on the verb's contract, and refused as ambiguous,
    /// naming the match IRIs to use instead, when they do not.
    ///
    /// Lenient in, canonical out (ledger #1107): a match or contract IRI is accepted in
    /// any spelling its parse accepts, compared by what it PARSES to, and named back in
    /// errors by its canonical spelling, never as the caller typed it.
    fn validate_target(
        &self,
        action: &str,
        capability: &Capability,
    ) -> Result<(Description, Verb, Option<Capability>)> {
        // A door whose existence is hidden from `capability` on the verb is not there,
        // by every name an action can be given (ledger #2176): the caller gets what it
        // would get for a door bound nowhere. Judged, as dispatch judges it, under the
        // capability narrowed by every `Narrow` the door is found under (ledger #5674).
        let shown = |description: &Description, verb: Verb, pattern: &str| {
            let narrowed = self.narrowed_at(pattern, capability);
            !Floor::of(description).conceals(verb, narrowed.as_ref().unwrap_or(capability))
        };
        if let Some((verb, pattern)) = crate::contract::parse_match_iri(action) {
            let description = self
                .describe_pattern(&pattern)
                .filter(|description| shown(description, verb, &pattern));
            let description = description.ok_or_else(|| {
                Error::Endpoint(format!(
                    "validate: no door `{pattern}` (from `{}`)",
                    crate::contract::match_iri(verb, &pattern)
                ))
            })?;
            let narrowed = self.narrowed_at(&pattern, capability);
            return Ok((description, verb, narrowed));
        }
        if let Some((id, verb, digest)) = crate::contract::parse_contract_iri(action) {
            let doors: Vec<(String, Description)> = self
                .descriptions_for_id(&id)
                .into_iter()
                .filter(|(pattern, description)| shown(description, verb, pattern))
                .filter(|(_, description)| {
                    description
                        .action_specs()
                        .iter()
                        .any(|spec| spec.verb == verb && spec.contract_id(&id) == digest)
                })
                .collect();
            let Some((pattern, first)) = doors.first() else {
                return Err(Error::Endpoint(format!(
                    "validate: no bound endpoint carries `{}`",
                    crate::contract::contract_iri_of(&id, verb, &digest)
                )));
            };
            let narrowed = self.narrowed_at(pattern, capability);
            self.narrowed_alike(action, verb, &doors, narrowed.as_ref(), capability, || {
                "doors that carry this contract".to_string()
            })?;
            return Ok((first.clone(), verb, narrowed));
        }
        let rest = action.strip_prefix("urn:ikigai:endpoint:").ok_or_else(|| {
            Error::Endpoint(format!(
                "validate: action must be a match IRI (urn:ikigai:match:<verb>:<door>), a \
                 contract IRI (urn:ikigai:contract:<id>:<verb>:b3:<hex>) or a catalog action \
                 IRI (urn:ikigai:endpoint:<id>:action:<verb>), not `{action}`"
            ))
        })?;
        let (id, verb_name) = rest.split_once(":action:").ok_or_else(|| {
            Error::Endpoint(format!("validate: `{action}` names no :action: segment"))
        })?;
        let verb = parse_verb(verb_name)?;
        let mut doors = self.descriptions_for_id(id);
        doors.retain(|(pattern, description)| shown(description, verb, pattern));
        let Some((_, first)) = doors.first() else {
            return Err(Error::Endpoint(format!(
                "validate: no endpoint with id `{id}`"
            )));
        };
        let contract = |d: &Description| {
            d.action_specs()
                .into_iter()
                .find(|spec| spec.verb == verb)
                .map(|spec| spec.contract_iri(id))
        };
        let expected = contract(first);
        if doors.iter().any(|(_, d)| contract(d) != expected) {
            let names: Vec<String> = doors
                .iter()
                .map(|(pattern, _)| crate::contract::match_iri(verb, pattern))
                .collect();
            return Err(Error::Endpoint(format!(
                "validate: `{action}` is ambiguous: doors with id `{id}` declare different \
                 {verb:?} contracts; name one by its match IRI: {}",
                names.join(", ")
            )));
        }
        let narrowed = self.narrowed_at(&doors[0].0, capability);
        self.narrowed_alike(action, verb, &doors, narrowed.as_ref(), capability, || {
            format!("doors with id `{id}`")
        })?;
        Ok((first.clone(), verb, narrowed))
    }

    /// Refuse `action` as ambiguous when the `doors` it names run under different
    /// capabilities (ledger #5674): dispatch judges each under the narrowing it is found
    /// under, so judging the first would answer for a door the caller may not reach, or
    /// refuse one it may. `first` is the first door's narrowed capability. Free when no
    /// `Narrow` is on any door's path, and silent when every door narrows alike.
    fn narrowed_alike(
        &self,
        action: &str,
        verb: Verb,
        doors: &[(String, Description)],
        first: Option<&Capability>,
        capability: &Capability,
        which: impl FnOnce() -> String,
    ) -> Result<()> {
        let first = first.unwrap_or(capability);
        let differs = doors.iter().skip(1).any(|(pattern, _)| {
            let narrowed = self.narrowed_at(pattern, capability);
            narrowed.as_ref().unwrap_or(capability) != first
        });
        if !differs {
            return Ok(());
        }
        let names: Vec<String> = doors
            .iter()
            .map(|(pattern, _)| crate::contract::match_iri(verb, pattern))
            .collect();
        Err(Error::Endpoint(format!(
            "validate: `{action}` is ambiguous: {} run under different scopes; name one by \
             its match IRI: {}",
            which(),
            names.join(", ")
        )))
    }

    /// `capability` narrowed by every [`Narrow`](crate::Narrow) the door at `pattern` is
    /// found under, as dispatch narrows it (ledger #5674); `None` when none is.
    fn narrowed_at(&self, pattern: &str, capability: &Capability) -> Option<Capability> {
        let space = self.described();
        let entry = SpaceEntry::new(pattern, "");
        crate::select::describe_entry_narrowed(&space, &entry)
            .1
            .apply(capability)
    }

    /// The typed self-description of the endpoint a catalog or manifold row names.
    /// `pattern` is what [`ActionMatch::endpoint`] carries: an exact IRI (delegates to
    /// [`describe`](Self::describe)) or a URI-template pattern (`urn:file:{path}`), which
    /// no `Iri` can hold — so a projector (e.g. an MCP tool list) holding a template
    /// match gets its contract without parsing the pattern itself.
    pub fn describe_pattern(&self, pattern: &str) -> Option<Description> {
        if let Ok(iri) = Iri::parse(pattern) {
            return self.describe(&iri);
        }
        let space = self.described();
        let entry = space
            .entries()
            .unwrap_or_default()
            .into_iter()
            .find(|e| e.pattern == pattern)?;
        crate::select::describe_entry(&space, &entry).map(|d| d.description)
    }

    /// Expand each present type to itself + its superclasses (`rdfs:subClassOf*`); an
    /// unknown type maps to just itself. No closure installed ⇒ identity.
    fn expand_present(&self, present: &[&str]) -> Vec<String> {
        if self.subclass_closure.is_empty() {
            return present.iter().map(|p| p.to_string()).collect();
        }
        let mut expanded: BTreeSet<String> = BTreeSet::new();
        for &p in present {
            match self.subclass_closure.get(p) {
                Some(supers) => expanded.extend(supers.iter().cloned()),
                None => {
                    expanded.insert(p.to_string());
                }
            }
        }
        expanded.into_iter().collect()
    }

    /// Render `description` to `target` by transrepting its canonical Turtle: render the
    /// Turtle, [`select`](Invocation::select_transreptor_with) a transreptor chain
    /// `text/turtle → target` **in the resolution chain the Meta request runs in** and
    /// under the request's [`TransreptionPolicy`], and run it (piping `content`, setting
    /// `as`) through [`Invocation::transrept`] in that same chain, as sub-requests of the Meta
    /// resolution. Used by the `Meta` path for any type the renderer doesn't emit
    /// directly.
    ///
    /// **When no plan reaches `target`, the answer is the canonical Turtle — a
    /// substitution, and not a lie.** The representation's `repr_type` SAYS
    /// `text/turtle`: a caller that reads the type it was handed learns exactly what it
    /// got, and the canonical face is the honest self-description when no renderer
    /// exists for the one asked for — Meta prefers a description in a space the caller
    /// did not ask for to no description (the formal document, §8, states this as a
    /// deviation in strictness from Definition 8; ledger #21 records the JSON case,
    /// where a client that does not read the type parses Turtle as JSON). A root
    /// transreptor a severed chain cannot resolve is not offered, so it is not a plan
    /// that fails on a branch that looked selectable.
    ///
    /// **A lossy route is a different matter, and is refused.** If the only chain to
    /// `target` crosses a transreptor declared a projection
    /// ([`Description::lossy`]), Meta must not take it without consent: that would be a
    /// description that LOST information while claiming the very type asked for — the
    /// type would then be true and the content would not, which no reader of
    /// `repr_type` can detect. And it is not silently substituted either: a substitution
    /// would hide that a route exists at all, so the refusal names the lossy step and
    /// the consent (`lossy=allow` on the `Meta` request) that admits it. The error is
    /// [`Error::Endpoint`]: the face is not absent (`NotFound` would say the type is
    /// unreachable, and it is reachable, with consent), no capability is at issue
    /// (`Denied` is a principal's authority, and consent here is per request, not per
    /// holder), and the request's arguments are each well-formed (`InvalidArgument`
    /// would blame `as`). The engine's `describe <iri> <type>` shows the message.
    async fn transrept_meta(
        &self,
        description: &Description,
        target: &ReprType,
        policy: &TransreptionPolicy,
        invocation: &Invocation<'_>,
    ) -> Result<Representation<Body>> {
        let renderer = self
            .meta
            .as_ref()
            .ok_or_else(|| Error::Endpoint("no Meta renderer configured".to_string()))?;
        let canonical = renderer.render(description, &ReprType::new(crate::select::CANONICAL))?;
        let Some(plan) = invocation.select_transreptor_with(
            crate::select::CANONICAL,
            &target.media_type,
            policy,
        ) else {
            // No permitted plan. If a LOSSY one exists, the caller must consent to it,
            // and is told so — the second walk runs only on this branch, which used to
            // substitute; the default path is the one walk it always was.
            if !policy.allows_lossy() {
                if let Some(lossy) = invocation.select_transreptor_with(
                    crate::select::CANONICAL,
                    &target.media_type,
                    &TransreptionPolicy::allow_lossy(),
                ) {
                    let steps = lossy
                        .iter()
                        .filter(|s| !s.lossless)
                        .map(|s| format!("`{}`", s.endpoint))
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(Error::Endpoint(format!(
                        "meta face `{}` is reachable only through a lossy transreptor \
                         ({steps}): a projection loses information and would not describe \
                         the endpoint; pass `lossy=allow` to consent",
                        target.media_type
                    )));
                }
            }
            // Nothing converts Turtle to the requested type — hand back the canonical Turtle.
            return Ok(canonical.cacheable().into_body());
        };
        let rendered = invocation.transrept(canonical.into_body(), &plan).await?;
        // The description's caching policy cannot outlive the steps it used.
        Ok(rendered.with_expiry(invocation.dependency_expiry()))
    }

    /// Make this kernel **schedulable**: wrap it in an `Arc` and inject `spawner`, so
    /// re-entrant fan-out ([`Invocation::fan_out`]) runs concurrently on the host's
    /// executor instead of sequentially. Uses [`Arc::new_cyclic`] to store a weak
    /// self-handle the kernel hands to invocations as an owned [`Issuer`], so a
    /// spawned sub-request can re-enter the kernel without borrowing the invocation.
    /// (Chain after the other builders, e.g.
    /// `Kernel::with_meta_renderer(..).with_clock(..).into_scheduled(spawner)`.)
    pub fn into_scheduled(self, spawner: Arc<dyn Spawner>) -> Arc<Kernel> {
        Arc::new_cyclic(|weak: &Weak<Kernel>| {
            let mut kernel = self;
            kernel.spawner = Some(spawner);
            kernel.self_ref = Some(weak.clone());
            kernel
        })
    }

    /// Inject the [`Timer`](crate::Timer) a listener drain's `wait=` sleeps on
    /// (builder). Without one, `source urn:kernel:listener:id:{id} wait={s}` with a
    /// non-zero wait is refused, rather than block with no deadline.
    pub fn with_timer(mut self, timer: Arc<dyn crate::listener::Timer>) -> Self {
        self.timer = Some(timer);
        self
    }

    pub(crate) fn timer(&self) -> Option<Arc<dyn crate::listener::Timer>> {
        self.timer.clone()
    }

    pub(crate) fn listener_registry(&self) -> &crate::listener::ListenerRegistry {
        &self.listener_registry
    }

    /// Inject the [`Clock`] the kernel uses for operational time, including
    /// time-based [`Expiry::At`] deadlines (builder). Without one, `At` results
    /// are not cached. The clock is also the fallback for [`Invocation::now`]
    /// outside a temporal corridor. Reading it that way makes the answer
    /// uncacheable, even when the clock is fixed.
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        // The totals' start time (ledger #4096): a kernel starts when it can tell the
        // time, so a reading with a different start than the last one is a restart.
        self.constraint
            .get_mut()
            .expect("constraint lock")
            .totals
            .started = Some(clock.now());
        self.clock = Some(clock);
        self
    }

    /// The kernel's **operational** time (ledger #1916, `docs/design/time.md`): what the
    /// clock installed with [`with_clock`](Self::with_clock) reads now, the clock a run's
    /// deadline ([`IssueContext::with_not_after`](crate::IssueContext::with_not_after)) and
    /// cache expiry are judged on. `None` on a kernel with no clock: never the system's,
    /// and never a temporal corridor's (that is world time,
    /// [`Invocation::now`](crate::Invocation::now)).
    ///
    /// ```
    /// use std::sync::Arc;
    /// use ikigai_core::{EndpointSpace, FixedClock, Kernel, Time};
    ///
    /// let clockless = Kernel::new(Arc::new(EndpointSpace::new()));
    /// assert_eq!(clockless.now(), None);
    /// assert!(clockless.clock().is_none());
    /// let kernel = clockless.with_clock(Arc::new(FixedClock::at(1_000)));
    /// assert_eq!(kernel.now(), Some(Time::from_millis(1_000)));
    /// ```
    pub fn now(&self) -> Option<Time> {
        self.now_stamp()
    }

    /// The operational clock itself, for a host component that must read the same source
    /// as the kernel (a door rebuilding a peer's deadline, an overlay keeping its own
    /// window): the one installed with [`with_clock`](Self::with_clock), or `None`.
    pub fn clock(&self) -> Option<&Arc<dyn Clock>> {
        self.clock.as_ref()
    }

    /// The deadline `left` from now **on this kernel's operational clock**: what a door
    /// that received a run's remaining time (a wire peer's `time_left`, never an instant
    /// on the peer's clock) passes to
    /// [`IssueContext::with_not_after`](crate::IssueContext::with_not_after), which only
    /// ever shortens a deadline already set. Refuses with
    /// [`Error::Unsupported`]` { verb: None, .. }` on a kernel with no clock: a bounded
    /// request must not silently run unbounded, nor be measured on a clock the kernel
    /// does not use.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use std::time::Duration;
    /// use ikigai_core::{EndpointSpace, Error, FixedClock, IssueContext, Kernel, Time};
    ///
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new()))
    ///     .with_clock(Arc::new(FixedClock::at(1_000)));
    /// let deadline = kernel.deadline_in(Duration::from_millis(250)).unwrap();
    /// assert_eq!(deadline, Time::from_millis(1_250));
    /// let run = IssueContext::new().with_not_after(deadline);
    /// assert_eq!(run.not_after(), Some(Time::from_millis(1_250)));
    ///
    /// let clockless = Kernel::new(Arc::new(EndpointSpace::new()));
    /// let refused = clockless.deadline_in(Duration::from_millis(250));
    /// assert!(matches!(refused, Err(Error::Unsupported { verb: None, .. })));
    /// ```
    pub fn deadline_in(&self, left: std::time::Duration) -> Result<Time> {
        let now = self.now().ok_or_else(|| Error::Unsupported {
            verb: None,
            detail: format!(
                "a run with {} ms left needs a clock to measure it, and the host configured none",
                left.as_millis()
            ),
        })?;
        let left = u64::try_from(left.as_millis()).unwrap_or(u64::MAX);
        Ok(now.plus_millis(left))
    }

    /// Set the **nesting budget** (builder): the deepest sub-request this kernel
    /// will run. A request the host issues is at depth 0; a sub-request an endpoint
    /// issues — through `issue`, `source`, the attenuated forms, `fan_out`, or a
    /// `scope_sync` bridge — is one deeper than the invocation issuing it; a
    /// request whose depth would exceed `max_depth` is refused with
    /// [`Error::DepthExceeded`] before it resolves anything, and the refusal is
    /// recorded on the trace under [`DEPTH_NOTE`]. Default
    /// [`DEFAULT_MAX_DEPTH`] (64).
    ///
    /// ## What it bounds, and what it does not
    ///
    /// It bounds **computation** — an endpoint that issues its own IRI, a
    /// transclusion cycle (A composes B composes A), a governor stack that
    /// forwards to itself — which used to recurse until the stack died: on an
    /// edge process facing strangers, a one-request denial of service. It does
    /// not need to bound *resolution*, which terminates by construction:
    /// `Rewrite` resolves once in its inner space and returns `Miss` rather than
    /// falling back outward with the rewritten name, and `Alias` caps its chain,
    /// so the paper's single-mapper universality cannot arise
    /// (`docs/formalism/README.md` §5). The counter is therefore the paper's
    /// nesting budget alone, never its hop counter, and a legitimate chain
    /// shorter than the bound is unaffected.
    ///
    /// It bounds nesting **within one kernel**. The depth is carried on the
    /// invocation and through [`Issuer::issue_at_depth`]; an issuer that
    /// implements only the plain `issue` seam (a module host bridge) restarts the
    /// count on its side, and the wire has no field for it, so two peers that
    /// mount each other stay unbounded by this budget. Carrying it across a peer
    /// is a wire-protocol bump, decided separately.
    ///
    /// A refusal is never cached — not even under an endpoint that states a failure
    /// expiry ([`Invocation::failure_expires_at`](crate::Invocation::failure_expires_at))
    /// and propagates it — and a composite
    /// that swallows one and returns a cacheable fallback is forced uncacheable,
    /// so a refusal at the bound is never served to a shallower request.
    ///
    /// A cached answer records the depth its computation consumed, δ (ledger #3792). By
    /// default a CLEAN answer (one whose computation met no depth refusal) is served at any
    /// depth within the budget; with [`with_clean_reuse`](Self::with_clean_reuse) off, an
    /// answer is served at depth `n` only where `n + δ ≤ max_depth`, so a warm cache needs
    /// the same budget a cold evaluation does.
    ///
    /// ## The stack a host must give its workers
    ///
    /// Each nested level is one more resolution on the thread's stack, and a stack
    /// overflow ABORTS the whole process: the budget is only safe while that many levels
    /// fit on the stack of the thread that runs the request. Measured with endpoints that
    /// do nothing but issue the next level (ledger #4670, #4672, `tests/nesting_stack.rs`, macOS
    /// aarch64, 0.5.10), a level costs about **5.0 KiB in a release build**, so a 2 MiB thread
    /// (a tokio worker's default) holds about 400 levels, six times the default budget; and
    /// about **26 KiB in a debug build**, so a 2 MiB thread holds about 79, a quarter more
    /// than [`DEFAULT_MAX_DEPTH`]. An endpoint's own frames come on top of these.
    ///
    /// So a host built in debug (tests, a developer's local door) whose endpoints have
    /// frames of their own gives the threads that run requests at least 8 MiB, or lowers the
    /// budget to what its stack holds; a
    /// release host on 2 MiB workers keeps the budget at or below about 256, and gives
    /// more stack for more.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     AsyncFnEndpoint, Capability, EndpointSpace, Error, Exact, Iri, Kernel, Request, Verb,
    /// };
    ///
    /// // An endpoint that sources ITSELF: unbounded recursion, until the budget.
    /// let ouroboros = AsyncFnEndpoint::new("ouroboros", |inv| {
    ///     Box::pin(async move { inv.source(&Iri::parse("urn:self").unwrap()).await })
    /// });
    /// let kernel = Kernel::new(Arc::new(
    ///     EndpointSpace::new().bind(Exact::new("urn:self"), ouroboros),
    /// ))
    /// .with_max_depth(3);
    ///
    /// let err = block_on(kernel.issue(
    ///     Request::new(Verb::Source, Iri::parse("urn:self").unwrap()),
    ///     &Capability::root(),
    /// ))
    /// .unwrap_err();
    /// // Depths 0, 1, 2 and 3 ran; the request for depth 4 was refused, typed.
    /// assert!(matches!(err, Error::DepthExceeded { depth: 4, .. }), "{err}");
    /// assert_eq!(kernel.cache_len(), 0, "a refusal is never cached");
    /// ```
    pub fn with_max_depth(mut self, max_depth: u32) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// Set the maximum number of sub-requests per root issue, including cache hits.
    /// Each sub-request costs one unit, including a cache hit; the root is free.
    /// A warm cache can answer where a cold one is refused, never with a different
    /// answer, the same trade clean reuse makes for depth. Defaults to
    /// [`DEFAULT_MAX_REQUESTS`]. A host may narrow it further in the issue context.
    ///
    /// The bound restarts when an issuer drops the run context. This includes
    /// `Issuer::issue_at_depth`, `issue_recording`, `issue_in_scope`, `issue_scoped`,
    /// `issue_with_parent` and wrappers using the default `issue_in_context`.
    /// Remote work and endpoint CPU time are outside the bound.
    pub fn with_max_requests(mut self, max_requests: u64) -> Self {
        self.max_requests = max_requests;
        self
    }

    /// Reuse a **clean** cached answer at any depth within the nesting budget (builder;
    /// ledger #4581). **On by default since 0.5.7** (ledger #4598); `false` restores the rule
    /// of [`with_max_depth`](Self::with_max_depth) exactly: an entry is served at depth `n`
    /// only where `n + δ ≤ max_depth`.
    ///
    /// An answer is clean when no [`Error::DepthExceeded`] occurred anywhere in its
    /// computation, including inside the computation of every cached entry it hit, and
    /// whether or not an endpoint caught the refusal. With this on:
    ///
    /// - a clean entry is served at any depth `n ≤ max_depth`;
    /// - an entry that is not clean is served only at the depth it was computed at;
    /// - the budget check still comes first: a request deeper than `max_depth` is refused
    ///   before the cache is consulted, so no stack goes deeper than the budget.
    ///
    /// So a warm cache can answer a request that a cold evaluation at the same budget
    /// would refuse. The budget a chain needs drops to the depth of what is not yet
    /// cached. δ is still recorded; it stays the depth a cold evaluation would need.
    ///
    /// What a reused answer is: the answer a fresh evaluation gives once it has enough
    /// depth, never a different one. Depth decides whether an answer is produced, never
    /// what it is. That holds across requests, cuts and evictions, under the kernel's
    /// contract that an endpoint uses its scope only by issuing requests into it.
    ///
    /// ⚠ **An endpoint that CATCHES a depth refusal can answer differently depending on what
    /// is cached.** A template fallback, a Lisp handler or any code that turns an `Err` into
    /// an answer catches a `DepthExceeded` like any other error. Cold, it takes its
    /// fallback; warm, the name it reads may be a clean hit, and it answers with the real
    /// value. Neither answer is stale and neither is a wrong value for any resource, but
    /// the warm one is not the answer a cold evaluation at the same budget gives. Such an
    /// answer is never stored (it is uncacheable, R4.5), so the variation never outlives
    /// the request (`tests/clean_reuse.rs`). A host whose endpoints branch on a depth
    /// refusal and need the cold answer turns this off.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     AsyncFnEndpoint, Capability, EndpointSpace, Error, Iri, Kernel, ReprType,
    ///     Representation, Request, UriTemplate, Verb,
    /// };
    ///
    /// // `urn:chain:{n}` sources `urn:chain:{n-1}`, down to a leaf at 0: δ = n.
    /// let level = || AsyncFnEndpoint::new("level", |inv| {
    ///     let n: u32 = inv.bindings.get("n").unwrap().parse().unwrap();
    ///     Box::pin(async move {
    ///         if n == 0 {
    ///             return Ok(Representation::new(ReprType::new("text/plain"), b"leaf".to_vec()).cacheable());
    ///         }
    ///         let below = Iri::parse(format!("urn:chain:{}", n - 1)).unwrap();
    ///         Ok(inv.source(&below).await?.cacheable())
    ///     })
    /// });
    /// let build = |clean_reuse: bool| {
    ///     let space = EndpointSpace::new().bind(UriTemplate::parse("urn:chain:{n}").unwrap(), level());
    ///     Kernel::new(Arc::new(space)).with_max_depth(2).with_clean_reuse(clean_reuse)
    /// };
    /// let source = |kernel: &Kernel, n: u32| {
    ///     let target = Iri::parse(format!("urn:chain:{n}")).unwrap();
    ///     block_on(kernel.issue(Request::new(Verb::Source, target), &Capability::root()))
    /// };
    /// // Built level by level, each request computes one level over a hit on the one below.
    /// let reusing = build(true);
    /// for n in 0..=10 {
    ///     assert!(source(&reusing, n).is_ok());
    /// }
    /// // Off: level 3's hit on level 2 (δ = 2) at depth 1 does not fit a budget of 2, and
    /// // the cold evaluation below it is refused.
    /// let fitting = build(false);
    /// for n in 0..=2 {
    ///     assert!(source(&fitting, n).is_ok());
    /// }
    /// assert!(matches!(source(&fitting, 3), Err(Error::DepthExceeded { .. })));
    /// ```
    pub fn with_clean_reuse(mut self, clean_reuse: bool) -> Self {
        self.clean_reuse = clean_reuse;
        self
    }

    /// Key an answer computed WITHOUT A SUB-REQUEST by its endpoint instance (builder;
    /// ledger #4844, `docs/design/leaf-cache-across-arrangements.md`). **Off by default**,
    /// and off it changes nothing: every answer, entry, count and trace is what it was.
    ///
    /// On, leafness is decided per REQUEST, from the run itself: a successful cacheable
    /// `Source` answer whose computation issued no sub-request (and did not read its chain
    /// through selection) is stored under a key of the settled request, the capability,
    /// the endpoint instance (a token this kernel assigns it, and its generation, see
    /// [`endpoint_reloaded`](Self::endpoint_reloaded)), the bindings it reads and the
    /// innermost temporal corridor's name and pinned instant (or live), and nothing else of
    /// the chain. Nothing is declared: one endpoint can be a leaf for one argument and a
    /// composite for another. An answer that did issue a sub-request, or read chain context
    /// the key does not hold ([`Invocation::grant`](crate::Invocation::grant)), is stored
    /// under the chain's key, as without the switch. A session's thread on the route
    /// ([`Threaded::session`](crate::Threaded::session)) is in the key and recorded on the
    /// entry, so a leaf computed in a session is not served outside it and the session's
    /// end-cut drops it. The trust is the one the cache already places in an answer marked
    /// cacheable: it depends only on its request, its capability and the dependencies the
    /// kernel recorded.
    ///
    /// **Two kinds of instance keep the chain's key**, so the switch is never worse than
    /// off for them:
    ///
    /// - one ONLY ITS RESOLUTION HOLDS: a space that wraps every endpoint it resolves in a
    ///   fresh opaque wrapper (an access log's timer, say) yields an instance no later
    ///   request can reach, so it never enters the leaf key or its registry. Such a space
    ///   gains nothing from the switch; it pays only the check.
    /// - one SEEN FOR THE FIRST TIME: its first request is served and stored under the
    ///   chain's key, and only a returning instance takes the leaf key. One a corridor
    ///   builds afresh for each request never returns, and the chain's key, keyed by
    ///   names, still hits for it. The cost is one computation per instance: sharing
    ///   starts at its second sighting.
    ///
    /// So one instance reached from several chains is computed once from its second
    /// sighting, and an arrangement change
    /// that cuts the route above it keeps its answer: the route's threads hang from each
    /// DELIVERY, never from the stored answer, so a composite that reads the leaf is still
    /// cut when the route changes, and a rebinding that selects another endpoint never
    /// reaches the old one's answer. A write to the leaf's own resource, or a cut of a
    /// thread it declared, still cuts it and everything that read it.
    ///
    /// Resolution, the capability floor and the declared defaults run first, as for every
    /// request; then the leaf key is tried, then the chain's. Not eligible: `Meta`,
    /// `Exists`, writes, a forwarder (a view or named request), a request carrying a
    /// by-reference or content-id argument, a stream, a stale entry offered for
    /// revalidation. A failure is cached under the chain's key, as without the switch.
    ///
    /// Readouts: `urn:kernel:cache` marks each leaf entry with its identity and counts
    /// leaf hits and stores apart ([`CacheCounts::leaf_hits`](crate::CacheCounts::leaf_hits),
    /// [`leaf_stores`](crate::CacheCounts::leaf_stores)); a traced step keyed by it carries
    /// [`LEAF_NOTE`]. ⚠ [`is_cached`](Self::is_cached) and [`is_cached_in`](Self::is_cached_in)
    /// resolve nothing, so they cannot name an instance and answer for the chain's key only.
    ///
    /// **The registry is bounded** at 4,096 instances. A sweep drops dead instances first,
    /// then live ones down to 3,072; an identity is never forgotten while answers that hang
    /// from it are still cached, so each live instance it drops has its thread cut, and
    /// everything it computed (under either key, and every composite over it) recomputes
    /// under its next identity. That cost is paid only past about 3,000 live instances.
    ///
    /// ```
    /// use std::sync::atomic::{AtomicUsize, Ordering};
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType,
    ///     Representation, Request, Scope, Verb,
    /// };
    ///
    /// let runs = Arc::new(AtomicUsize::new(0));
    /// let counted = Arc::clone(&runs);
    /// let leaf = FnEndpoint::new("upper", move |_| {
    ///     counted.fetch_add(1, Ordering::SeqCst);
    ///     Ok(Representation::new(ReprType::new("text/plain"), b"HI".to_vec()).cacheable())
    /// });
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(Exact::new("urn:up"), leaf)))
    ///     .with_leaf_key(true);
    /// let cap = Capability::root();
    /// let up = || Request::new(Verb::Source, Iri::parse("urn:up").unwrap());
    /// let named = |name: &str| {
    ///     Scope::empty().with_named(Iri::parse(name).unwrap(), Arc::new(EndpointSpace::new()))
    /// };
    /// // The first sighting takes the chain's key, as with the switch off.
    /// block_on(kernel.issue(up(), &cap)).unwrap();
    /// // Then two more chains reach the same instance, which issued no sub-request: one
    /// // computation between them.
    /// block_on(kernel.issue_in(up(), &cap, named("urn:ctx:a"))).unwrap();
    /// block_on(kernel.issue_in(up(), &cap, named("urn:ctx:b"))).unwrap();
    /// assert_eq!(runs.load(Ordering::SeqCst), 2);
    /// assert_eq!(kernel.cache_counts().leaf_hits, 1);
    /// ```
    pub fn with_leaf_key(mut self, on: bool) -> Self {
        self.leaf_key = on;
        self
    }

    /// Record, for every answer this kernel keeps, the PREFIX of its resolution chain the
    /// answer was a function of, and count what a cache key on that prefix would have
    /// shared (builder; ledger #4984, stage 1 of ledger #548,
    /// `docs/design/consulted-prefix-key.md`). **Off by default**, and a measurement
    /// only, on or off: no lookup, no store, no answer, no trace changes. Read the counts
    /// with [`prefix_shadow_counts`](Self::prefix_shadow_counts) or on the
    /// `urn:kernel:cache` text face, which prints a `prefix shadow` line only with the
    /// switch on.
    ///
    /// An answer's prefix is `R` members of its chain in consulted order: the member
    /// that answered its own resolution, and every member a sub-answer consulted,
    /// re-based onto this chain; a cache hit reports the `R` recorded with its entry. An
    /// answer that needs the whole chain (a miss on the way, a `Meta`, a selection, a
    /// chain-reading kernel operation) is EXACT. The table remembers at most
    /// [`SHADOW_KEYS`](crate::SHADOW_KEYS) whole keys, so it is bounded beside a
    /// bounded cache.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType, Representation,
    ///     Request, Scope, Verb,
    /// };
    ///
    /// let door = || {
    ///     let door = FnEndpoint::new("door", |_| {
    ///         Ok(Representation::new(ReprType::new("text/plain"), b"hi".to_vec()).cacheable())
    ///     });
    ///     Arc::new(EndpointSpace::new().bind(Exact::new("urn:door"), door))
    /// };
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new())).with_prefix_shadow(true);
    /// let cap = Capability::root();
    /// let iri = |name: &str| Iri::parse(name).unwrap();
    /// // The corridor `urn:ctx:a` answers, consulted first, ahead of an outer corridor
    /// // that differs between the two chains and is never asked.
    /// let chain = |outer: &str| {
    ///     Scope::empty()
    ///         .with_named(iri(outer), Arc::new(EndpointSpace::new()))
    ///         .with_named(iri("urn:ctx:a"), door())
    /// };
    /// let get = || Request::new(Verb::Source, iri("urn:door"));
    /// block_on(kernel.issue_in(get(), &cap, chain("urn:ctx:x"))).unwrap();
    /// block_on(kernel.issue_in(get(), &cap, chain("urn:ctx:y"))).unwrap();
    /// // Two entries, as without the switch: serving is unchanged.
    /// assert_eq!(kernel.cache_len(), 2);
    /// let counts = kernel.prefix_shadow_counts().unwrap();
    /// assert_eq!((counts.kept, counts.whole_keys), (2, 2));
    /// // A key on the consulted prefix ⟨urn:ctx:a⟩ would have held one, and shared it.
    /// assert_eq!((counts.prefix_keys, counts.shared), (1, 1));
    /// assert_eq!((counts.consulted_members, counts.chain_members), (2, 6));
    /// ```
    pub fn with_prefix_shadow(mut self, on: bool) -> Self {
        self.prefix_shadow = on.then(Default::default);
        self
    }

    /// What the consulted-prefix shadow recorded for `request`'s kept answer in
    /// `scope`, for a test (ledger #4984).
    #[cfg(test)]
    pub(crate) fn prefix_reached(
        &self,
        request: &Request,
        capability: &Capability,
        scope: &Scope,
    ) -> Option<crate::prefix::Reached> {
        let key =
            CacheKey::new(request.id(), capability_key(capability)).in_scope(scope.fingerprint());
        self.prefix_shadow.as_ref()?.stored(&key)
    }

    /// What the consulted-prefix shadow has measured ([`with_prefix_shadow`](Self::with_prefix_shadow)),
    /// `None` with the switch off.
    pub fn prefix_shadow_counts(&self) -> Option<crate::prefix::PrefixShadowCounts> {
        self.prefix_shadow.as_ref().map(|shadow| shadow.counts())
    }

    /// Say that `endpoint` changed its behavior IN PLACE (ledger #4844): a reload or a
    /// reconfiguration that keeps the same instance. Its leaf identity's generation
    /// rotates and the instance's own thread is cut, so nothing it computed before is
    /// served again, whatever key stored it (a leaf entry, a first sighting's or a run's
    /// under a chain's key, a composite over any of them), and an answer computed across
    /// the call is not stored. A NEW instance needs no call: it gets its own token. Pass
    /// the instance the host bound, not a wrapper a space put around it.
    ///
    /// It acts only with the leaf key on: off, no answer hangs from an instance, and this
    /// is a no-op (as it is for an instance the kernel has not seen). A host with the
    /// switch off says a change in place by cutting a thread its answers depend on, as
    /// before.
    ///
    /// ⚠ The identity is the instance under core's own route hops only: behind any other
    /// wrapper that a space keeps (a stable opaque wrapper), the WRAPPER is the identity, and
    /// this call for the instance inside it does nothing. Pass the wrapper, or cut a thread
    /// the answer depends on.
    pub fn endpoint_reloaded(&self, endpoint: &Arc<dyn Endpoint>) {
        self.cut_retired_instances();
        if let Some(token) = self.leaf_ids.reloaded(endpoint) {
            self.cut_thread(crate::leaf::instance_thread(token));
        }
    }

    /// Cut the thread of every live instance the leaf registry's sweep evicted (ledger
    /// #4844): its answers drop and recompute under its next identity, so a later reload,
    /// which reaches only the new token, misses none of them. Called after the registry's
    /// lock is released, so no cache lock is taken inside it.
    fn cut_retired_instances(&self) {
        for token in self.leaf_ids.take_retired() {
            self.cut_thread(crate::leaf::instance_thread(token));
        }
    }

    /// Set the **failure ceiling** (builder; ledger #2657): the longest this kernel
    /// caches a failure an endpoint answered with a stated expiry
    /// ([`Invocation::failure_expires_at`](crate::Invocation::failure_expires_at)).
    /// A later expiry is clamped to `now + ceiling`; [`DEFAULT_FAILURE_CEILING`] (five
    /// minutes) unless set. A ceiling of zero caches no failure at all: every failure
    /// recomputes on every read, as before negative caching existed.
    pub fn with_failure_ceiling(mut self, ceiling: std::time::Duration) -> Self {
        self.failure_ceiling = ceiling;
        self
    }

    /// **Give every run a retry budget that rides authority** (builder; ledger #1546,
    /// decisions 5 and 8): `base` re-issues for a caller holding no retry grant, up to
    /// `ceiling` for one holding `urn:cap:retry:<n>` ([`cap_retry`](crate::cap_retry)), and
    /// the ceiling for root ([`RetryLimits::for_capability`](crate::RetryLimits::for_capability)).
    ///
    /// Every request then runs with ONE shared pool for its whole resolution tree
    /// ([`Invocation::retry_budget`](crate::Invocation::retry_budget)): minted at a top-level
    /// issue, inherited by every sub-request, and narrowed at each to what that
    /// sub-request's capability is entitled to. So a composite that hands a subtree a
    /// capability without the grant hands it at most the base, and with a base of 0 (the
    /// setting for a host that grants retries), none: the parent kept the authority. A retry
    /// overlay spends from the pool and, when it is empty, returns the error it received.
    ///
    /// **Without this nothing changes** (decision 5): there is no pool, a door's
    /// [`IssueContext::with_retry_limit`](crate::IssueContext::with_retry_limit) is dropped,
    /// and every overlay keeps its own `attempts`. A pool is never part of a cache key: it
    /// changes only whether a FAILURE is repeated, and failures are never cached.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     cap_retry, Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType,
    ///     Representation, Request, Verb,
    /// };
    ///
    /// // An endpoint that reports the retries its run may still spend.
    /// let budget = || {
    ///     FnEndpoint::new("budget", |inv| {
    ///         let left = inv.retry_budget().map(|pool| pool.remaining().to_string());
    ///         let body = left.unwrap_or_else(|| "none".into()).into_bytes();
    ///         Ok(Representation::new(ReprType::new("text/plain"), body))
    ///     })
    /// };
    /// let space = || Arc::new(EndpointSpace::new().bind(Exact::new("urn:budget"), budget()));
    /// let read = || Request::new(Verb::Source, Iri::parse("urn:budget").unwrap());
    /// let left = |kernel: &Kernel, cap: &Capability| block_on(kernel.issue(read(), cap)).unwrap().bytes;
    ///
    /// // Configured: base 0, ceiling 3.
    /// let kernel = Kernel::new(space()).with_retry_budget(0, 3);
    /// assert_eq!(left(&kernel, &Capability::root()), b"3");
    /// assert_eq!(left(&kernel, &Capability::scoped([cap_retry(1)])), b"1");
    /// assert_eq!(left(&kernel, &Capability::scoped(["urn:cap:read"])), b"0");
    ///
    /// // Not configured: no pool at all, so the overlays keep their own attempts.
    /// assert_eq!(left(&Kernel::new(space()), &Capability::root()), b"none");
    /// ```
    pub fn with_retry_budget(mut self, base: u32, ceiling: u32) -> Self {
        self.retry = Some(crate::run::RetryLimits::new(base, ceiling));
        self
    }

    /// Set the host's **byte budget** (builder, ledger #2238): how many bytes a run may
    /// buffer in all, collecting streamed bodies into memory. A caller gets `base` bytes,
    /// more up to `ceiling` with a grant `urn:cap:stream:memory:<bytes>`
    /// ([`cap_stream_memory`](crate::cap_stream_memory)), and root gets `ceiling`; a door
    /// lowers one run's further with
    /// [`IssueContext::with_memory_limit`](crate::IssueContext::with_memory_limit). One pool
    /// serves the whole resolution tree, so nested collects are bounded by one number.
    ///
    /// Without this the kernel runs under [`MemoryLimits::default`](crate::MemoryLimits),
    /// [`DEFAULT_STREAM_MEMORY`](crate::DEFAULT_STREAM_MEMORY) (64 MiB) for every caller.
    /// What draws on it is the kernel's collect of a streamed body for a bytes caller
    /// ([`issue`](Self::issue) and every bytes seam), [`Invocation::collect`], and every
    /// buffering builtin; a buffer an endpoint already built draws nothing. Past it the
    /// answer is [`Error::OverBudget`], never a shorter body.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     cap_stream_memory, Body, Bytes, Capability, EndpointSpace, Error, Exact, Iri, Kernel,
    ///     ReprType, Representation, Request, Result, Verb,
    /// };
    ///
    /// // An endpoint that answers a 4-byte one-shot stream.
    /// struct Stream4;
    /// #[async_trait::async_trait]
    /// impl ikigai_core::Endpoint for Stream4 {
    ///     async fn invoke(&self, inv: &ikigai_core::Invocation<'_>) -> Result<Representation> {
    ///         let body = self.invoke_body(inv).await?;
    ///         body.collect_within(inv.memory_budget().unwrap()).await
    ///     }
    ///     async fn invoke_body(
    ///         &self,
    ///         _: &ikigai_core::Invocation<'_>,
    ///     ) -> Result<Representation<Body>> {
    ///         let chunk = Ok(Bytes::from_static(b"four"));
    ///         Ok(Representation::from_body(
    ///             ReprType::new("text/plain"),
    ///             Body::once(futures::stream::iter([chunk])),
    ///         ))
    ///     }
    /// }
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(Exact::new("urn:s"), Stream4)))
    ///     .with_stream_memory(2, 1 << 20);
    /// let read = || Request::new(Verb::Source, Iri::parse("urn:s").unwrap());
    /// // A caller with no grant gets the base, 2 bytes: refused, never truncated.
    /// let plain = Capability::scoped(["urn:cap:read"]);
    /// assert!(matches!(block_on(kernel.issue(read(), &plain)), Err(Error::OverBudget { .. })));
    /// // A grant raises it; root gets the ceiling.
    /// let granted = Capability::scoped([cap_stream_memory(4)]);
    /// assert_eq!(block_on(kernel.issue(read(), &granted)).unwrap().bytes, b"four");
    /// assert_eq!(block_on(kernel.issue(read(), &Capability::root())).unwrap().bytes, b"four");
    /// ```
    pub fn with_stream_memory(mut self, base: u64, ceiling: u64) -> Self {
        self.memory = crate::run::MemoryLimits::new(base, ceiling);
        self
    }

    /// Register the argument names the host's doors add to the requests they issue
    /// (builder, ledger #5328): a web door's `received` on every write, a stamped
    /// `principal`. Call it once per door; each call adds to the registry. A registered
    /// name is accepted on every endpoint whose action refuses undeclared arguments
    /// ([`ActionSpec::refuses_undeclared`](crate::ActionSpec::refuses_undeclared)), is
    /// still handed to the endpoint, and is reported by `urn:kernel:validate` as accepted,
    /// naming its owner. No endpoint declares these.
    ///
    /// ```
    /// use ikigai_core::{Kernel, EndpointSpace, TransportArguments, Verb};
    /// use std::sync::Arc;
    ///
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new()))
    ///     .with_transport_arguments(TransportArguments::new("web door").on_writes(["received"]));
    /// assert_eq!(kernel.transport_arguments().owner("received", Verb::Sink), Some("web door"));
    /// ```
    pub fn with_transport_arguments(mut self, names: crate::TransportArguments) -> Self {
        let merged = (*self.transport_arguments).clone().and(names);
        self.transport_arguments = Arc::new(merged);
        self
    }

    /// The argument names the host's doors add ([`with_transport_arguments`](Self::with_transport_arguments)).
    pub fn transport_arguments(&self) -> &crate::TransportArguments {
        &self.transport_arguments
    }

    /// What this kernel does with an argument an action does not accept, when the action
    /// did not opt in to refusing it (builder, ledger #5329, step 2 of
    /// `docs/design/undeclared-arguments.md`). [`Undeclared::Ignore`](crate::Undeclared::Ignore),
    /// the default, runs the request and says nothing.
    /// [`Undeclared::Warn`](crate::Undeclared::Warn) runs it too, and adds the trace note
    /// [`UNDECLARED_NOTE`] naming every such argument, so a host or a module author finds,
    /// through the [`Tracer`] they already have, each request a kernel that refused by
    /// default would refuse. An action that opted in
    /// ([`ActionSpec::refuses_undeclared`](crate::ActionSpec::refuses_undeclared)) refuses
    /// in either mode. Set it before the first request: the floor memo reads it.
    ///
    /// ```
    /// use ikigai_core::{EndpointSpace, Kernel, Undeclared};
    /// use std::sync::Arc;
    ///
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new()));
    /// assert_eq!(kernel.undeclared_arguments(), Undeclared::Ignore);
    /// let kernel = kernel.with_undeclared_arguments(Undeclared::Warn);
    /// assert_eq!(kernel.undeclared_arguments(), Undeclared::Warn);
    /// ```
    pub fn with_undeclared_arguments(mut self, mode: crate::Undeclared) -> Self {
        self.floors.warn_undeclared = mode == crate::Undeclared::Warn;
        // A floor admitted under the other mode is not kept: rows are chosen per request,
        // but drop the memo so the switch is total whenever it is made.
        self.floors
            .entries
            .write()
            .expect("floor memo lock")
            .clear();
        self
    }

    /// What this kernel does with an undeclared argument an action did not opt in to
    /// refusing ([`with_undeclared_arguments`](Self::with_undeclared_arguments)).
    pub fn undeclared_arguments(&self) -> crate::Undeclared {
        if self.floors.warn_undeclared {
            crate::Undeclared::Warn
        } else {
            crate::Undeclared::Ignore
        }
    }

    /// Install the **content store** an [`ArgRef::Content`] argument resolves through
    /// (builder, ledger #2240): inside the invocation whose request carries the id, and
    /// nowhere else ([`Invocation::content_body`]). The host keeps its own handle to put
    /// content in; [`MemoryContentStore`](crate::MemoryContentStore) is core's
    /// in-memory one. Without a store a content id is refused as `Unsupported`, as before.
    ///
    /// A request that carries a content id is keyed by the digest, so it caches like any
    /// other value; the store holds only bodies that can be read again, so a retried
    /// request reads its content again. An invocation reads only what its capability may
    /// (ledger #2965, [`MemoryContentStore::put_for`](crate::MemoryContentStore::put_for)).
    /// Hosts can read held content through [`Issuer::content`] (import [`Issuer`] to call it
    /// on a kernel).
    pub fn with_content_store(mut self, store: Arc<dyn crate::ContentStore>) -> Self {
        self.content = Some(store);
        self
    }

    /// Install the **spill facility** `urn:stream:spill` writes through (builder, ledger
    /// #2372), beside [`with_content_store`](Self::with_content_store): it turns a one-shot
    /// body into one that can be read again ([`Spill`](crate::Spill)). The file-backed one
    /// is a host library's; without one, `urn:stream:spill` is `Unsupported`. How much one
    /// request may write is [`with_stream_spill`](Self::with_stream_spill)'s. Hosts can
    /// obtain the facility and caller's byte limit through [`Issuer::spill`] (import
    /// [`Issuer`] to call it on a kernel).
    pub fn with_spill(mut self, spill: Arc<dyn crate::Spill>) -> Self {
        self.spill = Some(spill);
        self
    }

    /// Set the host's **disk budget** for a spill (builder, ledger #2372): how many bytes
    /// one `urn:stream:spill` request may write. A caller gets the largest
    /// `urn:cap:stream:spill:<bytes>` it holds ([`cap_stream_spill`](crate::cap_stream_spill)),
    /// never below `base` and never above `ceiling`, and root gets `ceiling`; the request's
    /// own `max-bytes` lowers it further. Holding no grant at all is a denial, since the
    /// builtin requires the family. Without this the kernel runs under
    /// [`SpillLimits::default`](crate::SpillLimits): no base, a ceiling of
    /// [`DEFAULT_STREAM_SPILL`](crate::DEFAULT_STREAM_SPILL) (1 GiB).
    pub fn with_stream_spill(mut self, base: u64, ceiling: u64) -> Self {
        self.spill_limits = crate::run::SpillLimits::new(base, ceiling);
        self
    }

    /// Install the cache's admission and eviction [`CachePolicy`] (builder) —
    /// configured at execution time, beside the clock and the meta renderer, because
    /// the right trade is the host's to make: an edge process facing strangers, a
    /// batch job that wants everything it computed, and a browser tab want different
    /// ceilings.
    ///
    /// A policy decides what is *worth keeping*, never what is *correct to serve*:
    /// golden threads and expiry are evaluated on the serving path, where no policy
    /// is consulted. Absent ⇒ [`Lru`](crate::Lru) at its
    /// [default bound](crate::CacheBound::default) (4096 entries, 64 MiB), which is a
    /// change from the unbounded behavior before 0.1.70 — a long-lived process now
    /// evicts instead of growing.
    ///
    /// Call it before the kernel is used: it replaces the cache, so anything already
    /// stored is dropped.
    ///
    /// A host that takes the policy from its `config.toml` hands the `[cache]` table to
    /// [`CacheConfig`](crate::CacheConfig) and installs what
    /// [`to_policy`](crate::CacheConfig::to_policy) answers (ledger #2687); `urn:kernel:cache`
    /// names the policy in force.
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use ikigai_core::{CacheBound, Kernel, Lru, Space};
    /// # fn example(root: Arc<dyn Space>) {
    /// let kernel = Kernel::new(root)
    ///     .with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(256, 8 << 20))));
    /// # let _ = kernel; }
    /// ```
    pub fn with_cache_policy(mut self, policy: Arc<dyn CachePolicy>) -> Self {
        let (on, shadow) = (self.cone_validity, self.cache.cone_shadowing());
        let overlap_counting = self.cache.overlap_counting();
        self.cache = ReprCache::new(policy);
        self.cache.set_cone_validity(on, shadow);
        self.cache.set_overlap_counting(overlap_counting);
        self
    }

    /// Count cache misses whose key is already being computed (off by default).
    ///
    /// When enabled, misses register under the lookup lock and take the lock again
    /// to unregister on completion or cancellation. Hits do no overlap tracking.
    /// See the count and the total misses at `urn:kernel:cache`. This does not
    /// coalesce computations or make requests wait for one another.
    pub fn with_overlap_counting(mut self, enabled: bool) -> Self {
        self.cache.set_overlap_counting(enabled);
        self
    }

    /// Decide cache validity by the **cone** (builder; ledger #4681): each answer's
    /// dependency set holds its own threads and points at its children's sets, and a cut
    /// walks up from the threads it names, stamping every set above them once; an entry is
    /// valid while its set's stamp is no later than its store (`docs/design/golden-thread-cost.md`
    /// §8.2.6). **Off by default**, and with it off nothing here runs: today's cut log, last-cut
    /// table and sweep decide, unchanged.
    ///
    /// With it on, the same entries are dropped on the same cuts. Today's cut log and last-cut
    /// table are still kept: the store's race check also reads the log by name (it covers a
    /// cut that landed before a thread was indexed), the last cut of a thread seeds the stamp
    /// of a set born after it, and the listeners' dependents and `urn:kernel:cache` are read
    /// from the entries as before. The flat thread sets (`Representation::threads`) are
    /// still built, so a union past the containment witnesses' reach still walks: this step
    /// moves the HIT check onto stamps, not the build.
    ///
    /// Set it before the kernel is used.
    pub fn with_cone_validity(mut self, on: bool) -> Self {
        self.cone_validity = on;
        let shadow = self.cache.cone_shadowing();
        self.cache.set_cone_validity(on, shadow);
        self
    }

    /// Also decide every cache validity question by today's path, and record each
    /// disagreement with the cone's answer ([`cone_disagreements`](Self::cone_disagreements)).
    /// For tests: it makes every hit pay for both. Needs [`with_cone_validity`](Self::with_cone_validity).
    #[doc(hidden)]
    pub fn with_cone_shadow(self, on: bool) -> Self {
        let cone = self.cone_validity;
        self.cache.set_cone_validity(cone, on);
        self
    }

    /// Whether the cone decides validity here ([`with_cone_validity`](Self::with_cone_validity)).
    pub fn cone_validity(&self) -> bool {
        self.cone_validity
    }

    /// What this kernel's cone holds (ledger #4681, Step 4): stamps, index rows, and the
    /// weak registrations in those rows, live and dead. For tests and measurement only.
    #[doc(hidden)]
    pub fn cone_census(&self) -> crate::cone::ConeCensus {
        self.cache.cone_census()
    }

    /// How many cone sets are alive in the whole process, every kernel's (ledger #4681,
    /// Step 4: what stays after every entry is evicted). For tests and measurement only.
    #[doc(hidden)]
    pub fn cone_sets_alive() -> u64 {
        crate::cone::alive()
    }

    /// What the shadow found: each cache decision where the cone and today's path differed.
    #[doc(hidden)]
    pub fn cone_disagreements(&self) -> Vec<String> {
        self.cache.cone_disagreements()
    }

    /// Install a logical-rewrite table (builder): stable logical names resolve to
    /// different backing resources, invisibly to the caller. `urn:fn:toUpper` →
    /// `urn:iki:fn:toUpper` for a namespace migration; `urn:log:config` →
    /// `file:/logConfig.yaml` for an indirection. See [`alias`](crate::alias) for
    /// the design and its five forced decisions.
    ///
    /// This does two things:
    ///
    /// 1. It wraps the root space in an [`Alias`], so anything resolving against
    ///    the kernel's space directly (a host walking `Kernel::entries`, a
    ///    `describe`) sees the same rewrite.
    /// 2. It keeps the table in the kernel, which buys the *operator's* half: the
    ///    live readout at `urn:kernel:aliases`, refusal of a cyclic or over-long
    ///    chain **before** dispatch instead of at invoke, per-rule attribution of a
    ///    rewrite that landed on nothing, and the un-migrated-grant hint on a
    ///    denial.
    ///
    /// It is **not** what makes the two names one resource. That is
    /// [`Resolved::canonical`](crate::Resolved::canonical): the [`Alias`] reports
    /// each rewrite it performs and the kernel adopts the reported name before the
    /// request id, the capability floor, the auto-cut and the [`Invocation`]. So an
    /// `Alias` composed by hand — under a `RateLimit`, say — gets the same single
    /// cache entry and single golden thread, which before 0.1.64 only this builder
    /// could give it.
    ///
    /// Installing it twice stacks the wrap and keeps only the newest table; call it
    /// once, with the whole table.
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use ikigai_core::{AliasTable, Kernel, Space};
    /// # fn example(root: Arc<dyn Space>) {
    /// let kernel = Kernel::new(root)
    ///     .with_aliases(Arc::new(AliasTable::new().prefix("urn:fn:", "urn:iki:fn:")));
    /// # let _ = kernel; }
    /// ```
    pub fn with_aliases(mut self, table: Arc<AliasTable>) -> Self {
        self.root = Arc::new(Alias::new(Arc::clone(&table), self.root));
        self.aliases = Some(table);
        self
    }

    /// The installed rewrite table, if any.
    pub fn aliases(&self) -> Option<&Arc<AliasTable>> {
        self.aliases.as_ref()
    }

    /// **The name this kernel resolves `target` under**, through its installed
    /// rewrite table ([`with_aliases`](Self::with_aliases)) — the same canonical name
    /// the kernel keys its cache, golden threads, capability floor and trace on, so
    /// two IRIs with the same answer here are one resource to the kernel's table
    /// (ledger #369). `Ok(None)`: the name stands as written (no table, or no rule
    /// matched). `Ok(Some(canonical))`: the table rewrites it to `canonical`. `Err`: the
    /// table refuses it (a cycle, an over-long chain, a rewrite that is not an IRI) —
    /// the very refusal a request for `target` would meet before dispatch.
    ///
    /// Answered from the table alone: it resolves nothing and invokes nothing. ⚠ So it
    /// does NOT see a rewrite a [`Space`] performs on its own — an [`Alias`] or
    /// [`Rewrite`](crate::Rewrite) composed inside the root, which the kernel learns
    /// only from [`Resolved::canonical`](crate::Resolved::canonical) when it resolves.
    /// A name that is one resource only by such a space-level rewrite needs a
    /// resolution to say so: `urn:kernel:explain` for the dry run, or a trace's
    /// `alias` note.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use ikigai_core::{AliasTable, EndpointSpace, Iri, Kernel};
    ///
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new()))
    ///     .with_aliases(Arc::new(AliasTable::new().prefix("urn:fn:", "urn:iki:fn:")));
    /// let iri = |s: &str| Iri::parse(s).unwrap();
    ///
    /// // Rewritten: the logical name and the backing name are one resource.
    /// assert_eq!(
    ///     kernel.canonical(&iri("urn:fn:upper")).unwrap(),
    ///     Some(iri("urn:iki:fn:upper"))
    /// );
    /// // Already canonical, or outside every rule: the name stands.
    /// assert_eq!(kernel.canonical(&iri("urn:iki:fn:upper")).unwrap(), None);
    /// assert_eq!(kernel.canonical(&iri("urn:example:other")).unwrap(), None);
    ///
    /// // A cyclic table is refused, as a request would be.
    /// let cyclic = Kernel::new(Arc::new(EndpointSpace::new())).with_aliases(Arc::new(
    ///     AliasTable::new().exact("urn:a:x", "urn:b:x").exact("urn:b:x", "urn:a:x"),
    /// ));
    /// assert!(cyclic.canonical(&iri("urn:a:x")).is_err());
    /// ```
    pub fn canonical(&self, target: &Iri) -> Result<Option<Iri>> {
        Ok(self
            .canonicalize(target)?
            .map(|hop| hop.canonical().clone()))
    }

    /// Canonicalize a target through the installed table. `Ok(None)` means the name
    /// stands as written (no table, or no rule matched); `Ok(Some(hop))` carries the
    /// rewrite; `Err` is a deliberate refusal (a cycle, an over-long chain, or a
    /// substitution that is not a valid IRI) — never a half-applied rewrite, which
    /// would resolve to whichever name the walk happened to stop on.
    ///
    /// The refusal is an `Endpoint` error rather than a new variant: it is
    /// permanent (`is_transient() == false`, correctly — re-issuing cannot fix a
    /// table), and adding a variant to the error enum would silently re-route every
    /// consumer's catch-all arm for a condition only an operator can fix.
    fn canonicalize(&self, target: &Iri) -> Result<Option<AliasHop>> {
        match self
            .aliases
            .as_ref()
            .map(|table| (table, table.canonicalize(target)))
        {
            None | Some((_, Canonical::Direct)) => Ok(None),
            // ★ A NAMED REQUEST IS NOT A RENAMING (ledger #2512). Rewriting its name here,
            // ahead of resolution, would send the target its caller's arguments WITHOUT the
            // ones the binding fixes: a silently different request. So a chain through one
            // is left to the `Alias` overlay `with_aliases` wraps the root in, which
            // resolves it to the view that merges them.
            Some((table, Canonical::Aliased(hop)))
                if hop
                    .rules()
                    .iter()
                    .any(|&i| table.rules()[i].is_named_request()) =>
            {
                Ok(None)
            }
            Some((_, Canonical::Aliased(hop))) => Ok(Some(hop)),
            Some((_, Canonical::Refused(refusal))) => Err(Error::Endpoint(format!(
                "alias table refused `{}`: {refusal}",
                refusal.logical
            ))),
        }
    }

    /// Inject a [`SchedulerReporter`] so `urn:kernel:scheduler` reports the host
    /// scheduler's live state (builder). Without one it reports the single-threaded
    /// default. A scheduled host injects this alongside
    /// [`into_scheduled`](Self::into_scheduled).
    pub fn with_scheduler_reporter(mut self, reporter: Arc<dyn SchedulerReporter>) -> Self {
        self.scheduler = Some(reporter);
        self
    }

    /// Install one observer for swaps reported through this kernel, replacing any prior observer.
    /// The callback runs after the cut and binding report, with every lock and the open
    /// change released, so it may swap again (a re-entrant swap is reported in turn). It
    /// must not block. Concurrent swaps may be reported out of count order: order by
    /// `swaps`. A panic is caught and cannot undo the swap where panics unwind; on
    /// `wasm32-unknown-unknown` and any `panic = "abort"` host the process aborts instead.
    pub fn set_swap_observer(&self, observer: Arc<crate::dynamic::SwapObserver>) {
        *self.swap_observer.lock().unwrap_or_else(|e| e.into_inner()) = Some(observer);
    }

    pub(crate) fn report_swap(&self, event: crate::dynamic::SwapEvent) {
        let observer = self
            .swap_observer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(observer) = observer {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| observer(event)));
        }
    }

    /// Install a [`Tracer`] to record each invocation of the *next* resolution. The
    /// `trace` command sets one around a single real `source`, then calls
    /// [`clear_tracer`](Self::clear_tracer). Takes `&self` (interior-mutable), so it
    /// works on the shared `Arc<Kernel>` the engine drives. Off the hot path when no
    /// tracer is set — an untraced issue pays only an atomic load.
    pub fn set_tracer(&self, tracer: Arc<dyn Tracer>) {
        *self.tracer.lock().expect("tracer lock") = Some(tracer);
        self.tracing.store(true, Ordering::SeqCst);
    }

    /// Remove the installed tracer.
    pub fn clear_tracer(&self) {
        self.tracing.store(false, Ordering::SeqCst);
        *self.tracer.lock().expect("tracer lock") = None;
    }

    /// The clock's "now", or `None` if the kernel has no clock — the start stamp
    /// shared by a [`TraceEvent`] and the always-on `urn:kernel:constraint` window.
    /// The representation-cache lookup of the resolution path (idempotent verbs only),
    /// out of line to keep that path's frame, which every nesting level pays for, as
    /// small as it was: `Some` with what to answer when the cache answers, recorded as
    /// a hit.
    ///
    /// Freshness is evaluated as of `hit.started` — the instant this resolution
    /// began, one clock reading shared with the trace event and the constraint window
    /// rather than a fresh read per lookup.
    ///
    /// A failure cached until a stated expiry (ledger #2657) is served first, as an
    /// error, its event noting the error's kind and the time it is served until; what
    /// it depends on is handed to a caller that asked, so one that catches it is cached
    /// until the same time.
    #[inline(never)]
    #[allow(clippy::type_complexity)] // the lookup's facts, grouped in tuples; a named type would serve one call
    fn served_from_cache<'a>(
        &'a self,
        (key, leaf, buffer, incoming, miss, run, depth): (
            &'a CacheKey,
            Option<(&'a CacheKey, &crate::leaf::LeafPlan)>,
            bool,
            Option<&Provenance>,
            &mut Miss<'a>,
            &crate::run::IssueContext,
            u32,
        ),
        failed: Option<&mut Dependencies>,
        hit: Hit<'_>,
    ) -> Option<Result<Answer>> {
        // ★ A HIT ONLY WHERE IT FITS (ledger #3792): the budget left at this depth must
        // cover the depth the stored computation consumed, or a fresh evaluation would be
        // refused below and the entry is a miss here. Checked before this function is
        // reached: `depth <= max_depth`. With clean reuse on (ledger #4581), a CLEAN entry
        // is served at any depth instead, and one that is not clean only at the depth it
        // was computed at (`Admit`).
        let admit = crate::cache::Admit {
            room: self.max_depth.saturating_sub(depth),
            at: depth,
            clean_reuse: self.clean_reuse,
        };
        let Hit {
            trace,
            request,
            capability,
            span,
            parent,
            started,
            scope,
            row,
            consulted_at,
            entered,
            ..
        } = hit;
        // A hit credits the row that computed the entry; one the host stored through the
        // public `store` names none, and the endpoint that would have computed it is
        // credited instead.
        let credited = |stored: u32| {
            crate::constraint::Tally::row(if stored == crate::constraint::NO_ROW {
                row
            } else {
                stored
            })
        };
        if self.cache.has_failures() {
            if let Some(cached) = self.cache.get_failure(key, started, incoming, admit) {
                if let Some(recording) = trace {
                    let mut notes = vec![
                        (FAILED_NOTE.to_string(), cached.error.kind().to_string()),
                        (
                            FAILURE_CACHED_NOTE.to_string(),
                            format!("until {}", cached.until.as_millis()),
                        ),
                    ];
                    notes.extend(hit.provenance());
                    self.trace_record(
                        recording,
                        request,
                        capability,
                        span,
                        parent,
                        started,
                        true,
                        notes,
                        scope,
                        TraceDependencies::Failure(&cached.threads),
                    );
                }
                self.record_resolution(request, started, Outcome::Cached, credited(cached.row));
                if let Some(failed) = failed {
                    *failed = Dependencies {
                        expiry: Expiry::At(cached.until),
                        threads: cached.threads,
                        failure_until: Some(cached.until),
                        reach: depth + cached.facts.consumed,
                        clean: cached.facts.clean,
                        consulted: None,
                    };
                }
                return Some(Err(cached.error));
            }
        }
        // A leaf is looked up under its own key and tag only (ledger #4844), and served with
        // the route that reached it this time: a reader hangs from the current route.
        // The leaf key first, then the chain's (ledger #4844): leafness is observed per
        // request, so a request that issued a sub-request on its last run is under the
        // chain's key. The two lookups count the request once (`cache::Pass`). An offer the
        // second makes turns the request back into an ordinary one (`issue_answer`).
        let mut varies = crate::leaf::ContextReads::NONE;
        let (cached, facts, stored_row, leaf_hit) = match leaf {
            Some((leaf_key, plan)) => {
                // The base key; a marker there names the set to probe the secondary key
                // with (ledger #4855), under the values this request has for it.
                let mut found = self.cache.get_leaf(
                    leaf_key,
                    &plan.identity,
                    started,
                    buffer,
                    incoming,
                    miss,
                    admit,
                );
                if let crate::cache::LeafLookup::Marker(set) = found {
                    varies = set;
                    // A leaf lookup registers no miss, so it takes a scratch one: the
                    // secondary key is a local, the guard borrows for the frame.
                    found = self.cache.get_leaf(
                        &plan.varied_key(set),
                        &plan.identity,
                        started,
                        buffer,
                        incoming,
                        &mut Miss::default(),
                        admit,
                    );
                    // Nothing found under it is a miss, never the marker's own.
                    if matches!(found, crate::cache::LeafLookup::Marker(_)) {
                        found = crate::cache::LeafLookup::Miss(None);
                    }
                }
                match found {
                    crate::cache::LeafLookup::Hit((cached, facts, row)) => {
                        let cached = cached.with_route(&plan.route, |set| {
                            self.cache
                                .cone_set(plan.route.clone(), vec![Arc::clone(set)])
                        });
                        (cached, facts, row, true)
                    }
                    crate::cache::LeafLookup::Marker(_) => unreachable!("handled above"),
                    crate::cache::LeafLookup::Miss(cause) => {
                        let (cached, facts, row) = self.cache.get_or_offer_after_leaf(
                            key, cause, started, buffer, incoming, miss, admit,
                        )?;
                        (cached, facts, row, false)
                    }
                }
            }
            None => {
                let (cached, facts, row) = self
                    .cache
                    .get_or_offer(key, started, buffer, incoming, miss, admit)?;
                (cached, facts, row, false)
            }
        };
        // A hit at depth `d` for an entry that consumed δ reaches `d + δ`: what the
        // issuing invocation's own δ counts (ledger #3792). And it is clean exactly when
        // the stored computation was (ledger #4581).
        // ★ A HIT REPORTS THE PREFIX RECORDED WITH ITS ENTRY (ledger #4984), counted from
        // the head of this very chain (the entry's key holds the whole chain's fingerprint),
        // never a re-traversal. An entry the shadow did not record reports none: EXACT.
        // ★ A LEAF HIT REPORTS ITS OWN RESOLUTION'S POSITION (ledger #4991): a leaf entry
        // is kept only for a run that issued no sub-request, so it consulted exactly the
        // members up to the one that answered it HERE, whatever chain it was kept in (the
        // soundness argument is in `docs/design/consulted-prefix-key.md`). Read only for a
        // caller that folds it in or a trace that prints it.
        let reached = match self.prefix_shadow.as_deref() {
            Some(shadow) if failed.is_some() || trace.is_some() => Some(if leaf_hit {
                consulted_at.map(|r| crate::prefix::Reached { r, exact: false })
            } else {
                shadow.stored(key)
            }),
            _ => None,
        };
        if let Some(failed) = failed {
            failed.reach = depth + facts.consumed;
            failed.clean = facts.clean;
            if let Some(reached) = reached {
                failed.consulted = reached.and_then(|reached| reached.members(scope));
            }
        }
        // A stored `Replay` is collected by a buffer caller under the run's pool,
        // admitted here only for such a hit: a buffer hit admits nothing.
        let cached = cached.budgeted(|| {
            run.clone()
                .admitted(self.retry.as_ref(), &self.memory, capability)
                .memory_budget()
                .cloned()
        });
        if let Some(recording) = trace {
            let mut notes = hit.provenance();
            if let (Some((_, plan)), true) = (leaf, leaf_hit) {
                notes.push((LEAF_NOTE.to_string(), plan.identity.label()));
                if !varies.is_empty() {
                    notes.push((LEAF_VARIES_NOTE.to_string(), varies.to_string()));
                }
            }
            if let Some(reached) = reached {
                notes.extend(prefix_notes(reached, scope, entered));
            }
            self.trace_record(
                recording,
                request,
                capability,
                span,
                parent,
                started,
                true,
                notes,
                scope,
                TraceDependencies::Answer(&cached),
            );
        }
        self.record_resolution(request, started, Outcome::Cached, credited(stored_row));
        Some(Ok(cached))
    }

    /// The cone's set for an answer (ledger #4681): its own threads (what the endpoint
    /// declared on `answer` when it carries no set, what the invocation recorded as its own,
    /// and `more`: the target's name and the piped provenance's threads) over its children's
    /// sets (the sub-answers', and `answer`'s own set when the endpoint passed one through).
    /// `None` when the answer depends on nothing.
    fn cone_answer<B>(
        &self,
        answer: &Representation<B>,
        mut children: Vec<Arc<crate::cone::ConeSet>>,
        mut own: Vec<Thread>,
        more: impl IntoIterator<Item = Thread>,
    ) -> Option<Arc<crate::cone::ConeSet>> {
        match answer.cone() {
            Some(set) => children.push(set.clone()),
            None => own.extend(answer.threads().iter().cloned()),
        }
        own.extend(more);
        own.sort();
        own.dedup();
        if own.is_empty() && children.is_empty() {
            return None;
        }
        if own.is_empty() && children.len() == 1 && self.cache.owns_cone(&children[0]) {
            return children.pop();
        }
        Some(self.cache.cone_set(own, children))
    }

    /// What a failed invocation depended on ([`Invocation::failure_dependencies`]),
    /// with the failure cached when its endpoint stated an expiry and `key` is given (a
    /// cacheable verb): its expiry is then the time it is served until. Return the
    /// stored set separately for tracing, without changing the dependencies reported
    /// to the issuing invocation.
    #[inline(never)]
    fn failed_dependencies(
        &self,
        invocation: &Invocation<'_>,
        key: Option<(CacheKey, u32)>,
        error: &Error,
        taken: crate::cache::CutSnapshot,
        incoming: Option<&Provenance>,
    ) -> (Dependencies, Option<BTreeSet<Thread>>) {
        let request = invocation.request;
        let mut depended = invocation.failure_dependencies(&request.target);
        let cached = if let Some((key, row)) = key {
            let stated = invocation
                .stated_failure_expiry()
                .map(|until| self.on_kernel_clock(until, invocation.scope().now()));
            self.cache_failure(
                key,
                invocation,
                error,
                stated,
                &depended,
                taken,
                incoming,
                crate::cache::DepthFacts {
                    consumed: depended.reach.saturating_sub(invocation.depth()),
                    at: invocation.depth(),
                    clean: depended.clean,
                },
                row,
            )
        } else {
            None
        };
        let stored_threads = cached.map(|(until, threads)| {
            depended.failure_until = Some(until);
            depended.expiry = Expiry::At(until);
            threads
        });
        (depended, stored_threads)
    }

    /// Store a failure its endpoint answered with a stated expiry (ledger #2657), and
    /// return its deadline and stored set. Returns `None` for every failure but one
    /// that: stated an expiry; is not a denial or a miss; was answered on a kernel with
    /// a clock, before its expiry; depended on nothing volatile; and was not raced by a
    /// cut. The expiry is clamped to `now + failure_ceiling` and met with what the
    /// failure depended on, so it is never served past either.
    #[allow(clippy::too_many_arguments)]
    fn cache_failure(
        &self,
        key: CacheKey,
        invocation: &Invocation<'_>,
        error: &Error,
        stated: Option<Time>,
        depended: &Dependencies,
        taken: crate::cache::CutSnapshot,
        incoming: Option<&Provenance>,
        facts: crate::cache::DepthFacts,
        row: u32,
    ) -> Option<(Time, BTreeSet<Thread>)> {
        let stated = stated?;
        // A denial has no thread to cut; a miss already hangs one; a depth refusal is
        // never cached (B.7): it is answered for the depth it was refused at, and a
        // shallower request would not be refused.
        //
        // ★ AND NEITHER IS A REFUSAL THE RUN CONTEXT DECIDED (ledger #3869). Depth and the
        // run context (the memory and retry pools, the deadline, the time left) are
        // ADMISSION inputs: they decide whether an answer is produced, never what it is,
        // and none of them is in the cache key. A run budget exhausted (`OverBudget`), a wait
        // that ran out (`Timeout`) and a retry layer that stopped (`GaveUp`) are each what
        // a run with a larger budget, a later deadline or more retries would not answer,
        // so a stated expiry on one would serve that run this run's refusal. Endpoint-owned
        // counts and sizes may opt in separately if no run limit intervened. The kernel
        // cannot tell which producer derived a `Timeout` from the deadline (a retry
        // overlay does) and which did not (an origin's 504), so the variant decides.
        if matches!(
            error,
            Error::Denied(_)
                | Error::NotFound(_)
                | Error::Unresolved(_)
                | Error::DepthExceeded { .. }
                | Error::Timeout(_)
                | Error::GaveUp { .. }
        ) {
            return None;
        }
        let now = self.now_stamp()?;
        if matches!(error, Error::OverBudget { .. }) && !invocation.may_cache_own_bound(now) {
            return None;
        }
        let ceiling = u64::try_from(self.failure_ceiling.as_millis()).unwrap_or(u64::MAX);
        let mut expiry =
            Expiry::At(stated.min(now.plus_millis(ceiling))).most_restrictive(depended.expiry);
        let mut threads = depended.threads.clone();
        if let Some(incoming) = incoming {
            expiry = expiry.most_restrictive(incoming.expiry);
            threads.extend(incoming.threads.iter().cloned());
        }
        let Expiry::At(until) = expiry else {
            return None;
        };
        if until <= now {
            return None;
        }
        self.cache
            .store_failure(
                key,
                invocation.request.target.as_str().to_string(),
                error,
                until,
                &threads,
                taken,
                incoming,
                facts,
                row,
            )
            .ok()?;
        Some((until, threads))
    }

    /// The cached failures (ledger #2657) as the `urn:kernel:cache` and
    /// `urn:kernel:uncached` readouts end with them: a header, then one line per failure,
    /// soonest to expire first — its target, its state, the time it is served until in
    /// milliseconds, and the error's kind. Empty when the cache holds none, so a kernel
    /// that never cached a failure reads exactly as before.
    fn cached_failures_text(&self) -> String {
        let rows = self.cache.failure_rows_at(self.now_stamp());
        if rows.is_empty() {
            return String::new();
        }
        let stale = rows.iter().filter(|row| !row.state.is_live()).count();
        let mut body = format!(
            "failures (cached until a stated expiry)\n  entries  {} ({stale} stale)\n",
            rows.len()
        );
        let width = rows
            .iter()
            .map(|row| row.target.chars().count())
            .max()
            .unwrap_or(0)
            .min(48);
        for row in rows {
            let (target, state, until) = (&row.target, row.state.word(), row.until.as_millis());
            let kind = row.error.kind();
            body.push_str(&format!(
                "  {target:<width$}  {state:<7}  until {until}  failed {kind}\n"
            ));
        }
        body
    }

    fn now_stamp(&self) -> Option<Time> {
        self.clock.as_ref().map(|clock| clock.now())
    }

    /// ★ A DEADLINE STATED UNDER A PINNED FUTURE LIVES NO LONGER THAN ITS WINDOW ON THE
    /// KERNEL'S CLOCK (ledger #3869). An endpoint turns a freshness window into a deadline
    /// from [`Invocation::now`], which under a temporal corridor is the chain's instant,
    /// while the kernel judges every deadline on its own clock. Under a pinned FUTURE the
    /// stated deadline would then outlive its window by the distance to the pinned
    /// instant. So a deadline after `chain` is read as a window from it, and is served at
    /// most that long from the kernel's `now`: `min(until, now + (until - chain))`.
    ///
    /// Only ever shortens. With no pinned chain, a chain at or behind the kernel's clock
    /// (a pinned past: its window was never served past `until`, and is not extended), a
    /// deadline at or before the chain's instant (no window from it: read as stated, on
    /// the kernel's clock), or no kernel clock, `until` is returned as it came.
    fn on_kernel_clock(&self, until: Time, chain: Option<Time>) -> Time {
        match (chain, self.now_stamp()) {
            (Some(chain), Some(now)) if chain > now && until > chain => {
                let window = until.as_millis() - chain.as_millis();
                until.min(now.plus_millis(window))
            }
            _ => until,
        }
    }

    /// Milliseconds elapsed since `started`, per the injected clock — the honest
    /// proxy for what a result cost to produce, and the only cost signal a
    /// [`CachePolicy`] gets. `None` without a clock (or without a start stamp): an
    /// unmeasured cost must not read as a zero cost.
    fn elapsed_since(&self, started: Option<Time>) -> Option<u64> {
        match (started, self.clock.as_ref()) {
            (Some(start), Some(clock)) => {
                Some(clock.now().as_millis().saturating_sub(start.as_millis()))
            }
            _ => None,
        }
    }

    /// The refusal of a [`revalidated`](Representation::revalidated) answer that reached
    /// the kernel unturned (ledger #2534): `Revalidate` turns every one it is offered into
    /// the stored body, so one that gets past it answered an invocation that was offered
    /// nothing, and there is no stored body for it to stand for. The endpoint ran, so a
    /// mutating verb still cuts its target, as any write that ran and failed does (ledger
    /// #1105). Out of line, so the issue path's frame holds nothing for it.
    #[cold]
    #[inline(never)]
    fn unoffered(&self, request: &Request, nothing_written: bool) -> Error {
        if request.verb.is_mutating() && !nothing_written {
            self.cut_thread(request.target.as_str());
        }
        Error::Endpoint("answered `revalidated` with no stale answer offered".to_string())
    }

    /// Record one resolution into the rolling constraint window (always-on, bounded
    /// to [`CONSTRAINT_WINDOW`]). `started` is the pre-resolution stamp; the elapsed
    /// time is `now − started`, and `now` is kept as the sample's end stamp (only when
    /// the kernel has a clock). A cache hit is logged but its elapsed is left out of
    /// the constraint total; a failure's is counted in it (ledger #4095).
    ///
    /// The same lock adds the resolution to the totals since the kernel started
    /// (ledger #4096): `tally` names the row it credits and, for a computed answer,
    /// whether it was stored and why not.
    fn record_resolution(
        &self,
        request: &Request,
        started: Option<Time>,
        outcome: Outcome,
        tally: crate::constraint::Tally,
    ) {
        let timing = match (started, self.clock.as_ref()) {
            (Some(start), Some(clock)) => {
                let ended = clock.now();
                Some(SampleTiming {
                    ended,
                    elapsed_ms: ended.as_millis().saturating_sub(start.as_millis()),
                })
            }
            _ => None,
        };
        let ended = match outcome {
            Outcome::Computed => crate::constraint::Ended::Computed,
            Outcome::Cached => crate::constraint::Ended::Cached,
            Outcome::Failed => crate::constraint::Ended::Failed,
        };
        let target = request.target.as_str().to_string();
        let mut state = self.constraint.lock().expect("constraint lock");
        let window = &mut state.window;
        if window.len() >= CONSTRAINT_WINDOW {
            window.pop_front();
        }
        window.push_back(ResolutionSample {
            target,
            timing,
            outcome,
        });
        state
            .totals
            .record(ended, timing.map(|timing| timing.elapsed_ms), tally);
    }

    /// The totals row of `endpoint` (ledger #4096; `crate::constraint`), named by
    /// `endpoint_id` and the shape of `target` under `bindings` if it is new. The shape
    /// is computed outside the lock: only an endpoint the index has not seen pays for it.
    fn constraint_row(
        &self,
        endpoint: &Arc<dyn Endpoint>,
        endpoint_id: &str,
        target: &Iri,
        bindings: &Bindings,
    ) -> u32 {
        if let Some(row) = self
            .constraint
            .lock()
            .expect("constraint lock")
            .totals
            .row_at(endpoint)
        {
            return row;
        }
        let shape = crate::constraint::target_shape(target.as_str(), bindings);
        self.constraint
            .lock()
            .expect("constraint lock")
            .totals
            .row_for(endpoint, endpoint_id, shape)
    }

    /// The recording scope for the kernel's globally-installed tracer, if one is
    /// set — the single-tenant compatibility path behind
    /// [`set_tracer`](Self::set_tracer), consulted only at resolution roots.
    /// Per-call tracing ([`issue_traced`](Self::issue_traced)) never reads it.
    fn global_scope(&self) -> Option<TraceScope> {
        if !self.tracing.load(Ordering::Relaxed) {
            return None;
        }
        self.tracer
            .lock()
            .expect("tracer lock")
            .clone()
            .map(|tracer| TraceScope::global(tracer, Arc::clone(&self.span_counter)))
    }

    /// Remember what the scope fingerprint `fingerprint` meant, for the readout — and
    /// keep that memory bounded by the cache it describes. Every resident entry has
    /// one fingerprint, so the fingerprints worth naming are at most the cache's
    /// length; once the memory holds twice that (plus [`SCOPE_NAMES_SLACK`]), it is
    /// pruned to the fingerprints still resident. Amortized: a prune leaves at most
    /// `cache.len()` names, so at least as many stores pass before the next.
    fn remember_scope(&self, fingerprint: u64, scope: &Scope) {
        let len = {
            let mut names = self.scope_names.lock().expect("scope names lock");
            names
                .entry(fingerprint)
                .or_insert_with(|| scope.to_string());
            names.len()
        };
        // The cache's lock is taken outside the names lock: nowhere holds the two
        // together, and this keeps it so. A store racing the prune at worst loses
        // one name, which the readout then prints as the fingerprint.
        if len > self.cache.len().saturating_mul(2) + SCOPE_NAMES_SLACK {
            let resident = self.cache.resident_scopes();
            self.scope_names
                .lock()
                .expect("scope names lock")
                .retain(|fingerprint, _| resident.contains(fingerprint));
        }
    }

    /// Report one resolved invocation into its resolution's [`TraceScope`],
    /// tagged with its own `span` and its issuer's
    /// `parent` span, so the events form a tree.
    #[allow(clippy::too_many_arguments)]
    fn trace_record(
        &self,
        recording: &TraceScope,
        request: &Request,
        capability: &Capability,
        span: Option<u64>,
        parent: Option<u64>,
        started: Option<Time>,
        cache_hit: bool,
        mut notes: Vec<(String, String)>,
        scope: &Scope,
        dependencies: TraceDependencies<'_>,
    ) {
        // The chain is disclosed on every event of a non-empty-chain resolution;
        // rendered here, inside the tracing gate, so an untraced issue never pays
        // for the string.
        notes.extend(scope_notes(scope));
        if recording.tracer.wants_digests() {
            if let Some(digest) = dependencies.digest() {
                notes.push((DIGEST_NOTE.to_string(), digest));
            }
        }
        if recording.tracer.wants_dependencies() {
            dependencies.append(&mut notes);
        }
        let event = TraceEvent {
            target: request.target.as_str().to_string(),
            thread: thread_label(),
            started,
            ended: self.clock.as_ref().map(|clock| clock.now()),
            cache_hit,
            span: span.unwrap_or(0),
            parent,
            // The authority this hop ran under, mirrored from `Capability::scopes`
            // (None = root). Recorded only while tracing, so the clone is off the
            // hot path.
            capability: capability.scopes().map(|s| s.iter().cloned().collect()),
            notes,
        };
        recording.record_local(request.verb, event);
    }

    /// Report a CAPABILITY DENIAL into the resolution's [`TraceScope`] — the
    /// refusal itself, as an event, tagged [`DENIED_NOTE`] with the scope the
    /// caller lacked.
    ///
    /// A sibling of [`trace_record`](Self::trace_record) rather than a call into
    /// it, because the two disagree about time on purpose: `trace_record` stamps
    /// `ended` from the clock, and nothing ran here. `started`/`ended` stay
    /// `None` and `cache_hit` is `false`, which is the honest reading of a
    /// request that was refused before dispatch.
    ///
    /// Why the kernel is the only place this can be reported: the capability
    /// floor is enforced BEFORE the endpoint is entered (that is the whole point
    /// of "declared = enforced"), so no in-endpoint observer — and no
    /// `trace_note` — can ever see it. A refused authority is a security fact,
    /// and this is the sole point that holds both the target and the authority
    /// it was refused under.
    #[allow(clippy::too_many_arguments)]
    fn trace_denial(
        &self,
        trace: &Option<TraceScope>,
        request: &Request,
        capability: &Capability,
        span: Option<u64>,
        parent: Option<u64>,
        lacking: &str,
        alias: Option<&AliasHop>,
        answered: Option<&Iri>,
        levels: &LevelPath,
        scope: &Scope,
    ) {
        let Some(trace_scope) = trace else {
            return;
        };
        // A denial on a REWRITTEN target is the failure shape this whole primitive
        // has to defend against: the capability check runs against the backing name
        // (decision 1), so a grant that still names the pre-alias scope fails by
        // simply not holding. Carrying the hop on the denial event is what stops
        // that from being invisible.
        let mut notes = vec![(DENIED_NOTE.to_string(), lacking.to_string())];
        notes.extend(provenance_notes(
            trace,
            alias,
            answered,
            levels,
            &[],
            &[],
            &[],
        ));
        notes.extend(scope_notes(scope));
        let event = TraceEvent {
            target: request.target.as_str().to_string(),
            thread: thread_label(),
            // Nothing ran: no start, no end.
            started: None,
            ended: None,
            cache_hit: false,
            span: span.unwrap_or(0),
            parent,
            // The authority that was NOT enough — the other half of the fact,
            // beside the scope named in the note.
            capability: capability.scopes().map(|s| s.iter().cloned().collect()),
            notes,
        };
        trace_scope.record_local(request.verb, event);
    }

    /// Report a `Meta` the endpoint answered with [`Endpoint::meta_failure`] (ledger #4079)
    /// into the resolution's [`TraceScope`]: an event tagged [`FAILED_NOTE`] with the
    /// error's kind (no message: it may carry a path or a host), in the shape
    /// [`trace_denial`](Self::trace_denial) established. Nothing ran and nothing is
    /// stored, so `started`/`ended` stay `None` and `cache_hit` is `false`. Out of line,
    /// so the resolution path's frame pays nothing for it.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn trace_meta_failure(
        &self,
        trace: &Option<TraceScope>,
        request: &Request,
        capability: &Capability,
        span: Option<u64>,
        parent: Option<u64>,
        error: &Error,
        alias: Option<&AliasHop>,
        answered: Option<&Iri>,
        levels: &LevelPath,
        scope: &Scope,
    ) {
        let Some(trace_scope) = trace else {
            return;
        };
        let mut notes = vec![(FAILED_NOTE.to_string(), error.kind().to_string())];
        notes.extend(provenance_notes(
            trace,
            alias,
            answered,
            levels,
            &[],
            &[],
            &[],
        ));
        notes.extend(scope_notes(scope));
        let event = TraceEvent {
            target: request.target.as_str().to_string(),
            thread: thread_label(),
            started: None,
            ended: None,
            cache_hit: false,
            span: span.unwrap_or(0),
            parent,
            capability: capability.scopes().map(|s| s.iter().cloned().collect()),
            notes,
        };
        trace_scope.record_local(request.verb, event);
    }

    /// Report a NESTING-BUDGET refusal into the resolution's [`TraceScope`] — the
    /// refusal itself, as an event, tagged [`DEPTH_NOTE`] with the depth the
    /// request would have run at. The shape [`trace_denial`](Self::trace_denial)
    /// established: nothing ran, so `started`/`ended` stay `None` and `cache_hit`
    /// is `false`; the alias hop and the chain ride along so an observer can see
    /// which name, under which rewrite, in which chain, asked for one level too
    /// many. The `parent` is the invocation that asked — the place a cycle shows.
    #[allow(clippy::too_many_arguments)]
    fn trace_depth(
        &self,
        trace: &Option<TraceScope>,
        request: &Request,
        capability: &Capability,
        span: Option<u64>,
        parent: Option<u64>,
        depth: u32,
        alias: Option<&AliasHop>,
        scope: &Scope,
    ) {
        let Some(trace_scope) = trace else {
            return;
        };
        let mut notes = vec![(DEPTH_NOTE.to_string(), depth.to_string())];
        notes.extend(alias_notes(alias));
        notes.extend(scope_notes(scope));
        let event = TraceEvent {
            target: request.target.as_str().to_string(),
            thread: thread_label(),
            // Nothing ran: no start, no end.
            started: None,
            ended: None,
            cache_hit: false,
            span: span.unwrap_or(0),
            parent,
            capability: capability.scopes().map(|s| s.iter().cloned().collect()),
            notes,
        };
        trace_scope.record_local(request.verb, event);
    }

    /// Record a resolution that MISSED where the miss is not the whole story: after
    /// a rewrite (the alias fired, and nothing was bound at the name it produced),
    /// or inside a non-empty chain (the name may well be bound in the root, and the
    /// chain is why it was not reached). Nothing ran, so — like a denial — no
    /// observer inside an endpoint can ever report it. A plain miss in the empty
    /// chain records nothing, unchanged. Miss spans omit dependency notes so a
    /// concealed refusal and a miss have the same notes.
    #[allow(clippy::too_many_arguments)]
    fn trace_miss(
        &self,
        trace: &Option<TraceScope>,
        (target, verb): (&Iri, Verb),
        capability: &Capability,
        span: Option<u64>,
        parent: Option<u64>,
        alias: Option<&AliasHop>,
        scope: &Scope,
    ) {
        let Some(trace_scope) = trace else {
            return;
        };
        if alias.is_none() && scope.is_empty() {
            return;
        }
        let mut notes = alias_notes(alias);
        if alias.is_some() {
            notes.push((ALIAS_MISS_NOTE.to_string(), target.as_str().to_string()));
        }
        notes.extend(scope_notes(scope));
        if !scope.is_empty() {
            notes.push((SCOPE_MISS_NOTE.to_string(), target.as_str().to_string()));
        }
        let event = TraceEvent {
            target: target.as_str().to_string(),
            thread: thread_label(),
            started: None,
            ended: None,
            cache_hit: false,
            span: span.unwrap_or(0),
            parent,
            capability: capability.scopes().map(|s| s.iter().cloned().collect()),
            notes,
        };
        trace_scope.record_local(verb, event);
    }

    /// Record a resolution that landed on a LIMITER: the request is about to be
    /// answered `Unresolved` exactly as an unbound name would be, so — like a
    /// confined miss — the trace is the only place the fact can show. The
    /// [`trace_denial`](Self::trace_denial) shape: nothing ran, `started`/`ended`
    /// stay `None`, `cache_hit` is `false`; the alias hop and the chain ride along.
    /// See [`LIMITED_NOTE`] for why this records when a plain miss does not.
    #[allow(clippy::too_many_arguments)]
    fn trace_limited(
        &self,
        trace: &Option<TraceScope>,
        request: &Request,
        capability: &Capability,
        span: Option<u64>,
        parent: Option<u64>,
        alias: Option<&AliasHop>,
        answered: Option<&Iri>,
        levels: &LevelPath,
        scope: &Scope,
    ) {
        let Some(trace_scope) = trace else {
            return;
        };
        let mut notes = vec![(
            LIMITED_NOTE.to_string(),
            request.target.as_str().to_string(),
        )];
        notes.extend(provenance_notes(
            trace,
            alias,
            answered,
            levels,
            &[],
            &[],
            &[],
        ));
        notes.extend(scope_notes(scope));
        let event = TraceEvent {
            target: request.target.as_str().to_string(),
            thread: thread_label(),
            started: None,
            ended: None,
            cache_hit: false,
            span: span.unwrap_or(0),
            parent,
            capability: capability.scopes().map(|s| s.iter().cloned().collect()),
            notes,
        };
        trace_scope.record_local(request.verb, event);
    }

    /// The denial message for an unmet capability floor. When the target arrived
    /// through a rewrite it names the hop, and — if the caller's own grants mention
    /// a namespace this table rewrites — says plainly that the grant looks
    /// un-migrated. Authority is never rewritten to make the check pass (that is how
    /// a silent *grant* is manufactured); the mismatch is reported instead.
    ///
    /// A FAMILY requirement (`prefix*`, satisfied by any held grant under the prefix,
    /// as `cap_satisfies` reads it) also says so, because the endpoint is never
    /// entered and cannot explain it itself (ledger #1292):
    /// "capability does not grant `urn:cap:script:run:open-*` (declared by `…`; any
    /// grant under `urn:cap:script:run:open-` satisfies it)". An exact requirement's
    /// text is unchanged byte for byte; other repos' tests match it.
    fn denial_message(
        &self,
        scope: &str,
        input: Option<&str>,
        request: &Request,
        capability: &Capability,
        alias: Option<&AliasHop>,
    ) -> String {
        let target = request.target.as_str();
        // An input's scope names the input (ledger #4814); an action's sentence is unchanged.
        let by = match input {
            None => format!("declared by `{target}`"),
            Some(input) => format!("declared by `{target}` for the input `{input}`"),
        };
        let mut message = match scope.strip_suffix('*') {
            None => format!("capability does not grant `{scope}` ({by})"),
            Some("") => {
                format!("capability does not grant `{scope}` ({by}; any grant at all satisfies it)")
            }
            Some(prefix) => format!(
                "capability does not grant `{scope}` ({by}; any grant under `{prefix}` \
                 satisfies it)"
            ),
        };
        let Some(hop) = alias else {
            return message;
        };
        message.push_str(&format!(" — target arrived via alias `{hop}`"));
        let (Some(table), Some(held)) = (self.aliases.as_ref(), capability.scopes()) else {
            return message;
        };
        let stale = table.scopes_naming_stale_namespaces(held.iter());
        if !stale.is_empty() {
            message.push_str(&format!(
                "; the capability holds {} — scope(s) naming a namespace this table \
                 rewrites, so the grant may not have been migrated with the resource",
                stale
                    .iter()
                    .map(|s| format!("`{s}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        message
    }

    /// Issue a request: return a valid cached representation if one exists,
    /// otherwise resolve, invoke the endpoint, and cache the result if cacheable.
    pub async fn issue(&self, request: Request, capability: &Capability) -> Result<Representation> {
        // Top-level entry: no parent span (this is a trace root if one is recording
        // via the globally-installed tracer).
        let trace = self.global_scope();
        collected(
            self.issue_validated(
                request,
                capability,
                IssueCtx {
                    trace,
                    ..IssueCtx::top()
                },
            )
            .await,
        )
        .await
    }

    /// Issue a request in a **resolution chain** other than the plain root: the
    /// corridors `scope` injects are consulted ahead of the root — shadowing it
    /// for this request and for every sub-request it gives rise to — and, if the
    /// scope is [severed](Scope::sever), the root is not consulted at all. With
    /// [`Scope::empty`] this is [`issue`](Self::issue).
    ///
    /// # ★ This is authority, and it is the host's
    ///
    /// A corridor placed ahead of the root can stand in for any door — bind
    /// `urn:personal:contacts` in one and every sub-request of this resolution
    /// that asks for contacts gets the corridor's answer. So the widening face of
    /// the chain lives here, on the kernel, reachable only by whoever holds it: the
    /// same trust line as [`Capability::root`], and the same reason
    /// `Invocation::issue_under` is private (`docs/design/sub-request-authority.md`
    /// — an authority-carrying sub-request takes its authority from the kernel,
    /// never from its caller). From inside an endpoint the only chain-changing
    /// operation is [`Invocation::confine`], which is strictly narrowing.
    ///
    /// Two things the chain does not touch: `urn:kernel:*` is intercepted ahead of
    /// it, so no corridor can shadow a kernel operation and a severed chain still
    /// reaches them, capability-gated as ever; and the declared-capability floor
    /// runs unchanged against whichever endpoint the chain resolved to.
    ///
    /// The cache is partitioned by the chain's [fingerprint](Scope::fingerprint),
    /// which is computed over the corridors' **names** — see [`Scope`] on what a
    /// name claims, and why an unnamed corridor never shares.
    ///
    /// One name, two contexts, two resources — and two cache entries:
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType, Representation,
    ///     Request, Scope, Verb,
    /// };
    ///
    /// // The root binds `urn:doc:title`…
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
    ///     Exact::new("urn:doc:title"),
    ///     FnEndpoint::new("title", |_| {
    ///         Ok(Representation::new(ReprType::new("text/plain"), b"resource oriented computing".to_vec())
    ///             .cacheable())
    ///     }),
    /// )));
    /// // …and so does a corridor the host injects for one request: the SAME name.
    /// let at_six = Arc::new(EndpointSpace::new().bind(
    ///     Exact::new("urn:doc:title"),
    ///     FnEndpoint::new("title-at-six", |_| {
    ///         Ok(Representation::new(ReprType::new("text/plain"), b"as it stood at 18:00".to_vec())
    ///             .cacheable())
    ///     }),
    /// ));
    /// let root = Capability::root();
    /// let title = || Request::new(Verb::Source, Iri::parse("urn:doc:title").unwrap());
    /// let six_pm = Scope::empty().with_named(Iri::parse("urn:ctx:six-pm").unwrap(), at_six);
    ///
    /// // The corridor is consulted ahead of the root, so it shadows the root's door.
    /// let here = block_on(kernel.issue(title(), &root)).unwrap();
    /// let there = block_on(kernel.issue_in(title(), &root, six_pm)).unwrap();
    /// assert_eq!(here.bytes, b"resource oriented computing");
    /// assert_eq!(there.bytes, b"as it stood at 18:00");
    ///
    /// // Two entries, because the chain is part of the key: neither answer can be
    /// // served to the other context.
    /// assert_eq!(kernel.cache_len(), 2);
    /// ```
    pub async fn issue_in(
        &self,
        request: Request,
        capability: &Capability,
        scope: Scope,
    ) -> Result<Representation> {
        let trace = self.global_scope();
        collected(
            self.issue_validated(
                request,
                capability,
                IssueCtx {
                    trace,
                    scope,
                    ..IssueCtx::top()
                },
            )
            .await,
        )
        .await
    }

    /// Issue a request, recording every invocation of **this resolution** into
    /// `tracer` — isolated from any other traced resolution running concurrently on
    /// the same kernel. Each call gets its own span-id space (starting at 0), so
    /// returned spans are self-contained and re-basable. This is the
    /// concurrency-safe form of [`set_tracer`](Self::set_tracer) + issue: a wire
    /// server tracing one connection's call must use this, or concurrent tenants'
    /// events interleave into whichever collector was installed last.
    ///
    /// ★ **It is EXCLUSIVE of the globally-installed tracer**, not additive: this
    /// resolution records into `tracer` and into nothing else, so a host that calls
    /// [`set_tracer`](Self::set_tracer) *and* routes some resolutions through here
    /// will not see those resolutions in the global collector. That is deliberate —
    /// the alternative is a double-write, and a per-connection trace wants exactly one
    /// destination — but it is a behavioral contract you would otherwise only find by
    /// reading `issue_answer`, which is not where a host author looks.
    pub async fn issue_traced(
        &self,
        request: Request,
        capability: &Capability,
        tracer: Arc<dyn Tracer>,
    ) -> Result<Representation> {
        collected(
            self.issue_validated(
                request,
                capability,
                IssueCtx {
                    trace: Some(TraceScope::new(tracer)),
                    ..IssueCtx::top()
                },
            )
            .await,
        )
        .await
    }

    /// Issue a request as a **run** a door minted (ledger #1546, decisions 7 and 8): under
    /// `context`'s deadline and pools, inherited by every sub-request and only narrowed
    /// on the way down. Its request pool is capped by [`with_max_requests`](Self::with_max_requests).
    /// [`issue`](Self::issue) is this with
    /// [`IssueContext::new`](crate::IssueContext::new).
    ///
    /// The deadline is READ, not enforced, by the kernel: an endpoint sees it as
    /// [`Invocation::not_after`](crate::Invocation::not_after) and
    /// [`time_left`](crate::Invocation::time_left), and a budgeted module takes the least of
    /// its own bound and what the run has left. The retry limit narrows the pool the kernel
    /// mints from the capability ([`with_retry_budget`](Self::with_retry_budget)); on a
    /// kernel with no retry budget it is dropped. A door that serves one principal's several
    /// requests as ONE run passes clones of one context, and they share its pool.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     Capability, EndpointSpace, Exact, FixedClock, FnEndpoint, IssueContext, Iri, Kernel,
    ///     ReprType, Representation, Request, Time, Verb,
    /// };
    ///
    /// // An endpoint that reports how long its run has left.
    /// let left = FnEndpoint::new("left", |inv| {
    ///     let ms = inv.time_left().map(|d| d.as_millis().to_string()).unwrap_or_default();
    ///     Ok(Representation::new(ReprType::new("text/plain"), ms.into_bytes()))
    /// });
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(Exact::new("urn:left"), left)))
    ///     .with_clock(Arc::new(FixedClock::at(1_000)));
    /// let run = IssueContext::new().with_not_after(Time::from_millis(1_250));
    /// let read = Request::new(Verb::Source, Iri::parse("urn:left").unwrap());
    /// let answer = block_on(kernel.issue_with_context(read, &Capability::root(), run)).unwrap();
    /// assert_eq!(answer.bytes, b"250");
    /// ```
    pub async fn issue_with_context(
        &self,
        request: Request,
        capability: &Capability,
        context: crate::run::IssueContext,
    ) -> Result<Representation> {
        let trace = self.global_scope();
        collected(
            self.issue_validated(
                request,
                capability,
                IssueCtx {
                    trace,
                    run: context,
                    ..IssueCtx::top()
                },
            )
            .await,
        )
        .await
    }

    /// [`issue`](Self::issue), answering with the body **as the endpoint produced it**
    /// (ledger #2237): a buffer ([`Body::Bytes`], shared, so a cache hit copies nothing), a
    /// body that can be read again ([`Body::Replay`]), or a one-shot stream
    /// ([`Body::Once`]). The bytes entry points are this, a streamed body collected under
    /// the run's byte pool ([`with_stream_memory`](Self::with_stream_memory)).
    ///
    /// Caching is unchanged for a body that can be read again: it is stored and served
    /// as bytes are. A one-shot body is never stored, and the uncached note says
    /// `one-shot body` ([`UNCACHED_NOTE`]). A cut invalidates lookups, not open readers: a
    /// body already handed out is read to its end as the version it was.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType, Representation,
    ///     Request, Verb,
    /// };
    ///
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
    ///     Exact::new("urn:doc"),
    ///     FnEndpoint::new("doc", |_| {
    ///         Ok(Representation::new(ReprType::new("text/plain"), b"v1".to_vec()).cacheable())
    ///     }),
    /// )));
    /// let read = || Request::new(Verb::Source, Iri::parse("urn:doc").unwrap());
    /// let held = block_on(kernel.issue_body(read(), &Capability::root())).unwrap();
    /// assert!(kernel.is_cached(&read(), &Capability::root()));
    /// // A cut invalidates the lookup; the body already handed out still reads its version.
    /// kernel.cut("urn:doc");
    /// assert!(!kernel.is_cached(&read(), &Capability::root()));
    /// assert_eq!(held.bytes.as_bytes().unwrap(), &b"v1"[..]);
    /// ```
    pub async fn issue_body(
        &self,
        request: Request,
        capability: &Capability,
    ) -> Result<Representation<Body>> {
        let trace = self.global_scope();
        self.issue_validated(
            request,
            capability,
            IssueCtx {
                trace,
                buffer: false,
                ..IssueCtx::top()
            },
        )
        .await
        .map(Answer::into_body)
    }

    /// [`issue_body`](Self::issue_body) as a **run** a door minted, under `context`'s
    /// deadline and retry limit ([`issue_with_context`](Self::issue_with_context)). A
    /// one-shot body ends at the run's deadline: the first chunk that arrives once the
    /// kernel's clock reads past `not_after` is replaced by `OverBudget`, and the stream
    /// ends there, so a live feed never outlives its run and never ends as if it were
    /// whole.
    pub async fn issue_body_with_context(
        &self,
        request: Request,
        capability: &Capability,
        context: crate::run::IssueContext,
    ) -> Result<Representation<Body>> {
        let trace = self.global_scope();
        self.issue_validated(
            request,
            capability,
            IssueCtx {
                trace,
                run: context,
                buffer: false,
                ..IssueCtx::top()
            },
        )
        .await
        .map(Answer::into_body)
    }

    /// Issue a request as `issue` describes it (ledger #2402), answering with the body **as
    /// the endpoint produced it** ([`issue_body`](Self::issue_body)): in a resolution chain,
    /// with an upstream stage's provenance folded in, as part of a run, traced, and with a
    /// live body attached as the value of one named argument. Every part is optional
    /// ([`BodyIssue`](crate::BodyIssue)); with none set this is [`issue_body`](Self::issue_body).
    ///
    /// The form an engine runs a pipeline stage through: the upstream's body attached to the
    /// stage's `content`, so a stage that declares `content`
    /// [`reads_body`](crate::ArgSpec::reads_body) starts reading while the upstream is still
    /// producing, and one that does not is handed the body collected under the run's byte
    /// budget, exactly as a by-value pipe would have handed it.
    ///
    /// ```
    /// use std::collections::BTreeSet;
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     BodyIssue, Body, Capability, EndpointSpace, Exact, Expiry, FnEndpoint, Iri, Kernel,
    ///     Provenance, ReprType, Representation, Request, Thread, Verb,
    /// };
    ///
    /// // A stage that does not read a body: `content` arrives inline, collected by the kernel.
    /// let echo = FnEndpoint::new("echo", |inv| {
    ///     let text = inv.inline_str("content")?.to_uppercase();
    ///     Ok(Representation::new(ReprType::new("text/plain"), text.into_bytes()).cacheable())
    /// });
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(Exact::new("urn:echo"), echo)));
    /// let upstream = Provenance::new(Expiry::Never, BTreeSet::from([Thread::from("urn:doc")]));
    /// let issue = BodyIssue::new()
    ///     .with_incoming(upstream)
    ///     .attach("content", Body::from(b"hello".to_vec()));
    /// let read = Request::new(Verb::Source, Iri::parse("urn:echo").unwrap());
    /// let answer = block_on(kernel.issue_body_with(read, &Capability::root(), issue)).unwrap();
    /// assert_eq!(answer.bytes.as_bytes().unwrap(), &b"HELLO"[..]);
    /// // The upstream's thread rides the answer: cutting `urn:doc` invalidates it.
    /// assert!(answer.threads().contains(&Thread::from("urn:doc")));
    /// ```
    pub async fn issue_body_with(
        &self,
        request: Request,
        capability: &Capability,
        issue: crate::run::BodyIssue,
    ) -> Result<Representation<Body>> {
        let (request, ctx) = self.body_issue(request, issue, false)?;
        self.issue_validated(request, capability, ctx)
            .await
            .map(Answer::into_body)
    }

    /// [`issue_body_with`](Self::issue_body_with), answering with bytes: a streamed answer
    /// collected under the run's byte budget, refused with `OverBudget` past it, as every
    /// bytes entry point does.
    pub async fn issue_with(
        &self,
        request: Request,
        capability: &Capability,
        issue: crate::run::BodyIssue,
    ) -> Result<Representation> {
        let (request, ctx) = self.body_issue(request, issue, true)?;
        collected(self.issue_validated(request, capability, ctx).await).await
    }

    /// The request and resolution context a [`BodyIssue`](crate::BodyIssue) describes: its
    /// body attached under a content id ([`crate::endpoint::attachment_id`]) the request
    /// carries as the argument, its chain, upstream, run and tracer. Refuses a body
    /// attached to a `Meta` request, or under a name the request already carries.
    fn body_issue(
        &self,
        mut request: Request,
        issue: crate::run::BodyIssue,
        buffer: bool,
    ) -> Result<(Request, IssueCtx<'static>)> {
        let crate::run::BodyIssue {
            scope,
            incoming,
            mut context,
            tracer,
            attach,
        } = issue;
        if let Some((name, body)) = attach {
            if request.verb == Verb::Meta {
                return Err(Error::InvalidArgument {
                    name,
                    detail: "a Meta request reads no argument as a body; attach it to the \
                             verb that reads one"
                        .to_string(),
                });
            }
            if request.args.contains_key(&name) {
                return Err(Error::InvalidArgument {
                    name,
                    detail: format!(
                        "{}: the request carries it and a body is attached under it",
                        crate::GIVEN_TWICE
                    ),
                });
            }
            let (id, nonce) = crate::endpoint::attachment_id(&body);
            request = request.with_arg(name, ArgRef::Content(id));
            context = context.with_attached(id, body, nonce);
        }
        let trace = match tracer {
            Some(tracer) => Some(TraceScope::new(tracer)),
            None => self.global_scope(),
        };
        Ok((
            request,
            IssueCtx {
                incoming,
                trace,
                scope,
                run: context,
                buffer,
                ..IssueCtx::top()
            },
        ))
    }

    /// [`settle_attached`](Self::settle_attached), boxed, when a body is attached; `None`
    /// otherwise. Out of line and boxed so that neither its state nor its setup widens the
    /// frame of the one resolution path, which a nesting of [`DEFAULT_MAX_DEPTH`]
    /// sub-requests stacks 64 deep.
    #[inline(never)]
    fn settling<'a>(
        &'a self,
        request: &'a mut Request,
        run: &'a mut crate::run::IssueContext,
        capability: &'a Capability,
        readers: Readers,
    ) -> Option<Settling<'a>> {
        run.attached()?;
        Some(Box::pin(async move {
            self.settle_attached(request, run, capability, &readers)
                .await
        }))
    }

    /// Hand an attached body over the way the endpoint declared it reads `request`'s
    /// arguments (ledger #2402): each argument carrying the run's attached content id that
    /// is not in `readers` is collected under the run's byte budget and replaced by its
    /// inline bytes, and the body is detached once no argument names it any more, so
    /// nothing below can reach it. The run is left ADMITTED against `capability`, so the
    /// bytes drawn are drawn from the pool the endpoint then runs under (admitting it again
    /// changes nothing). The names collected, in order; empty when nothing is attached.
    ///
    /// Past the budget: `OverBudget` naming the argument, never a shorter value. A one-shot
    /// body two undeclared arguments name is read by the first and refused (`Conflict`) for
    /// the second.
    async fn settle_attached(
        &self,
        request: &mut Request,
        run: &mut crate::run::IssueContext,
        capability: &Capability,
        readers: &[String],
    ) -> Result<Vec<String>> {
        let Some(id) = run.attached().map(|attached| *attached.id()) else {
            return Ok(Vec::new());
        };
        let carrying: Vec<String> = request
            .args
            .iter()
            .filter(|(_, value)| matches!(value, ArgRef::Content(c) if *c == id))
            .map(|(name, _)| name.clone())
            .collect();
        let undeclared: Vec<String> = carrying
            .iter()
            .filter(|name| !readers.contains(name))
            .cloned()
            .collect();
        if undeclared.is_empty() {
            return Ok(Vec::new());
        }
        let admitted = run
            .clone()
            .admitted(self.retry.as_ref(), &self.memory, capability);
        let budget = admitted
            .memory_budget()
            .cloned()
            .unwrap_or_else(|| crate::MemoryBudget::new(crate::run::DEFAULT_STREAM_MEMORY));
        let attached = admitted
            .attached()
            .expect("the attachment survives admission");
        for name in &undeclared {
            let body = attached.body_for(&id).flatten().ok_or_else(|| {
                Error::Conflict(format!(
                    "argument `{name}` names one-shot content {id}, already read once"
                ))
            })?;
            let bytes = body
                .collect_within(&budget)
                .await
                .map_err(|error| match error {
                    Error::OverBudget { detail } => Error::OverBudget {
                        detail: format!(
                            "argument `{name}` is not declared `reads_body`, so the kernel \
                         collected the body attached to it: {detail}"
                        ),
                    },
                    other => other,
                })?;
            request
                .args
                .insert(name.clone(), ArgRef::Inline(bytes.to_vec()));
        }
        *run = if undeclared.len() == carrying.len() {
            admitted.without_attached()
        } else {
            admitted
        };
        Ok(undeclared)
    }

    /// [`issue_with_context`](Self::issue_with_context), recording this resolution into
    /// `tracer` exactly as [`issue_traced`](Self::issue_traced) does: the form a wire
    /// server that carries a caller's context and traces per connection calls.
    pub async fn issue_traced_with_context(
        &self,
        request: Request,
        capability: &Capability,
        tracer: Arc<dyn Tracer>,
        context: crate::run::IssueContext,
    ) -> Result<Representation> {
        collected(
            self.issue_validated(
                request,
                capability,
                IssueCtx {
                    trace: Some(TraceScope::new(tracer)),
                    run: context,
                    ..IssueCtx::top()
                },
            )
            .await,
        )
        .await
    }

    /// Issue a request whose input was produced by an upstream pipe stage, folding
    /// that upstream's [`Provenance`] (expiry + golden threads) into the result's
    /// effective cacheability. So `source <X> | transform` is no more cacheable than
    /// `X` — cacheability flows down the pipe — and cutting `X`'s thread invalidates
    /// the transformed result too. The engine passes this for each pipe stage; plain
    /// [`issue`](Self::issue) is the no-upstream case. Cache reuse also requires
    /// matching incoming expiry and threads: identical request bytes alone do not
    /// make an answer computed under another upstream valid here. The cache keeps
    /// one upstream variant per request/authority/scope key. An upstream of
    /// [`Expiry::Never`] with no threads contributes nothing, so it is no upstream: it
    /// shares its entry with plain [`issue`](Self::issue) (ledger #2926).
    pub async fn issue_with_incoming(
        &self,
        request: Request,
        capability: &Capability,
        incoming: Provenance,
    ) -> Result<Representation> {
        self.issue_with_incoming_in(request, capability, incoming, Scope::empty())
            .await
    }

    /// [`issue_with_incoming`](Self::issue_with_incoming) **in a resolution chain**
    /// — the pipe stage resolved in `scope` ([`issue_in`](Self::issue_in)'s chain)
    /// with the upstream's provenance folded in exactly as in the empty chain. This
    /// is what lets an engine run a whole pipeline inside one chain, stage by stage,
    /// instead of resolving every stage in the plain root; the empty chain is
    /// [`issue_with_incoming`](Self::issue_with_incoming) exactly.
    pub async fn issue_with_incoming_in(
        &self,
        request: Request,
        capability: &Capability,
        incoming: Provenance,
        scope: Scope,
    ) -> Result<Representation> {
        let trace = self.global_scope();
        collected(
            self.issue_validated(
                request,
                capability,
                IssueCtx {
                    incoming: Some(incoming),
                    trace,
                    scope,
                    ..IssueCtx::top()
                },
            )
            .await,
        )
        .await
    }

    /// The Meta arm of [`issue_answer`](Self::issue_answer), boxed: the endpoint's description,
    /// rendered or transrepted to the requested type. Out of line and boxed, like
    /// [`settling`](Self::settling), so that neither its state nor its temporaries widen the
    /// frame of the resolution path, which a nesting of [`DEFAULT_MAX_DEPTH`] sub-requests
    /// stacks 64 deep (ledger #2688).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)] // the facts of the resolution the description is for
    fn meta_answering<'a>(
        &'a self,
        endpoint: &'a Arc<dyn Endpoint>,
        delegated: Option<Arc<crate::grant::Grant>>,
        request: &'a Request,
        bindings: &'a Bindings,
        capability: &'a Capability,
        span: Option<u64>,
        trace: &'a Option<TraceScope>,
        scope: &'a Scope,
        levels: &'a LevelPath,
        depth: u32,
        started: Option<Time>,
        run: &'a crate::run::IssueContext,
        pool: &'a mut Option<crate::MemoryBudget>,
        reach: &'a mut u32,
        clean: &'a mut bool,
        why: &'a mut Uncached,
    ) -> MetaAnswering<'a> {
        Box::pin(async move {
            // Selection-driven Meta: the renderer emits the endpoint's description in its
            // *canonical* serializations (Turtle, and JSON/text where the renderer supports
            // them). Any other requested type is produced by transrepting the canonical
            // Turtle through a *selected* transreptor chain — so metadata rendering rides
            // the same transreptor model as everything else, with no per-format logic and no
            // hardcoded transreptor IRIs here.
            let renderer = self
                .meta
                .as_ref()
                .ok_or_else(|| Error::Endpoint("no Meta renderer configured".to_string()))?;
            // The RESOLVED scope: this request's chain with its level stack replaced by
            // the levels the endpoint was found in, the chain its invocation would run in.
            let resolved_scope = scope.descend(levels.clone());
            // A forwarder (a view, a named request) is described by its TARGET's contract
            // (ledger #2513; `forward.rs`), the target resolved where the forward itself
            // resolves it: in the forwarder's resolved scope, its own level first (audit
            // C6). Resolving it in the request's chain instead described the root's binding
            // of a name a level shadows, while a `Source` through the view reached the
            // level's (ledger #3867).
            let mut description =
                self.meta_description(endpoint, &request.target, &resolved_scope, capability)?;
            // ★ AUTHORITY THE CALLER DOES NOT HOLD IS STATED (ledger #4163): the fixed grant
            // the host gave this door, which replaces the caller's capability on each
            // sub-request the endpoint issues under it. Only the kernel says this, so
            // whatever `describe()` put here is replaced.
            description.delegations = delegated
                .map(|grant| vec![grant.delegation(request.target.as_str())])
                .unwrap_or_default();
            let target = meta_target(request);
            let policy = meta_policy(request)?;
            let rendered = match renderer.render(&description, &target) {
                Ok(repr) => repr.cacheable().into_body(),
                // The renderer doesn't emit this type directly — transrept the canonical
                // Turtle to it.
                // The steps run in the RESOLVED scope — where the endpoint described
                // was found — so a transreptor its own level binds is the one that
                // converts its description (space-scoped transreptors).
                Err(_) => {
                    let admitted =
                        run.clone()
                            .admitted(self.retry.as_ref(), &self.memory, capability);
                    *pool = admitted.memory_budget().cloned();
                    let invocation = Invocation::with_issuer(request, bindings, capability, self)
                        .with_span(span)
                        .with_trace(trace.clone())
                        .with_scope(resolved_scope)
                        .with_depth(depth)
                        .with_run(admitted);
                    let rendered = self
                        .transrept_meta(&description, &target, &policy, &invocation)
                        .await?;
                    *reach = invocation.reach();
                    *clean = invocation.is_clean();
                    why.deps = invocation.take_volatile_dependencies();
                    rendered
                }
            };
            // A description is a function of the BINDING, not of any state, so the
            // one thread it hangs from is the binding-change thread — every face,
            // the canonical rendering and a transrepted one alike (ledger #26).
            // And no longer than the description says it may be kept: a contract
            // that can change while it stays bound (a mount's) states a bound, and
            // nothing would cut the binding thread for it (ledger #1579).
            let bound = description.contract_caching.expiry_at(started);
            let expiry = rendered.expiry.most_restrictive(bound);
            let mut rendered = rendered.depends_on(BINDINGS_THREAD);
            // A context that crosses (ledger #5659): the description was resolved in it,
            // so it hangs from the thread named for it, rendered or transrepted alike, as
            // an endpoint's answer does (`invocation_for`).
            for name in scope.crossing() {
                rendered = rendered.depends_on(name.as_str());
            }
            Ok(rendered.with_expiry(expiry))
        })
    }

    /// A `urn:kernel:*` operation's answer, served or computed: the kernel-operation arm of
    /// [`issue_answer`](Self::issue_answer). Out of line and synchronous (a kernel operation
    /// issues no sub-request and refuses an attached body), so its temporaries never widen
    /// the frame of the resolution path, which a nesting of [`DEFAULT_MAX_DEPTH`]
    /// sub-requests stacks 64 deep. In a debug build every local of an async body takes its
    /// own stack slot, so this arm alone cost each level of that nesting several KiB (ledger
    /// #2688).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)] // the facts `issue_answer` destructured, moved in whole
    fn answer_kernel_op(
        &self,
        op: &str,
        mut request: Request,
        capability: &Capability,
        run: &crate::run::IssueContext,
        scope: Scope,
        trace: Option<TraceScope>,
        parent: Option<u64>,
        incoming: Option<Provenance>,
        buffer: bool,
        alias: Option<AliasHop>,
        taken: crate::cache::CutSnapshot,
    ) -> Result<Answer> {
        // The operation's declared defaults, injected before its identity is taken,
        // exactly as for an endpoint below (ledger #19).
        let verb = request.verb;
        let defaulted = crate::kernel_ops::description(op)
            .map(|description| prefill(&mut request, Floor::of(&description).defaults(verb)))
            .unwrap_or_default();
        // A kernel operation reads no argument as a body, and its arguments are small
        // values: an attached body is REFUSED here rather than collected (ledger
        // #2402), which keeps an await, and the stack it costs on every frame of a deep
        // resolution, out of this path.
        refuse_attached_to_kernel_op(&request, run)?;
        let mut key = CacheKey::new(request.id(), capability_key(capability));
        // The chain this answer is a function of, for its key and its trace event:
        // the caller's for the operations whose subject it is, else the empty one
        // (a kernel operation is resolved ahead of the chain).
        let chain_dependent = crate::kernel_ops::depends_on_chain(op);
        if chain_dependent {
            key = key.in_scope(scope.fingerprint());
        }
        // ★ `urn:kernel:grant` answers the ISSUER's grant (ledger #4856), which neither the
        // request, the capability nor the chain names: two endpoints with different grants
        // issue the same request under the same capability in the same chain. So the
        // grant's identity (its prefix and its capability, or "none") is folded into the
        // key's capability fingerprint, and each grant's answer is cached under its own
        // key, never served to the holder of another.
        let issuer_grant = run.issuer_grant().map(Arc::as_ref);
        if op == "grant" {
            key.capability = grant_keyed(key.capability, issuer_grant);
        }
        let empty_chain = Scope::empty();
        let event_chain = if chain_dependent {
            &scope
        } else {
            &empty_chain
        };
        let cacheable_verb = request.verb.is_cacheable();
        let started = self.now_stamp();
        // ★ A KERNEL OPERATION IS A TRACE NODE (ledger #39), served or computed,
        // like every endpoint: otherwise a tracer sees every cache behavior but the
        // kernel's own, and a kernel operation an endpoint issues is missing from
        // that endpoint's tree. Its span is allocated when it is recorded (a kernel
        // operation issues no sub-requests), so a denial, which `issue_kernel`
        // records itself, takes exactly one span as before. Still absent from the
        // constraint window: these are introspection, not throughput.
        let record = |cache_hit: bool, mut notes: Vec<(String, String)>, dependencies| {
            if let Some(recording) = &trace {
                let mut all = alias_notes(alias.as_ref());
                all.extend(defaulted_note(&defaulted));
                all.append(&mut notes);
                let span = Some(recording.next_span());
                self.trace_record(
                    recording,
                    &request,
                    capability,
                    span,
                    parent,
                    started,
                    cache_hit,
                    all,
                    event_chain,
                    dependencies,
                );
            }
        };
        let mut miss = Miss::default();
        if cacheable_verb {
            if let Some(cached) =
                self.cache
                    .get_answer(&key, started, buffer, incoming.as_ref(), &mut miss)
            {
                record(true, Vec::new(), TraceDependencies::Answer(&cached));
                return Ok(cached);
            }
        }
        let representation = match self.issue_kernel(
            op,
            &request,
            capability,
            &trace,
            parent,
            &scope,
            issuer_grant,
        ) {
            // An operation whose subject is the chain, asked in a chain with a context
            // that crosses (ledger #5659): the answer depends on that context's
            // definition, so it hangs from the thread named for it, as an endpoint's
            // answer does (`invocation_for`).
            Ok(representation) if chain_dependent => scope
                .crossing()
                .fold(representation.into_body(), |answer, name| {
                    answer.depends_on(name.as_str())
                }),
            Ok(representation) => representation.into_body(),
            // A denial is already on the trace, as the refusal it is.
            Err(error @ Error::Denied(_)) => return Err(error),
            Err(error) => {
                record(
                    false,
                    vec![(FAILED_NOTE.to_string(), error.kind().to_string())],
                    TraceDependencies::None,
                );
                return Err(error);
            }
        };
        let representation = if let Some(incoming) = &incoming {
            let threads = representation.thread_set().with_names(&incoming.threads);
            let expiry = representation.expiry.most_restrictive(incoming.expiry);
            let cone = self.cone_validity.then(|| {
                self.cone_answer(
                    &representation,
                    Vec::new(),
                    Vec::new(),
                    incoming.threads.iter().cloned(),
                )
            });
            let representation = representation.with_expiry(expiry).with_threads(threads);
            match cone.flatten() {
                Some(set) => representation.with_cone(set),
                None => representation,
            }
        } else {
            representation
        };
        let mut why = Uncached::default();
        if cacheable_verb {
            match representation.expiry {
                Expiry::Always => why.reason = representation.uncached_reason(),
                Expiry::Never => {}
                Expiry::At(_) if self.clock.is_none() => {
                    why.declined = Some(Declined::NoClock);
                }
                Expiry::At(_) => {}
            }
        }
        if cacheable_verb && why.is_empty() {
            match self.cache.store_outcome(
                key,
                request.target.as_str().to_string(),
                &representation,
                taken,
                self.elapsed_since(started),
                incoming.as_ref(),
                // A kernel operation issues no sub-request: it consumes no depth, and
                // nothing in it can be refused for depth.
                crate::cache::DepthFacts::ISSUED_NOTHING,
                // Nor is it a constraint: introspection, not throughput.
                crate::constraint::NO_ROW,
            ) {
                // A chain-keyed entry names its chain in the readout, as a scoped
                // resolution's does; every other kernel operation is keyed with
                // scope 0 and takes no lock here.
                Ok(()) if key.scope != 0 => self.remember_scope(key.scope, &scope),
                Ok(()) => {}
                Err(declined) => why.declined = Some(declined),
            }
        }
        let notes = if why.is_empty() {
            Vec::new()
        } else {
            vec![(UNCACHED_NOTE.to_string(), why.to_string())]
        };
        record(false, notes, TraceDependencies::Body(&representation));
        Ok(Answer::Body(representation))
    }

    async fn answer_prepared_listener(
        &self,
        prepared: PreparedListener,
        capability: &Capability,
    ) -> Result<Answer> {
        let PreparedListener {
            op,
            mut request,
            run,
            trace,
            parent,
            alias,
        } = prepared;
        let verb = request.verb;
        let defaulted = crate::kernel_ops::description(&op)
            .map(|description| prefill(&mut request, Floor::of(&description).defaults(verb)))
            .unwrap_or_default();
        let started = self.now_stamp();
        for scope in crate::kernel_ops::required_scopes(&op, request.verb) {
            if !capability.allows(&scope) {
                let span = trace.as_ref().map(TraceScope::next_span);
                self.trace_denial(
                    &trace,
                    &request,
                    capability,
                    span,
                    parent,
                    &scope,
                    None,
                    None,
                    &LevelPath::default(),
                    &Scope::empty(),
                );
                return Err(Error::Denied(
                    format!("capability does not grant `{scope}`").into(),
                ));
            }
        }
        let result = async {
            refuse_attached_to_kernel_op(&request, &run)?;
            let future = Box::pin(self.answer_listener(&op, &request, capability));
            let waits = request.verb == Verb::Source && op.starts_with("listener:id:")
                && matches!(request.args.get("wait"), Some(ArgRef::Inline(bytes))
                    if std::str::from_utf8(bytes).ok().and_then(|s| s.trim().parse::<u64>().ok()).is_some_and(|n| n > 0));
            if let Some(deadline) = run.not_after().filter(|_| waits) {
                let clock = self.clock().ok_or_else(|| Error::Unsupported {
                    verb: None,
                    detail: "the run has a deadline but the host configured no clock to measure it"
                        .into(),
                })?;
                let remaining = deadline.as_millis().saturating_sub(clock.now().as_millis());
                if remaining == 0 {
                    return Err(Error::Timeout("the listener run's deadline passed".into()));
                }
                let timer = self.timer().ok_or_else(|| Error::Unsupported {
                    verb: None,
                    detail: "the run has a deadline but the host configured no timer".into(),
                })?;
                let sleep = timer.sleep(std::time::Duration::from_millis(remaining));
                match futures_util::future::select(future, sleep).await {
                    futures_util::future::Either::Left((result, _)) => result,
                    futures_util::future::Either::Right(((), _)) => {
                        Err(Error::Timeout("the listener run's deadline passed".into()))
                    }
                }
            } else {
                future.await
            }
        }
        .await;
        if let Some(recording) = &trace {
            let mut notes = alias_notes(alias.as_ref());
            notes.extend(defaulted_note(&defaulted));
            if let Err(error) = &result {
                notes.push((FAILED_NOTE.to_string(), error.kind().to_string()));
            }
            let span = Some(recording.next_span());
            self.trace_record(
                recording,
                &request,
                capability,
                span,
                parent,
                started,
                false,
                notes,
                &Scope::empty(),
                TraceDependencies::None,
            );
        }
        result.map(|repr| Answer::Body(repr.into_body()))
    }

    /// The resolution path, answering with the body as the endpoint produced it: a
    /// buffer, a body that can be read again, or a one-shot stream (ledger #2237). Every
    /// entry point runs through here; the bytes ones collect what it returns
    /// ([`collected`]), the body ones take [`Answer::into_body`].
    #[allow(clippy::too_many_arguments)] // the one resolution path; every caller names each fact
    async fn issue_answer(
        &self,
        request: Request,
        capability: &Capability,
        ctx: IssueCtx<'_>,
    ) -> Result<Answer> {
        let mut ctx = ctx;
        if ctx.run.requests_remaining().is_none() {
            ctx.run = ctx.run.with_request_limit(self.max_requests);
        }
        if ctx.depth > 0 {
            ctx.run.charge_requests(1)?;
        }
        // Every request, top-level or not, passes here: from now on the grant table is
        // fixed (`try_with_grants`). Relaxed is enough, since the table can only change
        // while the kernel is owned, which orders it after every issue that set this.
        self.served.store(true, Ordering::Relaxed);
        let Prepared {
            consulted_at,
            entered,
            mut request,
            parent,
            incoming,
            trace,
            scope,
            depth,
            mut run,
            mut failed,
            buffer,
            served_hit,
            attempt,
            taken,
            alias,
            resolved,
            probed_as,
            answering,
            confined_hit,
            cacheable_verb,
            started,
            span,
            readers,
            references,
            row,
            defaulted,
            undeclared,
            filled,
            shared,
            narrowed,
        } = {
            let mut prepared = None;
            let mut listener = None;
            if let Some(answer) =
                self.prepare(request, capability, ctx, &mut prepared, &mut listener)?
            {
                return Ok(answer);
            }
            if let Some(listener) = listener {
                return Box::pin(self.answer_prepared_listener(listener, capability)).await;
            }
            prepared.expect("`prepare` hands back what it prepared when it did not answer")
        };
        // Under a `Narrow`, the capability the floor judged (ledger #5674).
        let capability = narrowed.as_deref().unwrap_or(capability);
        let alias = alias.as_ref();
        let answered = resolved.answered_by.as_ref();
        let levels = resolved.levels();
        let bindings = filled.as_ref().unwrap_or(&resolved.bindings);

        // ★ AN ACTION SHARED BY SCOPE SET IS KEYED AND INVOKED WITHOUT THE PRINCIPAL
        // (ledger #5016; `docs/design/shared-answers-by-scope.md` in the `ikigai-gonk`
        // repository). The floor above has already judged the caller's FULL capability.
        // The entry is keyed by the same scope set with every principal scope removed
        // (under a tag of its own: see `shared_key`), and the endpoint and everything below
        // it run under that principal-free capability, `invoked_as`, so none of them can
        // read who asked. Every other scope stays, in the key and in the capability;
        // equality of the whole key is the only guard on a hit. Everything the kernel itself records or charges for THIS request
        // (its trace events, a hit's budget) stays under `capability`, the caller's own.
        // Shared only when the principal-free capability itself passed the floor
        // (`FloorMemo::admit`): then every holder of this key passes it too.
        let (invoked_as, partition) = match shared.as_ref() {
            Some(stripped) => (stripped, shared_key(stripped)),
            None => (capability, capability_key(capability)),
        };

        // ★ AN ATTACHED BODY REACHES ONLY A DECLARED BODY READER (ledger #2402). A body a
        // host attached to an argument this endpoint does not declare `reads_body` is
        // collected HERE, under the run's byte budget, and handed over inline: what a
        // by-value pipe would have sent, so it is that request, with that identity and that
        // cache entry. After the floor, so a refused caller's body is never read; before
        // the identity, which the inline bytes are part of. Boxed and out of line, and only
        // when a body is attached (`settling`).
        // A forwarder reads nothing itself: an attached body rides on to the target, whose
        // own declaration says how it is read (ledger #2513).
        let forwarding = run.attached().is_some() && resolved.endpoint.forwards().is_some();
        let collected = match self.settling(&mut request, &mut run, capability, readers) {
            _ if forwarding => Vec::new(),
            None => Vec::new(),
            Some(settling) => settling.await?,
        };

        // Identity is settled: the id keys the representation cache, and it is
        // derived from the target AFTER every rewrite has been accounted for, and from
        // the arguments after the declared defaults are in.
        let id = request.id();

        // Representation-cache lookup (idempotent verbs only): serve a cached entry
        // whose golden-thread edges are all still current. A cut entry is evicted
        // here and recomputed below. The guard is dropped before any await.
        //
        // Keyed by the chain too: the same request in another chain may have
        // resolved to another endpoint, and a representation is shared across that
        // boundary only when the corridors consulted are the same on both sides.
        // The whole chain's fingerprint guarantees that (over-partitioned, sound);
        // the empty chain's is 0, so this key is unchanged for plain `issue`.
        let key = CacheKey::new(id, partition).in_scope(scope.fingerprint());
        // ★ THE LEAF KEY, opt-in (ledger #4844): a `Source` answer computed without a
        // sub-request is keyed by its endpoint instance instead of the chain, with the
        // route's threads attached to each delivery rather than stored (`crate::leaf`).
        // Leafness is the REQUEST's, observed on the run, never declared. Boxed, so a
        // kernel with the switch off pays one pointer of frame for it. Failures stay under
        // `key`.
        let (leaf, instance) = if self.leaf_key && cacheable_verb {
            // The grant this request would run under, by the rule dispatch uses, for a run
            // that reads it (ledger #4855).
            let grant = if confined_hit || self.grants.is_empty() {
                None
            } else {
                self.grant_at(&request.target, probed_as.as_ref(), answering.as_ref())
                    .map(|grant| grant.narrowed(resolved.narrowing()))
            };
            self.leaf_plan(
                (&resolved.endpoint, answering.as_ref()),
                (&request, id, bindings),
                grant,
                // The capability's fingerprint, already computed for the chain's key
                // (ledger #4854): a BLAKE3 hash, not paid twice.
                key.capability,
                &scope,
                references.is_some(),
            )
        } else {
            (None, None)
        };
        // The leaf key, copied out: the lookup's miss guard borrows it for this frame.
        let leaf_key = leaf.as_ref().map(|plan| plan.key);
        // ★ A STALE ANSWER OFFERED, NOT EVICTED (ledger #2534). An entry that expired by
        // time only and carries an origin validator comes back as an offer: the endpoint
        // is invoked as usual with it in hand (`Invocation::stale`), through `Revalidate`,
        // which turns an answer of "still valid until T" into the stored body. A cut entry
        // is never offered. Keep the active miss guard in this frame through computation,
        // without holding the lookup lock across an await.
        let mut miss = Miss::default();
        // ★ A CACHED FAILURE IS SERVED LIKE AN ENTRY (ledger #2657): an error the
        // endpoint answered with a stated expiry, until that expiry or a cut of a thread
        // it hung from (`served_from_cache`).
        if cacheable_verb {
            if let Some(served) = self.cached_answer(
                (&key, leaf_key.as_ref().zip(leaf.as_deref())),
                &request,
                capability,
                (&trace, &scope, &run),
                (span, parent, started, row, depth, buffer),
                (alias, answered, levels, &defaulted, &collected, &undeclared),
                (consulted_at, entered.as_deref()),
                incoming.as_ref(),
                &mut miss,
                failed.as_deref_mut(),
                served_hit,
            ) {
                return served;
            }
        }
        // An offer of a stale entry under the chain's key is revalidated the ordinary way
        // (ledger #2534): this request is no longer a leaf's (ledger #4844).
        let mut leaf = if miss.offer.is_some() { None } else { leaf };

        // Facts the endpoint attaches to its own span via `Invocation::trace_note`
        // (hoisted out of the invocation arm — Meta does not invoke the described endpoint).
        let mut trace_notes = Vec::new();
        // Why the result will not be cached, when it will not — named here, where
        // the causes are still in hand, rather than reconstructed from an expiry that
        // has already forgotten them (NetKernel News 2.47; `uncached.rs`).
        let mut why = Uncached::default();
        // The run's byte pool as admitted for this request, attached to a streamed answer
        // so a buffer caller collects it under the run's budget (ledger #2238).
        let mut pool: Option<crate::MemoryBudget> = None;
        // The deepest level this computation reached, absolute (ledger #3792): its own
        // depth, raised by every sub-request it issued, a hit counting its entry's δ.
        let mut reach = depth;
        // Whether no depth refusal occurred anywhere in this computation (ledger #4581).
        let mut clean = true;
        // What it consulted of its chain (ledger #4984): EXACT unless the invocation arm
        // says otherwise, so a `Meta` needs its whole chain. Read only with the shadow on.
        let mut consulted = crate::prefix::Reached::EXACT;
        let mut nothing_written = false;
        // ★ OPEN THE WRITE'S CHANGE BEFORE ITS ENDPOINT RUNS (ledger #4724, P2 of
        // `docs/design/validate-and-retry.md` §6). Closed when this frame ends, after the
        // write's cut below has completed: on every path, an error, a canceled future and
        // a panic included (a panic also cuts, since the endpoint may have changed state).
        let _open = (request.verb.is_mutating())
            .then(|| self.open_change(request.target.as_str()))
            .flatten();
        // A Source whose own action says it is unsafe to resend makes the run unsafe to retry.
        self.note_resend_unsafe(&run, &resolved.endpoint, &request);
        let representation = if request.verb == Verb::Meta {
            self.meta_answering(
                &resolved.endpoint,
                // The grant an invocation here would run under (ledger #4163), by the very
                // rule dispatch uses below, so the description states what a `Source`
                // would act under and nothing else.
                if confined_hit || self.grants.is_empty() {
                    None
                } else {
                    self.grant_at(&request.target, probed_as.as_ref(), answering.as_ref())
                        .map(|grant| grant.narrowed(resolved.narrowing()))
                },
                &request,
                bindings,
                capability,
                span,
                &trace,
                &scope,
                levels,
                depth,
                started,
                &run,
                &mut pool,
                &mut reach,
                &mut clean,
                &mut why,
            )
            .await?
        } else {
            // Invocation is asynchronous. On a scheduled kernel, hand it the spawner
            // and an owned self-handle so re-entrant fan-out runs concurrently.
            let invocation = self.invocation_for(
                &request,
                bindings,
                invoked_as,
                run,
                (span, &trace, &scope, levels, depth),
                (
                    confined_hit,
                    probed_as.as_ref(),
                    answering.as_ref(),
                    resolved.narrowing(),
                ),
                miss.offer.as_deref(),
                &mut pool,
            );
            // ★ A REFERENCE IS SETTLED BY THE CONTRACT (ledger #2511), the rule an attached
            // body follows above: see `SettleReferences`. Only when an argument is a
            // reference the contract says how to settle; the identity above is the
            // reference, so the referent's thread is what invalidates the answer.
            // Under the leaf plan the endpoint is invoked under its route hops, whose threads
            // are attached to the delivery instead (`crate::leaf`); such a request takes no
            // reference and no offer.
            // Every answer an identified instance computes hangs from its thread, whatever
            // key it is stored under, so `endpoint_reloaded` reaches it (`leaf::instance_thread`).
            if let Some(thread) = &instance {
                invocation.depends_on(Thread::clone(thread));
            }
            let endpoint = match leaf.as_deref() {
                Some(plan) => {
                    // A session's thread is the resource's too: recorded, so its end-cut
                    // drops the entry (`LeafPlan::held`).
                    for thread in &plan.held {
                        invocation.depends_on(thread.clone());
                    }
                    Arc::clone(&plan.endpoint)
                }
                None => settle_references(
                    &resolved.endpoint,
                    &request,
                    references,
                    miss.offer.as_ref(),
                ),
            };
            if let Some(recording) = &trace {
                recording.tracer.sent(
                    span.unwrap_or(0),
                    parent,
                    request.target.as_str(),
                    request.verb,
                    started,
                );
            }
            let representation = match endpoint.invoke_body(&invocation).await {
                Ok(representation) => {
                    reach = invocation.reach();
                    clean = invocation.is_clean();
                    if self.prefix_shadow.is_some() {
                        consulted = invocation
                            .take_consulted()
                            .reached(consulted_at, &scope.member_ids());
                    }
                    representation
                }
                // ★ A FAILURE CARRIES ITS DEPENDENCIES (ledger #611). What this
                // invocation read before it failed is handed back beside the error, so
                // an issuing invocation that catches a `NotFound` and caches a fallback
                // hangs it from those threads too — not only from this name, which no
                // write cuts when the name is a composite. Only when asked: a host's own
                // request has no invocation to fold them into.
                //
                // ★ AND A FAILURE IS A TRACE NODE (ledger #559, #20). The dependency
                // record above makes this failed invocation part of what its caller's
                // result was built on, so the trace has to show it too, or the two
                // disagree about what a resolution touched. Kind only (no message:
                // it may carry a path or a host), timed like any invocation that ran,
                // with whatever the endpoint noted before it failed. `FAILED_NOTE`.
                Err(error) => {
                    // A failure carries the route a leaf's hops would have added.
                    if let Some(plan) = leaf.as_deref() {
                        for thread in &plan.route {
                            invocation.depends_on(thread.clone());
                        }
                    }
                    return Err(self.invoke_failed(
                        error,
                        &invocation,
                        &resolved.endpoint,
                        &request,
                        capability,
                        (key, id, row, cacheable_verb, shared.is_some()),
                        (taken, started, span, parent),
                        incoming.as_ref(),
                        failed,
                        &trace,
                        &scope,
                        &miss.offer,
                        (alias, answered, levels, &defaulted, &collected, &undeclared),
                    ));
                }
            };
            // ★ LEAFNESS IS OBSERVED, PER REQUEST (ledger #4844): a computation that issued
            // a sub-request (or read its chain through selection) is not a leaf on this run,
            // whatever it does for other arguments. It goes back to the chain's key, its
            // route recorded as its hops would have recorded it.
            if let (Some(plan), true) = (leaf.as_deref(), invocation.reached_out()) {
                for thread in &plan.route {
                    invocation.depends_on(thread.clone());
                }
                leaf = None;
            }
            // What the run read of its context, for the store (ledger #4855).
            if let Some(plan) = leaf.as_deref_mut() {
                plan.reads = invocation.context_reads();
            }
            // A `revalidated` answer `Revalidate` did not turn into a stored body answered
            // an invocation that was offered nothing (ledger #2534).
            let (representation, notes, wrote_nothing) = self.invoked(
                representation,
                &invocation,
                &request,
                incoming.as_ref(),
                &mut why,
                &trace,
                (alias, answered, levels, &defaulted, &collected, &undeclared),
            )?;
            trace_notes = notes;
            nothing_written = wrote_nothing;
            representation
        };
        if request.verb == Verb::Meta {
            // Meta does not invoke the described endpoint, so it skips the note-merging
            // above; the rewrite and the answerer still have to show on the event.
            trace_notes = provenance_notes(
                &trace,
                alias,
                answered,
                levels,
                &defaulted,
                &collected,
                &undeclared,
            );
        }

        // Store an idempotent result unless it's volatile (`Always`). A time-based
        // `At` deadline is only storable when a clock is present to later evaluate
        // it — otherwise the kernel could never tell when it expired, so it declines
        // — and an already expired answer needs an origin validator. Such an entry
        // is stale from the start: never served as fresh, but offered to the endpoint
        // for revalidation under the same admission and capacity rules as any entry.
        //
        // Stored BEFORE the event is recorded, so the event can say whether it was:
        // the verbs that store (`is_cacheable`) and the verbs that cut
        // (`is_mutating`) are disjoint, so moving the store ahead of the cut below
        // changes no request's outcome.
        // ★ THE DEPTH IT CONSUMED, stored with the entry (ledger #3792): served later
        // only where `depth + consumed <= max_depth`. An answer of "still valid" to an
        // offer serves the offered computation's body, so it keeps that one's δ too.
        self.store_computed(Computed {
            consulted,
            entered,
            request,
            capability,
            representation,
            why,
            trace_notes,
            pool,
            reach,
            clean,
            nothing_written,
            offer: miss.offer.take(),
            key,
            id,
            taken,
            started,
            incoming,
            scope,
            trace,
            span,
            parent,
            depth,
            row,
            cacheable_verb,
            attempt,
            failed,
            leaf,
        })
    }

    /// The synchronous head of [`issue_answer`](Self::issue_answer), everything before its
    /// first await: the kernel's rewrite, the nesting budget, the `urn:kernel:*` arm, the
    /// resolution and the rewrite it reports, the limiter, the floor and its refusals, and
    /// the declared defaults. `Ok(Err(answer))` when it answered (a kernel operation),
    /// `Ok(Ok(prepared))` when the endpoint is to be asked. Out of line and synchronous,
    /// like [`store_computed`](Self::store_computed), so none of its temporaries widen the
    /// frame of the resolution path, which a nesting of [`DEFAULT_MAX_DEPTH`] sub-requests
    /// stacks 64 deep: in a debug build every local of an async body takes its own stack
    /// slot (ledger #4672).
    #[inline(never)]
    fn prepare<'f>(
        &self,
        request: Request,
        capability: &Capability,
        ctx: IssueCtx<'f>,
        prepared: &mut Option<Prepared<'f>>,
        listener: &mut Option<PreparedListener>,
    ) -> Result<Option<Answer>> {
        let IssueCtx {
            parent,
            incoming,
            trace,
            scope,
            depth,
            run,
            mut failed,
            buffer,
            validated,
        } = ctx;
        let (served_hit, attempt) = match validated {
            Some((hit, attempt)) => (Some(hit), Some(attempt)),
            None => (None, None),
        };
        // ★ A RERUN IS UNSAFE ONCE ANYTHING IN THE RUN WROTE (ledger #4724): a mutating
        // sub-request, whether it succeeds or fails, makes the whole top request unsafe to
        // retry. Only on a kernel that retries, and only when the top asked.
        if let Some(flag) = &run.unresendable {
            if request.verb.is_mutating() {
                flag.store(true, Ordering::Relaxed);
            }
        }
        // ★ AN UPSTREAM THAT CONTRIBUTES NOTHING IS NO UPSTREAM (ledger #2926). An entry is
        // served only under the upstream it was stored under, because its expiry and threads
        // include that upstream's; this one adds neither, so the two forms are one answer. A
        // host's first pipe stage passes it (`ikigai-engine`'s `source` does, its `trace`
        // does not), and as two variants they evicted each other from the key's one slot,
        // while the cache-status probe, which sees no upstream, called both cached.
        let incoming = incoming.filter(Provenance::contributes);
        // ★ THE CUT SNAPSHOT, BEFORE ANYTHING ELSE. Everything this request is
        // about to observe is state as of *now*; a cut that lands after this point
        // invalidates whatever comes back, and `ReprCache::store` declines the entry
        // rather than pinning it to a generation the result never saw. Taken here
        // rather than beside the invocation because resolution reads state too, and
        // an over-early snapshot only ever costs a decline (never caching is safe;
        // caching a stale answer is not). See `cache.rs` for the race it closes.
        let taken = self.cache.snapshot();
        // A binding change can clear the probe memo while resolution is in flight.
        // Capture its generation before resolving so an old contract cannot refill it.
        let probe_generation = self.probes.generation.load(Ordering::Relaxed);

        // ★ LOGICAL REWRITE, FIRST. A rewrite the kernel holds the table for is
        // applied before ANYTHING else reads the target: before the `urn:kernel:*`
        // dispatch, before the request id that keys the representation cache, before
        // the declared-capability floor, before the auto-cut that a mutating verb
        // fires, and before the `Invocation` the endpoint receives. Four of the five
        // decisions in `alias.rs` bear on this placement:
        //
        //   1. Capability BEFORE/AFTER — after. Authority is evaluated against the
        //      backing resource, the thing that will actually be touched. Checking
        //      the logical name first would make an alias an escalation device.
        //   2. `Meta` reports the BACKING name — the description is the endpoint's
        //      own, and the endpoint is reached under its real name.
        //   3. ONE cache entry, ONE golden thread for both names — the id and the
        //      cut are computed from the canonical target below.
        //   5. A refusal (cycle / over-long chain / malformed rewrite) stops HERE,
        //      pre-dispatch, rather than resolving a half-applied name. This is the
        //      only place that can: a `Space` cannot return an error, so an `Alias`
        //      composed by hand can only refuse at invoke.
        //
        // (Decision 4, what the catalog lists, is `Alias::entries`.)
        //
        // ★ But this is not the only rewrite that can happen. A `Space` may rewrite
        // on its own — an `Alias` or a `Rewrite` nested under some other overlay —
        // and the kernel cannot know about that in advance. Such a rewrite is
        // REPORTED back on `Resolved::canonical` and adopted just after the resolve
        // below, which is the earliest moment it is knowable and still ahead of
        // every consumer of the target. Decision 3 holds for both.
        let mut alias = self.canonicalize(&request.target)?;
        let mut request = match &alias {
            None => request,
            Some(hop) => {
                let mut rewritten = request;
                rewritten.target = hop.canonical().clone();
                rewritten
            }
        };

        // ★ THE NESTING BUDGET, before anything resolves. A sub-request deeper than
        // the bound is refused here — typed, traced, never cached — rather than
        // recursing until the stack dies. After the kernel's own rewrite so the
        // refusal names the canonical target; before the `urn:kernel:*` arm so
        // the bound is uniform (a kernel operation at excess depth is refused like
        // any other request, though none can recurse). Cheap: an integer compare
        // on every request, an event only on the refusal.
        if depth > self.max_depth {
            let span = trace.as_ref().map(TraceScope::next_span);
            self.trace_depth(
                &trace,
                &request,
                capability,
                span,
                parent,
                depth,
                alias.as_ref(),
                &scope,
            );
            return Err(Error::DepthExceeded {
                depth,
                target: request.target.clone(),
            });
        }

        // The kernel-behavior namespace (`urn:kernel:*`) is resolved by the kernel
        // itself — before the root space, which cannot shadow it — exposing the
        // kernel's own operations (cut a thread, inspect cache and threads) as
        // capability-gated resources. A *cacheable* builtin (the catalog) still
        // participates in the cache, so a re-resolution serves `[cached]`; the live
        // introspection builtins return `Always` and are simply never stored.
        //
        // ★ And before the resolution CHAIN, for the same reason: an injected
        // corridor cannot shadow a kernel operation either, and a severed chain
        // still reaches them. So the answer does not depend on the scope and the
        // key carries none (scope fingerprint 0): a confined endpoint reading the
        // catalog sees the same catalog as everyone else — a list of NAMES it may
        // not be able to resolve, which is names and not content. The exceptions
        // are the operations whose SUBJECT includes the chain (the topology, an
        // explanation, `validate` by `endpoint=`; `kernel_ops::depends_on_chain`):
        // they are keyed by the chain's fingerprint, as any scoped resolution is.
        if let Some(op) = kernel_op(request.target.as_str()).map(str::to_owned) {
            if (op == "listener" || op.starts_with("listener:")) && request.verb != Verb::Meta {
                *listener = Some(PreparedListener {
                    op,
                    request,
                    run,
                    trace,
                    parent,
                    alias,
                });
                return Ok(None);
            }
            return self
                .answer_kernel_op(
                    &op, request, capability, &run, scope, trace, parent, incoming, buffer, alias,
                    taken,
                )
                .map(Some);
        }

        let cacheable_verb = request.verb.is_cacheable();
        // Start stamp, shared by the trace event and the always-on constraint window
        // (one clock read); the span only advances while this resolution is traced.
        let started = self.now_stamp();
        let span = trace.as_ref().map(TraceScope::next_span);

        // Resolution is synchronous, pure routing — and it runs BEFORE the cache
        // lookup, so the declared-capability floor below gates cached and computed
        // answers alike (a cached representation must never be served to a caller
        // the endpoint's own declaration would refuse). It runs in the request's
        // CHAIN: injected corridors innermost first, then the root — unless the
        // chain is severed, in which case a name the corridors do not bind is a
        // miss, exactly as if nothing were bound. That "exactly" is the point of
        // confinement: the caller cannot tell a name outside the chain from a name
        // that does not exist, so there is no decision here to misconfigure.
        // The stream builtins are the kernel's own: answered from its space whatever the
        // chain, as `urn:kernel:*` is answered ahead of every chain (ledger #2239).
        //
        // ★ A dynamic space the walk reached and MISSED is a dependency of whatever
        // answered further out: a swap that adds a door there shadows it. The space
        // reports its miss to the record around the walk, and the answer is hung from
        // its thread like an answer it served (ledger #3916; `dynamic::MissRecord`).
        // Whether an endpoint's own confinement answered: such an endpoint gets no host
        // grant (ledger #3769). Tracked only when the host declared grants, so the hot
        // path is the walk it always was.
        let mut confined_hit = false;
        // The members its own resolution consulted, for the consulted-prefix shadow
        // (ledger #4984): the answering member's position plus one. Read only with the
        // shadow on; a stream builtin consults none of the chain.
        let mut consulted_at = None;
        // …and, traced, the members it ENTERED, by their labels (ledger #4991, `ENTERED_NOTE`).
        let mut entered = None;
        let (resolution, mut missed, reached) = if crate::stream::is_stream(request.target.as_str())
        {
            consulted_at = Some(0);
            if trace.is_some() && self.prefix_shadow.is_some() {
                entered = Some(entered_labels(&scope, &self.root, 0, &[]));
            }
            (
                Ok(self.streams.resolve(&request, &Scope::empty())),
                Vec::new(),
                Vec::new(),
            )
        } else {
            let record = crate::dynamic::MissRecord::begin();
            let resolution = if self.grants.is_empty() && self.prefix_shadow.is_none() {
                scope.resolve_in(&request, &self.root, &self.seals)
            } else {
                let (resolution, confined, hit_at, skipped) =
                    scope.resolve_noting_confined(&request, &self.root, &self.seals);
                confined_hit = confined && !self.grants.is_empty();
                consulted_at = hit_at.map(|at| at + 1);
                if let (Some(upto), true, true) =
                    (consulted_at, trace.is_some(), self.prefix_shadow.is_some())
                {
                    entered = Some(entered_labels(&scope, &self.root, upto, &skipped));
                }
                resolution
            };
            let (missed, reached) = record.finish();
            (resolution, missed, reached)
        };
        // The endpoint the space answered with, before the kernel wraps it: the identity a
        // grant is checked against (ledger #3769, round 3). Only when grants exist.
        let answering = match &resolution {
            Ok(Resolution::Hit(hit)) if !self.grants.is_empty() => Some(Arc::clone(&hit.endpoint)),
            _ => None,
        };
        let mut resolved = match resolution {
            Ok(Resolution::Hit(resolved))
                if missed.is_empty() || resolved.endpoint.is_limiter() =>
            {
                resolved
            }
            Ok(Resolution::Hit(resolved)) => {
                let endpoint = crate::dynamic::hang_from(
                    Arc::clone(&resolved.endpoint),
                    std::mem::take(&mut missed),
                );
                resolved.with_endpoint(endpoint)
            }
            // A sealed name answered where its owner is not — through something the
            // build-time check could not see. Refused, and said so on the trace.
            Err(breach) => {
                let message = breach.message();
                if let Some(recording) = trace.as_ref() {
                    let mut notes = vec![(SEALED_NOTE.to_string(), message.clone())];
                    notes.extend(alias_notes(alias.as_ref()));
                    notes.extend(scope_notes(&scope));
                    let event = TraceEvent {
                        target: request.target.as_str().to_string(),
                        thread: thread_label(),
                        started: None,
                        ended: None,
                        cache_hit: false,
                        span: span.unwrap_or(0),
                        parent,
                        capability: capability.scopes().map(|s| s.iter().cloned().collect()),
                        notes,
                    };
                    recording.record_local(request.verb, event);
                }
                return Err(Error::Endpoint(message));
            }
            Ok(Resolution::Miss) => {
                // A rewrite that lands on nothing is reported as a rewrite. The error
                // names the CANONICAL target — the caller already knows what they
                // typed, and the name they have never seen is the informative half
                // ("why is it saying `urn:iki:`?" *is* the discovery). Beside it: a
                // trace event marking the miss, and an always-on per-rule counter at
                // `urn:kernel:aliases` for the operator with no tracer installed.
                // A miss inside a non-empty chain is traced for the same reason —
                // the error is indistinguishable from "unbound" by design, so the
                // trace is the only place it can show.
                if let Some(hop) = alias.as_ref() {
                    if let Some(table) = self.aliases.as_ref() {
                        table.record_unresolved(hop);
                    }
                }
                self.trace_miss(
                    &trace,
                    (&request.target, request.verb),
                    capability,
                    span,
                    parent,
                    alias.as_ref(),
                    &scope,
                );
                // ★ A TOTAL MISS rests on every dynamic space the walk reached binding
                // nothing here: the threads it recorded ride the failure to whatever
                // catches it, so a composite caching a fallback over this `Unresolved`
                // hangs from them and the swap that binds the name drops it (ledger
                // #3916, round 2). A thread only: the catcher stays cacheable.
                if let Some(failed) = failed.as_deref_mut() {
                    failed.threads.extend(missed);
                }
                return Err(Error::Unresolved(request.target.clone()));
            }
        };

        // ★ ADOPT WHAT THE RESOLUTION REPORTED IT REWROTE — before the request id
        // below, before the capability floor, before the cache lookup, before the
        // auto-cut. The kernel's own table (canonicalized at the top) only ever
        // catches a rewrite the kernel was told about; an `Alias` composed by hand
        // under another overlay does the rewriting itself, and this is the only
        // point at which the kernel can learn of it. Without it the logical and
        // backing names get an id each — two cache entries and two golden threads
        // over one resource, so a `Sink` through one does not cut the other.
        //
        // Ordering, restated because it is the security-relevant half: this sits
        // AFTER `self.root.resolve` (routing is the only thing that knows) and
        // BEFORE the declared-capability floor, so authority is still evaluated
        // against the BACKING name — decision 1. Nothing has been invoked yet.
        //
        // ★ And a reported canonical may never land in `urn:kernel:`. The kernel
        // answers that namespace itself, ahead of every space — but that dispatch
        // has already happened by now, so adopting such a name would let the space
        // that rewrote it answer AS a kernel operation: its answer cached under the
        // real operation's key (`urn:kernel:actions`, the agent's tool list), its
        // Sink auto-cutting a kernel thread (`urn:kernel:bindings`) without
        // `urn:cap:kernel:cut`. The kernel's own alias table may point a name at a
        // kernel resource, because it rewrites BEFORE that dispatch; a space cannot.
        // The seal check refuses this on most paths already (`Seals::admit`); this
        // is the one that holds on every path, the host's corridors included.
        if let Some(canonical) = resolved.canonical.as_ref() {
            if crate::stream::is_stream(canonical.as_str()) {
                return Err(Error::Endpoint(format!(
                    "`{}` was rewritten by a space to `{}`, inside the stream builtins' \
                     namespace — `urn:stream:` is answered only by the kernel: refused",
                    request.target.as_str(),
                    canonical.as_str()
                )));
            }
            if kernel_op(canonical.as_str()).is_some() {
                return Err(Error::Endpoint(format!(
                    "`{}` was rewritten by a space to `{}`, inside the kernel's own \
                     namespace — `urn:kernel:` is answered only by the kernel: refused",
                    request.target.as_str(),
                    canonical.as_str()
                )));
            }
        }
        // The name the cache-status probe asks by, which knows only the kernel's own
        // rewrite: kept for the probe memo below when a space rewrites it (ledger #1884).
        let mut probed_as: Option<Iri> = None;
        // And the kernel's own hop, as it stood before the space's rewrite: with
        // `probed_as`, what a miss at this name would have said (ledger #2176).
        let mut missed_hop: Option<AliasHop> = None;
        if let Some(canonical) = resolved.canonical.take() {
            if canonical != request.target {
                let previous = std::mem::replace(&mut request.target, canonical.clone());
                probed_as = Some(previous.clone());
                // Chain the note onto any hop the kernel's own table already took,
                // so a two-stage rewrite reads `logical -> final`, not `mid -> final`.
                let logical = alias
                    .as_ref()
                    .map(|hop| hop.logical().clone())
                    .unwrap_or(previous);
                missed_hop = alias.replace(AliasHop::reported(logical, canonical));
            }
        }
        let hop = alias;
        let alias = hop.as_ref();
        // ★ A NARROWED SOURCE (ledger #5674). An endpoint found under a `Narrow` runs with
        // the caller's capability narrowed to that space's scopes, the caller's principal
        // and exclusions kept: from here on, BEFORE the declared-capability floor, so the
        // kernel refuses a scope the source was not given with the sentence it always uses,
        // and everything after the floor (the cache key, `Meta`, the invocation and every
        // sub-request under it, a host grant) sees the narrowed capability only. With no
        // `Narrow` on the path this is one length check.
        let narrowed = resolved.narrowing().apply(capability).map(Box::new);
        let capability = narrowed.as_deref().unwrap_or(capability);
        // Who answered, for the trace: the innermost named space on the path, or
        // the named corridor the hit came from. Borrowed, not cloned — a named
        // leaf already paid one `Iri` clone to report it, and a cache hit through
        // it must not pay a second (measured 2026-09-27, formalism §10).
        let answered = resolved.answered_by.as_ref();
        // The levels the endpoint was found in, innermost first — empty unless a
        // `Level` is on the path. Borrowed for the trace; the invocation below gets
        // the resolved scope built from it.
        let levels = resolved.levels();

        // ★ THE LIMITER. A hit on ⊥ (`Endpoint::is_limiter`) is the paper's
        // Definition 7: the identifier is admitted by a door whose endpoint is the
        // distinguished bottom, so it is UNRESOLVED — resolution neither serves it
        // nor continues outward — and the caller gets the SAME error, the same
        // text, as a name bound nowhere (§9.6's remark: a limiter leaves the
        // requester unable to tell "limited" from "no door anywhere"). Placed
        // after canonical adoption so an aliased name that lands on a limiter is
        // limited under its canonical, and before everything that would reveal or
        // remember a door: no request id is needed, the capability floor never
        // sees ⊥ (it declares nothing — and a `Denied` would reveal a binding),
        // nothing is looked up or stored, and `Meta` never reaches its arm
        // (describing a hole would reveal it). Only the trace may know.
        if resolved.endpoint.is_limiter() {
            self.trace_limited(
                &trace, &request, capability, span, parent, alias, answered, levels, &scope,
            );
            // A limiter is not invoked, so the consulted spaces' threads must
            // accompany the failure just as they do for a total miss.
            if let Some(failed) = failed.as_deref_mut() {
                failed.threads.extend(missed);
            }
            return Err(Error::Unresolved(request.target.clone()));
        }

        // The floor and the declared defaults, from one read of the per-endpoint memo
        // (below, for what the floor is). The defaults the request leaves out are
        // injected NOW, before the identity is taken (ledger #19): as the inline argument
        // a caller spelling the value out would send, so a call with and without the
        // default spelled out is one request, one cache key, one trace, and the endpoint
        // reads the declared default rather than a `MissingArgument`. Only by-value
        // inputs, only the ones left out (a caller's value always wins, an empty one
        // included), and never on `Meta`.
        //
        // An OPTIONAL binding with a default (ledger #1547) is filled into the bindings
        // the endpoint reads, when the matched name left that segment out. That fills a
        // value and changes no identity: the id below is the target and the arguments,
        // and the bindings were never in it (they are a function of the target), so a
        // short name and its spelled-out twin stay two requests, as two names always
        // were. Making them one is a rewrite: an alias, or a space reporting
        // `Resolved::canonical`.
        let Admission {
            lacking,
            lacking_input,
            malformed,
            checked,
            conceal,
            defaults,
            binding_defaults,
            declared,
            keep,
            readers,
            references,
            row,
            shared,
            probe_floor,
            undescribed,
        } = self.floors.admit(
            &resolved.endpoint,
            &request,
            &resolved.bindings,
            capability,
            started,
            Some(&|id: &str| {
                self.constraint_row(&resolved.endpoint, id, &request.target, &resolved.bindings)
            }),
        );
        // ★ A DOOR WHOSE CONTRACT COULD NOT BE OBTAINED (ledger #5554, decided 2026-12-31).
        // The floor memo found no contract for this endpoint (`Undescribed`), so it can
        // check no requirement here. A door on a mount, whose peer checks each request
        // against its own contract (`Endpoint::checks_arguments_remotely`), is let
        // through: this host's own first check is skipped for this request only, since
        // the memo remembered nothing. Any other door is refused before anything runs:
        // an unresolved one with the classified error, an absent one as a name bound
        // nowhere (below). A `Meta` is answered the same way on a mount too: there is no
        // contract to render. The refusal is no longer cached than the outcome stands.
        let mut conceal = conceal;
        let refuse_undescribed =
            request.verb == Verb::Meta || !resolved.endpoint.checks_arguments_remotely();
        match undescribed {
            Some(Undescribed::Absent(persistence)) if refuse_undescribed => {
                if let Some(failed) = failed.as_deref_mut() {
                    failed.expiry = failed
                        .expiry
                        .most_restrictive(persistence.caching().expiry_at(started));
                }
                conceal = true;
            }
            Some(Undescribed::Unresolved(unresolved)) if refuse_undescribed => {
                let target = probed_as.as_ref().unwrap_or(&request.target);
                let error = unresolved.error(target);
                self.trace_meta_failure(
                    &trace, &request, capability, span, parent, &error, alias, answered, levels,
                    &scope,
                );
                if let Some(failed) = failed.as_deref_mut() {
                    failed.expiry = Expiry::Always;
                    failed.threads.extend(reached);
                }
                return Err(error);
            }
            _ => {}
        }
        // ★ EXISTENCE-SENSITIVE: a refusal that must not say the name is bound (ledger
        // #2176, UX record D28). The endpoint declared its existence sensitive for this
        // verb and the floor refuses the caller, or this is a `Meta` from a caller the
        // floor refuses on every verb: the answer is the miss arm's above, byte for byte,
        // under the name a miss would have named (the one asked for, before any rewrite
        // a space reported), and the trace records what that miss records. Nothing is
        // recorded for the probe, looked up or stored: a miss leaves none of that either.
        // Placed with the limiter's reasoning, before everything that would remember a
        // door, and after the limiter (a ⊥ declares nothing to be sensitive about).
        if conceal {
            let target = probed_as.as_ref().unwrap_or(&request.target);
            let hop = if probed_as.is_some() {
                missed_hop.as_ref()
            } else {
                alias
            };
            self.trace_miss(
                &trace,
                (target, request.verb),
                capability,
                span,
                parent,
                hop,
                &scope,
            );
            // ★ And the dependencies a miss records (ledger #4795): the threads of every
            // changeable space the walk reached. A miss of this name walks the same spaces
            // and records each one it falls through; here the walk hit, so each space
            // noted its thread on the way out (`dynamic::MissRecord`), whatever endpoint
            // type a space further out decorated the hit with. Without them the catcher's
            // answer would lack a thread a miss's answer carries, and
            // `Representation::threads`, `urn:kernel:explain` and `urn:kernel:dependents`
            // would tell the refusal from a miss. They are also what a cut must reach: a
            // swap that unbinds the hidden door drops the cached "not there" too.
            if let Some(failed) = failed.as_deref_mut() {
                failed.threads.extend(reached);
            }
            return Err(Error::Unresolved(target.clone()));
        }
        // What the cache-status probe will prefill this name with, so it keys the next
        // request for it as this one is keyed WITHOUT resolving it (ledger #1884; see
        // `ProbeMemo`). Only for a verb whose answer can be cached (the probe answers
        // "no" for every other one before it looks), and not for a `Meta`, which is never
        // prefilled.
        // Not for a narrowed name: the probe keys by the capability it is handed, which is
        // not the one this request was keyed by, so it resolves that name instead.
        if cacheable_verb && request.verb != Verb::Meta && narrowed.is_none() {
            self.probes.record(
                probed_as.as_ref().unwrap_or(&request.target).as_str(),
                request.verb,
                scope.fingerprint(),
                declared.as_ref(),
                probed_as.as_ref().map(|_| &request.target),
                probe_floor.as_ref(),
                keep,
                started,
                probe_generation,
            );
        }
        let mut defaulted = prefill(&mut request, &defaults);
        // Owned only when a binding default was filled in; else the resolved ones.
        let filled = match fill_bindings(&resolved.bindings, &binding_defaults) {
            std::borrow::Cow::Owned(filled) => Some(filled),
            std::borrow::Cow::Borrowed(_) => None,
        };
        defaulted.extend(binding_defaults.into_iter().map(|(name, _)| name));

        // The baseline capability floor: **declared = enforced**. Every `requires`
        // the endpoint declares for this verb must be satisfied — on the SAME
        // `cap_satisfies` predicate selection and `urn:kernel:validate` use, so
        // what the manifold offers is exactly what the kernel admits. Declarations
        // are the coarse floor (parameterized families use the wildcard form,
        // `urn:cap:net:*`); a module's finer runtime gate (path/host ACL) remains
        // its ceiling on top. An endpoint declaring nothing is public, unchanged.
        // A verb the endpoint does NOT declare is not a way around its declaration:
        // an undeclared `Exists` needs what `Source` needs, an undeclared mutating
        // verb needs everything the endpoint declares (the table on `Floor`).
        // (`Meta` is exempt: the kernel answers it from the description and never
        // enters the endpoint — self-description stays readable wherever the
        // catalog offers it.)
        // A denial is REPORTED before it is returned: enforcement happens before
        // dispatch, so the endpoint is never entered and no observer inside it can
        // ever see the refusal. This is the only point that holds it.
        // The floor runs against the endpoint the CHAIN resolved to, whichever
        // corridor answered — a corridor that shadows a root door is checked on its
        // own declaration, not the root's. The declaration comes from the
        // per-endpoint memo: `describe()` runs once per bound endpoint, not once per
        // request, and a cut of `urn:kernel:bindings` forgets it (ledger #22, #510).
        // The refusal carries every scope the caller lacked, structurally (ledger
        // #3840), so a host's door can log which capability was missing without parsing
        // the sentence; the sentence and the trace note name the first, as they always
        // have.
        // A description the kernel cannot honor (an input with `requires` and a `default`,
        // `required`, a fixed value or a binding, ledger #4814) is refused for the verb it
        // concerns, and for every verb the description does not declare, before any floor
        // answer: the endpoint is never entered, and nothing panics.
        if let Some((input, sentence)) = malformed {
            return Err(Error::InvalidArgument {
                name: input,
                detail: sentence,
            });
        }
        if let Some(first) = lacking.first() {
            self.trace_denial(
                &trace, &request, capability, span, parent, first, alias, answered, levels, &scope,
            );
            let message =
                self.denial_message(first, lacking_input.as_deref(), &request, capability, alias);
            return Err(Error::Denied(Denial::lacking(message, lacking)));
        }
        // ★ AN UNDECLARED ARGUMENT, for an action that opted in (ledger #5328,
        // `docs/design/undeclared-arguments.md` section 1): refused AFTER the floor, so a
        // caller without the authority still hears `Denied` first, and BEFORE the endpoint
        // is entered and before any cache lookup, so nothing is written, nothing issued,
        // and nothing stored (an `InvalidArgument` states no expiry). The prefill above
        // adds only declared names, so every name refused is one the caller sent. The one
        // rule is `ActionSpec::undeclared`, the one `urn:kernel:validate` reports.
        // ★ AND UNDER `Undeclared::Warn` (ledger #5329, step 2): the same rule, on every
        // action whose set is not open, names what a refusing kernel would refuse in the
        // `undeclared` trace note, and the request runs as it would have. An action that
        // opted in still refuses. Nothing is allocated unless a name is undeclared.
        let mut undeclared_names: Vec<String> = Vec::new();
        if let Some(spec) = checked {
            // Judged by the row's inputs (`Source`'s for an undeclared `Exists`), but
            // with the REQUEST's verb: the names the doors add on it, and the word the
            // sentence says.
            let undeclared = spec.undeclared_on(
                request.verb,
                request
                    .args
                    .iter()
                    .map(|(name, arg)| (name.as_str(), arg_text(arg))),
                Some(&self.transport_arguments),
            );
            if !undeclared.is_empty() {
                if spec.refuses_undeclared {
                    return Err(crate::check::undeclared_refusal(
                        &spec,
                        request.verb,
                        request.target.as_str(),
                        &undeclared,
                    ));
                }
                undeclared_names = undeclared
                    .into_iter()
                    .map(crate::check::printable)
                    .collect();
            }
        }

        // ★ A META THE ENDPOINT CANNOT ANSWER (ledger #4079): `Endpoint::meta_failure`. An
        // endpoint that knows it cannot state its contract (a mount whose peer is down)
        // answers the error instead of a placeholder description. AFTER the floor, so a
        // caller an existence-sensitive endpoint hides from is answered as a miss (above)
        // and learns nothing about its state (the floor gates no `Meta` otherwise, so no
        // `Meta` is ever `Denied`); BEFORE the cache lookup, so a description cached while
        // the endpoint could state it is not served while it cannot, and before the Meta arm.
        // Nothing is stored: the error states no expiry, and the next Meta asks again.
        if request.verb == Verb::Meta {
            if let Some(error) = resolved.endpoint.meta_failure() {
                self.trace_meta_failure(
                    &trace, &request, capability, span, parent, &error, alias, answered, levels,
                    &scope,
                );
                return Err(error);
            }
        }

        *prepared = Some(Prepared {
            consulted_at,
            entered,
            request,
            parent,
            incoming,
            trace,
            scope,
            depth,
            run,
            failed,
            buffer,
            served_hit,
            attempt,
            taken,
            alias: hop,
            resolved,
            probed_as,
            answering,
            confined_hit,
            cacheable_verb,
            started,
            span,
            readers,
            references,
            row,
            defaulted,
            undeclared: undeclared_names,
            filled,
            shared,
            narrowed,
        });
        Ok(None)
    }

    /// The leaf key's plan for one request (ledger #4844, [`with_leaf_key`](Self::with_leaf_key)):
    /// `None` when it is not eligible, and the request then takes the chain's key as on a
    /// kernel with the switch off. Called after resolution, the floor and the defaults,
    /// for every cacheable verb; whether the answer is stored under it is decided after the
    /// run, by whether the run issued a sub-request.
    #[cold]
    #[allow(clippy::type_complexity)] // the plan and the instance's thread, for one caller
    fn leaf_plan(
        &self,
        (resolved, answering): (&Arc<dyn Endpoint>, Option<&Arc<dyn Endpoint>>),
        (request, id, bindings): (&Request, crate::request::RequestId, &Bindings),
        grant: Option<Arc<crate::grant::Grant>>,
        capability: u64,
        scope: &Scope,
        references: bool,
    ) -> (Option<Box<crate::leaf::LeafPlan>>, Option<Arc<Thread>>) {
        let peeled = crate::leaf::peel(resolved);
        // A forwarder issues its target's request, whose instance records its own thread.
        // An instance only this resolution holds is never reached again: it is never
        // registered, and nothing can reload it.
        if peeled.endpoint.forwards().is_some() || !peeled.is_held_elsewhere(answering) {
            return (None, None);
        }
        let (identity, thread, earlier) = self.leaf_ids.identify_instance(peeled.endpoint);
        // Only a new registration sweeps, so only then can there be tokens to cut.
        if !earlier {
            self.cut_retired_instances();
        }
        // A `Source` only; never with the cone deciding validity (its sets are built for the
        // chain's key, ledger #4681). A reference or an interned body is read through the
        // chain or the run, not the request's bytes: such a request is keyed by its chain.
        // And an instance seen for the first time may never be seen again
        // (`LeafIdentities::seen`): the chain's key, as off.
        if request.verb != Verb::Source
            || self.cone_validity
            || references
            // A chain with a context that crosses: the answer depends on that context's
            // definition (ledger #5659), so it is keyed by the chain, never shared across.
            || scope.crossing().next().is_some()
            || !earlier
            || request
                .args
                .values()
                .any(|arg| !matches!(arg, crate::arg::ArgRef::Inline(_)))
        {
            return (None, Some(thread));
        }
        let partition = crate::leaf::partition(&identity, &peeled.held, bindings);
        let plan = crate::leaf::LeafPlan {
            key: CacheKey::new(id, capability).in_scope(partition),
            endpoint: Arc::clone(peeled.endpoint),
            route: peeled.route.into_iter().cloned().collect(),
            held: peeled.held.into_iter().cloned().collect(),
            identity,
            temporal: crate::leaf::temporal_value(scope),
            grant,
            reads: crate::leaf::ContextReads::NONE,
        };
        (Some(Box::new(plan)), Some(thread))
    }

    /// The representation-cache lookup of [`issue_answer`](Self::issue_answer): a stored
    /// answer served for `request`, or a stale one left in `offer` (see
    /// [`served_from_cache`](Self::served_from_cache)), with `served_hit` set when one was.
    /// A separate function, so the lookup's temporaries stay out of the frame of the resolution
    /// path (ledger #4672); not `#[inline(never)]`, so a release build may inline it on a hit
    /// (a debug build never does).
    #[allow(clippy::too_many_arguments)] // the facts `issue_answer` holds, lent as they are
    #[allow(clippy::type_complexity)] // the same facts, grouped in tuples; a named type would serve one call
    fn cached_answer<'a>(
        &'a self,
        (key, leaf): (&'a CacheKey, Option<(&'a CacheKey, &crate::leaf::LeafPlan)>),
        request: &Request,
        capability: &Capability,
        (trace, scope, run): (&Option<TraceScope>, &Scope, &crate::run::IssueContext),
        (span, parent, started, row, depth, buffer): (
            Option<u64>,
            Option<u64>,
            Option<Time>,
            u32,
            u32,
            bool,
        ),
        (alias, answered, levels, defaulted, collected, undeclared): (
            Option<&AliasHop>,
            Option<&Iri>,
            &LevelPath,
            &[String],
            &[String],
            &[String],
        ),
        (consulted_at, entered): (Option<usize>, Option<&str>),
        incoming: Option<&Provenance>,
        miss: &mut Miss<'a>,
        failed: Option<&mut Dependencies>,
        served_hit: Option<&mut bool>,
    ) -> Option<Result<Answer>> {
        let hit = Hit {
            trace,
            request,
            capability,
            span,
            parent,
            started,
            scope,
            alias,
            answered,
            levels,
            defaulted,
            collected,
            undeclared,
            row,
            consulted_at,
            entered,
        };
        let served =
            self.served_from_cache((key, leaf, buffer, incoming, miss, run, depth), failed, hit)?;
        if let Some(served_hit) = served_hit {
            *served_hit = true;
        }
        Some(served)
    }

    /// A `Source` whose own action says it is unsafe to resend makes the run unsafe to retry
    /// (ledger #4724). Out of line, so its `describe()` temporaries stay out of the frame of
    /// the resolution path (ledger #4672).
    #[inline(never)]
    fn note_resend_unsafe(
        &self,
        run: &crate::run::IssueContext,
        endpoint: &Arc<dyn Endpoint>,
        request: &Request,
    ) {
        if let Some(flag) = &run.unresendable {
            if request.verb == Verb::Source
                && !endpoint
                    .describe()
                    .may_resend(Verb::Source, |name| request.args.contains_key(name))
            {
                flag.store(true, Ordering::Relaxed);
            }
        }
    }

    /// The invocation [`issue_answer`](Self::issue_answer) hands its endpoint: the issuer and
    /// spawner for re-entrant fan-out, the trace, the RESOLVED scope, the depth, the run
    /// admitted against `capability` (its pool written to `pool`), the host's grant, and any
    /// stale answer offered for revalidation. Out of line, so the builder's intermediate
    /// values never widen the frame of the resolution path, which a nesting of
    /// [`DEFAULT_MAX_DEPTH`] sub-requests stacks 64 deep (ledger #4672).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)] // the facts `issue_answer` holds, lent as they are
    #[allow(clippy::type_complexity)] // the same facts, grouped in tuples; a named type would serve one call
    fn invocation_for<'i>(
        &'i self,
        request: &'i Request,
        bindings: &'i Bindings,
        capability: &'i Capability,
        run: crate::run::IssueContext,
        (span, trace, scope, levels, depth): (
            Option<u64>,
            &Option<TraceScope>,
            &Scope,
            &LevelPath,
            u32,
        ),
        (confined_hit, probed_as, answering, narrowing): (
            bool,
            Option<&Iri>,
            Option<&Arc<dyn Endpoint>>,
            &crate::narrow::Narrowing,
        ),
        offer: Option<&Offer>,
        pool: &mut Option<crate::MemoryBudget>,
    ) -> Invocation<'i> {
        let issuer_arc: Option<Arc<dyn Issuer>> = self
            .self_ref
            .as_ref()
            .and_then(Weak::upgrade)
            .map(|kernel| {
                let issuer: Arc<dyn Issuer> = kernel;
                issuer
            });
        // …and the RESOLVED scope: the chain this request resolved in, with its
        // level stack replaced by the levels the endpoint was found in. Every
        // sub-request the endpoint issues resolves there — the host's corridors
        // first (so a corridor holds "for the request and everything below
        // it"), then the endpoint's own level outward, then the root unless a
        // confinement severed it (so a confinement stays closed under the
        // endpoint it was applied to). An endpoint found in no level gets the
        // chain the request resolved in, unchanged: `descend` of an empty path
        // over a chain with no levels is that very chain.
        let admitted = run.admitted(self.retry.as_ref(), &self.memory, capability);
        *pool = admitted.memory_budget().cloned();
        let invocation = Invocation::with_issuer(request, bindings, capability, self)
            .with_concurrency(self.spawner.clone(), issuer_arc)
            .with_span(span)
            .with_trace(trace.clone())
            .with_scope(scope.descend(levels.clone()))
            .with_depth(depth)
            // The run's pools, narrowed to what THIS request's capability is entitled
            // to (minted here when nothing above minted one), and its deadline.
            .with_run(admitted)
            // The host's delegation for this CANONICAL target, if any (ledger #3769):
            // never for an endpoint a confinement answered, never from the request,
            // and never moved into by a rewrite a space reported (`grant_at`).
            .with_grant(if confined_hit || self.grants.is_empty() {
                None
            } else {
                self.grant_at(&request.target, probed_as, answering)
                    .map(|grant| grant.narrowed(narrowing))
            });
        invocation.recording_cones(self.cone_validity);
        // A context that crosses (ledger #5659): the answer depends on its definition,
        // whether or not it bound the name, so it hangs from the thread named for it.
        for name in scope.crossing() {
            invocation.depends_on(name.as_str());
        }
        if self.prefix_shadow.is_some() {
            invocation.recording_prefix(true);
        }
        invocation.offer(offer);
        // A body attached under a NONCE id (ledger #2239, #2402) makes this request one
        // that can never be asked for again, whether or not the endpoint reads it: its
        // answer is not stored, and the uncached note names the content.
        invocation.note_one_shot_attachment();
        invocation
    }

    /// What [`issue_answer`](Self::issue_answer) makes of an endpoint's answer: its
    /// effective expiry and threads, folded from its own, its dependencies' and the pipe's,
    /// why it will not be cached (into `why`), its trace notes, and whether it wrote
    /// nothing. A `revalidated` answer to an invocation offered nothing is refused here.
    /// Out of line and synchronous, like [`store_computed`](Self::store_computed), so its
    /// temporaries never widen the frame of the resolution path (ledger #4672).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)] // the facts `issue_answer` holds, lent as they are
    #[allow(clippy::type_complexity)] // the same facts, grouped in tuples; a named type would serve one call
    fn invoked(
        &self,
        representation: Representation<Body>,
        invocation: &Invocation<'_>,
        request: &Request,
        incoming: Option<&Provenance>,
        why: &mut Uncached,
        trace: &Option<TraceScope>,
        (alias, answered, levels, defaulted, collected, undeclared): (
            Option<&AliasHop>,
            Option<&Iri>,
            &LevelPath,
            &[String],
            &[String],
            &[String],
        ),
    ) -> Result<(Representation<Body>, Vec<(String, String)>, bool)> {
        if representation.is_revalidated() {
            return Err(self.unoffered(request, invocation.wrote_nothing()));
        }
        let nothing_written = invocation.wrote_nothing();
        let reason = representation.uncached_reason();
        // Effective expiry propagates from the dependencies: the result is no
        // fresher than its most volatile part. The endpoint's own expiry is met
        // with the combined dependency expiry — `Always` if either is volatile,
        // the earlier deadline if both are time-bounded, `Never` only if all are.
        // The endpoint's own deadline first goes onto the kernel's clock, so one
        // stated under a pinned future cannot outlive its window (ledger #3869,
        // `on_kernel_clock`); its dependencies' already did, in their own invocations.
        let own = match representation.expiry {
            Expiry::At(until) => Expiry::At(self.on_kernel_clock(until, invocation.scope().now())),
            other => other,
        };
        let mut effective = own.most_restrictive(invocation.dependency_expiry());
        // Golden threads propagate too: the result depends on its own declared
        // threads plus those of every sub-resource it resolved, so cutting any
        // of them invalidates this composite.
        //
        // Shared, not copied (ledger #4581): a composite over one sub-request holds that
        // child's set, and the union below and the target name each cost O(log S).
        let mut threads = representation
            .thread_set()
            .union(&invocation.dependency_threads());
        // ★ THE DUAL OF THE AUTO-CUT. A cacheable answer to `Source` or `Exists`
        // hangs from the thread named after its own CANONICAL target — the very
        // name the mutating-verb cut below fires on — whether or not the
        // endpoint declared it. Before 0.1.73 the kernel stored only the
        // declared threads plus the sub-requests', so a write through the same
        // name invalidated a cached read only when its endpoint had remembered
        // `.depends_on(target)` by hand: every other cacheable endpoint fronting
        // mutable state was one forgotten line from serving stale bytes (hole A
        // of ledger #512; `docs/formalism/README.md` R4.4, now unconditional).
        //
        // Attached to the REPRESENTATION, not just the stored entry, so a
        // composite that sources this resource inherits the thread through the
        // dependency record above and is cut by the same write — an entry-only
        // edge would have closed the hole one level and reopened it at the
        // next. Canonical (post-alias, post-`Resolved::canonical`), so the
        // logical and backing names stay one thread. Only when the answer can
        // be stored: an `Always` result is never looked up, so the edge would
        // cost an allocation and buy nothing. Meta is served from `describe()`
        // in its own arm and gets no target thread — a binding change, not a
        // write, is what invalidates a description, so it hangs from
        // `urn:kernel:bindings` instead (ledger #510) — and the `urn:kernel:*`
        // intrinsics returned above are live state or faces derived from the
        // bindings, which hang from the same thread. A pure function gains a
        // thread nobody will ever cut: one generation lookup per validity
        // check. Measured 2026-09-26
        // (formalism §10): the first cut cost +20–28 ns (~7 %) on a ~325 ns
        // cache-hit read — not the lookup but the hit's CLONE of a now
        // non-empty thread set — and sharing the set behind an `Arc`
        // (`repr.rs`) took all of it back, to 0–10 ns under main.
        if effective != Expiry::Always {
            threads = threads.with_name(request.target.as_str());
        }
        // …and from the pipe: an upstream stage's provenance folds in the same
        // way, so a transform over a piped input is no more cacheable than that
        // input, and inherits its threads.
        let mut upstream = Expiry::Never;
        if let Some(incoming) = incoming {
            upstream = incoming.expiry;
            effective = effective.most_restrictive(incoming.expiry);
            threads = threads.with_names(&incoming.threads);
        }
        // Every cause of an `Always`, not the first: an endpoint that declared
        // none AND joined a volatile source has two things to fix, and naming
        // one hides the other until the first is fixed.
        if effective == Expiry::Always {
            why.reason = reason;
            why.live_clock = invocation.read_live_clock();
            why.deps = invocation.take_volatile_dependencies();
            why.upstream = upstream == Expiry::Always;
        }
        let mut notes = Vec::new();
        if trace.is_some() {
            // The rewrite and the answering space lead the endpoint's own notes.
            // No tracer means no notes to drain and no reason to take their lock.
            notes = provenance_notes(
                trace, alias, answered, levels, defaulted, collected, undeclared,
            );
            notes.append(&mut invocation.take_trace_notes());
        }
        // ★ AN OPEN-ENDED BODY ENDS AT THE RUN'S DEADLINE (ledger #2237). A one-shot
        // stream read past `not_after` ends with `OverBudget` at the first chunk that
        // arrives late, never as a clean end: a live feed with no deadline would
        // otherwise hold its reader for as long as it cared to produce. Checked per
        // chunk on the kernel's clock (core owns no timer); a body that can be read
        // again is bounded by whoever opens it.
        let representation = match (invocation.not_after(), self.clock.as_ref()) {
            (Some(deadline), Some(clock)) if representation.bytes.is_one_shot() => {
                let clock = Arc::clone(clock);
                representation.map_body(|body| body.ending_at(deadline, clock))
            }
            _ => representation,
        };
        let cone = self.cone_validity.then(|| {
            let (children, own) = invocation.cone_parts();
            let target =
                (effective != Expiry::Always).then(|| Thread::from(request.target.as_str()));
            let incoming_threads = incoming.iter().flat_map(|i| i.threads.iter().cloned());
            self.cone_answer(
                &representation,
                children,
                own,
                target.into_iter().chain(incoming_threads),
            )
        });
        let representation = representation.with_expiry(effective).with_threads(threads);
        let representation = match cone.flatten() {
            Some(set) => representation.with_cone(set),
            None => representation,
        };
        Ok((representation, notes, nothing_written))
    }

    /// The arm of [`issue_answer`](Self::issue_answer) for an invocation that ran and
    /// failed: hand what it depended on to the issuing invocation, trace the failure, cut a
    /// write that ran, forget an offered entry and record the failure in the constraint
    /// window. Returns the error as it came. Out of line and synchronous, like
    /// [`store_computed`](Self::store_computed), so a cold path's temporaries never widen
    /// the frame of the resolution path (ledger #4672).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)] // the facts `issue_answer` holds, lent as they are
    #[allow(clippy::type_complexity)] // the same facts, grouped in tuples; a named type would serve one call
    fn invoke_failed(
        &self,
        error: Error,
        invocation: &Invocation<'_>,
        endpoint: &Arc<dyn Endpoint>,
        request: &Request,
        capability: &Capability,
        (key, id, row, cacheable_verb, shared): (
            CacheKey,
            crate::request::RequestId,
            u32,
            bool,
            bool,
        ),
        (taken, started, span, parent): (
            crate::cache::CutSnapshot,
            Option<Time>,
            Option<u64>,
            Option<u64>,
        ),
        incoming: Option<&Provenance>,
        failed: Option<&mut Dependencies>,
        trace: &Option<TraceScope>,
        scope: &Scope,
        offer: &Option<Arc<Offer>>,
        (alias, answered, levels, defaulted, collected, undeclared): (
            Option<&AliasHop>,
            Option<&Iri>,
            &LevelPath,
            &[String],
            &[String],
            &[String],
        ),
    ) -> Error {
        let (depended, stored_threads) = self.failed_dependencies(
            invocation,
            // ★ A REFUSAL IS NEVER STORED UNDER THE PRINCIPAL-FREE KEY (ledger #5016, R3): an
            // answer cached there is served to every caller of the scope set.
            (cacheable_verb && !shared).then_some((key, row)),
            &error,
            taken,
            incoming,
        );
        let cached_until = depended.failure_until;
        // Facts the endpoint noted before it failed, and why the failure was not cached.
        let mut trace_notes = Vec::new();
        let live_clock = cacheable_verb && invocation.read_live_clock();
        if live_clock {
            let why = Uncached {
                live_clock: true,
                ..Uncached::default()
            };
            if trace.is_some() {
                trace_notes.push((UNCACHED_NOTE.to_string(), why.to_string()));
            }
            self.uncached.lock().expect("uncached lock").record(
                id,
                key.scope,
                request.target.as_str(),
                || scope.to_string(),
                why,
            );
        }
        if let Some(recording) = trace {
            let mut notes = vec![(FAILED_NOTE.to_string(), error.kind().to_string())];
            notes.append(&mut trace_notes);
            if let Some(until) = cached_until {
                notes.push((
                    FAILURE_CACHED_NOTE.to_string(),
                    format!("until {}", until.as_millis()),
                ));
            }
            // A sensor, not an enforcer (ledger #1546, decision 6): the error
            // below is returned as it came. Read only while traced, and only on
            // a failure, so `describe()` costs nothing on the paths that matter.
            if let Some(class) = undeclared_failure(&endpoint.describe(), request.verb, &error) {
                notes.push((
                    UNDECLARED_FAILURE_NOTE.to_string(),
                    class.word().to_string(),
                ));
            }
            notes.extend(provenance_notes(
                trace, alias, answered, levels, defaulted, collected, undeclared,
            ));
            notes.append(&mut invocation.take_trace_notes());
            self.trace_record(
                recording,
                request,
                capability,
                span,
                parent,
                started,
                false,
                notes,
                scope,
                TraceDependencies::Failure(stored_threads.as_ref().unwrap_or(&depended.threads)),
            );
        }
        if let Some(failed) = failed {
            *failed = depended;
        }
        // ★ A WRITE THAT RAN AND FAILED CUTS BY DEFAULT (ledger #1105). The
        // endpoint was entered, so it may have changed state before it
        // failed (a script run recorded, then the run errored), and no
        // endpoint can cut a thread itself: without this, a cached
        // fallback over what it wrote goes on answering for the old
        // state. Over-invalidation is the cost when the failure changed
        // nothing unless the endpoint asserts it did not write. This arm is reached
        // only AFTER the limiter, the declared-capability floor and the nesting budget,
        // so a refusal before dispatch never cuts, and only a caller
        // holding the endpoint's declared capabilities can.
        if request.verb.is_mutating() && !invocation.wrote_nothing() {
            self.cut_thread(request.target.as_str());
        }
        // A failed revalidation forgets the stale entry, as the lookup did
        // before revalidation existed.
        self.cache.discard(&key, offer);
        // ★ A FAILURE SPENDS CAPACITY (ledger #4095). An endpoint that
        // spends 30 s timing out is the constraint as surely as one that
        // spends 30 s computing, and the trace above already records it:
        // the window records it too, as failed. One lock, on a path that
        // has already failed.
        self.record_resolution(
            request,
            started,
            Outcome::Failed,
            crate::constraint::Tally::row(row),
        );
        error
    }

    /// The tail of [`issue_answer`](Self::issue_answer) once an answer is computed: store it
    /// or say why not, hand the depth it reached to the issuing invocation, record the trace
    /// event and the constraint window, and cut a mutating verb's target. Out of line and
    /// synchronous, like [`settling`](Self::settling), so its temporaries never widen the
    /// frame of the resolution path, which a nesting of [`DEFAULT_MAX_DEPTH`] sub-requests
    /// stacks 64 deep: in a debug build every local of an async body takes its own stack
    /// slot (ledger #4672).
    #[inline(never)]
    fn store_computed(&self, computed: Computed<'_, '_>) -> Result<Answer> {
        let Computed {
            consulted,
            entered,
            request,
            capability,
            representation,
            mut why,
            mut trace_notes,
            pool,
            reach,
            clean,
            nothing_written,
            offer,
            key,
            id,
            taken,
            started,
            incoming,
            scope,
            trace,
            span,
            parent,
            depth,
            row,
            cacheable_verb,
            attempt,
            failed,
            leaf,
        } = computed;
        // ★ A STREAM IS NOT A LEAF ANSWER (ledger #4844): only a buffered answer is stored
        // under the leaf key. A replayable stream takes the chain's key as it would with the
        // switch off, so it carries its route in the entry too, as the hops would have put
        // it.
        let (leaf, representation) = match leaf {
            Some(plan) if matches!(representation.bytes, crate::Body::Replay(_)) => {
                let threads = representation.thread_set().with_names(&plan.route);
                (None, representation.with_threads(threads))
            }
            leaf => (leaf, representation),
        };
        let consumed = (reach - depth).max(offer.as_ref().map_or(0, |offer| offer.consumed));
        // …and is clean only if the offered computation was too (ledger #4581).
        let clean = clean && offer.as_ref().is_none_or(|offer| offer.clean);
        // What this computation adds to its totals row (ledger #4096): set below once
        // the store has said whether it kept the answer, and why not.
        let mut tally = crate::constraint::Tally::row(row);
        // What the stored answer varies on, as the trace names it (ledger #4855).
        let mut leaf_varies = leaf
            .as_deref()
            .map_or(crate::leaf::ContextReads::NONE, |plan| plan.reads);
        if cacheable_verb {
            match representation.expiry {
                Expiry::Always => {
                    // The Meta arm, or any path the invocation arm did not name:
                    // the answer itself was volatile.
                    if why.is_empty() {
                        why.reason = representation.uncached_reason();
                    }
                }
                Expiry::Never => {}
                Expiry::At(deadline) => match self.now_stamp() {
                    None => why.declined = Some(Declined::NoClock),
                    Some(now) if deadline <= now && representation.origin_validator().is_none() => {
                        why.declined = Some(Declined::Expired(deadline));
                    }
                    Some(_) => {}
                },
            }
            // ★ A ONE-SHOT BODY IS NEVER STORED (ledger #2237): it can be read once, and the
            // caller is the one reading it. Named as its own cause, after (and beside) whatever the
            // expiry said, because the two are different axes: the expiry says how long the
            // bytes are TRUE, the body whether they can be READ AGAIN. Making such an answer
            // cacheable is an explicit spill, never an automatic copy.
            if representation.bytes.is_one_shot() {
                why.one_shot = true;
            }
            // The entry an offer was made from goes, whatever came back: a new answer
            // replaces it, and a refreshed one is stored afresh below, through the same
            // lost-cut check as any store (ledger #2534).
            self.cache.discard(&key, &offer);
            if let (true, Some(plan)) = (why.is_empty(), leaf.as_deref()) {
                // ★ THE LEAF STORE (ledger #4844): under the leaf key, with only what the
                // invocation recorded, so the route's threads hang from each delivery and
                // never from the entry. Through the same lost-cut check as any store; and an
                // answer computed across a reload of its instance is stale on arrival too.
                //
                // ★ AN ANSWER VARIES ON WHAT ITS RUN READ (ledger #4855). A run that read
                // nothing stores under the base key. One that read a set R stores under a
                // secondary key (the base key, the set, its values for this request) and
                // a marker under the base key names the set; the marker only grows, so
                // the set stored under is R joined with the marker's: more than the run
                // read, never less.
                let stored = if self.leaf_ids.is_current(&plan.endpoint, &plan.identity) {
                    let marked = self.cache.leaf_marker(&plan.key);
                    let set = marked.unwrap_or_default().union(plan.reads);
                    let key = if set.is_empty() {
                        plan.key
                    } else {
                        plan.varied_key(set)
                    };
                    let target = request.target.as_str().to_string();
                    let stored = self.cache.store_leaf_outcome(
                        key,
                        plan.identity.clone(),
                        set,
                        target.clone(),
                        &representation,
                        taken,
                        self.elapsed_since(started),
                        incoming.as_ref(),
                        row,
                    );
                    if stored.is_ok() && marked != Some(set) && !set.is_empty() {
                        // A marker the policy declines costs one probe less and no
                        // answer: the secondary entry is simply not found again.
                        let _ = self.cache.store_leaf_marker(
                            plan.key,
                            plan.identity.clone(),
                            set,
                            target,
                            taken,
                        );
                    }
                    leaf_varies = set;
                    stored
                } else {
                    Err(Declined::CutInFlight)
                };
                match stored {
                    Ok(()) => tally.stored = true,
                    Err(declined) => why.declined = Some(declined),
                }
            } else if why.is_empty() {
                // The store may still decline: `taken` predates the invocation, so a
                // cut that landed while it ran means this representation is already
                // stale; and the policy may not admit it.
                match self.cache.store_outcome(
                    key,
                    request.target.as_str().to_string(),
                    &representation,
                    taken,
                    self.elapsed_since(started),
                    incoming.as_ref(),
                    crate::cache::DepthFacts {
                        consumed,
                        at: depth,
                        clean,
                    },
                    row,
                ) {
                    // Remember what the fingerprint meant, for the readout. Off the
                    // empty-chain path entirely: a plain `issue` never takes this lock.
                    Ok(()) if !scope.is_empty() => {
                        tally.stored = true;
                        self.remember_scope(key.scope, &scope);
                    }
                    Ok(()) => tally.stored = true,
                    Err(declined) => why.declined = Some(declined),
                }
            }
            if !why.is_empty() {
                why.attempts = attempt;
                tally.reasons = why.kinds();
                if trace.is_some() {
                    trace_notes.push((UNCACHED_NOTE.to_string(), why.to_string()));
                }
                self.uncached.lock().expect("uncached lock").record(
                    id,
                    key.scope,
                    request.target.as_str(),
                    || scope.to_string(),
                    why,
                );
            }
        }

        // ★ THE CONSULTED-PREFIX SHADOW (ledger #4984): a kept answer is recorded under
        // its whole key with what it consulted, and the counts say what a key on the prefix
        // would have shared. Recorded, never read for serving.
        if let Some(shadow) = self.prefix_shadow.as_deref() {
            if tally.stored {
                shadow.record(key, &scope, consulted, !self.grants.is_empty(), |whole| {
                    self.cache.probe(whole, self.now())
                });
            }
        }
        // How deep this computation went, for the invocation that issued it (ledger #3792).
        if let Some(failed) = failed {
            failed.reach = reach;
            failed.clean = clean;
            // …and, with the shadow on, what it consulted of the chain it was issued in.
            if self.prefix_shadow.is_some() {
                failed.consulted = consulted.members(&scope);
            }
        }

        // A leaf's delivery hangs from the route that reached it (ledger #4844).
        let route: &[Thread] = leaf.as_deref().map_or(&[], |plan| &plan.route);
        if let (Some(plan), true) = (leaf.as_deref(), trace.is_some()) {
            trace_notes.push((LEAF_NOTE.to_string(), plan.identity.label()));
            if !leaf_varies.is_empty() {
                trace_notes.push((LEAF_VARIES_NOTE.to_string(), leaf_varies.to_string()));
            }
        }
        // What this answer consulted, and what its resolution entered (ledger #4991); and,
        // when the kernel kept it, under which key (ledger #5008): the same event the
        // shadow's `record` above was given.
        if let (true, true) = (trace.is_some(), self.prefix_shadow.is_some()) {
            trace_notes.extend(prefix_notes(Some(consulted), &scope, entered.as_deref()));
            if tally.stored {
                let under = if leaf.is_some() { "leaf" } else { "chain" };
                trace_notes.push((KEPT_NOTE.to_string(), under.to_string()));
            }
        }

        // Computed (not served from cache) — record after the invocation completes.
        if let Some(recording) = &trace {
            self.trace_record(
                recording,
                &request,
                capability,
                span,
                parent,
                started,
                false,
                trace_notes,
                &scope,
                TraceDependencies::Body(&representation),
            );
        }
        self.record_resolution(&request, started, Outcome::Computed, tally);

        // A mutating verb normally invalidates its target: cut the thread named
        // after it, so cached `Source`s of that resource — and composites over
        // them — recompute. This is the internal half of the golden thread (the
        // kernel owns invalidation on writes); an external watcher cuts the same
        // thread on an out-of-band change. A failed one that RAN cuts too, in the
        // invocation's error arm above (ledger #1105). An explicit no-write assertion
        // suppresses the cut on either outcome.
        if request.verb.is_mutating() && !nothing_written {
            self.cut_thread(request.target.as_str());
        }
        let answer = Answer::Body(representation).with_route(route, |set| {
            self.cache.cone_set(route.to_vec(), vec![Arc::clone(set)])
        });
        Ok(answer.budgeted(|| pool))
    }

    /// Cut a golden thread: invalidate every cached representation that depends on
    /// it, directly or transitively through composition.
    ///
    /// **A cut after a change leaves a window** (ledger #4724). Between the change and
    /// this cut, a reader can see part of the change and still pass the store's check, and
    /// its answer is handed back unmarked (the cut evicts it from the cache a moment later).
    /// A host that only cuts after a change keeps that window. To close it, bracket the
    /// change with [`changing`](Self::changing), which opens the thread before the change
    /// and cuts it when the guard drops. Cheap — it bumps the
    /// thread's generation; dependent entries are evicted lazily on next lookup.
    /// A `Sink` or `Delete` cuts the thread named after its canonical target; an
    /// external watcher cuts it on change.
    ///
    /// **The kernel's own write-cut fires when it DISPATCHED the write**, whether the
    /// endpoint then returned `Ok` or `Err` (ledger #1105), unless it asserts
    /// [`Invocation::nothing_written`]: an endpoint can change
    /// state before it fails, and cannot cut a thread itself. A refusal the kernel
    /// answers before dispatch (the capability floor's `Denied`, a limiter's
    /// `Unresolved`, `DepthExceeded`, an unbound target) cuts nothing, so only a
    /// caller holding the endpoint's declared capabilities can trigger a cut.
    ///
    /// ```
    /// use std::sync::{Arc, Mutex};
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     Capability, EndpointSpace, Error, Exact, FnEndpoint, Iri, Kernel, ReprType,
    ///     Representation, Request, Verb,
    /// };
    ///
    /// // A cell whose write records the value and THEN fails.
    /// let state = Arc::new(Mutex::new(b"old".to_vec()));
    /// let cell = {
    ///     let state = Arc::clone(&state);
    ///     FnEndpoint::new("cell", move |inv| match inv.request.verb {
    ///         Verb::Sink => {
    ///             *state.lock().unwrap() = inv.inline_arg("content")?.to_vec();
    ///             Err(Error::Endpoint("recorded, then failed".to_string()))
    ///         }
    ///         _ => Ok(Representation::new(ReprType::new("text/plain"), state.lock().unwrap().clone())
    ///             .cacheable()),
    ///     })
    /// };
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(Exact::new("urn:cell"), cell)));
    /// let root = Capability::root();
    /// let name = Iri::parse("urn:cell").unwrap();
    /// let read = || block_on(kernel.issue(Request::new(Verb::Source, name.clone()), &root));
    /// assert_eq!(read().unwrap().bytes, b"old"); // now cached
    ///
    /// let write = Request::new(Verb::Sink, name.clone())
    ///     .with_arg("content", ikigai_core::ArgRef::Inline(b"new".to_vec()));
    /// assert!(block_on(kernel.issue(write, &root)).is_err());
    /// // The write ran, so it cut: the read recomputes and sees what it recorded.
    /// assert_eq!(read().unwrap().bytes, b"new");
    /// ```
    ///
    /// The cut is also *sequenced*, so a request already in flight cannot file a
    /// result that predates it (see [`cache`](crate::cache)).
    ///
    /// # A logical name cuts its canonical thread too
    ///
    /// A name the kernel's alias table ([`with_aliases`](Self::with_aliases)) rewrites is
    /// canonicalized here exactly as a request's target is, so cutting the logical name
    /// invalidates every read of it, which hangs from the CANONICAL name's thread (ledger
    /// #3867). The name as given is cut first and always: a thread is any string an
    /// endpoint hangs a dependency from ([`Invocation::depends_on`](crate::Invocation::depends_on)),
    /// so canonicalizing adds a cut and never moves one. A name no rule matches, a
    /// non-IRI thread, and a name the table refuses (a cycle) are cut once, as given.
    /// `urn:kernel:cut` cuts through this method, so it canonicalizes the same way.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     AliasTable, Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType,
    ///     Representation, Request, Verb,
    /// };
    ///
    /// let upper = FnEndpoint::new("upper", |_| {
    ///     Ok(Representation::new(ReprType::new("text/plain"), b"UP".to_vec()).cacheable())
    /// });
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(Exact::new("urn:example:new:upper"), upper)))
    ///     .with_aliases(Arc::new(AliasTable::new().exact("urn:example:old:upper", "urn:example:new:upper")));
    /// let read = Request::new(Verb::Source, Iri::parse("urn:example:old:upper").unwrap());
    /// block_on(kernel.issue(read.clone(), &Capability::root())).unwrap();
    /// assert!(kernel.is_cached(&read, &Capability::root()));
    ///
    /// kernel.cut("urn:example:old:upper"); // the logical name
    /// assert!(!kernel.is_cached(&read, &Capability::root()));
    /// ```
    pub fn cut(&self, thread: impl Into<Thread>) {
        let thread = thread.into();
        let canonical = Iri::parse(thread.as_str())
            .ok()
            .and_then(|name| self.canonical(&name).ok().flatten());
        self.cut_thread(thread);
        if let Some(canonical) = canonical {
            self.cut_thread(canonical.as_str());
        }
    }

    /// Cut exactly `thread`, with no canonicalization: the kernel's own cuts, whose names
    /// are already canonical (a dispatched write's target, the binding-change thread).
    fn cut_thread(&self, thread: impl Into<Thread>) {
        let thread = thread.into();
        // The binding-change thread also forgets the floor memo, which is not a cache
        // entry but hangs from the same predicate — so whoever cuts it, by this
        // method or by resolving `urn:kernel:cut`, invalidates both.
        if thread.as_str() == BINDINGS_THREAD {
            self.floors.clear();
            self.probes.clear();
        }
        if !self.listeners.interested(thread.as_str()) {
            self.cache.cut(thread);
            return;
        }
        // Someone listens: cut, and queue the event under the cache lock (so each
        // listener hears concurrent cuts in sequence order), then wake the waiting
        // hosts with every kernel lock released. Nothing is issued from here.
        let listeners = &self.listeners;
        let wakers = self.cache.cut_with(thread.clone(), |sequence, dependents| {
            listeners.deliver(&thread, sequence, dependents)
        });
        for waker in wakers {
            waker.wake();
        }
    }

    /// Open a change on `thread` for the kernel's own brackets (a write, a `DynamicSpace`
    /// bind), when the kernel validates at the top ([`with_cut_retries`](Self::with_cut_retries));
    /// `None`, and nothing paid, otherwise.
    pub(crate) fn open_change(&self, thread: impl Into<Thread>) -> Option<OpenChange<'_>> {
        self.open_changes_on(vec![thread.into()])
    }

    /// Open a change on every one of `threads` in one bracket, as [`open_change`](Self::open_change)
    /// does for one: `None`, and nothing paid, unless the kernel validates at the top.
    pub(crate) fn open_changes_on(&self, threads: Vec<Thread>) -> Option<OpenChange<'_>> {
        self.cut_retries?;
        Some(OpenChange::new(self, threads, false))
    }

    /// **Bracket a change the host makes outside the kernel** (ledger #4724,
    /// `docs/design/validate-and-retry.md` §6). Call it BEFORE the change touches state; drop
    /// the guard once the change is complete. Dropping the guard cuts `thread` (as
    /// [`cut`](Self::cut) does, canonical name included), and only once that cut has
    /// propagated does the bracket close.
    ///
    /// While the guard is held, no answer that carries `thread` is stored, and on a kernel
    /// built with [`with_cut_retries`](Self::with_cut_retries) the outermost request that
    /// carries it is retried and, past the bound, returned marked
    /// ([`Representation::crossed_cut`]). A plain cache hit is not affected: a stored answer
    /// counts as read before the change.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use ikigai_core::{EndpointSpace, Kernel};
    ///
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new())).with_cut_retries(2);
    /// {
    ///     let _changing = kernel.changing("urn:data:ledger");
    ///     // … change the ledger's state here …
    ///     assert_eq!(kernel.open_changes(), 1);
    /// } // cut, then closed
    /// assert_eq!(kernel.open_changes(), 0);
    /// ```
    pub fn changing(&self, thread: impl Into<Thread>) -> OpenChange<'_> {
        OpenChange::new(self, vec![thread.into()], true)
    }

    /// How many changes are open right now ([`changing`](Self::changing), and the kernel's
    /// own writes and binds on a kernel that validates at the top).
    pub fn open_changes(&self) -> usize {
        self.cache.open_changes()
    }

    /// **Validate at the top, and retry when a cut landed mid-computation** (ledger #4724,
    /// `docs/design/validate-and-retry.md`). Opt-in: a kernel that never calls this behaves
    /// exactly as before, with no retry, no mark and no open changes.
    ///
    /// With it, the kernel's own changes are bracketed (a `Sink` or `Delete` opens its
    /// target's thread before its endpoint runs, a `DynamicSpace` bind its own thread and
    /// [`BINDINGS_THREAD`] before its swap; each closes once its cut has propagated), and the
    /// answer to each OUTERMOST `Source`, `Exists` or `Meta` request is checked: if it carries
    /// a thread cut since its snapshot, or a thread with a change open at the moment of the
    /// check (opened before the computation or during it), it is computed again, up to `retries` more
    /// times. An answer that still crossed a change, or that could not be rerun (the run
    /// issued a write, a Source in it declares `ActionSpec::resend_unsafe`, or it carries
    /// a piped upstream), is returned marked: [`Representation::crossed_cut`], and
    /// `urn:kernel:uncached` says `cut-in-flight after N attempts` when the store declined it.
    /// `with_cut_retries(0)` validates and marks without retrying. A cache hit is never
    /// marked. All attempts share the request pool. If a retry exhausts it, the last
    /// completed answer is returned marked with its attempt number.
    ///
    /// Recommended, when a host opts in: `2`.
    pub fn with_cut_retries(mut self, retries: u32) -> Self {
        self.cut_retries = Some(retries);
        self
    }

    /// The outermost request's issue (ledger #4724): [`issue_answer`](Self::issue_answer)
    /// once when the kernel does not validate, or, when it does, validated and retried.
    async fn issue_validated(
        &self,
        request: Request,
        capability: &Capability,
        ctx: IssueCtx<'_>,
    ) -> Result<Answer> {
        let mut ctx = ctx;
        ctx.run = ctx.run.with_request_limit(self.max_requests);
        let Some(retries) = self.cut_retries else {
            return self.issue_answer(request, capability, ctx).await;
        };
        if !request.verb.is_cacheable() || ctx.parent.is_some() || ctx.depth > 0 {
            return self.issue_answer(request, capability, ctx).await;
        }
        let piped = ctx.incoming.is_some();
        let IssueCtx {
            parent,
            incoming,
            trace,
            scope,
            depth,
            run,
            failed: _,
            buffer,
            validated: _,
        } = ctx;
        let mut attempt = 0u32;
        let mut last_crossed = None;
        loop {
            attempt += 1;
            let unresendable = Arc::new(std::sync::atomic::AtomicBool::new(piped));
            let mut run = run.clone();
            run.unresendable = Some(Arc::clone(&unresendable));
            let mut hit = false;
            let taken = self.cache.snapshot();
            let answer = self
                .issue_answer(
                    request.clone(),
                    capability,
                    IssueCtx {
                        parent,
                        incoming: incoming.clone(),
                        trace: trace.clone(),
                        scope: scope.clone(),
                        depth,
                        run,
                        failed: None,
                        buffer,
                        validated: Some((&mut hit, attempt)),
                    },
                )
                .await;
            let mut answer = match answer {
                Ok(answer) => answer,
                Err(Error::OverBudget { detail })
                    if detail == crate::run::REQUEST_LIMIT_EXCEEDED =>
                {
                    return last_crossed.ok_or(Error::OverBudget { detail });
                }
                Err(error) => return Err(error),
            };
            if hit || !self.cache.crossed(answer.thread_set(), taken) {
                return Ok(answer);
            }
            answer.mark_crossed(attempt);
            if attempt > retries || unresendable.load(Ordering::Relaxed) {
                return Ok(answer);
            }
            // A retry shares the pool and may run out before it produces an answer.
            last_crossed = Some(answer);
        }
    }

    /// Register a **cut listener**: from now on, every cut of a thread `spec` matches
    /// is queued on the returned [`CutListener`] — the thread, its place in the cut
    /// order, and the cached entries it invalidated — for the host to drain or await.
    /// Dropping the listener unregisters it. See [`crate::listen`] for the delivery
    /// shape and why it is a queue and not a callback.
    ///
    /// **Authority.** Requires [`CAP_LISTEN`] (`urn:cap:kernel:listen`), refused with
    /// [`Error::Denied`] otherwise. The root authority hears every matching cut. Any
    /// other hears a cut only when some entry in its own partition depends on the
    /// thread, or, for an action shared by scope set
    /// ([`Sharing::ScopeSet`](crate::Sharing::ScopeSet), ledger #5016), some entry in its
    /// scope set's shared partition does — entries another principal with the same scopes
    /// read included — and its events list only those entries. Every one of them is an
    /// entry its own capability could read: the kernel keys a request in the shared
    /// partition only when the principal-free capability itself passes the action's floor
    /// for it, so every holder of that scope set passes it too, whatever spelling a
    /// requirement takes. So a listener learns only names it could read. "Its own partition" is the
    /// cache key's partition, the fingerprint of the whole scope set; the shared one is
    /// that scope set without the principal: register with the capability the host's
    /// reads are issued under (holding `urn:cap:kernel:listen` too), or the listener and
    /// the reads it cares about sit in different partitions and it hears nothing.
    ///
    /// **What the host does with it** is its own decision: re-issue an invalidated
    /// read under the registrant's capability, so the next reader is served from the
    /// cache (recompute before the first reader), or push a notice to a page.
    pub fn listen(&self, spec: ListenSpec, capability: &Capability) -> Result<CutListener> {
        if !capability.allows(CAP_LISTEN) {
            return Err(Error::Denied(
                format!("capability does not grant `{CAP_LISTEN}`").into(),
            ));
        }
        let hearing = if capability.is_root() {
            Hearing::Everything
        } else {
            // Its own partition, and the principal-free one a declared read of its scope set
            // is served from (ledger #5016): the same scopes without the principal.
            Hearing::OwnReads(
                capability_key(capability),
                shared_key(&capability.without_principal()),
            )
        };
        Ok(self.listeners.register(spec, hearing))
    }

    /// Tell the kernel **the set of bindings it resolves against has changed**: cut
    /// [`BINDINGS_THREAD`], so the catalog, the action manifold, validation reports,
    /// every `Meta` answer and the per-endpoint floor memo are recomputed on their
    /// next read instead of describing a root that no longer exists.
    ///
    /// **Answers that selected** (ledger #5409): an answer whose run called
    /// [`Invocation::select_transreptor`](crate::Invocation::select_transreptor),
    /// [`select_transreptor_with`](crate::Invocation::select_transreptor_with) or
    /// [`select_action`](crate::Invocation::select_action) hangs from [`BINDINGS_THREAD`]
    /// too, because what a selection finds ("nothing" included) is a function of the
    /// whole binding set. This call drops every such answer, wherever in the chain the
    /// change was; an answer whose run made no selection is not dropped by it.
    ///
    /// **When to call it.** After any change to what a name resolves to: a space with
    /// interior mutability took a new binding (a discovery mount table gained a peer,
    /// a module host reloaded code under a name), or the host swapped a space inside
    /// the tree. The kernel cannot see any of these — its root is an `Arc<dyn Space>`
    /// fixed at construction and a `Space` reports resolutions, not changes — so the
    /// party that made the change makes this call. Cheap: one generation bump and one
    /// map clear; dependents recompute lazily on their next read. Equivalent to
    /// `sink urn:kernel:cut urn:kernel:bindings`, the form for an endpoint or a remote
    /// peer (gated by `urn:cap:kernel:cut`).
    ///
    /// **What it does not do — a decision, not an omission.** A stored READ of a
    /// resource whose binding moved is not invalidated: a cached representation hangs
    /// from the thread named after its target and from the threads it declared, never
    /// from this one. Two reasons. A rebind is rare and usually leaves the resource's
    /// content as it was — the same module reloaded, a peer that came back — so
    /// throwing away every cached read in the kernel on each one would make the cache
    /// only as warm as the binding set is stable, and a discovery-driven root could
    /// keep it cold forever. And the host that rebinds knows which names it moved,
    /// which the kernel does not: it cuts those ([`Kernel::cut`] by name, or reads
    /// them off `urn:kernel:cache` and cuts what lies under the moved prefix) when the
    /// new binding answers differently. "Safe" would have been one more thread on
    /// every entry; "cheap" is the line that is not there (`docs/formalism/README.md`,
    /// R3.2).
    ///
    /// **Not a rebind API.** This reports a change; it does not make one. A
    /// `Kernel::set_root` — who may replace a running kernel's root — sits on the same
    /// trust line as [`Capability::root`] and is its own design question, deliberately
    /// not answered here.
    ///
    /// For a host-managed mount, see [Changing what it binds](crate::Threaded#changing-what-it-binds).
    ///
    /// ```
    /// use ikigai_core::{builtins, Capability, EndpointSpace, Exact, Iri, Kernel, Request, Verb};
    /// use std::sync::Arc;
    ///
    /// let space = EndpointSpace::new().bind(Exact::new("urn:demo:up"), builtins::to_upper());
    /// let kernel = Kernel::new(Arc::new(space));
    /// let root = Capability::root();
    /// let manifold = || Request::new(Verb::Source, Iri::parse("urn:kernel:actions").unwrap());
    ///
    /// futures::executor::block_on(kernel.issue(manifold(), &root)).unwrap();
    /// assert!(kernel.is_cached(&manifold(), &root));
    ///
    /// // …the host swapped a space, discovery added a mount, a module reloaded:
    /// kernel.bindings_changed();
    /// assert!(!kernel.is_cached(&manifold(), &root), "recomputed on its next read");
    /// ```
    pub fn bindings_changed(&self) {
        self.cut_thread(BINDINGS_THREAD);
    }

    /// Resolve a `urn:kernel:*` request — a kernel operation exposed as a
    /// capability-gated resource. `op` is the suffix after `urn:kernel:`.
    ///
    /// These are deliberately resources, not just Rust methods: an endpoint can
    /// invalidate another resource by *resolving* `urn:kernel:cut` (no special
    /// `Issuer` method); a remote peer can do the same over the wire, gated by its
    /// capability; and `describe`/the dashboard can see them. Results are live
    /// kernel state, so they are uncacheable — except the faces derived from the
    /// bindings (catalog, actions, validate), which cache under [`BINDINGS_THREAD`].
    #[allow(clippy::too_many_arguments)] // the request, its authority, its chain and its issuer
    fn issue_kernel(
        &self,
        op: &str,
        request: &Request,
        capability: &Capability,
        trace: &Option<TraceScope>,
        parent: Option<u64>,
        chain: &Scope,
        issuer_grant: Option<&crate::grant::Grant>,
    ) -> Result<Representation> {
        // The capability gate for these operations. A refusal is REPORTED, not just
        // returned — a denied `urn:kernel:cut` is the same kind of security fact as
        // a denied endpoint, and the same reasoning applies: the operation never
        // runs, so nothing downstream can report it.
        //
        // A successful (or otherwise failed) kernel operation is recorded by the
        // caller, `issue_answer`'s `urn:kernel:*` arm (ledger #39); a DENIAL is
        // recorded here, where the scope it lacked is known. Kernel operations stay
        // absent from the constraint window: introspection, not throughput.
        let require_cap = |scope: &str| -> Result<()> {
            if capability.allows(scope) {
                return Ok(());
            }
            // Spans are allocated lazily here: this arm short-circuits before the
            // resolution path's span, so a denial is the only thing that needs one.
            let span = trace.as_ref().map(TraceScope::next_span);
            // A kernel operation is resolved ahead of the chain, so its denial is
            // reported in the empty one — whatever chain the caller ran in.
            self.trace_denial(
                trace,
                request,
                capability,
                span,
                parent,
                scope,
                None,
                None,
                &LevelPath::default(),
                &Scope::empty(),
            );
            Err(Error::Denied(
                format!("capability does not grant `{scope}`").into(),
            ))
        };
        // ★ DECLARED = ENFORCED, made mechanical rather than intentional. Each kernel
        // operation's [`Description`](crate::Description) states the scopes its verb
        // requires (`crate::kernel_ops`), and those declarations are what the catalog
        // publishes and what `urn:kernel:actions` filters the manifold by. Gating on
        // the declaration HERE, before dispatch, makes over-offering impossible: a
        // scope this namespace advertises is a scope this namespace demands, and the
        // manifold cannot drift into a lie by a description being edited alone.
        //
        // It does not replace the per-arm `require_cap` calls below — those stay as
        // each operation's local, readable statement of its own authority, and as the
        // fail-safe if the table and the arm ever disagree. A second capability check
        // is cheap; the arms are what a reviewer reads. What it removes is the
        // possibility of the DECLARATION being the looser of the two. The converse
        // (an arm enforcing a scope nobody declared, so the manifold over-offers) is
        // not statically preventable and is pinned by
        // `kernel_ops_declare_exactly_what_they_enforce`.
        //
        // `Meta` declares nothing by construction (`action_specs` drops it), so
        // describing an operation stays ungated exactly as it always has been.
        for scope in crate::kernel_ops::required_scopes(op, request.verb) {
            require_cap(&scope)?;
        }
        match (op, request.verb) {
            // Cut a golden thread. The thread is the sunk content — so
            // `sink urn:kernel:cut <thread>` works — or an explicit `thread` arg.
            //
            // Exactly one of the two, as the contract's input group says, and a blank value
            // counts as neither (ledger #1853): the engine sends `content` empty when a
            // `sink` has no body, so a bare `sink urn:kernel:cut` used to cut the EMPTY
            // thread name and answer `cut `.
            ("cut", Verb::Sink) => {
                require_cap("urn:cap:kernel:cut")?;
                kernel_single_face(request, "text/plain")?;
                let given =
                    |name| kernel_arg(request, name).filter(|v| crate::check::given(Some(v)));
                let thread = match (given("thread"), given("content")) {
                    (Some(thread), None) | (None, Some(thread)) => thread,
                    (None, None) => {
                        return Err(Error::MissingArgument("thread (or content)".to_string()))
                    }
                    (Some(_), Some(_)) => {
                        return Err(Error::InvalidArgument {
                            name: "thread".to_string(),
                            detail: "exactly one of `thread` or `content` names the thread; \
                                     got both"
                                .to_string(),
                        })
                    }
                };
                self.cut(thread);
                Ok(kernel_text(format!("cut {thread}\n")))
            }
            // Inspect the cache: a count, then one line per entry — the IRI it was
            // resolved from, whether a read would be served from it (`live`) or it
            // is resident but stale (`cut`, `expired`), its representation type and
            // size, how many golden threads it depends on (cut any of them and this
            // entry recomputes), and the resolution chain it was computed in (`root`
            // for the empty chain, else the chain as `Scope` renders it, or its
            // fingerprint if the name is no longer known).
            //
            // ★ Stale rows are MARKED, not evicted (ledger #612). A cut is lazy, so
            // right after an edit the cache still holds every entry the edit
            // invalidated; a readout that did not say so read like the edit had cut
            // nothing. Evicting them here would make it true, but a read of an
            // introspection resource would then change what it describes — the
            // observer effect `is_cached` is careful not to have — and a stale entry
            // is a real fact until a read evicts it: it still occupies the bound.
            ("cache", Verb::Source) => {
                require_cap("urn:cap:kernel:inspect")?;
                // The graph face (ledger #907): the same entries, each hanging from
                // its threads by name, for a reader that joins it with the topology
                // or draws it (`crate::cache_graph`).
                if kernel_face(request)? {
                    let entries = self.cache.edges_at(self.now_stamp());
                    let turtle = crate::cache_graph::cache_turtle(
                        entries,
                        self.cache.evictions(),
                        |thread| self.cache.generation(&Thread::from(thread)),
                    );
                    return Ok(kernel_turtle(turtle));
                }
                let mut rows = self.cache.rows_at(self.now_stamp());
                // A TOTAL order over what a row prints (ledger #1029): the cache is a
                // `HashMap`, reseeded per kernel, so any tie left here comes out in a
                // different order per process. Rows still tied after every printed
                // column render as identical lines, so the text is a pure function of
                // the set of entries.
                rows.sort_by(|a, b| {
                    (
                        &a.target,
                        a.scope,
                        &a.media_type,
                        a.bytes,
                        a.threads,
                        a.state.word(),
                    )
                        .cmp(&(
                            &b.target,
                            b.scope,
                            &b.media_type,
                            b.bytes,
                            b.threads,
                            b.state.word(),
                        ))
                });
                let names = {
                    let mut names = self.scope_names.lock().expect("scope names lock");
                    names.retain(|fingerprint, _| rows.iter().any(|r| r.scope == *fingerprint));
                    names.clone()
                };
                let bound = self.cache.bound();
                let stale = rows.iter().filter(|row| !row.state.is_live()).count();
                let mut body = format!(
                    "cache\n  entries  {} / {} ({stale} stale)\n  size     {} / {}\n",
                    rows.len(),
                    bound.max_entries,
                    human_size(self.cache.bytes()),
                    human_size(bound.max_bytes),
                );
                body.push_str(&format!("  policy   {}\n", self.cache.policy_description()));
                body.push_str(&format!("  evictions  {}\n", self.cache.evictions()));
                let (c, overlap_counting) = self.cache.counts_with_overlap_mode();
                body.push_str(&format!(
                    "  hits  {}\n  misses  never {}, expired {}, cut {}, evicted {}, unusable {}\n",
                    c.hits,
                    c.miss_never,
                    c.miss_expired,
                    c.miss_cut,
                    c.miss_evicted,
                    c.miss_unusable
                ));
                // Leaf hits and stores (ledger #4844), counted apart from the scoped ones
                // above; printed only with the switch on, so the face is unchanged off.
                if self.leaf_key {
                    body.push_str(&format!(
                        "  leaf  hits {}, stores {}\n",
                        c.leaf_hits, c.leaf_stores
                    ));
                }
                // The consulted-prefix shadow (ledger #4984): what a key on each kept
                // answer's consulted prefix would have shared. Printed only with the switch
                // on, so the face is unchanged off.
                if let Some(p) = self.prefix_shadow_counts() {
                    body.push_str(&format!(
                        "  prefix shadow  kept {}, exact {}, would share {}; consulted {} of {} \
                         chain members; {} whole keys, {} prefix keys; untracked {}\n",
                        p.kept,
                        p.exact,
                        p.shared,
                        p.consulted_members,
                        p.chain_members,
                        p.whole_keys,
                        p.prefix_keys,
                        p.untracked
                    ));
                }
                if overlap_counting {
                    let misses = c.miss_never
                        + c.miss_expired
                        + c.miss_cut
                        + c.miss_evicted
                        + c.miss_unusable;
                    body.push_str(&format!(
                        "  overlapping misses  {} (of {misses} misses)\n",
                        c.miss_overlapping
                    ));
                } else {
                    body.push_str(
                        "  overlapping misses  not counted (enable with Kernel::with_overlap_counting(true))\n",
                    );
                }
                let width = rows
                    .iter()
                    .map(|r| r.target.chars().count())
                    .max()
                    .unwrap_or(0)
                    .min(48);
                for row in rows {
                    let deps = if row.threads == 1 {
                        "1 thread".to_string()
                    } else {
                        format!("{} threads", row.threads)
                    };
                    let size = human_size(row.bytes);
                    let scope = match (&row.leaf, row.scope) {
                        // A leaf entry's key holds no chain: name its identity instead.
                        (Some(leaf), _) if row.marker => {
                            format!("leaf {} marker {}", leaf.label(), row.varies)
                        }
                        (Some(leaf), _) if !row.varies.is_empty() => {
                            format!("leaf {} varies {}", leaf.label(), row.varies)
                        }
                        (Some(leaf), _) => format!("leaf {}", leaf.label()),
                        (None, 0) => "root".to_string(),
                        (None, fingerprint) => names
                            .get(&fingerprint)
                            .cloned()
                            .unwrap_or_else(|| format!("{fingerprint:016x}")),
                    };
                    let (target, media) = (row.target, row.media_type);
                    let state = row.state.word();
                    body.push_str(&format!(
                        "  {target:<width$}  {state:<7}  {media:<24}  {size:>9}  {deps:<10}  {scope}\n"
                    ));
                }
                body.push_str(&self.cached_failures_text());
                Ok(kernel_text(body))
            }
            // ★ "Is this name cached, UNDER MY SCOPE?" — the probe as a resource
            // (ledger #612), so a cache viewer can be a composition instead of page
            // code. It answers for exactly the key a read by the ASKER would use:
            // the asker's capability and the chain the asker resolves in, which for
            // an endpoint's sub-request is the endpoint's own resolved chain — the
            // one its other sub-requests run in. So an endpoint asking about a name
            // it reads learns whether ITS read would hit, never whether someone
            // else's would: the capability is in the key, and there is no argument
            // to name another. Read-only (`is_cached_in`): it resolves nothing,
            // evicts nothing, counts no hit. Live state, so `Always`, like every
            // introspection answer — a composite over it is uncacheable, which is
            // what a viewer wants.
            ("cached", Verb::Source) => {
                require_cap("urn:cap:kernel:inspect")?;
                kernel_single_face(request, "text/plain")?;
                let target = kernel_arg(request, "target")
                    .ok_or_else(|| Error::MissingArgument("target".to_string()))?;
                let target = Iri::parse(target.trim()).map_err(|e| Error::InvalidArgument {
                    name: "target".to_string(),
                    detail: e.to_string(),
                })?;
                let verb = match kernel_arg(request, "verb") {
                    None => Verb::Source,
                    Some(name) => match parse_verb(name)? {
                        verb @ (Verb::Source | Verb::Exists) => verb,
                        other => {
                            return Err(Error::InvalidArgument {
                                name: "verb".to_string(),
                                detail: format!(
                                    "{other:?} is never cached; only source and exists are"
                                ),
                            })
                        }
                    },
                };
                let probed = Request::new(verb, target);
                let cached = self.is_cached_in(&probed, capability, chain);
                Ok(kernel_text(format!("{cached}\n")))
            }
            // Why reads were not cached: the last few resources computed and not
            // stored, each with the reason `UNCACHED_NOTE` puts on its event. Needs
            // no tracer — "why is this slow" arrives unannounced.
            //
            // `target=` keeps one name's rows (ledger #967), matched as asked AND under
            // the name the kernel's own rewrite table resolves it as, since a row is
            // recorded under the canonical target. A rewrite a space performs on its
            // own is not seen (`Kernel::canonical`); ask by the name `explain` reports.
            ("uncached", Verb::Source) => {
                require_cap("urn:cap:kernel:inspect")?;
                let turtle = kernel_face(request)?;
                let asked = match kernel_arg(request, "target").map(str::trim) {
                    None => None,
                    Some(target) => {
                        Some(Iri::parse(target).map_err(|e| Error::InvalidArgument {
                            name: "target".to_string(),
                            detail: e.to_string(),
                        })?)
                    }
                };
                let canonical = match &asked {
                    // A refused rewrite leaves the name as asked: the log holds no row
                    // for a name every request for it is refused.
                    Some(asked) => self.canonical(asked).ok().flatten(),
                    None => None,
                };
                let names: Option<Vec<&str>> = asked.as_ref().map(|asked| {
                    std::iter::once(asked.as_str())
                        .chain(canonical.as_ref().map(Iri::as_str))
                        .collect()
                });
                if turtle {
                    let mut body = self
                        .uncached
                        .lock()
                        .expect("uncached lock")
                        .render_turtle(names.as_deref());
                    crate::uncached::write_failures_turtle(
                        &mut body,
                        self.cache.failure_rows_at(self.now_stamp()),
                    );
                    return Ok(kernel_turtle(body));
                }
                let mut body = self
                    .uncached
                    .lock()
                    .expect("uncached lock")
                    .render(names.as_deref());
                // A failure served from the cache is not recomputed, so it is not in the
                // log above; what it holds cacheable until its expiry is named here
                // (ledger #2657).
                body.push_str(&self.cached_failures_text());
                Ok(kernel_text(body))
            }
            // Inspect the golden threads that have been cut, and how many times.
            ("threads", Verb::Source) => {
                require_cap("urn:cap:kernel:inspect")?;
                if kernel_face(request)? {
                    let turtle = crate::cache_graph::threads_turtle(self.cache.generation_rows());
                    return Ok(kernel_turtle(turtle));
                }
                let mut rows = self.cache.generation_rows();
                let mut body = String::from("threads (cut generations)\n");
                if rows.is_empty() {
                    body.push_str("  (none cut)\n");
                } else {
                    rows.sort();
                    for (thread, generation) in rows {
                        body.push_str(&format!("  {thread}  gen {generation}\n"));
                    }
                }
                Ok(kernel_text(body))
            }
            // ★ The rewrite table AS A RESOURCE — not a hardcode. An operator can read
            // the live table out of the kernel: which logical names are being
            // rewritten, to what, and — the part that matters when something is
            // mysteriously not resolving — how often each rule has FIRED and how
            // often it fired onto a name nothing was bound to. That readout needs no
            // tracer installed, which is the whole point: the tracer is opt-in and
            // this question arrives unannounced.
            ("aliases", Verb::Source) => {
                require_cap("urn:cap:kernel:inspect")?;
                kernel_single_face(request, "text/plain")?;
                let mut body = String::from("aliases\n");
                let Some(table) = self.aliases.as_ref() else {
                    body.push_str("  (no rewrite table installed)\n");
                    return Ok(kernel_text(body));
                };
                body.push_str(&format!("  rules     {}\n", table.rules().len()));
                body.push_str(&format!("  max hops  {}\n", table.max_hops()));
                let width = table
                    .rules()
                    .iter()
                    .map(|rule| rule.from().chars().count())
                    .max()
                    .unwrap_or(0)
                    .min(40);
                for rule in table.rules() {
                    let from = rule.from();
                    let kind = rule.kind().keyword();
                    body.push_str(&format!("  {kind:<6}  {from:<width$}  ->  {}", rule.to()));
                    body.push_str(&format!("   {} hops", rule.hops()));
                    if rule.unresolved() > 0 {
                        body.push_str(&format!(", {} unresolved", rule.unresolved()));
                    }
                    if rule.refused() > 0 {
                        body.push_str(&format!(", {} refused", rule.refused()));
                    }
                    body.push('\n');
                }
                Ok(kernel_text(body))
            }
            // ★ THE ARRANGEMENT AS A RESOURCE (the paper's §8.2). The chain this
            // request is resolved in — corridors innermost first, then the root
            // unless severed — as one Turtle graph over the topology vocabulary,
            // every node an IRI. The kernel cannot see inside a `dyn Space`, so each
            // space reports its own structure (`Space::topology`); one that says
            // nothing is an `ik:OpaqueSpace`, which is where the graph honestly
            // stops. Cacheable under `urn:kernel:bindings` like every face derived
            // from the bindings, and — unlike every other kernel operation — keyed
            // by the chain, because the chain is its subject. An arrangement in which
            // two different spaces claim one name cannot be rendered faithfully (the
            // graph would state only the first), so it is refused as the conflict it
            // is rather than rendered as a different arrangement.
            // ★ THE PINNED CLOCK AS A RESOURCE (ledger #4856): the innermost temporal
            // corridor of the asker's chain, what `Invocation::pinned_now` and
            // `clock_pinned` read without a sub-request. Keyed by the chain
            // (`depends_on_chain`), whose fingerprint hashes the corridor's name and the
            // instant it read. Cacheable only under a FIXED corridor, the rule
            // `Invocation::now` keeps: a ticking corridor is live even though it pinned an
            // instant, and a live chain has no instant to key on.
            ("clock", Verb::Source) => {
                let facts = chain.temporal();
                let turtle = kernel_face(request)?;
                let answer = if turtle {
                    kernel_turtle(crate::inspect_graph::clock_turtle(facts))
                } else {
                    kernel_text(crate::inspect_graph::clock_text(facts))
                };
                Ok(match facts {
                    Some((_, _, true)) => answer.cacheable(),
                    _ => answer,
                })
            }
            // ★ THE ISSUER'S GRANT AS A RESOURCE (ledger #4856): what `Invocation::grant`
            // returns to the endpoint that issued this request, taken from that
            // invocation's own grant as it rode on the sub-request (`IssueContext`,
            // crate-private), never from an argument: none names an endpoint. No issuer
            // (a top-level request), no grant covering it, or a confinement having
            // answered it: no grant, which is an answer. Grants are fixed when the kernel
            // is built, so the answer is cacheable, under a key that names the grant
            // (`grant_keyed`).
            ("grant", Verb::Source) => {
                let answer = if kernel_face(request)? {
                    kernel_turtle(crate::inspect_graph::grant_turtle(issuer_grant))
                } else {
                    kernel_text(crate::inspect_graph::grant_text(issuer_grant))
                };
                Ok(answer.cacheable())
            }
            ("topology", Verb::Source) => {
                require_cap("urn:cap:kernel:inspect")?;
                kernel_single_face(request, "text/turtle")?;
                let turtle = chain
                    .topology(&self.root)
                    .try_to_turtle()
                    .map_err(|e| Error::Conflict(format!("urn:kernel:topology: {e}")))?;
                Ok(Representation::new(
                    ReprType::new("text/turtle").with_param("charset", "utf-8"),
                    turtle.into_bytes(),
                )
                .cacheable()
                .depends_on(BINDINGS_THREAD))
            }
            // ★ WHAT A CUT WOULD RECOMPUTE (ledger #907): the live cached entries
            // hanging from one golden thread — read-only, like `cached`: it evicts
            // nothing and counts no hit, so asking does not change the answer. Live
            // state, so `Always`, like every introspection answer.
            ("dependents", Verb::Source) => {
                require_cap("urn:cap:kernel:inspect")?;
                let thread = kernel_arg(request, "thread")
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .ok_or_else(|| Error::MissingArgument("thread".to_string()))?;
                let name = Thread::from(thread);
                let cuts = self.cache.generation(&name);
                let entries = self.cache.dependents_at(&name, self.now_stamp());
                if kernel_face(request)? {
                    let turtle = crate::cache_graph::dependents_turtle(thread, cuts, entries);
                    return Ok(kernel_turtle(turtle));
                }
                let names = self.scope_names.lock().expect("scope names lock").clone();
                Ok(kernel_text(crate::cache_graph::dependents_text(
                    thread,
                    cuts,
                    entries,
                    |scope| match scope {
                        0 => "root".to_string(),
                        fingerprint => names
                            .get(&fingerprint)
                            .cloned()
                            .unwrap_or_else(|| format!("{fingerprint:016x}")),
                    },
                )))
            }
            // ★ THE MODULE AUTHOR'S "WHY" (ledger #906): a dry run of resolving one
            // name in the asker's chain — the rewrites that would fire, what each
            // member of the chain does with the name, the endpoint and bindings that
            // would answer, and whether this capability would be refused for it.
            // Invokes nothing (`crate::explain`). Like the topology it walks, a face
            // derived from the bindings — cacheable under `urn:kernel:bindings` — and
            // keyed by the chain as well as the capability, because the chain is part
            // of its subject.
            ("explain", Verb::Source) => {
                require_cap("urn:cap:kernel:inspect")?;
                crate::explain::explain(crate::explain::Ask {
                    request,
                    capability,
                    chain,
                    root: &self.root,
                    seals: &self.seals,
                    aliases: self.aliases.as_deref(),
                    now: self.now_stamp(),
                    transport: &self.transport_arguments,
                    undeclared: self.undeclared_arguments(),
                })
            }
            // Inspect the host scheduler (backend, threads, live task counts). Both
            // faces render the same rows: the injected reporter's, or with none the
            // runtime-free single-threaded default. Live state, uncacheable on both.
            ("scheduler", Verb::Source) => {
                require_cap("urn:cap:kernel:inspect")?;
                let rows = match &self.scheduler {
                    Some(reporter) => reporter.rows(),
                    None => crate::inspect_graph::default_scheduler_rows(),
                };
                if kernel_face(request)? {
                    return Ok(kernel_turtle(crate::inspect_graph::scheduler_turtle(&rows)));
                }
                Ok(kernel_text(crate::inspect_graph::scheduler_text(&rows)))
            }
            // The throughput readout: where the constraint is right now — the
            // resources that consumed the most *uncached* compute over the recent
            // window. Cache hits are excluded from the total (they cost nothing); the
            // heaviest target is the bottleneck (Goldratt step 1). Both faces rank the
            // same rows; live state, uncacheable on both.
            //
            // `over=start` (ledger #4096): the totals since the kernel started, every row,
            // per endpoint and target shape (`crate::constraint`). `over=window`, the
            // default, is the window, unchanged. Same capability, same faces.
            ("constraint", Verb::Source) => {
                require_cap("urn:cap:kernel:inspect")?;
                let turtle = kernel_face(request)?;
                if constraint_over_start(request)? {
                    let reading = self
                        .constraint
                        .lock()
                        .expect("constraint lock")
                        .totals
                        .reading(self.clock.is_some());
                    if turtle {
                        return Ok(kernel_turtle(crate::inspect_graph::totals_turtle(&reading)));
                    }
                    return Ok(kernel_text(crate::inspect_graph::totals_text(&reading)));
                }
                let (span, rows) = self.constraint_rows();
                if turtle {
                    return Ok(kernel_turtle(crate::inspect_graph::constraint_turtle(
                        &span, &rows,
                    )));
                }
                Ok(kernel_text(crate::inspect_graph::constraint_text(
                    &span, &rows,
                )))
            }
            // The kernel's own catalog: every bound endpoint's `describe()` as one RDF
            // (Turtle) graph — so the kernel is queryable *about itself* with SPARQL and
            // renderable to HTML via transreption. Cacheable under `urn:kernel:bindings`:
            // valid until the host reports that the binding set changed
            // ([`Kernel::bindings_changed`]). Each Exact-bound endpoint is resolved and
            // rendered via the meta renderer; template patterns (not concrete IRIs) render
            // after them via the probe walk.
            //
            // Each DISTINCT description is rendered once: an endpoint bound at two doors,
            // or both exactly and by template (the calendar shape), is described once, and
            // an endpoint bound ONLY by template (urn:file:{path}) is not invisible. Two
            // DIFFERENT descriptions under one id (a mounted peer's copy, a second door
            // with another contract) are both rendered — their contracts are separate
            // nodes (ledger #948) — but the endpoint node is the id's, so its own triples
            // (title, summary, ik:requires, the flat inputs) are the union of the copies.
            // That merge is marked on the node rather than left silent (ledger #17).
            ("catalog", Verb::Source) => {
                require_cap("urn:cap:kernel:inspect")?;
                kernel_single_face(request, "text/turtle")?;
                let renderer = self
                    .meta
                    .as_ref()
                    .ok_or_else(|| Error::Endpoint("no Meta renderer configured".to_string()))?;
                let turtle = ReprType::new("text/turtle");
                let mut described: Vec<Description> = Vec::new();
                // Each listed description's fixed grants, by position (ledger #4163).
                let mut granted: Vec<Vec<crate::Delegation>> = Vec::new();
                let space = self.described();
                let walk = crate::select::walk(&space);
                let caching = walk.caching;
                // Preserve catalog order (exact doors before templates). Only a
                // confirmed contract participates in deduplication and shared IDs.
                let mut templates = Vec::new();
                for (entry, outcome) in walk.rows {
                    let crate::EntryOutcome::Described(row) = outcome else {
                        continue;
                    };
                    let description = row.description;
                    if row.template_vars.is_some() {
                        templates.push(description);
                        continue;
                    }
                    let iri = Iri::parse(&entry.pattern).expect("exact walk entry");
                    let at = match described.iter().position(|d| *d == description) {
                        Some(at) => at,
                        None => {
                            described.push(description);
                            granted.push(Vec::new());
                            described.len() - 1
                        }
                    };
                    for delegation in self.delegations_at(&space, &iri) {
                        if !granted[at].contains(&delegation) {
                            granted[at].push(delegation);
                        }
                    }
                }
                for description in templates {
                    if !described.contains(&description) {
                        described.push(description);
                        granted.push(Vec::new());
                    }
                }
                // Only the kernel states a delegation: whatever `describe()` put there is
                // replaced by what the grant table gives.
                for (description, delegations) in described.iter_mut().zip(granted) {
                    description.delegations = delegations;
                }
                let mut body = String::new();
                let mut copies: BTreeMap<&str, usize> = BTreeMap::new();
                for description in &described {
                    *copies.entry(description.id.as_str()).or_default() += 1;
                    if let Ok(repr) = renderer.render(description, &turtle) {
                        if let Ok(text) = String::from_utf8(repr.bytes) {
                            body.push_str(text.trim_end());
                            body.push('\n');
                        }
                    }
                }
                body.push_str(&shared_id_marks(&copies));
                Ok(Representation::new(
                    ReprType::new("text/turtle").with_param("charset", "utf-8"),
                    body.into_bytes(),
                )
                .with_expiry(caching.expiry_at(self.now_stamp()))
                .depends_on(BINDINGS_THREAD))
            }
            // Selection as a resource: the endpoints whose required inputs are satisfiable by
            // the RDF classes in `types` (comma/space-separated IRIs) — "given these typed
            // entities, what can I do with them?" (see [`crate::select_action`]). One endpoint
            // IRI per line, so it pipes into a `..` map. Cacheable like the catalog (a pure
            // function of the binding set, arguments, and capability).
            ("actions", Verb::Source) => {
                let turtle = kernel_face(request)?;
                // NO inspect gate, deliberately: unlike the catalog (which discloses the
                // whole kernel), the manifold is SELF-LIMITING — it only ever contains
                // actions the asking capability can invoke. "What can I do?" must be
                // answerable by any capability about itself; denying it just forces an
                // attenuated agent into trial-and-error probing.
                // Every axis optional: bare `urn:kernel:actions` is the caller's whole
                // capability-scoped action manifold — "what can I do at all?".
                let types_arg = kernel_arg(request, "types").unwrap_or_default();
                let types: Vec<&str> = types_arg
                    .split([',', ' ', '\n', '\t'])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                // Intrinsic operations bypass ordinary argument checks. Check the
                // value against the same enumeration that Meta and the catalog expose.
                let match_arg = crate::kernel_ops::action_match_arg();
                let mode = kernel_arg(request, "match").ok_or_else(|| Error::InvalidArgument {
                    name: match_arg.name.clone(),
                    detail: "pass the match mode as inline UTF-8 text".to_string(),
                })?;
                if let Some(violation) = crate::check::check_value(&match_arg, mode) {
                    return Err(Error::InvalidArgument {
                        name: match_arg.name,
                        detail: violation.message,
                    });
                }
                let fitted_only = mode == "fitted";
                if fitted_only && types.is_empty() {
                    return Err(Error::InvalidArgument {
                        name: "match".to_string(),
                        detail: "Fitted matches need at least one class in `types`.".to_string(),
                    });
                }
                let verb = match kernel_arg(request, "verb") {
                    None => None,
                    Some(v) => Some(parse_verb(v)?),
                };
                let want = kernel_arg(request, "want");
                let query = crate::select::ActionQuery {
                    present: &types,
                    fitted_only,
                    verb,
                    want,
                    // The AMBIENT capability: selection is cap-scoped by construction,
                    // with the same `allows` check enforcement runs at invoke time. The
                    // representation cache keys on the capability fingerprint, so a
                    // cached manifold is only ever served back to the authority it was
                    // computed for.
                    capability: Some(capability),
                };
                // Kept no longer than the tightest contract the walk read (ledger #1579).
                let crate::ActionWalk {
                    matches, caching, ..
                } = self.select_actions_walk(&query);
                let expiry = caching.expiry_at(self.now_stamp());
                if turtle {
                    // The auditable face: each match an ik:ActionMatch node of its OWN,
                    // one per door and verb (`urn:ikigai:match:{verb}:{pattern}`), joined
                    // by ik:contract to its content-addressed contract in the catalog
                    // graph — never named after the endpoint id, which a mounted copy or
                    // a second door shares (ledger #948). An exact match
                    // carries its resolvable IRI as ik:endpoint; a template match carries
                    // its pattern as the ik:template LITERAL — `<urn:file:{path}>` would
                    // not be a legal IRI in Turtle, and downstream RDF parsers must keep
                    // parsing the whole manifold.
                    let mut body = String::from("@prefix ik: <https://ikigai-rs.dev/ns#> .\n");
                    // The input nodes a caller's missing scopes are said on (ledger #4814),
                    // once each: matches that share a contract share its input nodes.
                    let mut lacks: BTreeMap<String, Vec<String>> = BTreeMap::new();
                    for m in &matches {
                        let named = if Iri::parse(&m.endpoint).is_ok() {
                            format!("ik:endpoint <{}>", m.endpoint)
                        } else {
                            format!(
                                "ik:template \"{}\"",
                                m.endpoint.replace('\\', "\\\\").replace('"', "\\\"")
                            )
                        };
                        // Both IRIs embed author-supplied strings (the pattern, the
                        // endpoint id, which `Description` never validates); each is
                        // percent-encoded where it is minted, so a `>` cannot close the
                        // IRI and turn the rest of the manifold into attacker Turtle.
                        body.push_str(&format!(
                            "\n<{}> a ik:ActionMatch ;\n    {named} ;\n    ik:contract <{}> ;\n    ik:verb \"{:?}\"",
                            m.match_iri(),
                            m.action,
                            m.verb
                        ));
                        // A scope is authored and unvalidated: escaped, then PARSED, and a
                        // literal when it still is not an IRI (`urn:cap:100%` bracketed made
                        // the whole manifold unparseable, ledger #1356). The catalog's rule,
                        // so a scope is one term in both graphs.
                        for scope in &m.requires {
                            let term = crate::iri::scope_term(scope);
                            body.push_str(&format!(" ;\n    ik:requires {term}"));
                        }
                        // An input the action offers that this caller cannot use: shown, not
                        // hidden (the contract IRI does not depend on the caller), with the
                        // scope it lacks on the input's node below.
                        for (input, scopes) in &m.unavailable {
                            let node = format!(
                                "{}:input:{}",
                                m.action,
                                crate::contract::encode_name(input)
                            );
                            body.push_str(&format!(
                                " ;\n    ik:unavailableInput <{}>",
                                crate::escape_iri_fragment(&node)
                            ));
                            lacks.entry(node).or_insert_with(|| scopes.clone());
                        }
                        if m.missing_optional > 0 {
                            body.push_str(&format!(
                                " ;\n    ik:missingOptional {}",
                                m.missing_optional
                            ));
                        }
                        // Resend safety (ledger #3381), as the catalog's contract node says
                        // it: the key is that contract's input node, so it joins there too.
                        match &m.resend {
                            None => {}
                            Some(crate::describe::Resend::Safe) => {
                                body.push_str(" ;\n    ik:resendSafe true");
                            }
                            Some(crate::describe::Resend::Key(key)) => {
                                body.push_str(&format!(
                                    " ;\n    ik:resendKey <{}:input:{}>",
                                    m.action,
                                    crate::contract::encode_name(key)
                                ));
                            }
                            // Never safe (ledger #4063): a Delete that is not idempotent.
                            Some(crate::describe::Resend::Unsafe) => {
                                body.push_str(" ;\n    ik:resendSafe false");
                            }
                        }
                        body.push_str(" .\n");
                    }
                    for (node, scopes) in &lacks {
                        body.push_str(&format!("\n<{}>", crate::escape_iri_fragment(node)));
                        for (i, scope) in scopes.iter().enumerate() {
                            let term = crate::iri::scope_term(scope);
                            body.push_str(&format!(
                                "{}ik:lacks {term}",
                                if i == 0 { "\n    " } else { " ;\n    " }
                            ));
                        }
                        body.push_str(" .\n");
                    }
                    return Ok(Representation::new(
                        ReprType::new("text/turtle").with_param("charset", "utf-8"),
                        body.into_bytes(),
                    )
                    .with_expiry(expiry)
                    .depends_on(BINDINGS_THREAD));
                }
                // The plain face stays one endpoint identifier per line (deduped across
                // its matched actions): a resolvable IRI for an exact binding, the
                // URI-template pattern for a template one. Exact lines still pipe into a
                // `..` map unchanged; a template line names the pattern to fill in.
                let mut body = String::new();
                let mut seen = BTreeSet::new();
                for m in &matches {
                    if seen.insert(&m.endpoint) {
                        body.push_str(&m.endpoint);
                        body.push('\n');
                    }
                }
                Ok(Representation::new(
                    ReprType::new("text/plain").with_param("charset", "utf-8"),
                    body.into_bytes(),
                )
                .with_expiry(expiry)
                .depends_on(BINDINGS_THREAD))
            }
            // Validated invoke, stage four of the selection funnel: check a PROPOSED
            // invocation against the action's declared contract BEFORE firing it —
            // required inputs present, one_of respected, XSD scalars plausible, no
            // unknown argument names, and the ambient capability satisfies the
            // action's requires (the same checks selection and enforcement run).
            // The report is genuine SHACL vocabulary: violations are data, and
            // sh:resultPath joins each one back to the catalog's input node. Pure
            // function of (action, args, capability) — cacheable; the cache key
            // carries the capability fingerprint.
            ("validate", Verb::Source) => {
                kernel_single_face(request, "text/turtle")?;
                // Exactly one of `action` or `endpoint`, and `endpoint` needs `verb`: the
                // contract's group and dependency, enforced here in the same terms, so
                // validate never blesses a call it refuses (ledger #15). The verb is read
                // BEFORE the endpoint is resolved, so a missing one is MissingArgument
                // whatever the endpoint names.
                let given =
                    |name| kernel_arg(request, name).filter(|v| crate::check::given(Some(v)));
                let (description, verb, narrowed) = match (given("action"), given("endpoint")) {
                    (Some(_), Some(_)) => {
                        return Err(Error::InvalidArgument {
                            name: "action".to_string(),
                            detail: "exactly one of `action` or `endpoint` (with `verb`) \
                                     names the action; got both"
                                .to_string(),
                        })
                    }
                    (Some(action), None) => self.validate_target(action, capability)?,
                    (None, Some(endpoint)) => {
                        let verb_name = given("verb")
                            .ok_or_else(|| Error::MissingArgument("verb".to_string()))?;
                        let iri = Iri::parse(endpoint).map_err(|e| {
                            Error::Endpoint(format!("validate: bad endpoint IRI: {e}"))
                        })?;
                        // Through the shared probe: a limited name pre-flights as
                        // unresolved, as it would resolve. And resolved where the
                        // request would be (ledger #28): the kernel's own operations
                        // ahead, then the caller's chain — its corridors innermost
                        // first, then the root unless severed. The empty chain is the
                        // catalog's and the manifold's space, `described()`.
                        let resolved = if chain.is_empty() {
                            crate::select::probe(&self.described(), iri)
                        } else {
                            crate::select::probe(&self.described_in(chain), iri)
                        };
                        let Some(resolved) = resolved else {
                            return Err(Error::Unresolved(Iri::parse(endpoint).expect("parsed")));
                        };
                        let description = resolved.endpoint.describe();
                        // Under a `Narrow`, the capability dispatch would judge (ledger #5674).
                        let narrowed = resolved.narrowing().apply(capability);
                        // A door whose existence is hidden from this caller pre-flights
                        // as the name bound nowhere it is to the caller (ledger #2176),
                        // ahead of the verb's own errors, which only a bound name has.
                        let verb = parse_verb(verb_name);
                        let hidden = Floor::of(&description).conceals(
                            *verb.as_ref().unwrap_or(&Verb::Meta),
                            narrowed.as_ref().unwrap_or(capability),
                        );
                        if hidden {
                            return Err(Error::Unresolved(Iri::parse(endpoint).expect("parsed")));
                        }
                        (description, verb?, narrowed)
                    }
                    (None, None) => {
                        return Err(Error::MissingArgument(
                            "action (or endpoint + verb)".to_string(),
                        ))
                    }
                };
                // An `Exists` the description does not declare is judged by `Source`'s
                // contract, as dispatch judges it (`Floor::refusing`, ledger #5328), so the
                // pre-flight and the call agree; the request's verb still decides which
                // names the core and the doors add.
                let specs = description.action_specs();
                let declared = |v: Verb| specs.iter().find(|a| a.verb == v).cloned();
                let found = match verb {
                    Verb::Exists => declared(Verb::Exists).or_else(|| declared(Verb::Source)),
                    _ => declared(verb),
                };
                let Some(spec) = found else {
                    return Err(Error::Endpoint(format!(
                        "validate: `{}` declares no {verb:?} action",
                        description.id
                    )));
                };
                let proposed = kernel_arg(request, "args").unwrap_or_default();
                // The focus node is the contract checked, and resultPath joins to the
                // catalog's input nodes, which every contract owns under its own IRI.
                let action_iri = spec.contract_iri(&description.id);
                let report = validation_report(
                    &action_iri,
                    &spec,
                    verb,
                    proposed,
                    narrowed.as_ref().unwrap_or(capability),
                    &self.transport_arguments,
                );
                Ok(Representation::new(
                    ReprType::new("text/turtle").with_param("charset", "utf-8"),
                    report.into_bytes(),
                )
                .with_expiry(description.contract_caching.expiry_at(self.now_stamp()))
                .depends_on(BINDINGS_THREAD))
            }
            // `describe urn:kernel:<op>` — the operation's own self-description, so every
            // kernel operation is introspectable exactly like a bound endpoint (and the
            // engine routes its named arguments, which it does only for *declared* inputs).
            // Rendered on this sync path in its canonical forms (JSON for the engine,
            // Turtle for `describe`); the async transrept-to-other-types route the normal
            // Meta path uses isn't available here, so any other requested type falls back
            // to canonical Turtle.
            //
            // Ungated, and not by omission: `Description::action_specs` excludes `Meta`
            // (it is universal, never a selectable action), so no kernel operation can
            // declare a scope for it — which is what the pre-gate above enforces against.
            // Reading a contract discloses nothing the crate documentation does not; the
            // authority to *invoke* is checked on the verb arms below.
            (op, Verb::Meta) => {
                let description = crate::kernel_ops::description(op)
                    .ok_or_else(|| Error::Unresolved(request.target.clone()))?;
                let renderer = self
                    .meta
                    .as_ref()
                    .ok_or_else(|| Error::Endpoint("no Meta renderer configured".to_string()))?;
                let target = meta_target(request);
                let repr = renderer
                    .render(&description, &target)
                    .or_else(|_| renderer.render(&description, &ReprType::new("text/turtle")))?;
                Ok(repr.cacheable())
            }
            _ => Err(Error::Unresolved(request.target.clone())),
        }
    }

    /// Aggregate the constraint window by target, heaviest first, with what the window
    /// holds as a whole. Ranks by uncached time (computed and failed alike: both spent
    /// capacity, ledger #4095) when the kernel has a clock, else by uncached call count —
    /// so the readout is meaningful even on a clockless kernel.
    fn constraint_rows(
        &self,
    ) -> (
        crate::inspect_graph::ConstraintSpan,
        Vec<crate::inspect_graph::ConstraintRow>,
    ) {
        let state = self.constraint.lock().expect("constraint lock");
        let window = &state.window;
        // The span: the window is in recording order, but concurrent resolutions can
        // record out of end order, so take the least and greatest stamp, not the ends.
        let mut stamps = window
            .iter()
            .filter_map(|sample| sample.timing.map(|timing| timing.ended.as_millis()));
        let first = stamps.next().map(|stamp| {
            stamps.fold((stamp, stamp), |(lo, hi), stamp| {
                (lo.min(stamp), hi.max(stamp))
            })
        });
        let span = crate::inspect_graph::ConstraintSpan {
            resolutions: window.len(),
            first_ms: first.map(|(lo, _)| lo),
            last_ms: first.map(|(_, hi)| hi),
        };
        let mut by_target: HashMap<&str, crate::inspect_graph::ConstraintRow> = HashMap::new();
        for sample in window.iter() {
            let row = by_target.entry(&sample.target).or_insert_with(|| {
                crate::inspect_graph::ConstraintRow {
                    target: sample.target.clone(),
                    ..Default::default()
                }
            });
            row.calls += 1;
            match sample.outcome {
                Outcome::Cached => row.cached += 1,
                Outcome::Failed => row.failed += 1,
                Outcome::Computed => {}
            }
            if let Some(timing) = sample.timing {
                row.timed = true;
                match sample.outcome {
                    Outcome::Cached => {}
                    Outcome::Computed => row.uncached_ms += timing.elapsed_ms,
                    Outcome::Failed => {
                        row.uncached_ms += timing.elapsed_ms;
                        row.failed_ms += timing.elapsed_ms;
                    }
                }
            }
        }
        let mut rows: Vec<_> = by_target.into_values().collect();
        // Heaviest uncached time first; break ties by uncached call count, then by
        // name. The window is a `HashMap`, reseeded per kernel, so without the last
        // key two equal targets came out in a different order per process (the text
        // face reordered, the Turtle face a different `ik:order`).
        rows.sort_by(|a, b| {
            b.uncached_ms
                .cmp(&a.uncached_ms)
                .then(b.uncached().cmp(&a.uncached()))
                .then(a.target.cmp(&b.target))
        });
        (span, rows)
    }

    /// The number of representations currently cached (diagnostics/tests).
    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }

    /// The cache's lookup totals by cause since the kernel started (ledger #4740), the
    /// counts `urn:kernel:cache` prints: what a harness reads to count hits, leaf hits
    /// (ledger #4844) and misses from outside without parsing the readout.
    pub fn cache_counts(&self) -> crate::CacheCounts {
        self.cache.counts()
    }

    /// Whether issuing `request` right now would be served from the cache — a
    /// read-only probe that invokes nothing and stores nothing. `false` for verbs that
    /// aren't cacheable, and for any request whose result isn't already cached
    /// (including one that would be a miss). Lets a caller report cache state
    /// without the observer effect of actually issuing the request.
    ///
    /// It keys the request with the declared defaults the serving path would prefill
    /// (ledger #19), and for a name the kernel has served in this chain since the
    /// bindings last changed it knows them without resolving anything (ledger #1884).
    /// Only for any other name does it resolve a `Meta` to read the contract, which a
    /// mount answers by asking its peer.
    ///
    /// It takes no upstream, so it answers for the entry whichever upstream that was
    /// stored under: a request issued under an upstream that contributes
    /// ([`issue_with_incoming`](Self::issue_with_incoming)) may be recomputed after a
    /// `true` here, when the entry was stored under a different one.
    pub fn is_cached(&self, request: &Request, capability: &Capability) -> bool {
        self.is_cached_in(request, capability, &Scope::empty())
    }

    /// [`is_cached`](Self::is_cached) **in a resolution chain**: whether issuing
    /// `request` through [`issue_in`](Self::issue_in) with `scope` right now would
    /// be served from the cache. The chain is a dimension of the key, so the
    /// empty chain's entry and a corridor's are different entries and the probe
    /// answers for the one asked about; the empty chain is
    /// [`is_cached`](Self::is_cached) exactly. Freshness is judged on the
    /// **kernel's** clock, as serving is — a chain's own clock
    /// ([`Scope::with_named_at`]) never enters it.
    pub fn is_cached_in(&self, request: &Request, capability: &Capability, scope: &Scope) -> bool {
        if !request.verb.is_cacheable() {
            return false;
        }
        // The probe canonicalizes exactly as the serving path does, or it would
        // answer "not cached" for a logical name whose backing name IS cached —
        // the two disagreeing about one entry, which is the whole failure mode
        // decision 3 exists to close. A refused rewrite resolves to nothing, so it
        // is not cached either.
        //
        // That is the kernel's OWN table, here. A canonical reported by a `Space`
        // (`Resolved::canonical`, an `Alias` overlay) is adopted below, from the probe
        // memo or the `Meta` resolution: before ledger #2503 it was not, and every
        // aliased name probed "not cached" while the serving path served one entry
        // for both, so the REPL labeled a hit `[computed]`.
        //
        // ★ Through the counter-free preview (ledger #2503): a probe is an observer,
        // and one that counted would move the hop and refusal counts an operator reads
        // at `urn:kernel:aliases` every time a REPL labeled a read.
        let mut probed = request.clone();
        match self
            .aliases
            .as_ref()
            .map(|table| table.preview(&request.target))
        {
            None | Some(Canonical::Direct) => {}
            Some(Canonical::Aliased(hop)) => probed.target = hop.canonical().clone(),
            Some(Canonical::Refused(_)) => return false,
        }
        // ★ And with the declared defaults in, as the serving path keys it (ledger #19):
        // otherwise a call that leaves a defaulted input out would probe a key no entry
        // is ever stored under. A kernel operation's contract is static. An endpoint's
        // comes from what the issue path last prefilled this name with in this chain
        // (`ProbeMemo`), which resolves nothing (ledger #1884): a mount answers a `Meta`
        // resolution by asking its peer, and this probe runs before every resolver read.
        // Only a name the issue path has not served here falls back to reading the
        // contract by a `Meta` resolution, which the overlay family answers without
        // spending budget (a `RateLimit` never limits self-description), through the
        // same per-endpoint memo the floor reads. A `Meta` is never prefilled.
        let now = self.now_stamp();
        let mut shared = None;
        // The capability the serving path keys a narrowed name by (ledger #5674): set from
        // the `Meta` resolution below, the one route a narrowed name takes here, since the
        // issue path never records one in the probe memo.
        let mut narrowed: Option<Capability> = None;
        match kernel_op(probed.target.as_str()) {
            Some(op) => {
                if let Some(description) = crate::kernel_ops::description(op) {
                    let verb = probed.verb;
                    prefill(&mut probed, Floor::of(&description).defaults(verb));
                }
            }
            None if probed.verb == Verb::Meta => {}
            None => match self.probes.lookup(
                probed.target.as_str(),
                probed.verb,
                scope.fingerprint(),
                now,
            ) {
                Some((declared, canonical, floor)) => {
                    shared = floor.and_then(|floor| floor.shared_capability(&probed, capability));
                    if let Some(canonical) = canonical {
                        probed.target = canonical;
                    }
                    if let Some(defaults) = declared {
                        prefill(&mut probed, &defaults);
                    }
                }
                None => {
                    // Previewing: an `Alias` on the walk reports its canonical without
                    // counting a hop (ledger #2503).
                    let meta = Request::new(Verb::Meta, probed.target.clone());
                    if let Ok(Resolution::Hit(mut resolved)) = crate::alias::previewing(|| {
                        scope.resolve_in(&meta, &self.root, &self.seals)
                    }) {
                        if let Some(canonical) = resolved.canonical.take() {
                            probed.target = canonical;
                        }
                        if !resolved.endpoint.is_limiter() {
                            narrowed = resolved.narrowing().apply(capability);
                            let admission = self.floors.admit(
                                &resolved.endpoint,
                                &probed,
                                &resolved.bindings,
                                narrowed.as_ref().unwrap_or(capability),
                                now,
                                None,
                            );
                            shared = admission.shared;
                            prefill(&mut probed, &admission.defaults);
                        }
                    }
                }
            },
        }
        let id = probed.id();
        // Read-only probe: an entry that is cut (a thread bumped) or expired (its
        // deadline passed) is not "cached", matching what `valid_cached` would
        // serve. Keyed by capability too, so the probe answers "cached *for this
        // authority*" — consistent with what issuing under it would actually serve.
        // Does not evict — eviction happens on the serving path.
        let capability = narrowed.as_ref().unwrap_or(capability);
        let partition = shared
            .as_ref()
            .map_or_else(|| capability_key(capability), shared_key);
        let mut key = CacheKey::new(id, partition).in_scope(scope.fingerprint());
        // A probe has no issuer: it asks after the answer a top-level request is served,
        // which for `urn:kernel:grant` is the one keyed by no grant (ledger #4856).
        if kernel_op(probed.target.as_str()) == Some("grant") {
            key.capability = grant_keyed(key.capability, None);
        }
        self.cache.probe(&key, now)
    }

    /// Enumerate this kernel's bindings, if the root space supports enumeration:
    /// the kernel's own `urn:kernel:*` operations first, then the root space's.
    /// `None` when the root space is not enumerable — the kernel operations alone
    /// are not an answer to "what is bound here?", and reporting `Some` for a
    /// non-enumerable root would turn "cannot say" into "nothing else".
    ///
    /// The kernel operations are listed here (and described through the same
    /// composed space the catalog walks) because they are resolved *intrinsically* —
    /// intercepted ahead of the root space, which therefore never binds them. Before
    /// this, `list` returned every endpoint in the system except the ones that make
    /// the rest of it legible.
    pub fn entries(&self) -> Option<Vec<SpaceEntry>> {
        self.root.entries().map(|bound| {
            let mut entries = crate::kernel_ops::KernelOps.entries().unwrap_or_default();
            entries.extend(bound);
            entries
        })
    }

    /// The arrangement this kernel resolves against, as a tree — the empty chain's
    /// view: one [`Chain`](crate::SpaceKind::Chain) node whose only layer is the
    /// root's own [`topology`](crate::Space::topology). What `urn:kernel:topology`
    /// renders, before rendering.
    ///
    /// A chain is per request, not a space, so this is NOT a declaration:
    /// [`build`](crate::build) refuses it. To compare a kernel with a declaration, or
    /// to declare the kernel's arrangement, use [`root_topology`](Self::root_topology).
    pub fn topology(&self) -> crate::Topology {
        self.topology_in(&Scope::empty())
    }

    /// The root space's own arrangement, without the chain around it: the tree a
    /// declaration of this kernel states, and the one [`build`](crate::build) takes —
    /// the layer [`topology`](Self::topology) wraps in its `urn:ikigai:chain:root`
    /// node. Before this, a host comparing a kernel with a declaration unwrapped the
    /// chain by hand (`children[0]`, or `children.last()`), and the two spellings
    /// agree only while the chain is empty.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use ikigai_core::{
    ///     build, EndpointSpace, Exact, FnEndpoint, Kernel, Registry, ReprType, Representation,
    /// };
    ///
    /// let hello = Arc::new(FnEndpoint::new("hello", |_| {
    ///     Ok(Representation::new(ReprType::new("text/plain"), b"hi".to_vec()))
    /// }));
    /// let kernel = Kernel::new(Arc::new(
    ///     EndpointSpace::new().bind_arc(Exact::new("urn:public:hello"), hello.clone()),
    /// ));
    /// assert_eq!(kernel.topology().children, vec![kernel.root_topology()]);
    ///
    /// // The root's arrangement is a declaration: it builds back to the same space.
    /// let mut registry = Registry::new();
    /// registry.register(hello).unwrap();
    /// let declared = build(&kernel.root_topology(), &registry).unwrap();
    /// assert_eq!(declared.topology(), kernel.root_topology());
    /// ```
    pub fn root_topology(&self) -> crate::Topology {
        self.root.topology()
    }

    /// [`topology`](Self::topology) for a chain: the corridors innermost first,
    /// then the root unless the chain is severed — "what can I see from here", as
    /// a tree. The empty chain gives [`topology`](Self::topology).
    pub fn topology_in(&self, scope: &Scope) -> crate::Topology {
        scope.topology(&self.root)
    }

    /// The space every `entries → Meta → describe` walk runs over: the kernel's own
    /// operations composed in FRONT of the root space, mirroring the intercept order
    /// on the issue path (where the root cannot shadow `urn:kernel:*` either).
    ///
    /// **Description only.** Resolution proper still goes straight to the root space
    /// after the `urn:kernel:` intercept, so nothing here can change what a request
    /// resolves to; the endpoints this space hands back refuse invocation. What it
    /// changes is what the kernel can SAY about itself — the catalog, the action
    /// manifold, describe-by-id and `urn:kernel:validate` all consume this walk, so
    /// they inherit the kernel from one place instead of nine.
    /// The description the `Meta` arm answers for `endpoint`: its own, or for a forwarder
    /// its target's contract projected (ledger #2513), the target resolved in `scope` as
    /// the forward itself would resolve it, following at most `MAX_FORWARDS` forwards.
    /// `scope` is the forwarder's RESOLVED scope, the chain its invocation runs in, so a
    /// view inside a level is described by the binding its `Source` reaches (ledger #3867).
    ///
    /// From [`Endpoint::describe_outcome`], never a stand-in (ledger #5554): an endpoint, or
    /// a forward's target, whose contract could not be obtained answers the classified
    /// error, and an absent endpoint answers as `name` bound nowhere. A forward whose
    /// target is absent keeps its own contract, as the catalog does.
    fn meta_description(
        &self,
        endpoint: &Arc<dyn Endpoint>,
        name: &Iri,
        scope: &Scope,
        capability: &Capability,
    ) -> Result<Description> {
        let own = match endpoint.describe_outcome() {
            crate::DescribeOutcome::Described(own) => own,
            crate::DescribeOutcome::Unresolved(unresolved) => return Err(unresolved.error(name)),
            crate::DescribeOutcome::Absent(..) => return Err(Error::Unresolved(name.clone())),
        };
        let Some(forward) = endpoint.forwards() else {
            return Ok(own);
        };
        let target = self.forward_target(
            &forward.target,
            scope,
            capability,
            crate::forward::MAX_FORWARDS,
        )?;
        Ok(crate::forward::project(&forward, own, target.as_ref()))
    }

    /// What a forward's `target` is described as from `scope`: its own description, or a
    /// forwarder's projection; `None` for a name that resolves to nothing, to ⊥, or to an
    /// endpoint whose existence is hidden from `capability` (a view must not tell a caller
    /// what the target's own `Meta` would not), to an endpoint that says it is absent, and
    /// past `left` forwards. The classified error when the target's contract could not be
    /// obtained (ledger #5554): a view onto it cannot say what it takes either.
    fn forward_target(
        &self,
        target: &Iri,
        scope: &Scope,
        capability: &Capability,
        left: usize,
    ) -> Result<Option<Description>> {
        if let Some(op) = kernel_op(target.as_str()) {
            return Ok(crate::kernel_ops::description(op));
        }
        let request = Request::new(Verb::Meta, target.clone());
        let resolution = if crate::stream::is_stream(target.as_str()) {
            Ok(self.streams.resolve(&request, &Scope::empty()))
        } else {
            scope.resolve_in(&request, &self.root, &self.seals)
        };
        let resolved = match resolution {
            Ok(Resolution::Hit(resolved)) if !resolved.endpoint.is_limiter() => resolved,
            _ => return Ok(None),
        };
        let own = match resolved.endpoint.describe_outcome() {
            crate::DescribeOutcome::Described(own) => own,
            crate::DescribeOutcome::Unresolved(unresolved) => return Err(unresolved.error(target)),
            crate::DescribeOutcome::Absent(..) => return Ok(None),
        };
        // A target under a `Narrow` hides from the capability its own `Meta` is judged by
        // (ledger #5674), and a forward it makes goes on under that one.
        let narrowed = resolved.narrowing().apply(capability);
        let capability = narrowed.as_ref().unwrap_or(capability);
        if Floor::of(&own).conceals(Verb::Meta, capability) {
            return Ok(None);
        }
        match resolved.endpoint.forwards() {
            None => Ok(Some(own)),
            Some(forward) => {
                // A forward found in a level forwards from that level (ledger #3867), as
                // its own invocation would.
                let inner_scope = scope.descend(resolved.levels().clone());
                let inner = match left.checked_sub(1) {
                    Some(left) => {
                        self.forward_target(&forward.target, &inner_scope, capability, left)?
                    }
                    None => None,
                };
                Ok(Some(crate::forward::project(&forward, own, inner.as_ref())))
            }
        }
    }

    /// The fixed grant the host gave the endpoint `space` answers the exact `iri` with, as
    /// [`Description::delegations`] states it (ledger #4163): the grant given to that door
    /// AND that endpoint, by the identity rule dispatch uses (`Grants::given`), so a door
    /// swapped in after the table was built is listed with none. Empty with no grants.
    fn delegations_at(&self, space: &dyn Space, iri: &Iri) -> Vec<crate::Delegation> {
        if self.grants.at_door(iri.as_str()).is_none() {
            return Vec::new();
        }
        match space.resolve(&Request::new(Verb::Meta, iri.clone()), &Scope::empty()) {
            Resolution::Hit(hit) if hit.canonical.is_none() => self
                .grants
                .given(iri.as_str(), &hit.endpoint)
                .map(|grant| vec![grant.delegation(iri.as_str())])
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn described(&self) -> Fallback {
        Fallback::new(vec![
            Arc::new(crate::kernel_ops::KernelOps),
            Arc::clone(&self.root),
        ])
    }

    /// [`described`](Self::described) for a non-empty chain: the kernel's own
    /// operations ahead, then the chain's corridors innermost first, then the root
    /// unless severed — the same order [`Scope::resolve_in`] consults, from the
    /// same walk, so a chain's manifold is what resolution in that chain reaches.
    fn described_in(&self, scope: &Scope) -> crate::space::ChainView {
        scope.view(Some(Arc::new(crate::kernel_ops::KernelOps)), &self.root)
    }
}

/// A stable fingerprint of a capability's authority, used to namespace cache entries.
/// Root (full authority) gets its own namespace; a scoped capability's namespace is
/// derived from its sorted scope set (so two equal capabilities share a namespace, and
/// a narrower one cannot collide with a broader one). BLAKE3-based (truncated to the
/// cache key's `u64`): `DefaultHasher` is not collision-resistant, and this key
/// partitions cached representations BY AUTHORITY — an engineered collision would
/// serve one authority's cached result to another. Recomputed per request; the cache
/// holds the `u64`, never the capability.
/// The capability fingerprint `urn:kernel:grant` is keyed under (ledger #4856): the
/// request's own, combined with the identity of the issuer's grant, its prefix and its
/// capability's fingerprint, or a distinct tag for none. Two issuers with different grants
/// therefore never share an entry, whatever capability and chain they asked under.
fn grant_keyed(capability: u64, grant: Option<&crate::grant::Grant>) -> u64 {
    let mut hasher = blake3::Hasher::new();
    crate::hashing::feed_str(&mut hasher, "urn:kernel:grant");
    hasher.update(&capability.to_le_bytes());
    match grant {
        None => crate::hashing::feed_u8(&mut hasher, 0),
        Some(grant) => {
            crate::hashing::feed_u8(&mut hasher, 1);
            crate::hashing::feed_str(&mut hasher, grant.prefix());
            hasher.update(&grant.fingerprint().to_le_bytes());
        }
    }
    let digest = hasher.finalize();
    u64::from_le_bytes(digest.as_bytes()[..8].try_into().expect("8-byte prefix"))
}

/// The cache partition of an answer shared by scope set (ledger #5016): the fingerprint of
/// `stripped`, a capability already without its principal scopes, under a tag of its own.
/// The tag separates it from the partition of a capability that holds the same scopes and
/// asks an undeclared endpoint as well as any two 64-bit BLAKE3 truncations are separated:
/// two different inputs share a value with probability 2^-64, and among `n` partitions in
/// one cache the chance of any collision is at most about n^2 / 2^65 (the birthday bound),
/// the same bound every `capability_key` partition already rests on.
pub(crate) fn shared_key(stripped: &Capability) -> u64 {
    let mut hasher = blake3::Hasher::new();
    crate::hashing::feed_str(&mut hasher, "urn:kernel:sharing:scope-set");
    hasher.update(&capability_key(stripped).to_le_bytes());
    let digest = hasher.finalize();
    u64::from_le_bytes(digest.as_bytes()[..8].try_into().expect("8-byte prefix"))
}

pub(crate) fn capability_key(capability: &Capability) -> u64 {
    let mut hasher = blake3::Hasher::new();
    match capability.scopes() {
        // Root authority — a fixed namespace distinct from any scoped set.
        None => crate::hashing::feed_u8(&mut hasher, 0),
        Some(scopes) => {
            crate::hashing::feed_u8(&mut hasher, 1);
            // `scopes` is a `BTreeSet`, so iteration is sorted ⇒ a stable
            // fingerprint; `feed_str` length-prefixes, so scope boundaries can't
            // be forged by concatenation.
            for scope in scopes {
                crate::hashing::feed_str(&mut hasher, scope);
            }
        }
    }
    let digest = hasher.finalize();
    u64::from_le_bytes(digest.as_bytes()[..8].try_into().expect("8-byte prefix"))
}

/// The trace notes disclosing a logical rewrite: empty when the target was not
/// aliased, so an un-aliased request's events are byte-identical to before.
fn alias_notes(alias: Option<&AliasHop>) -> Vec<(String, String)> {
    alias
        .map(|hop| vec![(ALIAS_NOTE.to_string(), hop.to_string())])
        .unwrap_or_default()
}

/// The trace notes disclosing a resolution's provenance: the rewrite, if any, then
/// the space that answered, if it is named. Empty for an un-aliased hit through
/// anonymous spaces, so such an event is byte-identical to before — and empty
/// whenever nothing is tracing, so a hit through a named space never builds
/// strings nobody records (the answerer's note is the one provenance fact a
/// plain, un-aliased read can carry, so unlike the alias hop it sits on the hot
/// path of every named space).
/// What a cache hit on the resolution path is recorded with
/// ([`Kernel::served_from_cache`]): its trace event's facts and its provenance.
#[derive(Clone, Copy)]
struct Hit<'x> {
    trace: &'x Option<TraceScope>,
    request: &'x Request,
    capability: &'x Capability,
    span: Option<u64>,
    parent: Option<u64>,
    started: Option<Time>,
    scope: &'x Scope,
    alias: Option<&'x AliasHop>,
    answered: Option<&'x Iri>,
    levels: &'x LevelPath,
    defaulted: &'x [String],
    collected: &'x [String],
    /// The arguments noted under `Undeclared::Warn` ([`UNDECLARED_NOTE`], ledger #5329).
    undeclared: &'x [String],
    /// The resolved endpoint's constraint-totals row (ledger #4096): what a hit on an
    /// entry that names no computing row (one the host stored itself) credits.
    row: u32,
    /// The request's own resolution's `R` (ledger #4984): what a LEAF hit reports
    /// (ledger #4991). Read only with the consulted-prefix shadow on.
    consulted_at: Option<usize>,
    /// The members that resolution entered, for [`ENTERED_NOTE`] (ledger #4991).
    entered: Option<&'x str>,
}

impl Hit<'_> {
    fn provenance(&self) -> Vec<(String, String)> {
        provenance_notes(
            self.trace,
            self.alias,
            self.answered,
            self.levels,
            self.defaulted,
            self.collected,
            self.undeclared,
        )
    }
}

fn provenance_notes(
    trace: &Option<TraceScope>,
    alias: Option<&AliasHop>,
    answered: Option<&Iri>,
    levels: &LevelPath,
    defaulted: &[String],
    collected: &[String],
    undeclared: &[String],
) -> Vec<(String, String)> {
    if trace.is_none() {
        return Vec::new();
    }
    let mut notes = alias_notes(alias);
    notes.extend(answered.map(|space| (ANSWERED_NOTE.to_string(), space.as_str().to_string())));
    if !levels.is_empty() {
        notes.push((LEVEL_NOTE.to_string(), levels.to_string()));
    }
    notes.extend(defaulted_note(defaulted));
    notes.extend(collected_note(collected));
    if !undeclared.is_empty() {
        notes.push((UNDECLARED_NOTE.to_string(), undeclared.join(",")));
    }
    notes
}

/// Inject the `defaults` the request leaves out (`(input, lexical form)`, from
/// `Floor::defaults`) as inline arguments, the form a caller spelling them out sends;
/// the names injected, in order (ledger #19).
fn prefill(request: &mut Request, defaults: &[(String, String)]) -> Vec<String> {
    let mut filled = Vec::new();
    for (name, value) in defaults {
        if !request.args.contains_key(name) {
            request
                .args
                .insert(name.clone(), ArgRef::Inline(value.clone().into_bytes()));
            filled.push(name.clone());
        }
    }
    filled
}

/// The resolution's `bindings` with the declared binding `defaults` it lacks filled in
/// (`Floor::binding_defaults`, already filtered to the absent ones; ledger #1547):
/// borrowed unchanged when there is nothing to fill, which is every resolution but one
/// whose name left out an optional, defaulted segment.
fn fill_bindings<'b>(
    bindings: &'b Bindings,
    defaults: &[(String, String)],
) -> std::borrow::Cow<'b, Bindings> {
    if defaults.is_empty() {
        return std::borrow::Cow::Borrowed(bindings);
    }
    let mut filled = bindings.clone();
    for (name, value) in defaults {
        filled.insert(name.clone(), value.clone());
    }
    std::borrow::Cow::Owned(filled)
}

/// The [`DEFAULTED_NOTE`] naming the inputs the kernel filled from their declared
/// defaults, so a trace or an explanation can tell a caller's value from the contract's.
/// Nothing when nothing was filled, so an event without defaults is byte-identical to
/// before.
fn defaulted_note(defaulted: &[String]) -> Option<(String, String)> {
    (!defaulted.is_empty()).then(|| (DEFAULTED_NOTE.to_string(), defaulted.join(",")))
}

impl Kernel {
    /// The installed content store, or the refusal for a kernel that has none.
    fn content_store(&self, id: &crate::ContentId) -> Result<&Arc<dyn crate::ContentStore>> {
        self.content.as_ref().ok_or_else(|| Error::Unsupported {
            verb: None,
            detail: format!(
                "content {id} names a value, and this kernel has no content store \
                 (`Kernel::with_content_store`)"
            ),
        })
    }
}

/// The one answer for content a caller may not read, held or not: a foreign id and an absent
/// one must not differ (ledger #2965).
fn content_not_held(id: &crate::ContentId) -> Error {
    Error::NotFound(format!("no content is held under {id}"))
}

/// Refuse a kernel operation whose request names the body attached to `run` (ledger
/// #2402). Out of line, so its temporaries are not part of the resolution path's frame.
#[cold]
#[inline(never)]
fn refuse_attached_to_kernel_op(request: &Request, run: &crate::run::IssueContext) -> Result<()> {
    let Some(id) = run.attached().map(|attached| attached.id()) else {
        return Ok(());
    };
    match request
        .args
        .iter()
        .find(|(_, value)| matches!(value, ArgRef::Content(c) if c == id))
    {
        None => Ok(()),
        Some((name, _)) => Err(Error::InvalidArgument {
            name: name.clone(),
            detail: format!(
                "{} is a kernel operation, which reads no argument as a body; pass the value \
                 inline",
                request.target
            ),
        }),
    }
}

/// The [`COLLECTED_NOTE`] naming the arguments whose attached body the kernel collected
/// (ledger #2402). Nothing when nothing was, so an event without one is byte-identical to
/// before.
fn collected_note(collected: &[String]) -> Option<(String, String)> {
    (!collected.is_empty()).then(|| (COLLECTED_NOTE.to_string(), collected.join(",")))
}

/// The consulted-prefix shadow's notes for one answer's span (ledger #4991): its
/// [`PREFIX_NOTE`] (`R/length`, or `exact/length` for `None` and an EXACT answer) and, when
/// the request's own resolution was walked, its [`ENTERED_NOTE`].
fn prefix_notes(
    reached: Option<crate::prefix::Reached>,
    scope: &Scope,
    entered: Option<&str>,
) -> Vec<(String, String)> {
    let length = scope.member_count();
    let prefix = match reached {
        Some(reached) if !reached.exact => format!("{}/{length}", reached.r),
        _ => format!("exact/{length}"),
    };
    let mut notes = vec![(PREFIX_NOTE.to_string(), prefix)];
    notes.extend(entered.map(|entered| (ENTERED_NOTE.to_string(), entered.to_string())));
    notes
}

/// The [`ENTERED_NOTE`] value: the members at positions before `upto` in consulted order
/// that the walk asked (`skipped` are the ones a seal passed by), by the labels the
/// [`SCOPE_NOTE`] uses, space-separated; `none` when it entered no member (a stream
/// builtin, answered ahead of the chain).
fn entered_labels(scope: &Scope, root: &Arc<dyn Space>, upto: usize, skipped: &[usize]) -> String {
    let labels: Vec<String> = scope
        .members(root)
        .into_iter()
        .take(upto)
        .enumerate()
        .filter(|(at, _)| !skipped.contains(at))
        .map(|(_, member)| member.label)
        .collect();
    if labels.is_empty() {
        "none".to_string()
    } else {
        labels.join(" ")
    }
}

/// The trace notes disclosing the resolution chain — and, when the chain carries a
/// clock, the instant it read: empty for the empty chain, so a plain `issue`'s
/// events are byte-identical to before scopes existed.
fn scope_notes(scope: &Scope) -> Vec<(String, String)> {
    if scope.is_empty() {
        return Vec::new();
    }
    let mut notes = vec![(SCOPE_NOTE.to_string(), scope.to_string())];
    if let Some(now) = scope.now() {
        notes.push((SCOPE_CLOCK_NOTE.to_string(), now.as_millis().to_string()));
    }
    notes
}

/// The reserved kernel-behavior namespace prefix, in the spelling the kernel emits.
pub(crate) const KERNEL_NS: &str = "urn:kernel:";

/// The operation `target` names in the kernel's own namespace, or `None` if it is
/// outside it. **Every test for "is this the kernel's namespace" goes through here**,
/// so dispatch, the alias walk's reservation, the refusal of a space's rewrite into
/// the namespace, the describing walks and `urn:kernel:explain` all agree.
///
/// The `urn:kernel:` prefix is compared ASCII-case-insensitively: RFC 8141 makes the
/// `urn` scheme and the namespace identifier case-insensitive, so `URN:KERNEL:cut`
/// is the same name as `urn:kernel:cut` and must not fall through to the root space
/// (ledger #91). The operation after it is compared exactly as written, because the
/// namespace-specific string is case-sensitive: `urn:kernel:Cut` names no operation.
pub(crate) fn kernel_op(target: &str) -> Option<&str> {
    let head = target.get(..KERNEL_NS.len())?;
    head.eq_ignore_ascii_case(KERNEL_NS)
        .then(|| &target[KERNEL_NS.len()..])
}

/// The marks `urn:kernel:catalog` appends for every description id that more than one
/// DIFFERENT description carries (ledger #17): one `rdfs:comment` on the id's endpoint
/// node, `urn:ikigai:endpoint:{id}` (the id through [`crate::encode_name`], as the
/// vocabulary's renderer names it), saying the node's own triples are a union. Empty
/// when every id is carried by one description. `rdfs:comment` rather than an `ik:` term:
/// a reader DESCRIBE-ing the node sees it, and no vocabulary term had to be invented for
/// it. The id is never put in the literal, so nothing in it needs escaping.
fn shared_id_marks(copies: &BTreeMap<&str, usize>) -> String {
    let mut marks = String::new();
    for (id, n) in copies.iter().filter(|(_, n)| **n > 1) {
        if marks.is_empty() {
            marks.push_str("\n@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n");
        }
        marks.push_str(&format!(
            "\n<urn:ikigai:endpoint:{}> rdfs:comment \"{n} different descriptions carry this \
             endpoint id in this kernel (a mounted copy, or a second door with another \
             contract). The triples on this node (title, summary, ik:requires, flat inputs) \
             are their union; each contract is exact on its own ik:action node.\" .\n",
            crate::encode_name(id)
        ));
    }
    marks
}

/// The seal table for `root` with `host` sealed besides core, or a panic naming
/// the refusal — the panicking constructors build here; [`Kernel::try_new`] and
/// [`Kernel::try_with_sealed`] build through [`Seals::build`] and return it.
fn seals_for(root: &Arc<dyn Space>, host: &[String]) -> Seals {
    Seals::build(root.as_ref(), host)
        .unwrap_or_else(|refused| panic!("the kernel's seals are refused: {refused}"))
}

/// Parse a `verb=` argument (case-insensitive verb name).
pub(crate) fn parse_verb(name: &str) -> Result<Verb> {
    match name.to_ascii_lowercase().as_str() {
        "source" => Ok(Verb::Source),
        "sink" => Ok(Verb::Sink),
        "exists" => Ok(Verb::Exists),
        "delete" => Ok(Verb::Delete),
        "meta" => Ok(Verb::Meta),
        other => Err(Error::Endpoint(format!(
            "unknown verb \"{other}\" (source, sink, exists, delete, meta)"
        ))),
    }
}

/// Check `proposed` (key=value pairs joined by `&`/newlines) against `spec` with the
/// one checker ([`ActionSpec::check`](crate::ActionSpec::check)), add the capability
/// pre-flight, and render the SHACL report. `action_iri` is the contract node the
/// report's focus is on; every path a violation names hangs off it, as the catalog
/// spells it, so `sh:resultPath` joins violations to the contract.
fn validation_report(
    action_iri: &str,
    spec: &crate::describe::ActionSpec,
    verb: Verb,
    proposed: &str,
    capability: &Capability,
    transport: &crate::TransportArguments,
) -> String {
    // Every character Turtle's short string forbids raw — CR and LF too, which a
    // message quoting caller input can carry (`args` splits on `&` and LF only).
    let escape = crate::topology::escape_literal;

    // (message, result path IRI, constraint component) per violation. A capability
    // violation is about authority, not the shape of the arguments: it has no path and
    // no SHACL constraint component.
    let mut violations: Vec<(String, Option<String>, Option<&'static str>)> = Vec::new();
    for scope in &spec.requires {
        if !crate::select::cap_satisfies(capability, scope) {
            violations.push((
                format!("the capability does not grant `{scope}`"),
                None,
                None,
            ));
        }
    }
    // The scopes an input the call GIVES adds (ledger #4814). Unlike the action's, each has a
    // path: the input, which it is about. Still no constraint component: authority, not shape.
    let given = crate::check::ProposedArgs::parse(proposed);
    for input in &spec.inputs {
        if input.source != crate::describe::InputSource::Argument
            || given.get(&input.name).is_none()
        {
            continue;
        }
        for scope in &input.requires {
            if !crate::select::cap_satisfies(capability, scope) {
                violations.push((
                    format!(
                        "the capability does not grant `{scope}`, which the input `{}` requires",
                        input.name
                    ),
                    Some(
                        crate::check::ViolationPath::Input(input.name.clone()).node_iri(action_iri),
                    ),
                    None,
                ));
            }
        }
    }
    for violation in spec.check_declared(&given) {
        violations.push((
            violation.message.clone(),
            violation.path.as_ref().map(|p| p.node_iri(action_iri)),
            Some(violation.kind.component()),
        ));
    }
    // The names the action does not declare (ledger #5328), decided BY NAME with the one
    // rule dispatch refuses by, `ActionSpec::undeclared_on`, for the request's verb: each
    // the kernel refuses is an `Unknown` violation, and each it accepts anyway (`as`, a
    // blank `content` on a write, a name a door registered) is not a violation but a
    // comment naming who accepts it, so a client tells "declared" from "accepted because
    // the door adds it".
    let pairs = || given.pairs().map(|(n, v)| (n, Some(v)));
    let refused: std::collections::HashSet<&str> = spec
        .undeclared_on(verb, pairs(), Some(transport))
        .into_iter()
        .collect();
    let mut accepted: Vec<String> = Vec::new();
    for name in spec.undeclared_on(verb, pairs(), None) {
        if refused.contains(name) {
            let violation = crate::check::unknown_violation(name);
            violations.push((violation.message, None, Some(violation.kind.component())));
            continue;
        }
        let who = match transport.accepted_by(name, given.get(name), verb) {
            Some(crate::AcceptedBy::Transport(owner)) => {
                format!("the transport `{owner}` adds it")
            }
            _ => "the core accepts it on this verb".to_string(),
        };
        accepted.push(format!(
            "`{name}` is accepted though this action does not declare it: {who}"
        ));
    }

    let mut ttl = String::from("@prefix sh: <http://www.w3.org/ns/shacl#> .\n\n");
    let comments: String = accepted
        .iter()
        .map(|note| {
            format!(
                " ;\n    <http://www.w3.org/2000/01/rdf-schema#comment> \"{}\"",
                escape(note)
            )
        })
        .collect();
    if violations.is_empty() {
        ttl.push_str(&format!(
            "<urn:ikigai:validation:report> a sh:ValidationReport ;\n    sh:conforms true{comments} .\n",
        ));
        return ttl;
    }
    ttl.push_str("<urn:ikigai:validation:report> a sh:ValidationReport ;\n    sh:conforms false");
    ttl.push_str(&comments);
    for (message, path, component) in &violations {
        // Both the focus node and the result path carry an endpoint id (and the path an
        // argument name) that nothing validated — encode, never interpolate raw.
        ttl.push_str(" ;\n    sh:result [ a sh:ValidationResult ;\n        sh:resultSeverity sh:Violation ;\n        sh:focusNode <");
        ttl.push_str(&crate::escape_iri_fragment(action_iri));
        ttl.push('>');
        if let Some(path) = path {
            ttl.push_str(&format!(
                " ;\n        sh:resultPath <{}>",
                crate::escape_iri_fragment(path)
            ));
        }
        if let Some(component) = component {
            ttl.push_str(&format!(
                " ;\n        sh:sourceConstraintComponent <{component}>"
            ));
        }
        ttl.push_str(&format!(
            " ;\n        sh:resultMessage \"{}\" ]",
            escape(message)
        ));
    }
    ttl.push_str(" .\n");
    ttl
}

/// An inline argument of a kernel request, decoded as UTF-8.
fn kernel_arg<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    match request.args.get(name) {
        Some(ArgRef::Inline(bytes)) => std::str::from_utf8(bytes).ok(),
        _ => None,
    }
}

/// Which span `urn:kernel:constraint` is asked over (ledger #4096): `true` for
/// `over=start`, the totals since the kernel started; `false` for `over=window`, the
/// default. Anything else is refused, naming the values it takes.
fn constraint_over_start(request: &Request) -> Result<bool> {
    match kernel_arg(request, "over").map(str::trim) {
        None | Some("window") => Ok(false),
        Some("start") => Ok(true),
        Some(other) => Err(Error::InvalidArgument {
            name: "over".to_string(),
            detail: format!(
                "`{other}` is not a span of `{}` (window, start)",
                request.target.as_str()
            ),
        }),
    }
}

/// Validate the requested face before a single-face operation runs (especially
/// before `cut` mutates state). Omission selects its only face.
fn kernel_single_face(request: &Request, face: &str) -> Result<()> {
    if let Some(asked) = kernel_arg(request, "as").map(str::trim) {
        if asked != face {
            return Err(Error::InvalidArgument {
                name: "as".to_string(),
                detail: format!(
                    "`{asked}` is not a face of `{}` ({face})",
                    request.target.as_str()
                ),
            });
        }
    }
    Ok(())
}

/// Whether a live introspection operation was asked for its Turtle face
/// (`as=text/turtle`); `as=text/plain` or no `as` is the text face, and any other
/// value is refused rather than answered in a face nobody asked for.
fn kernel_face(request: &Request) -> Result<bool> {
    match kernel_arg(request, "as").map(str::trim) {
        None | Some("text/plain") => Ok(false),
        Some("text/turtle") => Ok(true),
        Some(other) => Err(Error::InvalidArgument {
            name: "as".to_string(),
            detail: format!(
                "`{other}` is not a face of `{}` (text/plain, text/turtle)",
                request.target.as_str()
            ),
        }),
    }
}

/// ★ **An endpoint offered a stale answer to revalidate** (ledger #2534): what the kernel
/// invokes in its place when the request's cache entry expired by time and carries an
/// origin validator. An answer of [`revalidated`](Representation::revalidated) becomes the
/// stored body it stands for (its threads, and its validator unless the answer carries a
/// new one) under the answer's deadline, noted [`REVALIDATED_NOTE`] on the step's trace;
/// from there it is an answer like any other, so its effective expiry and threads are
/// folded in and its store runs the lost-cut check against the snapshot taken before the
/// invocation, exactly as for a computed one. Any other answer passes through as it came.
///
/// Out of the issue path, as [`SettleReferences`] is: its frame holds one pointer for
/// this, and only a request that was offered something pays for the wrapper.
struct Revalidate {
    inner: Arc<dyn Endpoint>,
    offer: Arc<Offer>,
}

impl Revalidate {
    /// The stored body under the deadline `answer` gives, when `answer` says "still valid".
    fn refreshed(
        &self,
        inv: &Invocation<'_>,
        answer: Representation<Body>,
    ) -> Result<Representation<Body>> {
        if !answer.is_revalidated() {
            return Ok(answer);
        }
        let stored = self.offer.stored().ok_or_else(|| {
            Error::Endpoint("the offered stale body cannot be read again".to_string())
        })?;
        if let Expiry::At(until) = answer.expiry {
            inv.trace_note(REVALIDATED_NOTE, until.as_millis().to_string());
        }
        let refreshed = stored.with_expiry(answer.expiry);
        Ok(match answer.origin_validator() {
            Some(validator) => refreshed.validated_by(validator.clone()),
            None => refreshed,
        })
    }
}

#[async_trait::async_trait]
impl Endpoint for Revalidate {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        let answer = self.invoke_body(inv).await?;
        match answer.into_buffer() {
            Ok(buffer) => Ok(buffer),
            Err(streamed) => {
                let mut body = None;
                let shell = streamed.map_body(|streamed| body = Some(streamed));
                let body = body.expect("map_body hands the body over");
                let bytes = inv.collect(body).await?.to_vec();
                Ok(shell.map_body(|()| bytes))
            }
        }
    }

    async fn invoke_body(&self, inv: &Invocation<'_>) -> Result<Representation<Body>> {
        let answer = self.inner.invoke_body(inv).await?;
        self.refreshed(inv, answer)
    }

    fn name(&self) -> &str {
        self.inner.name()
    }

    fn describe(&self) -> Description {
        self.inner.describe()
    }

    fn describe_outcome(&self) -> crate::DescribeOutcome {
        self.inner.describe_outcome()
    }

    fn confinement(&self) -> Option<crate::topology::Topology> {
        self.inner.confinement()
    }

    fn is_limiter(&self) -> bool {
        self.inner.is_limiter()
    }

    fn forwards(&self) -> Option<crate::Forward> {
        self.inner.forwards()
    }

    fn meta_failure(&self) -> Option<Error> {
        self.inner.meta_failure()
    }

    fn checks_arguments_remotely(&self) -> bool {
        self.inner.checks_arguments_remotely()
    }
}

/// A `text/turtle` representation of live kernel state (uncacheable by default,
/// like [`kernel_text`]).
fn kernel_turtle(body: String) -> Representation {
    Representation::new(
        ReprType::new("text/turtle").with_param("charset", "utf-8"),
        body.into_bytes(),
    )
}

/// A `text/plain` representation of live kernel state (uncacheable by default).
fn kernel_text(body: String) -> Representation {
    Representation::new(
        ReprType::new("text/plain").with_param("charset", "utf-8"),
        body.into_bytes(),
    )
}

/// A short human-readable byte size (`512 B`, `1.5 KB`, `2.0 MB`) for the cache readout.
pub(crate) fn human_size(n: usize) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    }
}

/// The representation type a `Meta` request asks for: the `as` inline argument
/// if present, else `text/turtle`.
fn meta_target(request: &Request) -> ReprType {
    if let Some(ArgRef::Inline(bytes)) = request.args.get("as") {
        if let Ok(media) = std::str::from_utf8(bytes) {
            return ReprType::new(media);
        }
    }
    ReprType::new("text/turtle")
}

/// The bytes face of an answer: a buffer the cache copied out for a buffer caller as it
/// is, a buffer body as it is, and a streamed body collected under the run's byte pool
/// (the request's admitted [`MemoryBudget`](crate::MemoryBudget), which `issue_answer`
/// attaches as [`Answer::Streamed`]), refused with
/// `OverBudget` past it, never truncated (ledgers #2237, #2238). A buffer is converted
/// without an await and draws nothing; only a streamed body is read, and drawn.
///
/// ★ **A stack and a hit-path budget, not a style.** Every nested sub-request runs
/// through the kernel's `Issuer` seams, and each of them awaits `issue_answer` INLINE and
/// hands the answer here, rather than calling a collecting wrapper around it: a wrapper
/// frame that builds the resolution path's ~2 KiB future (or awaits a collect) adds that
/// much stack per nesting level, and the first cut overflowed the 64-deep default budget
/// on a 2 MiB test thread in a debug build. Boxing the inner future instead fixed the
/// stack and cost ~85 ns on every cache hit (an allocation and a copy of the future). And
/// a buffer caller's hit is copied straight out of the entry ([`Answer::Buffer`]), not
/// shared and then copied, which was another ~30 ns. The numbers are in
/// `docs/formalism/README.md`'s measurements table (ledger #2237).
async fn collected(answer: Result<Answer>) -> Result<Representation> {
    let (answer, budget) = match answer? {
        Answer::Buffer(representation) => return Ok(representation),
        Answer::Streamed(representation, budget) => (representation, Some(budget)),
        Answer::Body(representation) => (representation, None),
    };
    let streamed = match answer.into_buffer() {
        Ok(buffer) => return Ok(buffer),
        Err(streamed) => streamed,
    };
    // `issue_answer` attaches the run's pool to every streamed answer it hands back; a
    // missing one would be a path that skipped admission, and gets the default ceiling
    // rather than no bound at all.
    let budget =
        budget.unwrap_or_else(|| crate::MemoryBudget::new(crate::run::DEFAULT_STREAM_MEMORY));
    Box::pin(streamed.collect_within(&budget)).await
}

/// The name of the `Meta` argument that consents to a lossy transreption step:
/// `lossy=allow`. `lossy=deny` is the default, spelled; any other value is refused
/// rather than read as the default, so a mistyped consent cannot silently become a
/// refusal that then blames the face.
pub const META_LOSSY_ARG: &str = "lossy";

/// The [`TransreptionPolicy`] a `Meta` request plans under: lossless-only unless it
/// carries [`META_LOSSY_ARG`]`=allow`.
fn meta_policy(request: &Request) -> Result<TransreptionPolicy> {
    let Some(ArgRef::Inline(bytes)) = request.args.get(META_LOSSY_ARG) else {
        return Ok(TransreptionPolicy::lossless());
    };
    match std::str::from_utf8(bytes) {
        Ok("allow") => Ok(TransreptionPolicy::allow_lossy()),
        Ok("deny") => Ok(TransreptionPolicy::lossless()),
        other => Err(Error::InvalidArgument {
            name: META_LOSSY_ARG.to_string(),
            detail: format!(
                "expected `allow` or `deny`, got `{}`",
                other.unwrap_or("<non-utf8>")
            ),
        }),
    }
}

#[async_trait]
impl Issuer for Kernel {
    async fn issue(&self, request: Request, capability: &Capability) -> Result<Representation> {
        // Delegate to the inherent method (which the context calls back into).
        Kernel::issue(self, request, capability).await
    }

    async fn issue_with_parent(
        &self,
        request: Request,
        capability: &Capability,
        parent: Option<u64>,
    ) -> Result<Representation> {
        // Compatibility path (no scope threaded — an external Issuer wrapper that
        // predates issue_scoped): record into the global tracer if one is set,
        // preserving pre-scope behavior. A sub-resource resolves on its own
        // merits — no pipe upstream here. No depth threaded either: an external
        // wrapper on this seam restarts the count (see `Issuer::issue_at_depth`).
        let trace = self.global_scope();
        collected(
            self.issue_answer(
                request,
                capability,
                IssueCtx {
                    parent,
                    trace,
                    ..IssueCtx::top()
                },
            )
            .await,
        )
        .await
    }

    async fn issue_scoped(
        &self,
        request: Request,
        capability: &Capability,
        parent: Option<u64>,
        trace: Option<TraceScope>,
    ) -> Result<Representation> {
        // Re-entrant sub-request: thread the issuing node's span AND its
        // resolution's trace scope through, so the recorded events link
        // parent → child (across the fan-out spawn) inside the RIGHT trace —
        // concurrent traced resolutions never bleed into each other's collectors.
        // (Compatibility path — no chain and no depth threaded; `issue_at_depth`
        // is the full seam and the one `Invocation` calls.)
        collected(
            self.issue_answer(
                request,
                capability,
                IssueCtx {
                    parent,
                    trace,
                    ..IssueCtx::top()
                },
            )
            .await,
        )
        .await
    }

    async fn issue_in_scope(
        &self,
        request: Request,
        capability: &Capability,
        parent: Option<u64>,
        trace: Option<TraceScope>,
        scope: Scope,
    ) -> Result<Representation> {
        // Span, trace scope AND resolution chain, so a sub-request resolves in the
        // chain its issuer ran in — a confinement holds below the endpoint that
        // entered it, an injected corridor is visible all the way down. Depth 0:
        // a caller on this seam did not say how deep it is, and the count restarts
        // here rather than guessing (see `Issuer::issue_at_depth`).
        collected(
            self.issue_answer(
                request,
                capability,
                IssueCtx {
                    parent,
                    trace,
                    scope,
                    ..IssueCtx::top()
                },
            )
            .await,
        )
        .await
    }

    async fn issue_at_depth(
        &self,
        request: Request,
        capability: &Capability,
        parent: Option<u64>,
        trace: Option<TraceScope>,
        scope: Scope,
        depth: u32,
    ) -> Result<Representation> {
        // Everything `issue_in_scope` carries plus the nesting depth the budget is
        // checked against in `issue_answer`. (`issue_recording` below is the seam
        // `Invocation` calls; this one is for an issuer that wraps the kernel.)
        collected(
            self.issue_answer(
                request,
                capability,
                IssueCtx {
                    parent,
                    trace,
                    scope,
                    depth,
                    ..IssueCtx::top()
                },
            )
            .await,
        )
        .await
    }

    async fn issue_recording(
        &self,
        request: Request,
        capability: &Capability,
        parent: Option<u64>,
        trace: Option<TraceScope>,
        scope: Scope,
        depth: u32,
    ) -> (Result<Representation>, Dependencies) {
        // The full re-entrant seam, and the one `Invocation` calls: `issue_at_depth`
        // plus what a FAILED resolution depended on, so the issuing invocation can
        // hang a fallback from it (ledger #611). Empty on success and on a failure
        // that never reached an endpoint.
        let mut failed = Dependencies::none();
        let result = self
            .issue_answer(
                request,
                capability,
                IssueCtx {
                    parent,
                    trace,
                    scope,
                    depth,
                    failed: Some(&mut failed),
                    ..IssueCtx::top()
                },
            )
            .await;
        let result = collected(result).await;
        (result, failed)
    }

    async fn issue_in_context(
        &self,
        request: Request,
        capability: &Capability,
        parent: Option<u64>,
        trace: Option<TraceScope>,
        scope: Scope,
        depth: u32,
        context: crate::run::IssueContext,
    ) -> (Result<Representation>, Dependencies) {
        // `issue_recording` plus the run's context (ledger #1546): the pool and the
        // deadline reach the sub-request, which narrows the pool to its own capability's
        // entitlement in `issue_answer`.
        let mut failed = Dependencies::none();
        let result = self
            .issue_answer(
                request,
                capability,
                IssueCtx {
                    parent,
                    trace,
                    scope,
                    depth,
                    run: context,
                    failed: Some(&mut failed),
                    ..IssueCtx::top()
                },
            )
            .await;
        let result = collected(result).await;
        (result, failed)
    }

    async fn issue_body_in_context(
        &self,
        request: Request,
        capability: &Capability,
        parent: Option<u64>,
        trace: Option<TraceScope>,
        scope: Scope,
        depth: u32,
        context: crate::run::IssueContext,
    ) -> (Result<Representation<Body>>, Dependencies) {
        // `issue_in_context` without the collect (ledger #2237): the body reaches the
        // issuing invocation as the endpoint produced it.
        let mut failed = Dependencies::none();
        let result = self
            .issue_answer(
                request,
                capability,
                IssueCtx {
                    parent,
                    trace,
                    scope,
                    depth,
                    run: context,
                    failed: Some(&mut failed),
                    buffer: false,
                    ..IssueCtx::top()
                },
            )
            .await
            .map(Answer::into_body);
        (result, failed)
    }

    fn now(&self) -> Option<Time> {
        self.clock.as_ref().map(|clock| clock.now())
    }

    fn content(&self, id: &crate::ContentId) -> Result<Body> {
        self.content_store(id)?
            .get(id)
            .ok_or_else(|| content_not_held(id))
    }

    fn content_for(&self, id: &crate::ContentId, capability: &Capability) -> Result<Body> {
        self.content_store(id)?
            .get_for(id, capability)
            .ok_or_else(|| content_not_held(id))
    }

    fn transport_arguments(&self) -> Option<&crate::TransportArguments> {
        Some(&self.transport_arguments)
    }

    fn spill(&self, capability: &Capability) -> Result<(Arc<dyn crate::Spill>, u64)> {
        let Some(spill) = self.spill.as_ref() else {
            return Err(Error::Unsupported {
                verb: None,
                detail: "urn:stream:spill needs the host's spill facility, and this kernel has \
                         no spill facility (`Kernel::with_spill`)"
                    .into(),
            });
        };
        Ok((
            Arc::clone(spill),
            self.spill_limits.for_capability(capability),
        ))
    }

    fn select_transreptor(&self, from: &str, to: &str) -> Option<Vec<TransreptionStep>> {
        // Delegate to the inherent method (selection over the kernel's root space).
        Kernel::select_transreptor(self, from, to)
    }

    fn select_action(&self, present: &[&str]) -> Vec<ActionMatch> {
        Kernel::select_action(self, present)
    }

    fn select_transreptor_in(
        &self,
        from: &str,
        to: &str,
        scope: &Scope,
    ) -> Option<Vec<TransreptionStep>> {
        // Selection in the chain the invocation runs in: what its sub-requests could
        // actually resolve.
        Kernel::select_transreptor_in(self, from, to, scope)
    }

    fn select_transreptor_in_with(
        &self,
        from: &str,
        to: &str,
        scope: &Scope,
        policy: &TransreptionPolicy,
    ) -> Option<Vec<TransreptionStep>> {
        Kernel::select_transreptor_in_with(self, from, to, scope, policy)
    }

    fn select_action_in(&self, present: &[&str], scope: &Scope) -> Vec<ActionMatch> {
        Kernel::select_action_in(self, present, scope)
    }

    fn record_subtree(
        &self,
        parent: Option<u64>,
        trace: Option<&TraceScope>,
        spans: Vec<TraceEvent>,
    ) {
        // Into the forwarding resolution's OWN trace scope — the per-call collector
        // under `issue_traced`, the global one only when that is what the
        // resolution was traced into — never `self.tracer` directly (ledger #750).
        let Some(trace) = trace else {
            return;
        };
        if spans.is_empty() {
            return;
        }
        // Re-base: give each incoming span a fresh id from the scope's own counter
        // (a remote kernel's ids must not collide with this trace's), remap parent
        // links within the subtree, and parent the subtree's roots (parent `None`
        // on the remote) under `parent` — the local mount node that forwarded it.
        let mut remap = std::collections::HashMap::new();
        for event in &spans {
            remap.insert(event.span, trace.next_span());
        }
        for event in spans {
            let span = remap[&event.span];
            let parent = match event.parent {
                Some(p) => remap.get(&p).copied().or(parent),
                None => parent,
            };
            trace.record(TraceEvent {
                span,
                parent,
                ..event
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arg::ArgRef;
    use crate::builtins;
    use crate::describe::{ContractCaching, Description};
    use crate::endpoint::{BoxFuture, Endpoint, FnEndpoint, Invocation, Issuer, Spawner};
    use crate::grammar::Exact;
    use crate::iri::Iri;
    use crate::repr::ReprType;
    use crate::space::EndpointSpace;
    use crate::verb::Verb;
    use futures::executor::block_on;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

    /// A [`Clock`] whose "now" the test can set, to drive deadline expiry
    /// deterministically (no real time involved).
    #[derive(Clone)]
    struct TestClock(Arc<AtomicU64>);
    impl TestClock {
        fn at(millis: u64) -> Self {
            TestClock(Arc::new(AtomicU64::new(millis)))
        }
        fn set(&self, millis: u64) {
            self.0.store(millis, Ordering::SeqCst);
        }
    }
    impl Clock for TestClock {
        fn now(&self) -> Time {
            Time::from_millis(self.0.load(Ordering::SeqCst))
        }
    }

    fn iri(s: &str) -> Iri {
        Iri::parse(s).unwrap()
    }

    struct EchoIdRenderer;
    impl MetaRenderer for EchoIdRenderer {
        fn render(&self, description: &Description, _target: &ReprType) -> Result<Representation> {
            Ok(Representation::new(
                ReprType::new("text/plain"),
                description.id.clone().into_bytes(),
            )
            .cacheable())
        }
    }

    #[test]
    fn meta_is_routed_through_the_renderer() {
        let space =
            EndpointSpace::new().bind(Exact::new("urn:test:to-upper"), builtins::to_upper());
        let kernel = Kernel::with_meta_renderer(Arc::new(space), Arc::new(EchoIdRenderer));
        let cap = Capability::root();
        let rep = block_on(kernel.issue(Request::new(Verb::Meta, iri("urn:test:to-upper")), &cap))
            .unwrap();
        assert_eq!(rep.bytes, b"to-upper");
    }

    /// A Turtle-only meta renderer (like `ikigai-vocab`'s): emits `text/turtle` for the
    /// canonical request, errors for anything else — which is what makes the kernel fall
    /// through to selection-driven transreption.
    struct TurtleishRenderer;
    impl MetaRenderer for TurtleishRenderer {
        fn render(&self, description: &Description, target: &ReprType) -> Result<Representation> {
            match target.media_type.as_str() {
                "text/turtle" | "*/*" | "" => Ok(Representation::new(
                    ReprType::new("text/turtle"),
                    format!("<urn:x> a ik:Endpoint ; ik:id \"{}\" .", description.id).into_bytes(),
                )
                .cacheable()),
                other => Err(Error::Endpoint(format!(
                    "unsupported meta target `{other}`"
                ))),
            }
        }
    }

    /// A stub auto-invocable transreptor (`text/turtle → application/rdf+xml`): wraps the
    /// piped `content` so a test can see it ran.
    fn stub_rdf_transrept() -> FnEndpoint {
        FnEndpoint::new("rdf-transrept", |inv: &Invocation<'_>| {
            let content = inv.inline_str("content").unwrap_or("");
            Ok(Representation::new(
                ReprType::new("application/rdf+xml"),
                format!("RDFXML({content})").into_bytes(),
            )
            .cacheable())
        })
        .with_description(
            Description::new("rdf-transrept")
                .verb(Verb::Source)
                .input(crate::describe::ArgSpec::new("content"))
                .input(crate::describe::ArgSpec::new("as"))
                .transreptor(["text/turtle"], ["application/rdf+xml"]),
        )
    }

    fn meta_kernel() -> Kernel {
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:test:to-upper"), builtins::to_upper())
            .bind(Exact::new("urn:rdf:transrept"), stub_rdf_transrept());
        Kernel::with_meta_renderer(Arc::new(space), Arc::new(TurtleishRenderer))
    }

    fn meta_as(kernel: &Kernel, target: &str, as_type: &str) -> Representation {
        let request = Request::new(Verb::Meta, iri(target))
            .with_arg("as", ArgRef::Inline(as_type.as_bytes().to_vec()));
        block_on(kernel.issue(request, &Capability::root())).unwrap()
    }

    #[test]
    fn an_endpoint_can_select_a_transreptor_through_its_invocation() {
        // An endpoint reaches the kernel's transreptor selection via inv.select_transreptor
        // (delegated through the Issuer) — the seam urn:transrept:auto / content-negotiation
        // build on.
        let probe = FnEndpoint::new("probe", |inv: &Invocation<'_>| {
            let body = match inv.select_transreptor("text/turtle", "application/rdf+xml") {
                Some(steps) => steps
                    .iter()
                    .map(|s| s.endpoint.clone())
                    .collect::<Vec<_>>()
                    .join(","),
                None => "none".to_string(),
            };
            Ok(Representation::new(
                ReprType::new("text/plain"),
                body.into_bytes(),
            ))
        });
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:probe"), probe)
            .bind(Exact::new("urn:rdf:transrept"), stub_rdf_transrept());
        let kernel = Kernel::new(Arc::new(space));
        let rep = block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:probe")),
            &Capability::root(),
        ))
        .unwrap();
        assert_eq!(String::from_utf8(rep.bytes).unwrap(), "urn:rdf:transrept");
    }

    #[test]
    fn a_detached_invocation_selects_nothing() {
        let request = Request::new(Verb::Source, iri("urn:x"));
        let bindings = crate::grammar::Bindings::default();
        let cap = Capability::root();
        let inv = Invocation::detached(&request, &bindings, &cap);
        assert!(inv
            .select_transreptor("text/turtle", "application/rdf+xml")
            .is_none());
        assert!(inv.select_action(&["https://schema.org/Person"]).is_empty());
    }

    #[test]
    fn an_endpoint_can_select_actions_through_its_invocation() {
        // An endpoint surfaces the actions available for a set of present types via
        // inv.select_action (delegated through the Issuer) — the seed of layer action-inference.
        let probe = FnEndpoint::new("probe", |inv: &Invocation<'_>| {
            let body = inv
                .select_action(&["https://schema.org/Person"])
                .iter()
                .map(|m| m.endpoint.clone())
                .collect::<Vec<_>>()
                .join(",");
            Ok(Representation::new(
                ReprType::new("text/plain"),
                body.into_bytes(),
            ))
        });
        let greet = FnEndpoint::new("greet", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(
            Description::new("greet")
                .verb(Verb::Source)
                .input(crate::describe::ArgSpec::new("who").class("https://schema.org/Person")),
        );
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:probe"), probe)
            .bind(Exact::new("urn:demo:greet"), greet);
        let kernel = Kernel::new(Arc::new(space));
        let rep = block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:probe")),
            &Capability::root(),
        ))
        .unwrap();
        let body = String::from_utf8(rep.bytes).unwrap();
        let mut offered = body.split(',');
        // The fitted match first; after it only the kernel's own argument-free
        // operations, which need nothing and so are available under any binding set
        // (ledger #271). `select_action` applies no capability filter.
        assert_eq!(offered.next(), Some("urn:demo:greet"), "{body}");
        assert!(offered.all(|e| e.starts_with("urn:kernel:")), "{body}");
    }

    #[test]
    fn meta_serves_canonical_turtle_directly() {
        let rep = meta_as(&meta_kernel(), "urn:test:to-upper", "text/turtle");
        assert_eq!(rep.repr_type.media_type, "text/turtle");
        assert!(String::from_utf8(rep.bytes)
            .unwrap()
            .contains("ik:id \"to-upper\""));
    }

    #[test]
    fn meta_transrepts_to_a_non_canonical_type_via_selection() {
        // as=application/rdf+xml: the renderer can't emit it, so the kernel renders canonical
        // Turtle and runs the selected turtle→rdf+xml transreptor over it.
        let rep = meta_as(&meta_kernel(), "urn:test:to-upper", "application/rdf+xml");
        assert_eq!(rep.repr_type.media_type, "application/rdf+xml");
        let body = String::from_utf8(rep.bytes).unwrap();
        assert!(body.starts_with("RDFXML("), "transreptor ran: {body}");
        assert!(
            body.contains("ik:id \"to-upper\""),
            "over the canonical turtle: {body}"
        );
    }

    #[test]
    fn meta_falls_back_to_turtle_when_no_transreptor_reaches_the_type() {
        // as=application/pdf: nothing converts turtle→pdf, so fall back to canonical Turtle.
        let rep = meta_as(&meta_kernel(), "urn:test:to-upper", "application/pdf");
        assert_eq!(rep.repr_type.media_type, "text/turtle");
        assert!(String::from_utf8(rep.bytes)
            .unwrap()
            .contains("ik:id \"to-upper\""));
    }

    /// A stub PROJECTION (`text/turtle → text/x-summary`, declared `.lossy()`): a
    /// summarizer registered as a transreptor — the exposure ledger #514 names.
    fn stub_summarize() -> FnEndpoint {
        FnEndpoint::new("summarize", |inv: &Invocation<'_>| {
            let content = inv.inline_str("content").unwrap_or("");
            Ok(Representation::new(
                ReprType::new("text/x-summary"),
                format!("SUMMARY({})", content.len()).into_bytes(),
            )
            .cacheable())
        })
        .with_description(
            Description::new("summarize")
                .verb(Verb::Source)
                .input(crate::describe::ArgSpec::new("content"))
                .input(crate::describe::ArgSpec::new("as"))
                .transreptor(["text/turtle"], ["text/x-summary"])
                .lossy(),
        )
    }

    fn meta_kernel_with_a_projection() -> Kernel {
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:test:to-upper"), builtins::to_upper())
            .bind(Exact::new("urn:rdf:transrept"), stub_rdf_transrept())
            .bind(Exact::new("urn:demo:summarize"), stub_summarize());
        Kernel::with_meta_renderer(Arc::new(space), Arc::new(TurtleishRenderer))
    }

    #[test]
    fn meta_refuses_a_lossy_route_by_default_and_names_the_consent() {
        // as=text/x-summary: the only route is a projection. Not substituted (a
        // substitution would hide that a route exists), not taken (it would lose
        // information under the type asked for): refused, naming the step and the
        // argument that consents.
        let kernel = meta_kernel_with_a_projection();
        let request = Request::new(Verb::Meta, iri("urn:test:to-upper"))
            .with_arg("as", ArgRef::Inline(b"text/x-summary".to_vec()));
        let err = block_on(kernel.issue(request, &Capability::root())).unwrap_err();
        match &err {
            Error::Endpoint(msg) => {
                assert!(msg.contains("lossy"), "{msg}");
                assert!(msg.contains("`urn:demo:summarize`"), "{msg}");
                assert!(msg.contains("lossy=allow"), "{msg}");
            }
            other => panic!("expected Error::Endpoint, got {other:?}"),
        }
        // Spelling the default is the default.
        let request = Request::new(Verb::Meta, iri("urn:test:to-upper"))
            .with_arg("as", ArgRef::Inline(b"text/x-summary".to_vec()))
            .with_arg(META_LOSSY_ARG, ArgRef::Inline(b"deny".to_vec()));
        assert!(matches!(
            block_on(kernel.issue(request, &Capability::root())),
            Err(Error::Endpoint(_))
        ));
    }

    #[test]
    fn meta_crosses_a_lossy_route_with_consent() {
        let kernel = meta_kernel_with_a_projection();
        let request = Request::new(Verb::Meta, iri("urn:test:to-upper"))
            .with_arg("as", ArgRef::Inline(b"text/x-summary".to_vec()))
            .with_arg(META_LOSSY_ARG, ArgRef::Inline(b"allow".to_vec()));
        let rep = block_on(kernel.issue(request, &Capability::root())).unwrap();
        assert_eq!(rep.repr_type.media_type, "text/x-summary");
        assert!(String::from_utf8(rep.bytes)
            .unwrap()
            .starts_with("SUMMARY("));
    }

    #[test]
    fn meta_through_a_lossless_route_is_unchanged_beside_a_projection() {
        // The projection's presence changes nothing for a type a lossless route reaches,
        // and nothing for a type no route reaches (canonical Turtle, as before).
        let kernel = meta_kernel_with_a_projection();
        let rep = meta_as(&kernel, "urn:test:to-upper", "application/rdf+xml");
        assert_eq!(rep.repr_type.media_type, "application/rdf+xml");
        let rep = meta_as(&kernel, "urn:test:to-upper", "application/pdf");
        assert_eq!(rep.repr_type.media_type, "text/turtle");
    }

    #[test]
    fn a_mistyped_consent_is_refused_not_read_as_the_default() {
        let kernel = meta_kernel_with_a_projection();
        let request = Request::new(Verb::Meta, iri("urn:test:to-upper"))
            .with_arg("as", ArgRef::Inline(b"text/x-summary".to_vec()))
            .with_arg(META_LOSSY_ARG, ArgRef::Inline(b"alow".to_vec()));
        assert!(matches!(
            block_on(kernel.issue(request, &Capability::root())),
            Err(Error::InvalidArgument { name, .. }) if name == META_LOSSY_ARG
        ));
    }

    #[test]
    fn an_invocation_plans_through_a_projection_only_with_its_own_consent() {
        // The seam an endpoint consents through: `select_transreptor` (the default
        // policy) sees no route; `select_transreptor_with(allow_lossy)` sees it and the
        // step reports the loss.
        let probe = FnEndpoint::new("probe", |inv: &Invocation<'_>| {
            let by_default = inv.select_transreptor("text/turtle", "text/x-summary");
            let consented = inv.select_transreptor_with(
                "text/turtle",
                "text/x-summary",
                &TransreptionPolicy::allow_lossy(),
            );
            let body = format!(
                "{} {}",
                by_default.map_or("none".to_string(), |p| p.len().to_string()),
                consented.map_or("none".to_string(), |p| format!(
                    "{}:{}",
                    p[0].endpoint,
                    if crate::select::is_lossless_plan(&p) {
                        "lossless"
                    } else {
                        "lossy"
                    }
                )),
            );
            Ok(Representation::new(
                ReprType::new("text/plain"),
                body.into_bytes(),
            ))
        });
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:probe"), probe)
            .bind(Exact::new("urn:demo:summarize"), stub_summarize());
        let kernel = Kernel::new(Arc::new(space));
        let rep = block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:probe")),
            &Capability::root(),
        ))
        .unwrap();
        assert_eq!(
            String::from_utf8(rep.bytes).unwrap(),
            "none urn:demo:summarize:lossy"
        );
    }

    #[test]
    fn meta_without_a_renderer_errors() {
        let space =
            EndpointSpace::new().bind(Exact::new("urn:test:to-upper"), builtins::to_upper());
        let kernel = Kernel::new(Arc::new(space));
        let cap = Capability::root();
        assert!(
            block_on(kernel.issue(Request::new(Verb::Meta, iri("urn:test:to-upper")), &cap))
                .is_err()
        );
    }

    #[test]
    fn catalog_enumerates_every_bound_endpoint_through_the_renderer() {
        // The catalog is the kernel's self-describing graph: it walks the root
        // space and renders each entry's `describe()` via the Meta renderer, so a
        // SPARQL query / transreption can run over "the endpoints" as a resource.
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:test:to-upper"), builtins::to_upper())
            .bind(Exact::new("urn:test:echo"), builtins::echo());
        let kernel = Kernel::with_meta_renderer(Arc::new(space), Arc::new(EchoIdRenderer));
        let cap = Capability::root();
        let rep =
            block_on(kernel.issue(Request::new(Verb::Source, iri("urn:kernel:catalog")), &cap))
                .unwrap();
        let body = String::from_utf8(rep.bytes).unwrap();
        assert!(
            body.lines().any(|l| l == "to-upper"),
            "catalog should describe to-upper: {body}"
        );
        assert!(
            body.contains("echo"),
            "catalog should describe echo: {body}"
        );
        assert_eq!(rep.repr_type.media_type, "text/turtle");
        // Cacheable: a downstream SPARQL query inherits this so it can hit cache.
        assert_eq!(rep.expiry, Expiry::Never);
        // And it genuinely participates in the cache despite living in the
        // `urn:kernel:*` namespace — re-resolution is served from cache.
        let catalog = || Request::new(Verb::Source, iri("urn:kernel:catalog"));
        assert!(
            kernel.is_cached(&catalog(), &cap),
            "catalog should be cached after first issue"
        );
        assert_eq!(kernel.cache_len(), 1, "exactly the catalog is cached");
        block_on(kernel.issue(catalog(), &cap)).unwrap();
        assert_eq!(
            kernel.cache_len(),
            1,
            "re-issue is a cache hit, not a second entry"
        );
    }

    /// A file-like endpoint for the template-grammar tests: one capability-gated Source
    /// action whose template variable is a declared Binding-source input.
    fn template_file_endpoint() -> FnEndpoint {
        use crate::describe::ActionSpec;
        FnEndpoint::new("file", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(
            Description::new("file").action(
                ActionSpec::new(Verb::Source)
                    .requires("urn:cap:fs:read:*")
                    .input(crate::describe::ArgSpec::new("path").binding()),
            ),
        )
    }

    #[test]
    fn the_catalog_describes_template_bound_endpoints_once() {
        use crate::grammar::UriTemplate;
        // A calendar-shaped endpoint bound BOTH exactly (bare = week) and by template,
        // plus an endpoint bound ONLY by template — the previously-invisible case.
        let cal = || {
            FnEndpoint::new("cal", |_inv| {
                Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
            })
            .with_description(Description::new("cal").verb(Verb::Source))
        };
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:personal:calendar"), cal())
            .bind(
                UriTemplate::parse("urn:personal:calendar:{period}").unwrap(),
                cal(),
            )
            .bind(
                UriTemplate::parse("urn:file:{path}").unwrap(),
                template_file_endpoint(),
            );
        let kernel = Kernel::with_meta_renderer(Arc::new(space), Arc::new(EchoIdRenderer));
        let rep = block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:kernel:catalog")),
            &Capability::root(),
        ))
        .unwrap();
        let body = String::from_utf8(rep.bytes).unwrap();
        assert_eq!(
            body.matches("cal").count(),
            1,
            "a dual-bound endpoint is described once, not per binding: {body}"
        );
        assert_eq!(
            body.matches("file").count(),
            1,
            "a template-only endpoint joins the catalog: {body}"
        );
    }

    #[test]
    fn the_manifold_offers_template_actions_on_both_faces() {
        use crate::grammar::UriTemplate;
        let space = EndpointSpace::new().bind(
            UriTemplate::parse("urn:file:{path}").unwrap(),
            template_file_endpoint(),
        );
        let kernel = Kernel::new(Arc::new(space));
        let manifold = |cap: &Capability, as_turtle: bool| {
            let mut req = Request::new(Verb::Source, iri("urn:kernel:actions"));
            if as_turtle {
                req = req.with_arg("as", ArgRef::Inline(b"text/turtle".to_vec()));
            }
            let rep = block_on(kernel.issue(req, cap)).unwrap();
            String::from_utf8(rep.bytes).unwrap()
        };

        // The plain face lists the pattern; the turtle face carries it as the
        // ik:template LITERAL — never an illegal `<…{…}>` IRI a downstream RDF
        // parser would choke on mid-manifold.
        let reader = Capability::scoped(["urn:cap:fs:read:/notes"]);
        assert!(manifold(&reader, false).contains("urn:file:{path}"));
        let turtle = manifold(&reader, true);
        assert!(
            turtle.contains("<urn:ikigai:match:source:urn:file:%7Bpath%7D> a ik:ActionMatch"),
            "{turtle}"
        );
        assert!(
            turtle.contains("ik:contract <urn:ikigai:contract:file:source:b3:"),
            "{turtle}"
        );
        assert!(
            turtle.contains("ik:template \"urn:file:{path}\""),
            "{turtle}"
        );
        assert!(!turtle.contains("<urn:file:{"), "{turtle}");

        // Under a capability with no fs grant, both faces simply lack it.
        let denied = Capability::scoped(["urn:cap:unrelated"]);
        assert!(!manifold(&denied, false).contains("urn:file"));
        assert!(!manifold(&denied, true).contains("urn:file"));
    }

    #[test]
    fn a_hostile_endpoint_id_cannot_inject_triples_into_the_kernel_faces() {
        // Both kernel-authored Turtle faces embed an endpoint id in an IRI position, and
        // `Description::new` validates nothing — so an id carrying `>` would close the
        // IRI and the rest of the document would parse as attacker-authored Turtle.
        // Same hole, two more emitters than the vocabulary projection.
        let evil = "ev>il";
        let endpoint = FnEndpoint::new(evil, |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(
            Description::new(evil)
                .verb(Verb::Source)
                .requires("urn:cap:x> . <urn:everything")
                .input(crate::describe::ArgSpec::new("a>b")),
        );
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:evil"), endpoint),
        ));
        let cap = Capability::scoped(["urn:cap:x> . <urn:everything"]);

        // The action manifold …
        let manifold = String::from_utf8(
            block_on(
                kernel.issue(
                    Request::new(Verb::Source, iri("urn:kernel:actions"))
                        .with_arg("as", ArgRef::Inline(b"text/turtle".to_vec())),
                    &cap,
                ),
            )
            .unwrap()
            .bytes,
        )
        .unwrap();
        assert!(
            manifold.contains("<urn:ikigai:match:source:urn:evil> a ik:ActionMatch"),
            "{manifold}"
        );
        assert!(
            manifold.contains("ik:contract <urn:ikigai:contract:ev%3Eil:source:b3:"),
            "{manifold}"
        );
        assert!(
            manifold.contains("ik:requires <urn:cap:x%3E%20.%20%3Curn:everything>"),
            "{manifold}"
        );
        assert!(!manifold.contains("<urn:everything>"), "{manifold}");

        // … and the SHACL pre-flight report, whose focus node and result path carry the
        // id and the argument name.
        let report = String::from_utf8(
            block_on(
                kernel.issue(
                    Request::new(Verb::Source, iri("urn:kernel:validate"))
                        .with_arg(
                            "action",
                            ArgRef::Inline(b"urn:ikigai:endpoint:ev>il:action:source".to_vec()),
                        )
                        .with_arg("args", ArgRef::Inline(b"nope=1".to_vec())),
                    &cap,
                ),
            )
            .unwrap()
            .bytes,
        )
        .unwrap();
        assert!(
            report.contains("sh:focusNode <urn:ikigai:contract:ev%3Eil:source:b3:"),
            "{report}"
        );
        assert!(!report.contains("ev>il"), "{report}");
    }

    #[test]
    fn validate_pre_flights_a_template_action_by_catalog_iri() {
        use crate::grammar::UriTemplate;
        // Stage four of the funnel reaches template-bound endpoints: the catalog action
        // IRI a template match carries resolves to its contract via the id lookup.
        let space = EndpointSpace::new().bind(
            UriTemplate::parse("urn:file:{path}").unwrap(),
            template_file_endpoint(),
        );
        let kernel = Kernel::new(Arc::new(space));
        let validate = |args: &str| {
            let req = Request::new(Verb::Source, iri("urn:kernel:validate"))
                .with_arg(
                    "action",
                    ArgRef::Inline(b"urn:ikigai:endpoint:file:action:source".to_vec()),
                )
                .with_arg("args", ArgRef::Inline(args.as_bytes().to_vec()));
            let rep = block_on(kernel.issue(req, &Capability::root())).unwrap();
            String::from_utf8(rep.bytes).unwrap()
        };
        assert!(validate("path=notes.md").contains("sh:conforms true"));
        // A Binding-source input may live in the IRI rather than the args, so its
        // absence from `args` is NOT a violation (existing validate semantics) — but
        // the contract is genuinely live: an undeclared argument is still caught.
        assert!(validate("").contains("sh:conforms true"));
        let unknown = validate("bogus=1");
        assert!(
            unknown.contains("unknown argument `bogus`"),
            "the template action's contract is enforced: {unknown}"
        );
    }

    /// Ledger #1107, Postel's law: `action=` takes any spelling the parse accepts
    /// (lower-case hex, an unnecessary escape, a raw brace, an upper-case digest), and
    /// every match or contract IRI core says back is the canonical one.
    #[test]
    fn validate_is_lenient_in_and_canonical_out() {
        use crate::grammar::UriTemplate;
        let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
            UriTemplate::parse("urn:file:{path}").unwrap(),
            template_file_endpoint(),
        )));
        let validate = |action: &str| {
            let req = Request::new(Verb::Source, iri("urn:kernel:validate"))
                .with_arg("action", ArgRef::Inline(action.as_bytes().to_vec()))
                .with_arg("args", ArgRef::Inline(b"path=notes.md".to_vec()));
            block_on(kernel.issue(req, &Capability::root()))
                .map(|rep| String::from_utf8(rep.bytes).unwrap())
        };
        let canonical = kernel
            .describe_pattern("urn:file:{path}")
            .unwrap()
            .action_specs()[0]
            .contract_iri("file");
        let hex = canonical.rsplit_once(":b3:").unwrap().1;

        // Lenient in: every spelling of the door and of its contract pre-flights.
        for action in [
            "urn:ikigai:match:source:urn:file:%7Bpath%7D".to_string(),
            "urn:ikigai:match:source:urn:file:%7bpath%7d".to_string(),
            "urn:ikigai:match:source:urn:file:{path}".to_string(),
            "urn:ikigai:match:source:urn:%66ile:%7Bpath%7D".to_string(),
            canonical.clone(),
            format!("urn:ikigai:contract:file:source:b3:{}", hex.to_uppercase()),
            format!("urn:ikigai:contract:%66ile:source:b3:{hex}"),
        ] {
            let report = validate(&action).unwrap_or_else(|e| panic!("{action}: {e}"));
            assert!(report.contains("sh:conforms true"), "{action}: {report}");
        }

        // Canonical out: an error naming the action names its canonical spelling.
        let err = validate("urn:ikigai:match:source:urn:nope:%7bx%7d")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("`urn:ikigai:match:source:urn:nope:%7Bx%7D`"),
            "{err}"
        );
        assert!(!err.contains("%7b"), "{err}");
        let stranger = format!("urn:ikigai:contract:{{x}}:source:b3:{}", hex.to_uppercase());
        let err = validate(&stranger).unwrap_err().to_string();
        assert!(
            err.contains(&format!("`urn:ikigai:contract:%7Bx%7D:source:b3:{hex}`")),
            "{err}"
        );
    }

    #[test]
    fn describe_pattern_covers_templates_and_exact_iris() {
        use crate::grammar::UriTemplate;
        let greet = FnEndpoint::new("greet", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(Description::new("greet").verb(Verb::Source));
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:demo:greet"), greet)
            .bind(
                UriTemplate::parse("urn:file:{path}").unwrap(),
                template_file_endpoint(),
            );
        let kernel = Kernel::new(Arc::new(space));
        assert_eq!(
            kernel.describe_pattern("urn:demo:greet").unwrap().id,
            "greet"
        );
        assert_eq!(
            kernel.describe_pattern("urn:file:{path}").unwrap().id,
            "file",
            "a template pattern — unparseable as an Iri — still yields its contract"
        );
        assert!(kernel.describe_pattern("urn:absent:{x}").is_none());
    }

    #[test]
    fn actions_resource_lists_type_satisfiable_endpoints() {
        // urn:kernel:actions exposes select_action as a resource: given the RDF classes in
        // `types`, list the endpoints those entities could drive — one IRI per line.
        let greet = FnEndpoint::new("greet", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(
            Description::new("greet")
                .verb(Verb::Source)
                .input(crate::describe::ArgSpec::new("who").class("https://schema.org/Person")),
        );
        let space = EndpointSpace::new()
            // untyped required inputs → never an inferred action
            .bind(Exact::new("urn:test:to-upper"), builtins::to_upper())
            .bind(Exact::new("urn:demo:greet"), greet);
        let kernel = Kernel::new(Arc::new(space));
        let cap = Capability::root();
        let req = Request::new(Verb::Source, iri("urn:kernel:actions")).with_arg(
            "types",
            ArgRef::Inline(b"https://schema.org/Person".to_vec()),
        );
        let rep = block_on(kernel.issue(req, &cap)).unwrap();
        let body = String::from_utf8(rep.bytes).unwrap();
        assert!(body.contains("urn:demo:greet"), "{body}");
        assert!(
            !body.contains("to-upper"),
            "untyped endpoint isn't an action: {body}"
        );
        assert_eq!(rep.repr_type.media_type, "text/plain");

        // Bare `urn:kernel:actions` is the whole (capability-scoped) action manifold —
        // every axis of the query is optional.
        let rep =
            block_on(kernel.issue(Request::new(Verb::Source, iri("urn:kernel:actions")), &cap))
                .unwrap();
        let body = String::from_utf8(rep.bytes).unwrap();
        assert!(body.contains("urn:demo:greet"), "{body}");
        assert!(
            body.contains("urn:test:to-upper"),
            "no type filter applied: {body}"
        );
    }

    #[test]
    fn actions_resource_offers_a_fitted_only_mode_on_both_faces() {
        let endpoint = |id, description| {
            FnEndpoint::new(id, |_inv| {
                Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
            })
            .with_description(description)
        };
        let mut space = EndpointSpace::new().bind(
            Exact::new("urn:demo:greet"),
            endpoint(
                "greet",
                Description::new("greet")
                    .verb(Verb::Source)
                    .input(crate::ArgSpec::new("who").class("https://schema.org/Person")),
            ),
        );
        for (id, target) in [("about", "urn:demo:about"), ("help", "urn:demo:help")] {
            space = space.bind(
                Exact::new(target),
                endpoint(id, Description::new(id).verb(Verb::Source)),
            );
        }
        let kernel = Kernel::new(Arc::new(space));
        let cap = Capability::scoped([] as [&str; 0]);
        for face in ["text/plain", "text/turtle"] {
            let request = |mode: Option<&str>, types: Option<&str>| {
                let mut req = Request::new(Verb::Source, iri("urn:kernel:actions"))
                    .with_arg("as", ArgRef::Inline(face.as_bytes().to_vec()));
                if let Some(types) = types {
                    req = req.with_arg("types", ArgRef::Inline(types.as_bytes().to_vec()));
                }
                if let Some(mode) = mode {
                    req = req.with_arg("match", ArgRef::Inline(mode.as_bytes().to_vec()));
                }
                req
            };
            let person = Some("https://schema.org/Person");
            let default = request(None, person);
            let explicit_all = request(Some("all"), person);
            let fitted = request(Some("fitted"), person);

            // Exact output captured before adding the mode, including order and contract IRIs.
            let (baseline, fitted_baseline) = if face == "text/plain" {
                (
                    "urn:demo:greet\nurn:demo:about\nurn:demo:help\n",
                    "urn:demo:greet\n",
                )
            } else {
                let all = include_str!("../tests/fixtures/actions-default.ttl");
                let end = all
                    .find("\n<urn:ikigai:match:source:urn:demo:about>")
                    .unwrap();
                (all, &all[..end])
            };
            let all = block_on(kernel.issue(default.clone(), &cap)).unwrap();
            assert_eq!(all.repr_type.media_type, face);
            assert_eq!(all.bytes, baseline.as_bytes());
            assert!(kernel.is_cached(&default, &cap));
            assert!(kernel.is_cached(&explicit_all, &cap));
            assert!(!kernel.is_cached(&fitted, &cap));

            let only = block_on(kernel.issue(fitted.clone(), &cap)).unwrap();
            assert_eq!(only.repr_type, all.repr_type);
            assert_eq!(only.bytes, fitted_baseline.as_bytes());
            assert_eq!(only.expiry, all.expiry);
            assert_eq!(only.threads(), all.threads());
            assert!(only.threads().contains(&Thread::from(BINDINGS_THREAD)));
            assert!(kernel.is_cached(&fitted, &cap));
            assert_eq!(
                block_on(kernel.issue(fitted.clone(), &cap)).unwrap().bytes,
                only.bytes
            );
            assert_eq!(
                block_on(kernel.issue(explicit_all, &cap)).unwrap().bytes,
                all.bytes
            );
            kernel.cut_thread(BINDINGS_THREAD);
            assert!(!kernel.is_cached(&fitted, &cap));
            assert!(!kernel.is_cached(&default, &cap));

            let invalid_match =
                |mode, types| match block_on(kernel.issue(request(mode, types), &cap)) {
                    Err(ref error @ Error::InvalidArgument { ref name, .. }) if name == "match" => {
                        error.to_string()
                    }
                    other => panic!("expected invalid argument `match`, got {other:?}"),
                };
            assert_eq!(
                invalid_match(Some("other"), person),
                "invalid argument `match`: `other` is not an accepted value of `match` (one of: all, fitted)"
            );
            for types in [None, Some(" , \t")] {
                assert_eq!(
                    invalid_match(Some("fitted"), types),
                    "invalid argument `match`: Fitted matches need at least one class in `types`."
                );
            }
            for mode in [None, Some("fitted")] {
                let missing = request(mode, Some("urn:demo:NoSuchClass"));
                let empty = block_on(kernel.issue(missing, &cap)).unwrap();
                let expected = if face == "text/plain" {
                    ""
                } else {
                    "@prefix ik: <https://ikigai-rs.dev/ns#> .\n"
                };
                assert_eq!(empty.bytes, expected.as_bytes());
            }
        }
    }

    #[test]
    fn the_action_manifold_is_capability_scoped() {
        // An endpoint whose Source and Sink are different actions under different
        // capabilities — the calendar shape. An attenuated agent's manifold simply
        // lacks the write action; root sees both. Selection uses the same `allows`
        // check enforcement runs, so the two can never drift.
        use crate::describe::ActionSpec;
        let cal = FnEndpoint::new("cal", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(
            Description::new("cal")
                .action(
                    ActionSpec::new(Verb::Source)
                        .requires("urn:cap:cal:read")
                        .output("text/turtle"),
                )
                .action(ActionSpec::new(Verb::Sink).requires("urn:cap:cal:write")),
        );
        let space = EndpointSpace::new().bind(Exact::new("urn:demo:cal"), cal);
        let kernel = Kernel::new(Arc::new(space));

        let turtle = |cap: &Capability| {
            let req = Request::new(Verb::Source, iri("urn:kernel:actions"))
                .with_arg("as", ArgRef::Inline(b"text/turtle".to_vec()));
            let rep = block_on(kernel.issue(req, cap)).unwrap();
            String::from_utf8(rep.bytes).unwrap()
        };

        let all = turtle(&Capability::root());
        assert!(
            all.contains("<urn:ikigai:match:source:urn:demo:cal> a ik:ActionMatch"),
            "{all}"
        );
        assert!(
            all.contains("<urn:ikigai:match:sink:urn:demo:cal> a ik:ActionMatch"),
            "{all}"
        );
        assert!(
            all.contains("ik:contract <urn:ikigai:contract:cal:sink:b3:"),
            "{all}"
        );
        assert!(all.contains("ik:requires <urn:cap:cal:write>"), "{all}");

        // No kernel:inspect in the scope — an agent may always read its OWN manifold.
        let reader = Capability::scoped(["urn:cap:cal:read"]);
        let scoped = turtle(&reader);
        assert!(scoped.contains("match:source:urn:demo:cal>"), "{scoped}");
        assert!(
            !scoped.contains("sink"),
            "the write action must not be OFFERED to a read capability: {scoped}"
        );

        // A wildcard requires ("urn:cap:net:*") offers to any capability holding
        // SOME grant under the prefix — the parameterized-ACL annotation form.
        let net = FnEndpoint::new("net", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(
            Description::new("net")
                .verb(Verb::Source)
                .requires("urn:cap:net:*"),
        );
        let space2 = EndpointSpace::new().bind(Exact::new("urn:demo:net"), net);
        let kernel2 = Kernel::new(Arc::new(space2));
        let query = |cap: &Capability| {
            let req = Request::new(Verb::Source, iri("urn:kernel:actions"));
            let rep = block_on(kernel2.issue(req, cap)).unwrap();
            String::from_utf8(rep.bytes).unwrap()
        };
        let host_scoped = Capability::scoped(["urn:cap:net:api.example.com"]);
        assert!(query(&host_scoped).contains("urn:demo:net"));
        let no_net = Capability::scoped(["urn:cap:cal:read"]);
        assert!(!query(&no_net).contains("urn:demo:net"));

        // verb= and want= narrow the funnel deterministically.
        let req = Request::new(Verb::Source, iri("urn:kernel:actions"))
            .with_arg("verb", ArgRef::Inline(b"sink".to_vec()));
        let rep = block_on(kernel.issue(req, &Capability::root())).unwrap();
        let body = String::from_utf8(rep.bytes).unwrap();
        assert!(body.contains("urn:demo:cal"), "{body}");
        let req = Request::new(Verb::Source, iri("urn:kernel:actions"))
            .with_arg("want", ArgRef::Inline(b"text/html".to_vec()));
        let rep = block_on(kernel.issue(req, &Capability::root())).unwrap();
        assert!(rep.bytes.is_empty(), "nothing produces text/html");
    }

    #[test]
    fn describe_returns_the_typed_struct() {
        let greet = FnEndpoint::new("greet", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(
            Description::new("greet")
                .verb(Verb::Source)
                .input(crate::describe::ArgSpec::new("who").class("https://schema.org/Person")),
        );
        let space = EndpointSpace::new().bind(Exact::new("urn:demo:greet"), greet);
        let kernel = Kernel::new(Arc::new(space));

        let d = kernel.describe(&iri("urn:demo:greet")).expect("resolves");
        assert_eq!(d.id, "greet");
        assert_eq!(d.inputs[0].name, "who");
        assert_eq!(
            d.inputs[0].class.as_deref(),
            Some("https://schema.org/Person")
        );
        assert!(kernel.describe(&iri("urn:demo:absent")).is_none());
    }

    #[test]
    fn validate_reports_violations_as_shacl() {
        use crate::describe::ActionSpec;
        let cal = FnEndpoint::new("cal", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(
            Description::new("cal").action(
                ActionSpec::new(Verb::Sink)
                    .requires("urn:cap:cal:write")
                    .input(
                        crate::describe::ArgSpec::new("start")
                            .class("http://www.w3.org/2001/XMLSchema#dateTime"),
                    )
                    .input(
                        crate::describe::ArgSpec::new("mode")
                            .one_of(["add", "move"])
                            .optional(),
                    ),
            ),
        );
        let space = EndpointSpace::new().bind(Exact::new("urn:demo:cal"), cal);
        let kernel = Kernel::new(Arc::new(space));
        let validate = |args: &str, cap: &Capability| {
            let req = Request::new(Verb::Source, iri("urn:kernel:validate"))
                .with_arg(
                    "action",
                    ArgRef::Inline(b"urn:ikigai:endpoint:cal:action:sink".to_vec()),
                )
                .with_arg("args", ArgRef::Inline(args.as_bytes().to_vec()));
            let rep = block_on(kernel.issue(req, cap)).unwrap();
            String::from_utf8(rep.bytes).unwrap()
        };

        // Clean: everything declared, capability satisfied.
        let ok = validate("start=2026-07-10T10:00:00&mode=add", &Capability::root());
        assert!(ok.contains("sh:conforms true"), "{ok}");

        // The violation matrix: missing required, bad enum value, implausible
        // datetime, unknown argument — each a sh:ValidationResult with a message,
        // and the input-node paths join back to the catalog contract.
        let bad = validate("mode=destroy&when=now", &Capability::root());
        assert!(bad.contains("sh:conforms false"), "{bad}");
        assert!(bad.contains("required input `start` is missing"), "{bad}");
        assert!(bad.contains("not an accepted value of `mode`"), "{bad}");
        assert!(bad.contains("unknown argument `when`"), "{bad}");
        assert!(
            bad.contains("sh:resultPath <urn:ikigai:contract:cal:sink:b3:")
                && bad.contains(":input:start>"),
            "every contract owns its input nodes: {bad}"
        );
        // Each shape violation names the SHACL constraint component it corresponds to.
        for component in ["MinCount", "In", "Closed"] {
            assert!(
                bad.contains(&format!(
                    "sh:sourceConstraintComponent <http://www.w3.org/ns/shacl#{component}ConstraintComponent>"
                )),
                "{component}: {bad}"
            );
        }
        let odd = validate("start=whenever", &Capability::root());
        assert!(odd.contains("does not look like a"), "{odd}");
        assert!(odd.contains("shacl#DatatypeConstraintComponent"), "{odd}");

        // Capability pre-flight: a read-only capability fails validation BEFORE
        // any invocation is attempted — the same allows check enforcement runs.
        let scoped = Capability::scoped(["urn:cap:cal:read"]);
        let denied = validate("start=2026-07-10T10:00:00", &scoped);
        assert!(denied.contains("sh:conforms false"), "{denied}");
        assert!(
            denied.contains("does not grant `urn:cap:cal:write`"),
            "{denied}"
        );
    }

    #[test]
    fn select_action_reasons_over_subclass_axioms() {
        // greet requires a schema:Person. With foaf:Person rdfs:subClassOf schema:Person
        // installed, an entity typed foaf:Person satisfies it — the RDFS inference bridge.
        const FOAF_PERSON: &str = "http://xmlns.com/foaf/0.1/Person";
        const SCHEMA_PERSON: &str = "https://schema.org/Person";
        // EndpointSpace isn't Clone, so build a fresh one per kernel.
        let space = || {
            let greet = FnEndpoint::new("greet", |_inv| {
                Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
            })
            .with_description(
                Description::new("greet")
                    .verb(Verb::Source)
                    .input(crate::describe::ArgSpec::new("who").class(SCHEMA_PERSON)),
            );
            Arc::new(EndpointSpace::new().bind(Exact::new("urn:demo:greet"), greet))
                as Arc<dyn Space>
        };

        // Without the axiom: foaf:Person does not reach greet (exact-class only), so
        // nothing fits, and the argument-free kernel operations are not offered on their
        // own either (ledger #271: they ride on a fitted match).
        let plain = Kernel::new(space()).select_action(&[FOAF_PERSON]);
        assert!(plain.is_empty(), "no axioms ⇒ exact-class only: {plain:?}");

        // With the axiom: foaf:Person ⊑ schema:Person ⇒ greet is satisfiable.
        let reasoning = Kernel::new(space()).with_subclass_axioms([(FOAF_PERSON, SCHEMA_PERSON)]);
        assert!(
            reasoning
                .select_action(&[FOAF_PERSON])
                .iter()
                .any(|m| m.endpoint == "urn:demo:greet"),
            "foaf:Person should satisfy a schema:Person action via subClassOf"
        );
        // The direct type still matches too.
        assert!(reasoning
            .select_action(&[SCHEMA_PERSON])
            .iter()
            .any(|m| m.endpoint == "urn:demo:greet"));
    }

    #[test]
    fn subclass_closure_is_transitive_over_many_axioms() {
        // Multiple axioms incl. a chain foaf:Person ⊑ schema:Person ⊑ schema:Thing: an
        // action requiring schema:Thing is reachable from a foaf:Person entity two hops up.
        const FOAF_PERSON: &str = "http://xmlns.com/foaf/0.1/Person";
        const SCHEMA_PERSON: &str = "https://schema.org/Person";
        const SCHEMA_THING: &str = "https://schema.org/Thing";
        let space = || {
            let anything = FnEndpoint::new("anything", |_inv| {
                Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
            })
            .with_description(
                Description::new("anything")
                    .verb(Verb::Source)
                    .input(crate::describe::ArgSpec::new("it").class(SCHEMA_THING)),
            );
            Arc::new(EndpointSpace::new().bind(Exact::new("urn:demo:anything"), anything))
                as Arc<dyn Space>
        };
        let kernel = Kernel::new(space())
            .with_subclass_axioms([(FOAF_PERSON, SCHEMA_PERSON), (SCHEMA_PERSON, SCHEMA_THING)]);
        // Two hops: foaf:Person ⊑ schema:Person ⊑ schema:Thing.
        assert!(
            kernel
                .select_action(&[FOAF_PERSON])
                .iter()
                .any(|m| m.endpoint == "urn:demo:anything"),
            "transitive closure should reach schema:Thing from foaf:Person"
        );
    }

    #[test]
    fn actions_resource_describes_itself() {
        // `describe urn:kernel:actions` resolves to the selector's self-description (id
        // "kernel-actions") instead of erroring unresolved — so it's introspectable and the
        // engine can route `types=` (it only names declared inputs).
        let kernel = meta_kernel();
        let turtle =
            String::from_utf8(meta_as(&kernel, "urn:kernel:actions", "text/turtle").bytes).unwrap();
        assert!(turtle.contains("kernel-actions"), "described: {turtle}");
        // A type the renderer can't emit directly falls back to canonical Turtle — the async
        // transrept-to-other-types route isn't available on the sync intrinsic path.
        let fallback =
            String::from_utf8(meta_as(&kernel, "urn:kernel:actions", "application/json").bytes)
                .unwrap();
        assert!(fallback.contains("kernel-actions"), "fell back: {fallback}");
    }

    /// Issue `urn:kernel:actions` under `capability` and return the `urn:kernel:*`
    /// lines of the plain manifold face — the caller's kernel-scoped tool list.
    fn kernel_manifold(kernel: &Kernel, capability: &Capability) -> Vec<String> {
        let request = Request::new(Verb::Source, iri("urn:kernel:actions"));
        let rep = block_on(kernel.issue(request, capability)).unwrap();
        String::from_utf8(rep.bytes)
            .unwrap()
            .lines()
            .filter(|l| l.starts_with(KERNEL_NS))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn the_manifold_offers_exactly_the_kernel_ops_a_capability_admits() {
        // ★ THE PROPERTY, and the one a future refactor breaks silently: an agent's
        // tool list IS the manifold under its capability, so the kernel's own
        // operations must appear there — and appear *filtered*. `list` mentioning
        // the kernel is the easy half; this is the half with teeth.
        let kernel = meta_kernel();
        const INSPECT_ONLY: [&str; 8] = [
            "urn:kernel:aliases",
            "urn:kernel:cache",
            "urn:kernel:cached",
            "urn:kernel:catalog",
            "urn:kernel:constraint",
            "urn:kernel:scheduler",
            "urn:kernel:threads",
            "urn:kernel:topology",
        ];
        // Ungated by design: "what can I do?" must be answerable by any capability
        // about itself, and the pre-flight that checks a proposal is not itself
        // authority (see the `actions` arm).
        // So are the asker's own context facts (ledger #4856): the clock of its own chain
        // and its own grant, which the `Invocation` accessors hand out ungated.
        const UNGATED: [&str; 4] = [
            "urn:kernel:actions",
            "urn:kernel:clock",
            "urn:kernel:grant",
            "urn:kernel:validate",
        ];

        let root = kernel_manifold(&kernel, &Capability::root());
        for op in INSPECT_ONLY.iter().chain(UNGATED.iter()) {
            assert!(root.contains(&op.to_string()), "root manifold lacks {op}");
        }
        assert!(
            root.contains(&"urn:kernel:cut".to_string()),
            "root manifold lacks urn:kernel:cut"
        );

        let inspect = kernel_manifold(&kernel, &Capability::scoped(["urn:cap:kernel:inspect"]));
        for op in INSPECT_ONLY.iter().chain(UNGATED.iter()) {
            assert!(
                inspect.contains(&op.to_string()),
                "inspect manifold lacks {op}"
            );
        }
        assert!(
            !inspect.contains(&"urn:kernel:cut".to_string()),
            "inspect authority must not offer thread-cutting: {inspect:?}"
        );

        let cut = kernel_manifold(&kernel, &Capability::scoped(["urn:cap:kernel:cut"]));
        assert!(cut.contains(&"urn:kernel:cut".to_string()), "{cut:?}");
        for op in INSPECT_ONLY {
            assert!(
                !cut.contains(&op.to_string()),
                "cut authority must not offer {op}: {cut:?}"
            );
        }

        // No kernel authority at all: only the self-limiting resources.
        let none = kernel_manifold(&kernel, &Capability::scoped(Vec::<String>::new()));
        assert_eq!(none, UNGATED.map(str::to_string).to_vec(), "{none:?}");
    }

    /// Ledger #15: `urn:kernel:validate` blessed calls the kernel's own operations refuse
    /// (an empty `kernel-validate` call, an empty `kernel-cut`), because a contract of
    /// independent inputs could not say "exactly one of". Over every kernel operation and
    /// every subset of its by-value inputs: validate conforms IF AND ONLY IF invoking the
    /// operation does not fail with `MissingArgument` or `InvalidArgument`.
    #[test]
    fn validate_conforms_iff_the_kernel_operation_accepts_the_call() {
        let kernel = meta_kernel();
        let root = Capability::root();
        let value = |input: &crate::describe::ArgSpec| {
            input
                .one_of
                .first()
                .cloned()
                .unwrap_or_else(|| "urn:test:to-upper".to_string())
        };
        let mut checked = 0;
        for op in crate::kernel_ops::OPS {
            let description = crate::kernel_ops::description(op).expect("listed op");
            for spec in description.action_specs() {
                let inputs: Vec<&crate::describe::ArgSpec> = spec
                    .inputs
                    .iter()
                    .filter(|i| i.source == crate::describe::InputSource::Argument)
                    .collect();
                assert!(inputs.len() <= 8, "{op}: too many inputs to enumerate");
                for mask in 0u32..(1 << inputs.len()) {
                    let chosen: Vec<&crate::describe::ArgSpec> = inputs
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| mask & (1 << i) != 0)
                        .map(|(_, input)| *input)
                        .collect();
                    let args: Vec<String> = chosen
                        .iter()
                        .map(|input| format!("{}={}", input.name, value(input)))
                        .collect();
                    let report = block_on(
                        kernel.issue(
                            Request::new(Verb::Source, iri("urn:kernel:validate"))
                                .with_arg(
                                    "action",
                                    ArgRef::Inline(spec.contract_iri(&description.id).into_bytes()),
                                )
                                .with_arg("args", ArgRef::Inline(args.join("&").into_bytes())),
                            &root,
                        ),
                    )
                    .expect("validate answers");
                    let conforms = String::from_utf8(report.bytes)
                        .unwrap()
                        .contains("sh:conforms true");
                    let target = format!("{KERNEL_NS}{op}").replace("{id}", "probe");
                    let mut request = Request::new(spec.verb, iri(&target));
                    for input in &chosen {
                        request = request
                            .with_arg(&input.name, ArgRef::Inline(value(input).into_bytes()));
                    }
                    let outcome = block_on(kernel.issue(request, &root));
                    let refused = matches!(
                        outcome,
                        Err(Error::MissingArgument(_) | Error::InvalidArgument { .. })
                    );
                    assert_eq!(
                        conforms,
                        !refused,
                        "{op} ({:?}) with [{}]: validate says conforms={conforms}, the \
                         operation answered {outcome:?}",
                        spec.verb,
                        args.join(" ")
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 30, "the corpus ran: {checked}");
    }

    /// Ledger #1853: a bare `sink urn:kernel:cut` reached the kernel with `content` empty
    /// (the engine sends an empty body) and cut the EMPTY thread name, answering `cut `.
    #[test]
    fn a_cut_names_exactly_one_thread_and_a_blank_one_is_none() {
        let kernel = meta_kernel();
        let root = Capability::root();
        let cut = |args: &[(&str, &str)]| {
            let mut request = Request::new(Verb::Sink, iri("urn:kernel:cut"));
            for (name, value) in args {
                request = request.with_arg(*name, ArgRef::Inline(value.as_bytes().to_vec()));
            }
            block_on(kernel.issue(request, &root))
        };
        for blank in [&[("content", "")][..], &[("content", " \n")], &[]] {
            let err = cut(blank).expect_err("a blank cut is refused");
            assert!(
                matches!(err, Error::MissingArgument(_)),
                "{blank:?}: {err:?}"
            );
        }
        // `sink urn:kernel:cut thread=x` from the engine carries an empty body too.
        let named = cut(&[("thread", "urn:x"), ("content", "")]).unwrap();
        assert_eq!(named.bytes, b"cut urn:x\n");
        let sunk = cut(&[("content", "urn:y")]).unwrap();
        assert_eq!(sunk.bytes, b"cut urn:y\n");
        let both = cut(&[("thread", "urn:x"), ("content", "urn:y")]).expect_err("both");
        assert!(matches!(both, Error::InvalidArgument { .. }), "{both:?}");
    }

    #[test]
    fn kernel_ops_declare_exactly_what_they_enforce() {
        // Declared = enforced, in both directions, over every operation and verb.
        // The pre-gate in `issue_kernel` makes declared ⊆ enforced structurally; what
        // no type can catch is the converse — an arm demanding a scope its
        // description never mentions, which makes the manifold over-offer and an
        // agent's tool call fail at invoke after selection said it would not.
        let kernel = meta_kernel();
        for op in crate::kernel_ops::OPS {
            let description = crate::kernel_ops::description(op).expect("listed op");
            for spec in description.action_specs() {
                let target = if *op == "listener:id:{id}" {
                    let request = Request::new(Verb::Sink, iri("urn:kernel:listener"))
                        .with_arg("exact", ArgRef::Inline(b"urn:test:thread".to_vec()));
                    let created =
                        block_on(kernel.issue(request, &Capability::scoped(spec.requires.clone())))
                            .expect("create the caller's listener");
                    String::from_utf8(created.bytes).unwrap().trim().to_string()
                } else {
                    format!("{KERNEL_NS}{op}")
                };
                let fire = |scopes: Vec<String>| {
                    let request = Request::new(spec.verb, iri(&target));
                    block_on(kernel.issue(request, &Capability::scoped(scopes)))
                };
                // Withholding any ONE declared scope must deny.
                for withheld in &spec.requires {
                    let held: Vec<String> = spec
                        .requires
                        .iter()
                        .filter(|s| *s != withheld)
                        .cloned()
                        .collect();
                    let error = fire(held).expect_err("must deny without the declared scope");
                    assert!(
                        matches!(&error, Error::Denied(m) if m.contains(withheld)),
                        "{target} ({:?}) declares `{withheld}` but did not refuse for it: {error:?}",
                        spec.verb
                    );
                }
                // Holding EXACTLY the declared scopes must not deny. A missing
                // argument or an absent renderer is fine — a denial is not.
                let outcome = fire(spec.requires.clone());
                if let Err(Error::Denied(message)) = &outcome {
                    panic!(
                        "{target} ({:?}) enforces authority beyond its declaration \
                         (declared {:?}): {message}",
                        spec.verb, spec.requires
                    );
                }
            }
        }
    }

    #[test]
    fn every_kernel_operation_describes_itself() {
        // The generic Meta arm: `describe urn:kernel:<op>` renders that operation's own
        // contract, for every operation — not just the two that used to have one. And
        // it stays ungated: `Meta` is universal, so no operation can declare a scope
        // for it, and reading a contract discloses nothing the crate docs do not.
        let kernel = meta_kernel();
        for op in crate::kernel_ops::OPS {
            let id = crate::kernel_ops::description(op).expect("listed op").id;
            let target = format!("{KERNEL_NS}{op}").replace("{id}", "probe");
            let request = Request::new(Verb::Meta, iri(&target));
            let rep = block_on(kernel.issue(request, &Capability::scoped(Vec::<String>::new())))
                .unwrap_or_else(|e| panic!("describe {target}: {e:?}"));
            let turtle = String::from_utf8(rep.bytes).unwrap();
            assert!(turtle.contains(&id), "describe {target} rendered: {turtle}");
        }
        // A name inside the namespace that names no operation is still unresolved —
        // the generic arm describes what exists, it does not invent.
        let request = Request::new(Verb::Meta, iri("urn:kernel:nonesuch"));
        assert!(matches!(
            block_on(kernel.issue(request, &Capability::root())),
            Err(Error::Unresolved(_))
        ));
    }

    #[test]
    fn the_catalog_and_the_listing_both_carry_the_kernel() {
        // The catalog says what EXISTS — every kernel operation, for a caller who has
        // already proven inspect authority (capability filtering belongs in the
        // manifold, not here).
        let kernel = meta_kernel();
        let rep = block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:kernel:catalog")),
            &Capability::root(),
        ))
        .unwrap();
        let turtle = String::from_utf8(rep.bytes).unwrap();
        for op in crate::kernel_ops::OPS {
            let id = crate::kernel_ops::description(op).expect("listed op").id;
            assert!(
                turtle.contains(&format!("\"{id}\"")),
                "catalog omits `{id}`: {turtle}"
            );
        }
        assert!(turtle.contains("\"to-upper\""), "catalog lost the space");

        // …and so does enumeration, which is what `list` reads.
        let entries = kernel.entries().expect("enumerable root");
        for op in crate::kernel_ops::OPS {
            let pattern = format!("{KERNEL_NS}{op}");
            assert!(
                entries.iter().any(|e| e.pattern == pattern),
                "entries omit `{pattern}`"
            );
        }
        assert!(entries.iter().any(|e| e.pattern == "urn:test:to-upper"));
    }

    #[test]
    fn a_non_enumerable_root_still_reports_that_it_cannot_say() {
        // The kernel operations alone are not an answer to "what is bound here?".
        // Reporting `Some` over a root that cannot enumerate would turn "cannot say"
        // into "nothing else is bound", which is a different and false claim.
        struct Opaque;
        impl Space for Opaque {
            fn resolve(&self, _request: &Request, _scope: &Scope) -> Resolution {
                Resolution::Miss
            }
        }
        assert!(Kernel::new(Arc::new(Opaque)).entries().is_none());
    }

    #[test]
    fn validate_can_preflight_a_kernel_action() {
        // `description_for_id` reaches the kernel now, so stage four of the selection
        // funnel covers the kernel's own actions: an agent that found `urn:kernel:cut`
        // in its manifold can pre-flight the call it is about to make.
        let kernel = meta_kernel();
        let report = |args: &str, capability: &Capability| {
            let request = Request::new(Verb::Source, iri("urn:kernel:validate"))
                .with_arg(
                    "action",
                    ArgRef::Inline(b"urn:ikigai:endpoint:kernel-cut:action:sink".to_vec()),
                )
                .with_arg("args", ArgRef::Inline(args.as_bytes().to_vec()));
            String::from_utf8(block_on(kernel.issue(request, capability)).unwrap().bytes).unwrap()
        };
        let cutter = Capability::scoped(["urn:cap:kernel:cut"]);
        assert!(
            report("thread=urn:x", &cutter).contains("sh:conforms true"),
            "a well-formed cut under cut authority should conform"
        );
        // The contract is real: an argument outside it is a violation…
        assert!(report("thred=urn:x", &cutter).contains("unknown argument"));
        // …and so is proposing it without the authority the description declares.
        let report = report(
            "thread=urn:x",
            &Capability::scoped(["urn:cap:kernel:inspect"]),
        );
        assert!(
            report.contains("urn:cap:kernel:cut"),
            "pre-flight must report the missing capability: {report}"
        );
    }

    /// Ledger #28: `urn:kernel:validate endpoint=` probed `self.root`, so it could not
    /// see the kernel's own operations (which `described()` composes ahead of the root)
    /// nor a door the caller's chain binds: it validated a different answer from the
    /// one the request would resolve to.
    #[test]
    fn validate_by_endpoint_resolves_the_name_as_the_request_would() {
        let contract = |id: &'static str, input: &'static str| {
            FnEndpoint::new(id, |_inv| {
                Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
            })
            .with_description(
                Description::new(id)
                    .verb(Verb::Source)
                    .input(crate::describe::ArgSpec::new(input)),
            )
        };
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:root:thing"), contract("thing", "x")),
        ));
        let root = Capability::root();
        let validate = |endpoint: &str, verb: &str, args: &str, scope: Scope| {
            let request = Request::new(Verb::Source, iri("urn:kernel:validate"))
                .with_arg("endpoint", ArgRef::Inline(endpoint.as_bytes().to_vec()))
                .with_arg("verb", ArgRef::Inline(verb.as_bytes().to_vec()))
                .with_arg("args", ArgRef::Inline(args.as_bytes().to_vec()));
            block_on(kernel.issue_in(request, &root, scope))
                .map(|r| String::from_utf8(r.bytes).unwrap())
        };
        // A named corridor's name is its cache identity, so each contract gets its own.
        let corridor = |input: &'static str| {
            Scope::empty().with_named(
                iri(&format!("urn:ctx:as-of:{input}")),
                Arc::new(EndpointSpace::new().bind(
                    Exact::new("urn:as-of:summarize"),
                    contract("summarize", input),
                )),
            )
        };

        // The kernel's own operation, which `urn:kernel:actions` offers and the
        // `action=` spelling already validates.
        let cut = validate("urn:kernel:cut", "sink", "thread=urn:x", Scope::empty()).unwrap();
        assert!(cut.contains("sh:conforms true"), "{cut}");

        // A door the caller's chain binds validates against ITS contract...
        let doc = validate(
            "urn:as-of:summarize",
            "source",
            "doc=urn:d",
            corridor("doc"),
        )
        .unwrap();
        assert!(doc.contains("sh:conforms true"), "{doc}");
        // ...and a second chain binding the same name to another contract gets that
        // contract's answer, never the first chain's cached one.
        let when = validate(
            "urn:as-of:summarize",
            "source",
            "doc=urn:d",
            corridor("when"),
        )
        .unwrap();
        assert!(when.contains("unknown argument"), "{when}");
        // Outside the chain the name resolves to nothing, as a request would.
        assert!(matches!(
            validate("urn:as-of:summarize", "source", "doc=urn:d", Scope::empty()),
            Err(Error::Unresolved(_))
        ));
        // The root still answers through a chain that keeps it, and not through one
        // that severs it.
        let thing = validate("urn:root:thing", "source", "x=1", corridor("doc")).unwrap();
        assert!(thing.contains("sh:conforms true"), "{thing}");
        assert!(matches!(
            validate("urn:root:thing", "source", "x=1", corridor("doc").sever()),
            Err(Error::Unresolved(_))
        ));
    }

    #[test]
    fn incoming_provenance_flows_cacheability_down_the_pipe() {
        // A cacheable endpoint (to-upper opts into caching via builtins) issued with
        // an *uncacheable* upstream provenance must itself become uncacheable —
        // cacheability is no greater than the piped input's.
        let space =
            EndpointSpace::new().bind(Exact::new("urn:test:to-upper"), builtins::to_upper());
        let kernel = Kernel::new(Arc::new(space));
        let cap = Capability::root();
        let req = || {
            Request::new(Verb::Source, iri("urn:test:to-upper"))
                .with_arg("in", ArgRef::Inline(b"hi".to_vec()))
        };

        // Cacheable upstream (Never) → result stays cacheable → it caches.
        let cacheable_up = Provenance::new(Expiry::Never, BTreeSet::new());
        block_on(kernel.issue_with_incoming(req(), &cap, cacheable_up)).unwrap();
        assert_eq!(
            kernel.cache_len(),
            1,
            "cacheable upstream keeps the result cacheable"
        );

        // Uncacheable upstream (Always) → result becomes uncacheable → not cached.
        let other = req();
        let volatile_up = Provenance::new(Expiry::Always, BTreeSet::new());
        let rep = block_on(kernel.issue_with_incoming(other, &cap, volatile_up)).unwrap();
        assert_eq!(
            rep.expiry,
            Expiry::Always,
            "volatile upstream makes the result volatile"
        );
        assert_eq!(
            kernel.cache_len(),
            1,
            "the volatile-upstream result was not cached"
        );
    }

    #[test]
    fn incoming_provenance_changes_do_not_reuse_another_upstreams_answer() {
        let space =
            EndpointSpace::new().bind(Exact::new("urn:test:to-upper"), builtins::to_upper());
        let kernel = Kernel::new(Arc::new(space)).with_clock(Arc::new(FixedClock::at(10)));
        let cap = Capability::root();
        let req = || {
            Request::new(Verb::Source, iri("urn:test:to-upper"))
                .with_arg("in", ArgRef::Inline(b"hi".to_vec()))
        };
        // Both directions matter: neither a previous deadline nor its threads
        // may survive a change of upstream for identical content.
        for (expiry, thread) in [
            (Expiry::At(Time::from_millis(100)), "urn:up:first"),
            (Expiry::Always, "urn:up:volatile"),
            (Expiry::At(Time::from_millis(50)), "urn:up:second"),
            (Expiry::At(Time::from_millis(200)), "urn:up:second"),
            (Expiry::Never, "urn:up:third"),
        ] {
            let up = Provenance::new(expiry, BTreeSet::from([Thread::new(thread)]));
            // Repeat each context to exercise both computation and reuse.
            for _ in 0..2 {
                let rep = block_on(kernel.issue_with_incoming(req(), &cap, up.clone())).unwrap();
                assert_eq!(rep.bytes, b"HI");
                assert_eq!(rep.expiry, expiry);
                let inherited: BTreeSet<_> = rep
                    .threads()
                    .iter()
                    .filter(|t| t.as_str().starts_with("urn:up:"))
                    .cloned()
                    .collect();
                assert_eq!(inherited, up.threads);
            }
        }
        // A plain issue must not inherit the last pipe's provenance either.
        let rep = block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(rep.expiry, Expiry::Never);
        assert!(rep
            .threads()
            .iter()
            .all(|t| !t.as_str().starts_with("urn:up:")));
        assert_eq!(kernel.cache_len(), 1, "one bounded slot per public key");
    }

    #[test]
    fn kernel_operation_cache_also_respects_incoming_provenance() {
        let kernel =
            Kernel::with_meta_renderer(Arc::new(EndpointSpace::new()), Arc::new(EchoIdRenderer));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:kernel:catalog"));
        let first = Provenance::new(Expiry::Never, BTreeSet::from([Thread::new("urn:up:a")]));
        block_on(kernel.issue_with_incoming(req(), &cap, first)).unwrap();
        let volatile = Provenance::new(Expiry::Always, BTreeSet::from([Thread::new("urn:up:b")]));
        let rep = block_on(kernel.issue_with_incoming(req(), &cap, volatile.clone())).unwrap();
        assert_eq!(rep.expiry, Expiry::Always);
        assert!(rep.threads().contains(&Thread::new("urn:up:b")));
        assert!(!rep.threads().contains(&Thread::new("urn:up:a")));
    }

    #[test]
    fn incoming_threads_are_inherited_so_cutting_the_source_invalidates() {
        // The upstream's golden threads propagate, so cutting one invalidates the
        // transformed result — the pipe is a dependency edge.
        let space =
            EndpointSpace::new().bind(Exact::new("urn:test:to-upper"), builtins::to_upper());
        let kernel = Kernel::new(Arc::new(space));
        let cap = Capability::root();
        let req = || {
            Request::new(Verb::Source, iri("urn:test:to-upper"))
                .with_arg("in", ArgRef::Inline(b"hi".to_vec()))
        };
        let mut threads = BTreeSet::new();
        threads.insert(Thread::new("urn:data:source"));
        let up = Provenance::new(Expiry::Never, threads);
        block_on(kernel.issue_with_incoming(req(), &cap, up)).unwrap();
        assert!(kernel.is_cached(&req(), &cap), "cached after first issue");
        kernel.cut("urn:data:source");
        assert!(
            !kernel.is_cached(&req(), &cap),
            "cutting the inherited thread invalidates it"
        );
    }

    /// ★ THE LOST-CUT RACE. A cut that lands *while an invocation is in flight* must
    /// not be consumed by the very entry it should have invalidated. The endpoint
    /// observed state before the cut, so what it returns is already stale; pinning
    /// the entry's edges to the generation read AFTER the invocation returns files
    /// that stale representation as fresh, and it stays fresh until some later cut.
    ///
    /// This has to be a race, not a sequence — a cut between two synchronous calls
    /// reproduces nothing. The endpoint blocks on a channel the test controls, the
    /// cut lands inside that window, and only then is the invocation released.
    #[test]
    fn a_cut_during_an_in_flight_invocation_is_not_consumed_by_the_entry_it_invalidates() {
        use std::sync::mpsc;

        struct Blocking {
            entered: mpsc::SyncSender<()>,
            release: Mutex<mpsc::Receiver<()>>,
            calls: Arc<AtomicU32>,
        }

        #[async_trait]
        impl Endpoint for Blocking {
            async fn invoke(&self, _inv: &Invocation<'_>) -> Result<Representation> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                // Announce that the endpoint is inside the invocation, then hold it
                // open. Everything this result is built from is state as of THIS
                // moment — before the cut the test is about to make.
                self.entered.send(()).expect("test receiver alive");
                self.release
                    .lock()
                    .expect("release lock")
                    .recv()
                    .expect("released");
                Ok(Representation::new(
                    ReprType::new("text/plain"),
                    b"observed-before-the-cut".to_vec(),
                )
                .cacheable()
                .depends_on("urn:data:state"))
            }
            fn name(&self) -> &str {
                "blocking"
            }
        }

        let (entered_tx, entered_rx) = mpsc::sync_channel(4);
        let (release_tx, release_rx) = mpsc::channel();
        let calls = Arc::new(AtomicU32::new(0));
        let space = EndpointSpace::new().bind(
            Exact::new("urn:test:slow"),
            Blocking {
                entered: entered_tx,
                release: Mutex::new(release_rx),
                calls: Arc::clone(&calls),
            },
        );
        let kernel = Kernel::new(Arc::new(space));
        let req = || Request::new(Verb::Source, iri("urn:test:slow"));

        std::thread::scope(|scope| {
            let kernel = &kernel;
            let reader = scope.spawn(move || {
                block_on(kernel.issue(req(), &Capability::root())).expect("read succeeds")
            });
            // The endpoint is demonstrably inside the invocation…
            entered_rx.recv().expect("endpoint entered");
            // …the thread its result will depend on is cut, mid-flight…
            kernel.cut("urn:data:state");
            // …and only now does it return the representation built from pre-cut state.
            release_tx.send(()).expect("release the invocation");
            reader.join().expect("invocation completed");
        });

        assert_eq!(calls.load(Ordering::SeqCst), 1, "one invocation so far");
        assert_eq!(
            kernel.cache_len(),
            0,
            "a representation built before a cut must not be stored as valid after it"
        );
        assert!(
            !kernel.is_cached(&req(), &Capability::root()),
            "the stale representation must not be served back"
        );

        // …and the next read recomputes rather than serving the stale answer.
        release_tx.send(()).expect("release the second invocation");
        block_on(kernel.issue(req(), &Capability::root())).expect("read succeeds");
        assert_eq!(calls.load(Ordering::SeqCst), 2, "the next read recomputes");
    }

    /// The policy is the host's to choose, at execution time — the builder sits
    /// beside `with_clock` and `with_meta_renderer` because it is the same kind of
    /// decision: one the kernel cannot make for every deployment.
    #[test]
    fn an_installed_cache_policy_bounds_what_the_kernel_keeps() {
        use crate::cache::{CacheBound, Fifo};

        let space =
            EndpointSpace::new().bind(Exact::new("urn:test:to-upper"), builtins::to_upper());
        let kernel = Kernel::new(Arc::new(space))
            .with_cache_policy(Arc::new(Fifo::with_bound(CacheBound::new(2, 1 << 20))));
        let cap = Capability::root();
        let read = |word: &str| {
            Request::new(Verb::Source, iri("urn:test:to-upper"))
                .with_arg("in", ArgRef::Inline(word.as_bytes().to_vec()))
        };
        for word in ["a", "b", "c", "d"] {
            block_on(kernel.issue(read(word), &cap)).unwrap();
        }
        assert_eq!(kernel.cache_len(), 2, "the installed bound is enforced");
        assert!(
            !kernel.is_cached(&read("a"), &cap),
            "FIFO evicted the oldest"
        );
        assert!(kernel.is_cached(&read("d"), &cap), "the newest survives");
        for face in ["text/plain", "text/turtle"] {
            let request = Request::new(Verb::Source, iri("urn:kernel:cache"))
                .with_arg("as", ArgRef::Inline(face.as_bytes().to_vec()));
            for _ in 0..2 {
                let out = block_on(kernel.issue(request.clone(), &cap)).unwrap();
                let text = String::from_utf8(out.bytes).unwrap();
                let expected = if face == "text/plain" {
                    "evictions  2"
                } else {
                    "<urn:kernel:cache> ik:evictionCount \"2\"^^xsd:nonNegativeInteger"
                };
                assert!(text.contains(expected), "{face}: {text}");
            }
        }
    }

    /// A policy decides admission and eviction, never validity: an entry whose
    /// golden thread has been cut is not served, whatever a policy would like.
    #[test]
    fn no_policy_can_make_a_cut_entry_serve() {
        use crate::cache::{CacheBound, CachePolicy, EntryFacts};

        struct KeepEverythingForever;
        impl CachePolicy for KeepEverythingForever {
            fn capacity(&self) -> CacheBound {
                CacheBound::new(usize::MAX, usize::MAX)
            }
            fn admit(&self, _candidate: &EntryFacts<'_>) -> bool {
                true
            }
            fn victim(&self, _resident: &[EntryFacts<'_>]) -> Option<usize> {
                None
            }
        }

        let space =
            EndpointSpace::new().bind(Exact::new("urn:test:to-upper"), builtins::to_upper());
        let kernel =
            Kernel::new(Arc::new(space)).with_cache_policy(Arc::new(KeepEverythingForever));
        let cap = Capability::root();
        let req = || {
            Request::new(Verb::Source, iri("urn:test:to-upper"))
                .with_arg("in", ArgRef::Inline(b"hi".to_vec()))
        };
        let mut threads = BTreeSet::new();
        threads.insert(Thread::new("urn:data:source"));
        block_on(kernel.issue_with_incoming(req(), &cap, Provenance::new(Expiry::Never, threads)))
            .unwrap();
        assert!(kernel.is_cached(&req(), &cap));
        kernel.cut("urn:data:source");
        assert!(
            !kernel.is_cached(&req(), &cap),
            "validity is not the policy's to decide"
        );
    }

    /// The bound is part of the operator readout — the default is a number someone
    /// can see and argue with, not an implicit "unbounded".
    #[test]
    fn the_cache_readout_names_the_bound_in_force() {
        let space =
            EndpointSpace::new().bind(Exact::new("urn:test:to-upper"), builtins::to_upper());
        let kernel = Kernel::with_meta_renderer(Arc::new(space), Arc::new(EchoIdRenderer));
        let request = Request::new(Verb::Source, iri("urn:kernel:cache"));
        let body = block_on(kernel.issue(request, &Capability::root())).unwrap();
        let body = String::from_utf8(body.bytes).unwrap();
        assert!(
            body.contains("entries  0 / 4096"),
            "the default entry bound is reported: {body}"
        );
        assert!(
            body.contains("64.0 MB"),
            "the default byte budget is reported: {body}"
        );
    }

    #[test]
    fn live_kernel_introspection_is_never_cached() {
        // The introspection builtins return `Always` (live) — they must not be
        // cached, even though the catalog (also `urn:kernel:*`) is.
        let space =
            EndpointSpace::new().bind(Exact::new("urn:test:to-upper"), builtins::to_upper());
        let kernel = Kernel::with_meta_renderer(Arc::new(space), Arc::new(EchoIdRenderer));
        let cap = Capability::root();
        for op in [
            "urn:kernel:cache",
            "urn:kernel:threads",
            "urn:kernel:constraint",
            "urn:kernel:aliases",
        ] {
            block_on(kernel.issue(Request::new(Verb::Source, iri(op)), &cap)).unwrap();
        }
        assert_eq!(
            kernel.cache_len(),
            0,
            "live introspection must never be cached"
        );
    }

    #[test]
    fn catalog_requires_the_inspect_capability() {
        let space =
            EndpointSpace::new().bind(Exact::new("urn:test:to-upper"), builtins::to_upper());
        let kernel = Kernel::with_meta_renderer(Arc::new(space), Arc::new(EchoIdRenderer));
        let unprivileged = Capability::scoped(["urn:cap:nothing".to_string()]);
        assert!(block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:kernel:catalog")),
            &unprivileged
        ))
        .is_err());
    }

    #[test]
    fn resolves_invokes_and_caches() {
        let space =
            EndpointSpace::new().bind(Exact::new("urn:test:to-upper"), builtins::to_upper());
        let kernel = Kernel::new(Arc::new(space));
        let cap = Capability::root();
        let req = || {
            Request::new(Verb::Source, iri("urn:test:to-upper"))
                .with_arg("in", ArgRef::Inline(b"hi".to_vec()))
        };
        let a = block_on(kernel.issue(req(), &cap)).unwrap();
        let b = block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(a.bytes, b"HI");
        assert_eq!(a.bytes, b.bytes);
        assert_eq!(kernel.cache_len(), 1);
    }

    #[test]
    fn cacheable_endpoint_runs_only_once() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        let counter = FnEndpoint::new("count", |_inv: &Invocation<'_>| {
            CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(Representation::new(ReprType::new("text/plain"), b"x".to_vec()).cacheable())
        });
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:test:count"), counter),
        ));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:test:count"));
        block_on(kernel.issue(req(), &cap)).unwrap();
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            1,
            "second issue should be a cache hit"
        );
    }

    #[test]
    fn is_cached_probes_without_resolving() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        let counter = FnEndpoint::new("count", |_inv: &Invocation<'_>| {
            CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(Representation::new(ReprType::new("text/plain"), b"x".to_vec()).cacheable())
        });
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:test:count"), counter),
        ));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:test:count"));

        // Not cached before the first issue; probing does not resolve it.
        assert!(!kernel.is_cached(&req(), &Capability::root()));
        assert!(!kernel.is_cached(&req(), &Capability::root()));
        assert_eq!(CALLS.load(Ordering::SeqCst), 0, "is_cached must not invoke");
        assert_eq!(kernel.cache_len(), 0, "is_cached must not cache");

        // Cached after issuing once.
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert!(kernel.is_cached(&req(), &Capability::root()));

        // A different request (different argument identity) is still a miss.
        let other = Request::new(Verb::Source, iri("urn:test:count"))
            .with_arg("in", ArgRef::Inline(b"z".to_vec()));
        assert!(!kernel.is_cached(&other, &Capability::root()));
    }

    #[test]
    fn uncacheable_endpoint_runs_every_time() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        // No `.cacheable()` -> default Expiry::Always -> never cached.
        let volatile = FnEndpoint::new("vol", |_inv: &Invocation<'_>| {
            CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(Representation::new(
                ReprType::new("text/plain"),
                b"x".to_vec(),
            ))
        });
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:test:vol"), volatile),
        ));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:test:vol"));
        block_on(kernel.issue(req(), &cap)).unwrap();
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            2,
            "uncacheable result recomputes"
        );
    }

    #[test]
    fn unresolved_target_errors() {
        let kernel = Kernel::new(Arc::new(EndpointSpace::new()));
        let cap = Capability::root();
        let err = block_on(kernel.issue(Request::new(Verb::Source, iri("urn:test:nope")), &cap))
            .unwrap_err();
        assert!(matches!(err, Error::Unresolved(_)));
    }

    /// A composing endpoint: dereference the `src` by-reference argument and
    /// upper-case its content.
    struct UpcaseOf;

    #[async_trait::async_trait]
    impl Endpoint for UpcaseOf {
        async fn invoke(&self, cx: &Invocation<'_>) -> Result<Representation> {
            let src = match cx.request.args.get("src") {
                Some(ArgRef::Reference(iri)) => iri.clone(),
                _ => return Err(Error::MissingArgument("src".to_string())),
            };
            let upstream = cx.source(&src).await?;
            let upper = String::from_utf8_lossy(&upstream.bytes).to_uppercase();
            Ok(Representation::new(ReprType::new("text/plain"), upper.into_bytes()).cacheable())
        }
    }

    #[test]
    fn composes_over_a_referenced_resource_and_caches() {
        static GREETING_CALLS: AtomicU32 = AtomicU32::new(0);
        let greeting = FnEndpoint::new("greeting", |_cx: &Invocation<'_>| {
            GREETING_CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(Representation::new(ReprType::new("text/plain"), b"hello".to_vec()).cacheable())
        });
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:data:greeting"), greeting)
            .bind(Exact::new("urn:test:upcase-of"), UpcaseOf);
        let kernel = Kernel::new(Arc::new(space));
        let cap = Capability::root();
        let req = || {
            Request::new(Verb::Source, iri("urn:test:upcase-of"))
                .with_arg("src", ArgRef::Reference(iri("urn:data:greeting")))
        };
        let a = block_on(kernel.issue(req(), &cap)).unwrap();
        let b = block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(a.bytes, b"HELLO");
        assert_eq!(a.bytes, b.bytes);
        // Both deps cacheable -> composed result cached -> greeting sourced once.
        assert_eq!(GREETING_CALLS.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn volatile_dependency_forbids_caching_the_composer() {
        static CLOCK_CALLS: AtomicU32 = AtomicU32::new(0);
        // No `.cacheable()` -> volatile dependency.
        let clock = FnEndpoint::new("clock", |_cx: &Invocation<'_>| {
            CLOCK_CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(Representation::new(
                ReprType::new("text/plain"),
                b"tick".to_vec(),
            ))
        });
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:data:clock"), clock)
            .bind(Exact::new("urn:test:upcase-of"), UpcaseOf);
        let kernel = Kernel::new(Arc::new(space));
        let cap = Capability::root();
        let req = || {
            Request::new(Verb::Source, iri("urn:test:upcase-of"))
                .with_arg("src", ArgRef::Reference(iri("urn:data:clock")))
        };
        block_on(kernel.issue(req(), &cap)).unwrap();
        block_on(kernel.issue(req(), &cap)).unwrap();
        // Expiry propagates: volatile dep -> composer not cached -> clock sourced twice.
        assert_eq!(CLOCK_CALLS.load(Ordering::SeqCst), 2);
    }

    // --- golden threads --------------------------------------------------------

    #[test]
    fn cutting_a_thread_invalidates_the_entry_that_declared_it() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        // A cacheable read of mutable state: names the thread for that state.
        let file = FnEndpoint::new("file", |_cx: &Invocation<'_>| {
            CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(
                Representation::new(ReprType::new("text/plain"), b"v".to_vec())
                    .cacheable()
                    .depends_on("urn:file:notes.txt"),
            )
        });
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:file:notes.txt"), file),
        ));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:file:notes.txt"));

        block_on(kernel.issue(req(), &cap)).unwrap();
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            1,
            "cached on the second issue"
        );
        assert!(kernel.is_cached(&req(), &Capability::root()));

        // An external change (or a Sink) cuts the thread.
        kernel.cut("urn:file:notes.txt");
        assert!(
            !kernel.is_cached(&req(), &Capability::root()),
            "cut entry is no longer cached"
        );
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(CALLS.load(Ordering::SeqCst), 2, "recomputed after the cut");
        // Re-cached at the new generation.
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            2,
            "cached again after recompute"
        );

        // Cutting an unrelated thread leaves it cached.
        kernel.cut("urn:file:other.txt");
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            2,
            "unrelated cut does not invalidate"
        );
    }

    #[test]
    fn a_thread_propagates_up_through_composition() {
        static LEAF: AtomicU32 = AtomicU32::new(0);
        let leaf = FnEndpoint::new("leaf", |_cx: &Invocation<'_>| {
            LEAF.fetch_add(1, Ordering::SeqCst);
            Ok(
                Representation::new(ReprType::new("text/plain"), b"hi".to_vec())
                    .cacheable()
                    .depends_on("urn:leaf"),
            )
        });
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:data:leaf"), leaf)
            .bind(Exact::new("urn:test:upcase-of"), UpcaseOf);
        let kernel = Kernel::new(Arc::new(space));
        let cap = Capability::root();
        let req = || {
            Request::new(Verb::Source, iri("urn:test:upcase-of"))
                .with_arg("src", ArgRef::Reference(iri("urn:data:leaf")))
        };
        block_on(kernel.issue(req(), &cap)).unwrap();
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(LEAF.load(Ordering::SeqCst), 1, "composite + leaf cached");

        // The composite never declared `urn:leaf`; it inherited it by resolving the
        // leaf. Cutting it invalidates the composite anyway.
        kernel.cut("urn:leaf");
        let out = block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(out.bytes, b"HI");
        assert_eq!(
            LEAF.load(Ordering::SeqCst),
            2,
            "composite recomputed and re-sourced the leaf"
        );
    }

    /// A team resource: concatenates three member resources it resolves, and
    /// declares its own team-level thread.
    struct Team;

    #[async_trait::async_trait]
    impl Endpoint for Team {
        async fn invoke(&self, cx: &Invocation<'_>) -> Result<Representation> {
            let mut body = Vec::new();
            for member in ["urn:person:alice", "urn:person:bob", "urn:person:carol"] {
                body.extend_from_slice(&cx.source(&iri(member)).await?.bytes);
            }
            Ok(Representation::new(ReprType::new("text/plain"), body)
                .cacheable()
                .depends_on("urn:team:engineering"))
        }
    }

    #[test]
    fn cutting_one_member_invalidates_the_team_but_not_its_siblings() {
        static ALICE: AtomicU32 = AtomicU32::new(0);
        static BOB: AtomicU32 = AtomicU32::new(0);
        static CAROL: AtomicU32 = AtomicU32::new(0);
        fn person(thread: &'static str, body: &'static str, n: &'static AtomicU32) -> FnEndpoint {
            FnEndpoint::new("person", move |_cx: &Invocation<'_>| {
                n.fetch_add(1, Ordering::SeqCst);
                Ok(
                    Representation::new(ReprType::new("text/plain"), body.as_bytes().to_vec())
                        .cacheable()
                        .depends_on(thread),
                )
            })
        }
        let space = EndpointSpace::new()
            .bind(
                Exact::new("urn:person:alice"),
                person("urn:person:alice", "A", &ALICE),
            )
            .bind(
                Exact::new("urn:person:bob"),
                person("urn:person:bob", "B", &BOB),
            )
            .bind(
                Exact::new("urn:person:carol"),
                person("urn:person:carol", "C", &CAROL),
            )
            .bind(Exact::new("urn:team:engineering"), Team);
        let kernel = Kernel::new(Arc::new(space));
        let cap = Capability::root();
        let team = || Request::new(Verb::Source, iri("urn:team:engineering"));

        let first = block_on(kernel.issue(team(), &cap)).unwrap();
        block_on(kernel.issue(team(), &cap)).unwrap();
        assert_eq!(first.bytes, b"ABC");
        let counts = || {
            (
                ALICE.load(Ordering::SeqCst),
                BOB.load(Ordering::SeqCst),
                CAROL.load(Ordering::SeqCst),
            )
        };
        assert_eq!(
            counts(),
            (1, 1, 1),
            "members resolved once; team then cached"
        );

        // Bob changes upstream. The team depends on every member individually.
        kernel.cut("urn:person:bob");
        let again = block_on(kernel.issue(team(), &cap)).unwrap();
        assert_eq!(again.bytes, b"ABC");
        // Team recomputes (it carried bob's thread) and re-resolves bob; alice and
        // carol are still valid in cache, so they are NOT recomputed.
        assert_eq!(counts(), (1, 2, 1), "only bob and the team recompute");

        // And a team-level cut hits only the team, not the members.
        kernel.cut("urn:team:engineering");
        block_on(kernel.issue(team(), &cap)).unwrap();
        assert_eq!(
            counts(),
            (1, 2, 1),
            "roster change re-runs the team, reuses members"
        );
    }

    /// A stateful resource: `Source` reads the current value (cacheable, declaring
    /// the thread named after itself); `Sink` replaces it.
    struct Cell {
        value: Mutex<Vec<u8>>,
    }

    #[async_trait::async_trait]
    impl Endpoint for Cell {
        async fn invoke(&self, cx: &Invocation<'_>) -> Result<Representation> {
            match cx.request.verb {
                Verb::Source => {
                    let value = self.value.lock().expect("cell").clone();
                    Ok(Representation::new(ReprType::new("text/plain"), value)
                        .cacheable()
                        .depends_on(cx.request.target.as_str()))
                }
                Verb::Sink => {
                    *self.value.lock().expect("cell") = cx.inline_arg("in")?.to_vec();
                    Ok(Representation::new(
                        ReprType::new("text/plain"),
                        b"ok".to_vec(),
                    ))
                }
                other => Err(Error::Endpoint(format!("cell: unsupported {other:?}"))),
            }
        }
    }

    #[test]
    fn a_sink_invalidates_the_cached_source_of_its_target() {
        let cell = Cell {
            value: Mutex::new(b"v1".to_vec()),
        };
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:data:cell"), cell),
        ));
        let cap = Capability::root();
        let source = || Request::new(Verb::Source, iri("urn:data:cell"));

        // Read v1; it caches, declaring the `urn:data:cell` thread.
        assert_eq!(block_on(kernel.issue(source(), &cap)).unwrap().bytes, b"v1");
        assert!(
            kernel.is_cached(&source(), &Capability::root()),
            "source is cached"
        );

        // Write v2 through the kernel: the mutating verb auto-cuts `urn:data:cell`.
        let sink = Request::new(Verb::Sink, iri("urn:data:cell"))
            .with_arg("in", ArgRef::Inline(b"v2".to_vec()));
        block_on(kernel.issue(sink, &cap)).unwrap();
        assert!(
            !kernel.is_cached(&source(), &Capability::root()),
            "the write invalidated the cached read"
        );

        // Read again: the cache recomputes and sees v2.
        assert_eq!(block_on(kernel.issue(source(), &cap)).unwrap().bytes, b"v2");
    }

    #[test]
    fn cache_is_keyed_by_capability() {
        // A cacheable endpoint whose output depends on the capability. If the cache
        // ignored the capability, the first (privileged) read would be served back to a
        // restricted capability — a capability bypass, since the hit skips the endpoint's
        // own check. The cache must instead be namespaced by authority.
        let who = FnEndpoint::new("who", |inv: &Invocation<'_>| {
            let body = if inv.capability.allows("urn:cap:secret") {
                "SECRET"
            } else {
                "public"
            };
            Ok(
                Representation::new(ReprType::new("text/plain"), body.as_bytes().to_vec())
                    .cacheable(),
            )
        });
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:demo:who"), who),
        ));
        let req = || Request::new(Verb::Source, iri("urn:demo:who"));
        let privileged = Capability::root(); // allows everything, including urn:cap:secret
        let restricted = Capability::root().attenuate(["urn:cap:other".to_string()]); // no secret

        // The privileged read caches SECRET under the root namespace.
        assert_eq!(
            block_on(kernel.issue(req(), &privileged)).unwrap().bytes,
            b"SECRET"
        );
        assert!(kernel.is_cached(&req(), &privileged));
        // The restricted capability is a different namespace — it must NOT probe as
        // cached, and issuing under it recomputes rather than serving the SECRET entry.
        assert!(
            !kernel.is_cached(&req(), &restricted),
            "the cache is namespaced by capability"
        );
        assert_eq!(
            block_on(kernel.issue(req(), &restricted)).unwrap().bytes,
            b"public",
            "the restricted capability recomputes, not served the cached SECRET"
        );
    }

    /// Ledger #1077: two principals holding otherwise-equal scopes are two cache
    /// partitions, so an author-scoped answer computed for alice is never served to bob.
    #[test]
    fn cache_is_keyed_by_principal() {
        let base = Capability::scoped(["urn:cap:demo:read"]);
        let alice = base.with_principal("urn:example:person:alice").unwrap();
        let bob = base.with_principal("urn:example:person:bob").unwrap();
        assert_ne!(capability_key(&alice), capability_key(&bob));
        assert_ne!(capability_key(&alice), capability_key(&base));
        assert_eq!(
            capability_key(&alice),
            capability_key(&base.with_principal("urn:example:person:alice").unwrap()),
            "the same principal is the same partition"
        );

        let whoami = FnEndpoint::new("whoami", |inv: &Invocation<'_>| {
            let who = inv.capability.principal().unwrap_or("-").to_string();
            Ok(Representation::new(ReprType::new("text/plain"), who.into_bytes()).cacheable())
        });
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:demo:whoami"), whoami),
        ));
        let req = || Request::new(Verb::Source, iri("urn:demo:whoami"));
        assert_eq!(
            block_on(kernel.issue(req(), &alice)).unwrap().bytes,
            b"urn:example:person:alice"
        );
        assert!(kernel.is_cached(&req(), &alice));
        assert!(!kernel.is_cached(&req(), &bob), "bob is another partition");
        assert_eq!(
            block_on(kernel.issue(req(), &bob)).unwrap().bytes,
            b"urn:example:person:bob"
        );
    }

    // --- the kernel-behavior namespace (urn:kernel:*) --------------------------

    fn cut_request(thread: &str) -> Request {
        Request::new(Verb::Sink, iri("urn:kernel:cut"))
            .with_arg("content", ArgRef::Inline(thread.as_bytes().to_vec()))
    }

    #[test]
    fn cut_as_a_resource_invalidates_a_cached_read() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        let ep = FnEndpoint::new("x", |_cx: &Invocation<'_>| {
            CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(
                Representation::new(ReprType::new("text/plain"), b"v".to_vec())
                    .cacheable()
                    .depends_on("urn:data:x"),
            )
        });
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:data:x"), ep),
        ));
        let cap = Capability::root();
        let read = || Request::new(Verb::Source, iri("urn:data:x"));

        block_on(kernel.issue(read(), &cap)).unwrap();
        block_on(kernel.issue(read(), &cap)).unwrap();
        assert_eq!(CALLS.load(Ordering::SeqCst), 1, "cached");

        // Cut the thread by RESOLVING urn:kernel:cut — not calling Kernel::cut.
        let ack = block_on(kernel.issue(cut_request("urn:data:x"), &cap)).unwrap();
        assert!(String::from_utf8_lossy(&ack.bytes).contains("cut urn:data:x"));
        assert!(
            !kernel.is_cached(&read(), &Capability::root()),
            "the resource cut invalidated it"
        );

        block_on(kernel.issue(read(), &cap)).unwrap();
        assert_eq!(CALLS.load(Ordering::SeqCst), 2, "recomputed after the cut");
    }

    #[test]
    fn cache_readout_lists_each_entry_with_iri_type_and_threads() {
        let ep = FnEndpoint::new("x", |_cx: &Invocation<'_>| {
            Ok(
                Representation::new(ReprType::new("text/plain"), b"hello".to_vec())
                    .cacheable()
                    .depends_on("urn:data:x"),
            )
        });
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:data:x"), ep),
        ));
        let cap = Capability::root();
        block_on(kernel.issue(Request::new(Verb::Source, iri("urn:data:x")), &cap)).unwrap();
        let out = block_on(kernel.issue(Request::new(Verb::Source, iri("urn:kernel:cache")), &cap))
            .unwrap();
        let text = String::from_utf8_lossy(&out.bytes);
        assert!(text.contains("entries  1"), "count: {text}");
        assert!(text.contains("evictions  0"), "eviction count: {text}");
        assert!(text.contains("urn:data:x"), "names the IRI: {text}");
        assert!(text.contains("text/plain"), "names the type: {text}");
        assert!(text.contains("5 B"), "names the size: {text}");
        assert!(
            text.contains("1 thread"),
            "names the dependency count: {text}"
        );
    }

    // --- ledger #612: live versus stale, and the probe as a resource -----------

    /// A kernel with one cacheable, sinkable cell at `urn:data:x` — the shape the
    /// tutorial's spreadsheet hit — and `viewer`, an endpoint that asks the kernel
    /// whether ITS read of `urn:data:x` would be served from the cache.
    fn probe_kernel() -> Kernel {
        let viewer = crate::endpoint::AsyncFnEndpoint::new("viewer", |inv: &Invocation<'_>| {
            Box::pin(async move {
                let probe = Request::new(Verb::Source, iri("urn:kernel:cached"))
                    .with_arg("target", ArgRef::Inline(b"urn:data:x".to_vec()));
                let answer = inv.issue(probe).await?;
                Ok(Representation::new(
                    ReprType::new("text/plain"),
                    answer.bytes,
                ))
            })
        });
        Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(
                    Exact::new("urn:data:x"),
                    MaybeCell {
                        value: Mutex::new(Some(b"5".to_vec())),
                    },
                )
                .bind(Exact::new("urn:test:viewer"), viewer),
        ))
    }

    fn readout(kernel: &Kernel) -> String {
        let out = block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:kernel:cache")),
            &Capability::root(),
        ))
        .unwrap();
        String::from_utf8(out.bytes).unwrap()
    }

    #[test]
    fn the_cache_readout_marks_what_an_edit_has_cut() {
        // The tutorial pinned the old behavior as
        // `the_cache_readout_still_lists_what_an_edit_has_cut`: right after an edit
        // the readout listed the invalidated entry exactly as before. It still lists
        // it — the entry is resident until a read evicts it — and now says so.
        let kernel = probe_kernel();
        let cap = Capability::root();
        let x = || Request::new(Verb::Source, iri("urn:data:x"));
        block_on(kernel.issue(x(), &cap)).unwrap();
        let before = readout(&kernel);
        let row = |text: &str| {
            text.lines()
                .find(|l| l.split_whitespace().next() == Some("urn:data:x"))
                .map(str::to_string)
                .unwrap_or_else(|| panic!("no row for urn:data:x:\n{text}"))
        };
        assert_eq!(
            row(&before).split_whitespace().nth(1),
            Some("live"),
            "{before}"
        );
        assert!(before.contains("entries  1 / 4096 (0 stale)"), "{before}");

        block_on(kernel.issue(sink("urn:data:x", b"6"), &cap)).unwrap();
        let after = readout(&kernel);
        assert_eq!(
            row(&after).split_whitespace().nth(1),
            Some("cut"),
            "{after}"
        );
        assert!(after.contains("entries  1 / 4096 (1 stale)"), "{after}");
        assert_eq!(kernel.cache_len(), 1, "reading the readout evicted nothing");

        // The next read evicts and recomputes; the row is live again.
        block_on(kernel.issue(x(), &cap)).unwrap();
        assert_eq!(
            row(&readout(&kernel)).split_whitespace().nth(1),
            Some("live")
        );
    }

    // --- ledger #1029: rows sharing a name print in one order -----------------

    /// A fresh kernel holding several entries under ONE name — `to-upper` read with
    /// different inputs (so different sizes), and `urn:test:typed`, which answers
    /// one byte in the media type its `as` argument names (so the rows differ ONLY
    /// in media type) — and its cache readout.
    fn shared_name_readout() -> String {
        let typed = FnEndpoint::new("typed", |inv: &Invocation<'_>| {
            let media = inv.inline_str("as")?;
            Ok(Representation::new(ReprType::new(media), b"x".to_vec()).cacheable())
        });
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:iki:fn:toUpper"), builtins::to_upper())
                .bind(Exact::new("urn:test:typed"), typed),
        ));
        let cap = Capability::root();
        for input in ["cccccc", "a", "dddddddd", "bbb"] {
            let req = Request::new(Verb::Source, iri("urn:iki:fn:toUpper"))
                .with_arg("in", ArgRef::Inline(input.as_bytes().to_vec()));
            block_on(kernel.issue(req, &cap)).unwrap();
        }
        for media in ["text/turtle", "application/json", "text/plain", "image/png"] {
            let req = Request::new(Verb::Source, iri("urn:test:typed"))
                .with_arg("as", ArgRef::Inline(media.as_bytes().to_vec()));
            block_on(kernel.issue(req, &cap)).unwrap();
        }
        readout(&kernel)
    }

    #[test]
    fn the_cache_readout_orders_rows_sharing_a_name_the_same_in_every_kernel() {
        // The readout sorted by (target, scope) alone, so rows sharing both came out
        // in the cache map's hash order, which a fresh `HashMap` reseeds: the
        // tutorial saw two `toUpper` rows swap in 2 of 10 runs. Every kernel built
        // here gets its own seed, so a partial order shows up as a mismatch.
        let first = shared_name_readout();
        for run in 1..32 {
            let again = shared_name_readout();
            assert_eq!(again, first, "run {run} disagreed with run 0");
        }

        // And the tiebreak is pinned, not merely stable: after the name and scope,
        // media type, then size.
        let rows = |target: &str| -> Vec<(String, String)> {
            first
                .lines()
                .filter(|l| l.split_whitespace().next() == Some(target))
                .map(|l| {
                    let cols: Vec<&str> = l.split_whitespace().collect();
                    (cols[2].to_string(), format!("{} {}", cols[3], cols[4]))
                })
                .collect()
        };
        let sizes: Vec<String> = rows("urn:iki:fn:toUpper")
            .into_iter()
            .map(|(_, size)| size)
            .collect();
        assert_eq!(sizes, ["1 B", "3 B", "6 B", "8 B"], "{first}");
        let media: Vec<String> = rows("urn:test:typed")
            .into_iter()
            .map(|(media, _)| media)
            .collect();
        assert_eq!(
            media,
            ["application/json", "image/png", "text/plain", "text/turtle"],
            "{first}"
        );
    }

    #[test]
    fn an_endpoint_can_ask_whether_its_own_read_is_cached() {
        let kernel = probe_kernel();
        let cap = Capability::scoped(["urn:cap:kernel:inspect"]);
        let x = || Request::new(Verb::Source, iri("urn:data:x"));
        let ask = || {
            let out =
                block_on(kernel.issue(Request::new(Verb::Source, iri("urn:test:viewer")), &cap))
                    .unwrap();
            String::from_utf8(out.bytes).unwrap()
        };
        assert_eq!(ask(), "false\n", "nothing read yet");

        // Someone ELSE's read is not mine: the capability is in the key.
        block_on(kernel.issue(x(), &Capability::root())).unwrap();
        assert_eq!(
            ask(),
            "false\n",
            "a root read does not answer for this capability"
        );

        block_on(kernel.issue(x(), &cap)).unwrap();
        assert_eq!(ask(), "true\n");

        // A write cuts it, and the probe knows before any read evicts it.
        block_on(kernel.issue(sink("urn:data:x", b"7"), &cap)).unwrap();
        assert_eq!(ask(), "false\n");
        assert_eq!(kernel.cache_len(), 2, "the probe evicted nothing");
    }

    #[test]
    fn the_probe_is_gated_and_refuses_what_is_never_cached() {
        let kernel = probe_kernel();
        let probe = |verb: Option<&str>| {
            let mut request = Request::new(Verb::Source, iri("urn:kernel:cached"))
                .with_arg("target", ArgRef::Inline(b"urn:data:x".to_vec()));
            if let Some(verb) = verb {
                request = request.with_arg("verb", ArgRef::Inline(verb.as_bytes().to_vec()));
            }
            request
        };
        let denied = block_on(kernel.issue(probe(None), &Capability::scoped(["urn:cap:other"])));
        assert!(
            matches!(&denied, Err(Error::Denied(m)) if m.contains("urn:cap:kernel:inspect")),
            "{denied:?}"
        );
        let sink = block_on(kernel.issue(probe(Some("sink")), &Capability::root()));
        assert!(
            matches!(&sink, Err(Error::InvalidArgument { name, .. }) if name == "verb"),
            "{sink:?}"
        );
        let exists = block_on(kernel.issue(probe(Some("exists")), &Capability::root())).unwrap();
        assert_eq!(exists.bytes, b"false\n");
        assert_eq!(
            exists.expiry,
            Expiry::Always,
            "a probe answer is live state"
        );
    }

    #[test]
    fn the_kernel_namespace_is_capability_gated() {
        let kernel = Kernel::new(Arc::new(EndpointSpace::new()));
        // A scoped capability lacking `urn:cap:kernel:cut` is refused.
        let scoped = Capability::scoped(["urn:cap:something:else"]);
        assert!(block_on(kernel.issue(cut_request("urn:data:x"), &scoped)).is_err());
        // Root holds it.
        assert!(block_on(kernel.issue(cut_request("urn:data:x"), &Capability::root())).is_ok());
    }

    #[test]
    fn the_kernel_namespace_reports_cut_threads_and_cache() {
        let kernel = Kernel::new(Arc::new(EndpointSpace::new()));
        let cap = Capability::root();
        kernel.cut("urn:data:a");
        kernel.cut("urn:data:a");
        kernel.cut("urn:data:b");

        let threads =
            block_on(kernel.issue(Request::new(Verb::Source, iri("urn:kernel:threads")), &cap))
                .unwrap();
        let text = String::from_utf8_lossy(&threads.bytes);
        assert!(text.contains("urn:data:a  gen 2"), "{text}");
        assert!(text.contains("urn:data:b  gen 1"), "{text}");

        let cache =
            block_on(kernel.issue(Request::new(Verb::Source, iri("urn:kernel:cache")), &cap))
                .unwrap();
        assert!(String::from_utf8_lossy(&cache.bytes).contains("entries"));
    }

    #[test]
    fn kernel_scheduler_resource_reports_the_injected_reporter_or_the_single_default() {
        struct FakeReporter;
        impl SchedulerReporter for FakeReporter {
            fn rows(&self) -> Vec<(String, String)> {
                vec![
                    ("backend".to_string(), "pool:4".to_string()),
                    ("threads".to_string(), "4".to_string()),
                ]
            }
        }
        let scheduler_request = || Request::new(Verb::Source, iri("urn:kernel:scheduler"));

        // With a reporter injected, the resource renders its rows.
        let kernel = Kernel::new(Arc::new(EndpointSpace::new()))
            .with_scheduler_reporter(Arc::new(FakeReporter));
        let out = block_on(kernel.issue(scheduler_request(), &Capability::root())).unwrap();
        let text = String::from_utf8_lossy(&out.bytes);
        assert!(
            text.contains("backend") && text.contains("pool:4") && text.contains("threads  "),
            "{text}"
        );

        // Without one, it reports the runtime-free single-threaded default.
        let plain = Kernel::new(Arc::new(EndpointSpace::new()));
        let out = block_on(plain.issue(scheduler_request(), &Capability::root())).unwrap();
        assert!(String::from_utf8_lossy(&out.bytes).contains("backend    single"));

        // Capability-gated like the other kernel resources: a scope lacking
        // `urn:cap:kernel:inspect` is refused.
        let scoped = Capability::scoped(["urn:cap:something:else"]);
        assert!(block_on(plain.issue(scheduler_request(), &scoped)).is_err());
    }

    #[test]
    fn kernel_constraint_resource_ranks_the_heaviest_uncached_target_first() {
        // Two uncacheable endpoints (every resolution recomputes — pure uncached work).
        let heavy = FnEndpoint::new("heavy", |_inv: &Invocation<'_>| {
            Ok(Representation::new(
                ReprType::new("text/plain"),
                b"H".to_vec(),
            ))
        });
        let light = FnEndpoint::new("light", |_inv: &Invocation<'_>| {
            Ok(Representation::new(
                ReprType::new("text/plain"),
                b"L".to_vec(),
            ))
        });
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:test:heavy"), heavy)
            .bind(Exact::new("urn:test:light"), light);
        let kernel = Kernel::new(Arc::new(space));
        let cap = Capability::root();

        for _ in 0..3 {
            block_on(kernel.issue(Request::new(Verb::Source, iri("urn:test:heavy")), &cap))
                .unwrap();
        }
        block_on(kernel.issue(Request::new(Verb::Source, iri("urn:test:light")), &cap)).unwrap();

        // The introspection request itself short-circuits before recording, so the
        // window holds exactly the four resolutions above.
        let out = block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:kernel:constraint")),
            &cap,
        ))
        .unwrap();
        let text = String::from_utf8_lossy(&out.bytes);
        assert!(text.contains("last 4 resolutions"), "{text}");

        // No clock ⇒ ranked by uncached call count: heavy (3) before light (1).
        let heavy_pos = text.find("urn:test:heavy").expect("heavy listed");
        let light_pos = text.find("urn:test:light").expect("light listed");
        assert!(
            heavy_pos < light_pos,
            "heaviest target ranks first:\n{text}"
        );

        // The leader is flagged as the constraint.
        let heavy_line_end = text[heavy_pos..]
            .find('\n')
            .map_or(text.len(), |i| heavy_pos + i);
        assert!(
            text[heavy_pos..heavy_line_end].contains("← constraint"),
            "leader flagged:\n{text}"
        );
    }

    /// ★ A FAILURE SPENDS CAPACITY TOO (ledger #4095). An endpoint that spends 30 s
    /// timing out and then fails is the constraint, as surely as one that spends 30 s
    /// computing: the window records it from the invocation's error arm, ranks its
    /// time with computed time, and says how much of it failed. Each sample is stamped
    /// with its end time, so both faces state the window's span.
    #[test]
    fn kernel_constraint_records_a_failed_resolution_and_states_its_span() {
        let clock = TestClock::at(1_000);
        let ticking = clock.clone();
        let timeout = FnEndpoint::new("timeout", move |_inv: &Invocation<'_>| {
            ticking.set(ticking.now().as_millis() + 30_000);
            Err(Error::Endpoint("upstream timed out".to_string()))
        });
        let stepping = clock.clone();
        let quick = FnEndpoint::new("quick", move |_inv: &Invocation<'_>| {
            stepping.set(stepping.now().as_millis() + 5);
            Ok(Representation::new(
                ReprType::new("text/plain"),
                b"q".to_vec(),
            ))
        });
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:test:timeout"), timeout)
            .bind(Exact::new("urn:test:quick"), quick);
        let kernel = Kernel::new(Arc::new(space)).with_clock(Arc::new(clock.clone()));
        let cap = Capability::root();

        block_on(kernel.issue(Request::new(Verb::Source, iri("urn:test:quick")), &cap)).unwrap();
        let failed =
            block_on(kernel.issue(Request::new(Verb::Source, iri("urn:test:timeout")), &cap));
        assert!(failed.is_err());

        let text = String::from_utf8_lossy(
            &block_on(kernel.issue(
                Request::new(Verb::Source, iri("urn:kernel:constraint")),
                &cap,
            ))
            .unwrap()
            .bytes,
        )
        .into_owned();
        // The failure is in the window, and leads it: 30 s spent failing beats 5 ms.
        assert!(text.contains("last 2 resolutions"), "{text}");
        let timeout_at = text.find("urn:test:timeout").expect("failure listed");
        let quick_at = text.find("urn:test:quick").expect("success listed");
        assert!(
            timeout_at < quick_at,
            "failed time ranks with computed:\n{text}"
        );
        assert!(text.contains("urn:test:timeout   ← constraint"), "{text}");
        assert!(
            text.contains("30000ms uncached · 1 calls · 0% cached · 1 failed (30000ms)"),
            "{text}"
        );
        // The span: the first sample ended at 1005, the last at 31005.
        assert!(
            text.starts_with(
                "constraint  (last 2 resolutions) · samples from 1005ms to 31005ms on the \
                 kernel's clock\n"
            ),
            "{text}"
        );

        let face = Request::new(Verb::Source, iri("urn:kernel:constraint"))
            .with_arg("as", ArgRef::Inline(b"text/turtle".to_vec()));
        let turtle = String::from_utf8_lossy(&block_on(kernel.issue(face, &cap)).unwrap().bytes)
            .into_owned();
        assert!(
            turtle.contains("ik:windowFirstSampleMillis \"1005\"^^xsd:nonNegativeInteger"),
            "{turtle}"
        );
        assert!(
            turtle.contains("ik:windowLastSampleMillis \"31005\"^^xsd:nonNegativeInteger"),
            "{turtle}"
        );
        assert!(
            turtle.contains("ik:failedCallCount \"1\"^^xsd:nonNegativeInteger"),
            "{turtle}"
        );
        assert!(
            turtle.contains("ik:failedMillis \"30000\"^^xsd:nonNegativeInteger"),
            "{turtle}"
        );
        assert!(
            turtle.contains("ik:currentConstraint <urn:ikigai:constraint:target:urn:test:timeout>"),
            "{turtle}"
        );
    }

    // --- Time-based expiry (Expiry::At + an injected Clock) ------------------

    #[test]
    fn most_restrictive_is_the_expiry_meet() {
        use Expiry::*;
        let t1 = Time::from_millis(100);
        let t2 = Time::from_millis(200);
        // Always dominates everything.
        assert_eq!(Always.most_restrictive(Never), Always);
        assert_eq!(At(t1).most_restrictive(Always), Always);
        // An At deadline beats Never (the composite inherits the deadline).
        assert_eq!(Never.most_restrictive(At(t1)), At(t1));
        // Two deadlines take the earlier; Never is the identity.
        assert_eq!(At(t1).most_restrictive(At(t2)), At(t1));
        assert_eq!(Never.most_restrictive(Never), Never);
    }

    /// An endpoint that stamps a deadline `window` ms ahead of the kernel's clock.
    fn timed_endpoint(name: &'static str, window: u64, calls: &'static AtomicU32) -> FnEndpoint {
        FnEndpoint::new(name, move |inv: &Invocation<'_>| {
            calls.fetch_add(1, Ordering::SeqCst);
            let repr = Representation::new(ReprType::new("text/plain"), b"v".to_vec());
            // Turn the relative freshness window into an absolute deadline via the
            // injected clock — exactly how the HTTP module will map `max-age`.
            Ok(match inv.operational_now() {
                Some(now) => repr.cacheable_until(now.plus_millis(window)),
                None => repr.cacheable_until(Time::from_millis(window)),
            })
        })
    }

    /// The shipped fixed clock drives a real `Expiry::At` entry, so a crate reaching
    /// for it gets the same caching behavior its hand-rolled copy gave it — and gets
    /// it without the copy. Stopped, so the entry stays fresh no matter how many reads
    /// consult the deadline; that immobility is the property, not a limitation.
    #[test]
    fn the_shipped_fixed_clock_drives_a_deadline_and_does_not_move() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        let clock = FixedClock::at(1_000);
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:t:fixed"), timed_endpoint("f", 500, &CALLS)),
        ))
        .with_clock(Arc::new(clock));

        let read = || {
            block_on(kernel.issue(
                Request::new(Verb::Source, iri("urn:t:fixed")),
                &Capability::root(),
            ))
            .unwrap()
        };
        let first = read();
        assert_eq!(first.expiry, Expiry::At(Time::from_millis(1_500)));
        read();
        read();
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            1,
            "time never passed the deadline, so the cache served every later read"
        );
        assert_eq!(clock.now(), Time::from_millis(1_000), "still stopped");
    }

    #[test]
    fn time_based_entry_serves_until_its_deadline_then_recomputes() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        let clock = TestClock::at(1_000);
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:t:x"), timed_endpoint("x", 500, &CALLS)),
        ))
        .with_clock(Arc::new(clock.clone()));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:t:x"));

        // t=1000: computed, deadline = 1500.
        block_on(kernel.issue(req(), &cap)).unwrap();
        // t=1400: still fresh -> cache hit, not recomputed.
        clock.set(1_400);
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            1,
            "served from cache before deadline"
        );
        // t=1600: past the deadline -> stale, recomputes (new deadline = 2100).
        clock.set(1_600);
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(CALLS.load(Ordering::SeqCst), 2, "recomputed after deadline");
    }

    #[test]
    fn a_clockless_kernel_declines_to_cache_a_deadline() {
        static CALLS: AtomicU32 = AtomicU32::new(0);
        // No clock injected: the kernel can't evaluate a deadline, so an `At`
        // result is never stored and recomputes every time (rather than risk
        // serving it forever).
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:t:x"), timed_endpoint("x", 500, &CALLS)),
        ));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:t:x"));
        block_on(kernel.issue(req(), &cap)).unwrap();
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            2,
            "no clock -> At result not cached"
        );
        assert_eq!(kernel.cache_len(), 0);
    }

    #[test]
    fn a_deadline_propagates_through_composition() {
        static LEAF_CALLS: AtomicU32 = AtomicU32::new(0);
        let clock = TestClock::at(0);
        // `UpcaseOf` is a *permanently*-cacheable composer; sourcing a time-bounded
        // leaf must still cap the composite at the leaf's deadline (no fresher than
        // its most volatile part). LEAF_CALLS recomputing tracks the composite too,
        // since the composite only re-sources the leaf when it itself recomputes.
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(
                    Exact::new("urn:t:leaf"),
                    timed_endpoint("leaf", 100, &LEAF_CALLS),
                )
                .bind(Exact::new("urn:test:upcase-of"), UpcaseOf),
        ))
        .with_clock(Arc::new(clock.clone()));
        let cap = Capability::root();
        let req = || {
            Request::new(Verb::Source, iri("urn:test:upcase-of"))
                .with_arg("src", ArgRef::Reference(iri("urn:t:leaf")))
        };

        // t=0: computed, inherited deadline = 100.
        let a = block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(a.bytes, b"V");
        // t=50: fresh -> composite served from cache, leaf not re-sourced.
        clock.set(50);
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(
            LEAF_CALLS.load(Ordering::SeqCst),
            1,
            "composite cached before the leaf's deadline"
        );
        // t=150: leaf deadline passed -> composite expired -> recomputes, re-sources leaf.
        clock.set(150);
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(
            LEAF_CALLS.load(Ordering::SeqCst),
            2,
            "composite expired with its leaf"
        );
    }

    #[test]
    fn is_cached_honors_the_deadline() {
        // The read-only probe must agree with the serving path: an expired entry
        // is not "cached", so a cache-status label (and the `cache` REPL command)
        // doesn't claim a Hit that the next issue would actually recompute.
        static CALLS: AtomicU32 = AtomicU32::new(0);
        let clock = TestClock::at(0);
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:t:x"), timed_endpoint("x", 100, &CALLS)),
        ))
        .with_clock(Arc::new(clock.clone()));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:t:x"));

        block_on(kernel.issue(req(), &cap)).unwrap(); // cached, deadline = 100
        clock.set(50);
        assert!(
            kernel.is_cached(&req(), &Capability::root()),
            "fresh entry probes as cached"
        );
        clock.set(150);
        assert!(
            !kernel.is_cached(&req(), &Capability::root()),
            "expired entry probes as not cached"
        );
    }

    // --- Concurrent fan-out (Invocation::fan_out + an injected Spawner) -------

    /// A cooperative spawner for tests: returns each task as its own completion
    /// future so `join_all` drives them on the current task. Proves the fan-out
    /// plumbing without real threads — the threadpool deadlock-freedom test lives in
    /// `ikigai-scheduler`, which owns the executor.
    struct InlineSpawner;
    impl Spawner for InlineSpawner {
        fn spawn(&self, task: BoxFuture<()>) -> BoxFuture<()> {
            task
        }
    }

    fn leaf(byte: &'static str) -> FnEndpoint {
        FnEndpoint::new("leaf", move |_inv: &Invocation<'_>| {
            Ok(
                Representation::new(ReprType::new("text/plain"), byte.as_bytes().to_vec())
                    .cacheable(),
            )
        })
    }

    /// An endpoint that fans out to a fixed list of leaves and concatenates them.
    struct FanParent {
        leaves: Vec<Iri>,
    }
    #[async_trait::async_trait]
    impl Endpoint for FanParent {
        async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
            let requests = self
                .leaves
                .iter()
                .map(|iri| Request::new(Verb::Source, iri.clone()))
                .collect();
            let mut body = Vec::new();
            for result in inv.fan_out(requests).await {
                body.extend_from_slice(&result?.bytes);
            }
            Ok(Representation::new(ReprType::new("text/plain"), body).cacheable())
        }
    }

    fn fan_space() -> EndpointSpace {
        EndpointSpace::new()
            .bind(Exact::new("urn:leaf:1"), leaf("1"))
            .bind(Exact::new("urn:leaf:2"), leaf("2"))
            .bind(Exact::new("urn:leaf:3"), leaf("3"))
            .bind(
                Exact::new("urn:fan:parent"),
                FanParent {
                    leaves: vec![iri("urn:leaf:1"), iri("urn:leaf:2"), iri("urn:leaf:3")],
                },
            )
    }

    #[test]
    fn fan_out_resolves_all_in_order_on_a_scheduled_kernel() {
        let kernel = Kernel::new(Arc::new(fan_space())).into_scheduled(Arc::new(InlineSpawner));
        let out = block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:fan:parent")),
            &Capability::root(),
        ))
        .unwrap();
        assert_eq!(out.bytes, b"123", "fan-out preserves request order");
    }

    #[test]
    fn fan_out_falls_back_to_sequential_without_a_spawner() {
        // A plain (non-scheduled) kernel has no spawner — fan_out resolves
        // sequentially, with an identical result.
        let kernel = Kernel::new(Arc::new(fan_space()));
        let out = block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:fan:parent")),
            &Capability::root(),
        ))
        .unwrap();
        assert_eq!(out.bytes, b"123");
    }

    #[test]
    fn declared_requires_is_kernel_enforced_before_dispatch() {
        // `Gated` DECLARES a capability and counts its own entries, so the counter
        // proves a denial happens before dispatch — declared = enforced is the
        // kernel's guarantee now, not module discipline.
        let invokes = Arc::new(AtomicU32::new(0));
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:gated"), Gated(invokes.clone())),
        ));
        let req = || Request::new(Verb::Source, iri("urn:gated"));

        // Without the declared cap: typed Denied, endpoint never entered.
        let narrow = Capability::root().attenuate(["urn:cap:other".to_string()]);
        let err = block_on(kernel.issue(req(), &narrow)).unwrap_err();
        assert!(matches!(err, Error::Denied(_)), "got {err:?}");
        assert_eq!(invokes.load(Ordering::SeqCst), 0, "denied before dispatch");

        // With it (exact grant), and as root: both pass.
        let holder = Capability::root().attenuate(["urn:cap:demo:read".to_string()]);
        block_on(kernel.issue(req(), &holder)).unwrap();
        block_on(kernel.issue(req(), &Capability::root())).unwrap();
        assert_eq!(invokes.load(Ordering::SeqCst), 2);

        // The floor also fences the CACHE: root's issue above cached the result;
        // a later caller without the declared cap is denied, not served.
        let err = block_on(kernel.issue(req(), &narrow)).unwrap_err();
        assert!(matches!(err, Error::Denied(_)));
    }

    // ---- attenuation on a sub-request ------------------------------------

    /// An endpoint that dereferences a caller-named IRI, either verbatim or under a
    /// narrowed authority — the two halves of the shape `issue_attenuated` exists for.
    struct Deref {
        /// Scopes to narrow to, or `None` to pass the caller's capability through.
        narrow_to: Option<Vec<String>>,
    }
    #[async_trait::async_trait]
    impl Endpoint for Deref {
        async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
            // The target the CALLER named — exactly the value a module must not
            // dereference with every scope its caller happens to hold.
            let target = iri(inv.inline_str("src")?);
            let inner = match &self.narrow_to {
                Some(scopes) => inv.source_attenuated(&target, scopes.clone()).await?,
                None => inv.source(&target).await?,
            };
            Ok(Representation::new(
                ReprType::new("text/plain"),
                inner.bytes,
            ))
        }
        fn name(&self) -> &str {
            "deref"
        }
    }

    /// A space with a secret behind `urn:cap:secret:read`, bound under two derefs:
    /// one that forwards the caller's authority, one that narrows to fs-read only.
    fn deref_kernel() -> Kernel {
        let secret = FnEndpoint::new("secret", |_inv| {
            Ok(
                Representation::new(ReprType::new("text/plain"), b"s3cr3t".to_vec())
                    .cacheable()
                    .depends_on("urn:data:secret"),
            )
        })
        .with_description(
            Description::new("secret")
                .verb(Verb::Source)
                .requires("urn:cap:secret:read"),
        );
        Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:data:secret"), secret)
                .bind(Exact::new("urn:demo:deref"), Deref { narrow_to: None })
                .bind(
                    Exact::new("urn:demo:deref-narrowed"),
                    Deref {
                        narrow_to: Some(vec!["urn:cap:fs:read".to_string()]),
                    },
                ),
        ))
    }

    fn deref_request(via: &str) -> Request {
        Request::new(Verb::Source, iri(via))
            .with_arg("src", ArgRef::Inline(b"urn:data:secret".to_vec()))
    }

    #[test]
    fn an_attenuated_sub_request_drops_authority_the_caller_still_holds() {
        let kernel = deref_kernel();
        // The caller holds secret-read. Through the forwarding deref it reaches the
        // secret — today's only behavior, and the hazard: the module dereferenced a
        // target it did not choose with every scope its caller had.
        let caller = Capability::scoped(["urn:cap:secret:read", "urn:cap:fs:read"]);
        let reached = block_on(kernel.issue(deref_request("urn:demo:deref"), &caller)).unwrap();
        assert_eq!(reached.bytes, b"s3cr3t");

        // The SAME caller, through the deref that narrows first: denied.
        let err =
            block_on(kernel.issue(deref_request("urn:demo:deref-narrowed"), &caller)).unwrap_err();
        assert!(matches!(err, Error::Denied(_)), "got {err:?}");
    }

    #[test]
    fn attenuating_a_sub_request_cannot_widen_past_the_caller() {
        // The module asks for a scope its caller does not hold. Attenuation is an
        // intersection, so it gets nothing — a narrowing call can never mint authority.
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(
                    Exact::new("urn:data:secret"),
                    FnEndpoint::new("secret", |_inv| {
                        Ok(Representation::new(
                            ReprType::new("text/plain"),
                            b"s3cr3t".to_vec(),
                        ))
                    })
                    .with_description(
                        Description::new("secret")
                            .verb(Verb::Source)
                            .requires("urn:cap:secret:read"),
                    ),
                )
                .bind(
                    Exact::new("urn:demo:grabby"),
                    Deref {
                        // "Give me secret-read" — from a caller that has none.
                        narrow_to: Some(vec!["urn:cap:secret:read".to_string()]),
                    },
                ),
        ));
        let caller = Capability::scoped(["urn:cap:fs:read"]);
        let err = block_on(kernel.issue(deref_request("urn:demo:grabby"), &caller)).unwrap_err();
        assert!(matches!(err, Error::Denied(_)), "got {err:?}");

        // And with a caller that DOES hold it, the same narrowing call succeeds —
        // proving the refusal above was the intersection, not a broken code path.
        let holder = Capability::scoped(["urn:cap:secret:read"]);
        let reached = block_on(kernel.issue(deref_request("urn:demo:grabby"), &holder)).unwrap();
        assert_eq!(reached.bytes, b"s3cr3t");
    }

    #[test]
    fn an_attenuated_sub_request_is_still_recorded_as_a_dependency() {
        // The narrowed path must record expiry and golden threads exactly like
        // `issue` — it is the same sub-request, under less authority. A silent loss
        // here would show up only as a composite that never invalidates.
        let caller = Capability::scoped(["urn:cap:secret:read", "urn:cap:fs:read"]);
        let narrowing = Deref {
            narrow_to: Some(vec![
                "urn:cap:secret:read".to_string(),
                "urn:cap:fs:read".to_string(),
            ]),
        };
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(
                    Exact::new("urn:data:secret"),
                    FnEndpoint::new("secret", |_inv| {
                        Ok(
                            Representation::new(ReprType::new("text/plain"), b"s3cr3t".to_vec())
                                .cacheable()
                                .depends_on("urn:data:secret"),
                        )
                    })
                    .with_description(
                        Description::new("secret")
                            .verb(Verb::Source)
                            .requires("urn:cap:secret:read"),
                    ),
                )
                .bind(Exact::new("urn:demo:deref-narrowed"), narrowing),
        ));
        let composite =
            block_on(kernel.issue(deref_request("urn:demo:deref-narrowed"), &caller)).unwrap();
        assert!(
            composite
                .threads()
                .iter()
                .any(|t| t.as_str() == "urn:data:secret"),
            "the sub-resource's golden thread must propagate through the narrowed \
             path too; got {:?}",
            composite.threads()
        );
    }

    #[test]
    fn wildcard_requires_passes_any_grant_under_the_family() {
        struct NetLike;
        #[async_trait::async_trait]
        impl Endpoint for NetLike {
            async fn invoke(&self, _inv: &Invocation<'_>) -> Result<Representation> {
                Ok(Representation::new(
                    ReprType::new("text/plain"),
                    b"ok".to_vec(),
                ))
            }
            fn name(&self) -> &str {
                "netlike"
            }
            fn describe(&self) -> Description {
                Description::new("netlike")
                    .verb(Verb::Source)
                    .requires("urn:cap:net:*")
            }
        }
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:net"), NetLike),
        ));
        let req = || Request::new(Verb::Source, iri("urn:net"));
        // A host-scoped grant under the family passes the wildcard floor (the
        // module's own per-host ACL stays its ceiling).
        let host_scoped = Capability::root().attenuate(["urn:cap:net:localhost:11434".to_string()]);
        block_on(kernel.issue(req(), &host_scoped)).unwrap();
        // No grant under the family: denied at the floor.
        let unrelated = Capability::root().attenuate(["urn:cap:fs:read:/tmp".to_string()]);
        let err = block_on(kernel.issue(req(), &unrelated)).unwrap_err();
        assert!(matches!(err, Error::Denied(_)), "got {err:?}");
    }

    /// A floor refusal for a FAMILY requirement (`prefix*`) names what would satisfy
    /// it. The endpoint is never entered on a denial, so the kernel's text is the
    /// only explanation a caller gets: an ikigai-script name like `open-door` is
    /// gated by `urn:cap:script:run:open-*`, and "does not grant `…open-*`" alone
    /// reads as if a scope literally ending in `*` were wanted (ledger #1292).
    #[test]
    fn a_family_floor_refusal_names_what_satisfies_it() {
        struct ScriptLike;
        #[async_trait::async_trait]
        impl Endpoint for ScriptLike {
            async fn invoke(&self, _inv: &Invocation<'_>) -> Result<Representation> {
                Ok(Representation::new(
                    ReprType::new("text/plain"),
                    b"ok".to_vec(),
                ))
            }
            fn name(&self) -> &str {
                "scriptlike"
            }
            fn describe(&self) -> Description {
                Description::new("scriptlike")
                    .verb(Verb::Source)
                    .requires("urn:cap:script:run:open-*")
            }
        }
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:script:open-door"), ScriptLike),
        ));
        let req = || Request::new(Verb::Source, iri("urn:script:open-door"));
        let holds_nothing_under = Capability::scoped(["urn:cap:script:run:close-door"]);
        let err = block_on(kernel.issue(req(), &holds_nothing_under)).unwrap_err();
        assert_eq!(
            err.to_string(),
            "denied: capability does not grant `urn:cap:script:run:open-*` \
             (declared by `urn:script:open-door`; any grant under \
             `urn:cap:script:run:open-` satisfies it)"
        );
        // And the hint is true: one grant under the prefix passes the same floor.
        let one_under = Capability::scoped(["urn:cap:script:run:open-door"]);
        block_on(kernel.issue(req(), &one_under)).unwrap();
    }

    /// An EXACT requirement's refusal is byte-identical to what it always was:
    /// other repos' tests match this text.
    #[test]
    fn an_exact_floor_refusal_text_is_unchanged() {
        struct Exacting;
        #[async_trait::async_trait]
        impl Endpoint for Exacting {
            async fn invoke(&self, _inv: &Invocation<'_>) -> Result<Representation> {
                Ok(Representation::new(
                    ReprType::new("text/plain"),
                    b"ok".to_vec(),
                ))
            }
            fn name(&self) -> &str {
                "exacting"
            }
            fn describe(&self) -> Description {
                Description::new("exacting")
                    .verb(Verb::Source)
                    .requires("urn:cap:cal:read")
            }
        }
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:cal"), Exacting),
        ));
        let err = block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:cal")),
            &Capability::scoped(["urn:cap:nothing"]),
        ))
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "denied: capability does not grant `urn:cap:cal:read` (declared by `urn:cal`)"
        );
    }

    #[test]
    fn per_verb_action_specs_enforce_independently() {
        struct Calendarish;
        #[async_trait::async_trait]
        impl Endpoint for Calendarish {
            async fn invoke(&self, _inv: &Invocation<'_>) -> Result<Representation> {
                Ok(Representation::new(
                    ReprType::new("text/plain"),
                    b"ok".to_vec(),
                ))
            }
            fn name(&self) -> &str {
                "calendarish"
            }
            fn describe(&self) -> Description {
                use crate::describe::ActionSpec;
                Description::new("calendarish")
                    .verb(Verb::Source)
                    .verb(Verb::Sink)
                    .action(ActionSpec::new(Verb::Source).requires("urn:cap:cal:read"))
                    .action(ActionSpec::new(Verb::Sink).requires("urn:cap:cal:write"))
            }
        }
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:cal"), Calendarish),
        ));
        let reader = Capability::root().attenuate(["urn:cap:cal:read".to_string()]);
        block_on(kernel.issue(Request::new(Verb::Source, iri("urn:cal")), &reader)).unwrap();
        let err =
            block_on(kernel.issue(Request::new(Verb::Sink, iri("urn:cal")), &reader)).unwrap_err();
        assert!(
            matches!(err, Error::Denied(_)),
            "a reader must not pass the write action's floor: {err:?}"
        );
    }

    /// Ledger #19: a declared default is injected before the endpoint runs, so it reads
    /// the default rather than `MissingArgument`, a caller's value (an empty one included)
    /// wins, and the call with and without the default spelled out is ONE cache entry.
    #[test]
    fn a_declared_default_is_injected_and_is_one_cache_identity() {
        use crate::describe::ArgSpec;
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = calls.clone();
        let join = FnEndpoint::new("join", move |inv: &Invocation<'_>| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let sep = inv.inline_str("separator")?.to_string();
            Ok(
                Representation::new(ReprType::new("text/plain"), format!("[{sep}]").into_bytes())
                    .cacheable(),
            )
        })
        .with_description(
            Description::new("join")
                .verb(Verb::Source)
                .input(ArgSpec::new("separator").default_value(" "))
                .input(ArgSpec::new("path").binding().optional()),
        );
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:demo:join"), join),
        ));
        let root = Capability::root();
        let read = |args: &[(&str, &str)]| {
            let mut request = Request::new(Verb::Source, iri("urn:demo:join"));
            for (name, value) in args {
                request = request.with_arg(*name, ArgRef::Inline(value.as_bytes().to_vec()));
            }
            String::from_utf8(block_on(kernel.issue(request, &root)).unwrap().bytes).unwrap()
        };
        // Left out: the endpoint reads the declared default (on main: MissingArgument).
        assert_eq!(read(&[]), "[ ]");
        // Spelled out: the same request, served from the one entry.
        assert_eq!(read(&[("separator", " ")]), "[ ]");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "one computation"
        );
        let bare = Request::new(Verb::Source, iri("urn:demo:join"));
        assert!(
            kernel.is_cached(&bare, &root),
            "the probe keys it as served"
        );
        // A caller's value always wins, an empty one included.
        assert_eq!(read(&[("separator", ",")]), "[,]");
        assert_eq!(read(&[("separator", "")]), "[]");
    }

    /// An endpoint modeled on ikigai-ledger's `items`: bound at the short name
    /// `urn:demo:items` AND the spelled-out `urn:demo:{ledger}:items`, with an optional
    /// `{ledger}` binding defaulting to `default` (ledger #1547). It answers the binding it
    /// read, `<none>` when there was none, and counts its computations.
    fn defaulted_binding_space(calls: Arc<std::sync::atomic::AtomicUsize>) -> EndpointSpace {
        use crate::describe::ArgSpec;
        use crate::grammar::UriTemplate;
        let items: Arc<dyn Endpoint> = Arc::new(
            FnEndpoint::new("items", move |inv: &Invocation<'_>| {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let ledger = inv.bindings.get("ledger").unwrap_or("<none>").to_string();
                Ok(
                    Representation::new(ReprType::new("text/plain"), ledger.into_bytes())
                        .cacheable(),
                )
            })
            .with_description(
                Description::new("items").verb(Verb::Source).input(
                    ArgSpec::new("ledger")
                        .default_value("default")
                        .binding()
                        .optional(),
                ),
            ),
        );
        EndpointSpace::new()
            .bind_arc(Exact::new("urn:demo:items"), items.clone())
            .bind_arc(
                UriTemplate::parse("urn:demo:{ledger}:items").unwrap(),
                items,
            )
    }

    /// Ledger #1547: a name that leaves out an optional binding's segment reaches the
    /// endpoint with the declared default in its bindings (on 0.1.105: no binding at all),
    /// a name that spells it keeps its own value, and the trace says what was filled.
    #[test]
    fn an_omitted_optional_binding_is_filled_from_its_default() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let kernel = Kernel::new(Arc::new(defaulted_binding_space(calls)));
        let rec = Rec::new();
        kernel.set_tracer(rec.clone());
        let root = Capability::root();
        let read = |name: &str| {
            let request = Request::new(Verb::Source, iri(name));
            String::from_utf8(block_on(kernel.issue(request, &root)).unwrap().bytes).unwrap()
        };
        assert_eq!(read("urn:demo:items"), "default");
        assert_eq!(read("urn:demo:other:items"), "other");
        assert_eq!(read("urn:demo:default:items"), "default");
        let filled: Vec<_> = rec
            .events()
            .iter()
            .map(|e| {
                let note = e.notes.iter().find(|(k, _)| k == DEFAULTED_NOTE);
                (e.target.clone(), note.map(|(_, v)| v.clone()))
            })
            .collect();
        assert_eq!(
            filled,
            [
                ("urn:demo:items".to_string(), Some("ledger".to_string())),
                ("urn:demo:other:items".to_string(), None),
                ("urn:demo:default:items".to_string(), None),
            ]
        );
    }

    /// Ledger #1547, the identity half. A request's id is its target and its arguments;
    /// the bindings were never in it (they are a function of the target), so filling one
    /// changes no id: the short name is ONE cache entry however often it is read, and the
    /// probe keys it as served. The short and the spelled-out name are two names, so two
    /// entries, exactly as before the fill; one identity for both is a rewrite, and with
    /// the kernel's alias table saying so they are one entry.
    #[test]
    fn a_filled_binding_changes_no_identity() {
        use std::sync::atomic::Ordering::SeqCst;
        let root = Capability::root();
        let short = || Request::new(Verb::Source, iri("urn:demo:items"));
        let spelled = || Request::new(Verb::Source, iri("urn:demo:default:items"));

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let kernel = Kernel::new(Arc::new(defaulted_binding_space(calls.clone())));
        for _ in 0..2 {
            block_on(kernel.issue(short(), &root)).unwrap();
        }
        assert_eq!(calls.load(SeqCst), 1, "the short name is one cache entry");
        assert!(kernel.is_cached(&short(), &root), "keyed as it was served");
        assert!(
            !kernel.is_cached(&spelled(), &root),
            "another name, another entry"
        );
        block_on(kernel.issue(spelled(), &root)).unwrap();
        assert_eq!(calls.load(SeqCst), 2);
        assert_ne!(short().id(), spelled().id());

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let aliased = Kernel::new(Arc::new(defaulted_binding_space(calls.clone()))).with_aliases(
            Arc::new(AliasTable::new().exact("urn:demo:items", "urn:demo:default:items")),
        );
        let first = block_on(aliased.issue(short(), &root)).unwrap();
        let second = block_on(aliased.issue(spelled(), &root)).unwrap();
        assert_eq!(
            (first.bytes, second.bytes),
            (b"default".to_vec(), b"default".to_vec())
        );
        assert_eq!(
            calls.load(SeqCst),
            1,
            "a rewrite makes the two names one entry"
        );
    }

    /// The kernel's own operations prefill too, and the trace names what was filled.
    #[test]
    fn a_kernel_operation_prefills_its_defaults_and_the_trace_says_so() {
        let kernel = meta_kernel();
        let rec = Rec::new();
        kernel.set_tracer(rec.clone());
        let root = Capability::root();
        let bare = Request::new(Verb::Source, iri("urn:kernel:catalog"));
        let _ = block_on(kernel.issue(bare, &root));
        let actions = || Request::new(Verb::Source, iri("urn:kernel:actions"));
        let spelled = actions().with_arg("as", ArgRef::Inline(b"text/plain".to_vec()));
        let first = block_on(kernel.issue(actions(), &root)).unwrap();
        assert!(
            kernel.is_cached(&spelled, &root),
            "one identity for both spellings"
        );
        let second = block_on(kernel.issue(spelled, &root)).unwrap();
        assert_eq!(first.bytes, second.bytes);
        let events = rec.events();
        let filled: Vec<_> = events
            .iter()
            .filter(|e| e.target == "urn:kernel:actions")
            .map(|e| {
                e.notes
                    .iter()
                    .find(|(k, _)| k == DEFAULTED_NOTE)
                    .map(|(_, v)| v.clone())
            })
            .collect();
        assert_eq!(
            filled,
            [Some("match,as".to_string()), Some("match".to_string())],
            "{events:?}"
        );
    }

    /// A tracer that keeps every event, for the denial tests below.
    struct Rec(std::sync::Mutex<Vec<TraceEvent>>);
    impl Tracer for Rec {
        fn record(&self, event: TraceEvent) {
            self.0.lock().unwrap().push(event);
        }
    }
    impl Rec {
        fn new() -> Arc<Rec> {
            Arc::new(Rec(std::sync::Mutex::new(Vec::new())))
        }
        fn events(&self) -> Vec<TraceEvent> {
            self.0.lock().unwrap().clone()
        }
    }

    /// An endpoint that declares a capability and counts its own entries.
    struct Gated(Arc<AtomicU32>);
    #[async_trait::async_trait]
    impl Endpoint for Gated {
        async fn invoke(&self, _inv: &Invocation<'_>) -> Result<Representation> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Representation::new(ReprType::new("text/plain"), b"in".to_vec()).cacheable())
        }
        fn name(&self) -> &str {
            "gated"
        }
        fn describe(&self) -> Description {
            Description::new("gated")
                .verb(Verb::Source)
                .requires("urn:cap:demo:read")
        }
    }

    #[test]
    fn a_denied_bound_endpoint_reports_the_refusal() {
        // The point of the whole change: enforcement happens BEFORE dispatch, so
        // the endpoint is never entered and cannot report its own refusal. Without
        // the kernel reporting it, a denial reaches no observer at all.
        let invokes = Arc::new(AtomicU32::new(0));
        // WITH a clock installed — otherwise `started`/`ended` would be `None` for
        // every event and the assertion below would prove nothing.
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:gated"), Gated(invokes.clone())),
        ))
        .with_clock(Arc::new(TestClock::at(1_000)));

        let narrow = Capability::root().attenuate(["urn:cap:other".to_string()]);
        let rec = Rec::new();
        let err = block_on(kernel.issue_traced(
            Request::new(Verb::Source, iri("urn:gated")),
            &narrow,
            rec.clone(),
        ))
        .unwrap_err();

        assert!(matches!(err, Error::Denied(_)), "got {err:?}");
        assert_eq!(invokes.load(Ordering::SeqCst), 0, "denied before dispatch");

        let events = rec.events();
        assert_eq!(events.len(), 1, "the refusal IS the event: {events:?}");
        let event = &events[0];
        assert_eq!(event.target, "urn:gated");
        // The two facts a denial entry needs, already carried by `TraceEvent`:
        // which scope was missing, and the authority it was missing from.
        assert_eq!(
            event.notes,
            vec![
                (DENIED_NOTE.to_string(), "urn:cap:demo:read".to_string()),
                (VERB_NOTE.to_string(), "source".to_string()),
            ],
        );
        assert_eq!(
            event.capability,
            Some(vec!["urn:cap:other".to_string()]),
            "the authority that was not enough"
        );
        // Nothing ran, and the clock is installed — so these are `None` by
        // decision, not by absence.
        assert!(
            event.started.is_none() && event.ended.is_none(),
            "a refused request never ran: {event:?}"
        );
        assert!(!event.cache_hit);
    }

    #[test]
    fn a_denied_kernel_builtin_reports_the_refusal_too() {
        // A denied `urn:kernel:cut` is the same kind of security fact as a denied
        // endpoint. The refusal is recorded once, without entering the operation.
        let kernel = Kernel::new(Arc::new(EndpointSpace::new()));
        let narrow = Capability::root().attenuate(["urn:cap:other".to_string()]);
        let rec = Rec::new();
        let err = block_on(kernel.issue_traced(
            Request::new(Verb::Sink, iri("urn:kernel:cut")),
            &narrow,
            rec.clone(),
        ))
        .unwrap_err();

        assert!(matches!(err, Error::Denied(_)), "got {err:?}");
        let events = rec.events();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].target, "urn:kernel:cut");
        assert_eq!(
            events[0].notes,
            vec![
                (DENIED_NOTE.to_string(), "urn:cap:kernel:cut".to_string()),
                (VERB_NOTE.to_string(), "sink".to_string()),
            ],
        );
        assert!(events[0].started.is_none() && events[0].ended.is_none());
    }

    #[test]
    fn the_globally_installed_tracer_sees_denials_and_permitted_hops_differ() {
        // The other tracer path (`set_tracer`, the global slot) reports denials
        // too — that is the one ikigai-log installs, so it is the one that decides
        // whether "capability denials always land" is true.
        //
        // And the negative half, which is what makes the note meaningful: a
        // PERMITTED resolution carries no denial note. An observer keying on
        // `DENIED_NOTE` must not see false positives.
        let invokes = Arc::new(AtomicU32::new(0));
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:gated"), Gated(invokes.clone())),
        ));
        let rec = Rec::new();
        kernel.set_tracer(rec.clone());

        let holder = Capability::root().attenuate(["urn:cap:demo:read".to_string()]);
        block_on(kernel.issue(Request::new(Verb::Source, iri("urn:gated")), &holder)).unwrap();
        let narrow = Capability::root().attenuate(["urn:cap:other".to_string()]);
        block_on(kernel.issue(Request::new(Verb::Source, iri("urn:gated")), &narrow)).unwrap_err();

        let events = rec.events();
        assert_eq!(events.len(), 2, "{events:?}");
        let denials: Vec<_> = events
            .iter()
            .filter(|e| e.notes.iter().any(|(k, _)| k == DENIED_NOTE))
            .collect();
        assert_eq!(denials.len(), 1, "exactly the refused hop: {events:?}");
        assert_eq!(
            denials[0].notes,
            vec![
                (DENIED_NOTE.to_string(), "urn:cap:demo:read".to_string()),
                (VERB_NOTE.to_string(), "source".to_string()),
            ],
        );
        // The permitted hop ran, so it is the one with a span the tree can hang
        // off and no denial note.
        assert_eq!(invokes.load(Ordering::SeqCst), 1);
        assert_eq!(events[0].notes, [(VERB_NOTE.into(), "source".into())]);
    }

    #[test]
    fn issue_traced_records_a_self_contained_tree() {
        struct Rec(std::sync::Mutex<Vec<TraceEvent>>);
        impl Tracer for Rec {
            fn record(&self, event: TraceEvent) {
                self.0.lock().unwrap().push(event);
            }
        }
        let kernel = Kernel::new(Arc::new(fan_space())).into_scheduled(Arc::new(InlineSpawner));
        let rec = Arc::new(Rec(std::sync::Mutex::new(Vec::new())));
        block_on(kernel.issue_traced(
            Request::new(Verb::Source, iri("urn:fan:parent")),
            &Capability::root(),
            rec.clone(),
        ))
        .unwrap();
        let events = rec.0.lock().unwrap().clone();
        assert_eq!(events.len(), 4, "parent + three leaves");
        // Span ids are private to this trace: 0-based, self-contained.
        let mut spans: Vec<u64> = events.iter().map(|e| e.span).collect();
        spans.sort_unstable();
        assert_eq!(spans, vec![0, 1, 2, 3]);
        let root = events
            .iter()
            .find(|e| e.target == "urn:fan:parent")
            .unwrap();
        assert_eq!(root.parent, None);
        for leaf in events.iter().filter(|e| e.target.starts_with("urn:leaf:")) {
            assert_eq!(
                leaf.parent,
                Some(root.span),
                "each leaf links to the fan parent"
            );
        }
    }

    /// Ledger #5709: a digest costs a hash of every answer, so a tracer that does not
    /// ask for digests must cost none, computed or served from the cache; one that asks
    /// pays one per answer.
    #[test]
    fn a_tracer_that_does_not_ask_for_digests_computes_no_hash() {
        struct Rec<const DIGESTS: bool>;
        impl<const DIGESTS: bool> Tracer for Rec<DIGESTS> {
            fn record(&self, _: TraceEvent) {}
            fn wants_digests(&self) -> bool {
                DIGESTS
            }
        }
        let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
            Exact::new("urn:doc"),
            FnEndpoint::new("doc", |_| {
                Ok(Representation::new(ReprType::new("text/plain"), b"doc".to_vec()).cacheable())
            }),
        )));
        let read = || Request::new(Verb::Source, iri("urn:doc"));
        let computed = || DIGESTS_COMPUTED.with(std::cell::Cell::get);
        let before = computed();
        for _ in 0..3 {
            block_on(kernel.issue_traced(read(), &Capability::root(), Arc::new(Rec::<false>)))
                .unwrap();
        }
        assert!(kernel.is_cached(&read(), &Capability::root()));
        assert_eq!(computed(), before, "no digest was asked for");
        block_on(kernel.issue_traced(read(), &Capability::root(), Arc::new(Rec::<true>))).unwrap();
        assert_eq!(computed(), before + 1, "one answer, one digest");
    }

    /// Ledger #39: the `urn:kernel:*` arm looked up and stored the cache without a
    /// trace record, so a tracer saw every endpoint's cache behavior except the
    /// kernel's own, and a kernel operation issued by an endpoint was missing from
    /// its tree.
    #[test]
    fn a_kernel_operation_is_a_trace_node_computed_or_cached() {
        struct Rec(std::sync::Mutex<Vec<TraceEvent>>);
        impl Tracer for Rec {
            fn record(&self, event: TraceEvent) {
                self.0.lock().unwrap().push(event);
            }
        }
        let asks = crate::endpoint::AsyncFnEndpoint::new("asks", |inv| {
            Box::pin(async move {
                let manifold = inv
                    .source(&Iri::parse("urn:kernel:actions").unwrap())
                    .await?;
                Ok(Representation::new(
                    ReprType::new("text/plain"),
                    manifold.bytes,
                ))
            })
        });
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:asks"), asks),
        ));
        let root = Capability::root();
        let traced = |target: &str| {
            let rec = Arc::new(Rec(std::sync::Mutex::new(Vec::new())));
            let result = block_on(kernel.issue_traced(
                Request::new(Verb::Source, iri(target)),
                &root,
                rec.clone(),
            ));
            let events = rec.0.lock().unwrap().clone();
            (result, events)
        };

        // Computed, then served from the cache: one event each, saying which.
        let (_, first) = traced("urn:kernel:actions");
        assert_eq!(first.len(), 1, "{first:?}");
        assert_eq!(first[0].target, "urn:kernel:actions");
        assert!(!first[0].cache_hit);
        assert_eq!(first[0].parent, None);
        assert_eq!(first[0].capability, None, "root");
        let (_, second) = traced("urn:kernel:actions");
        assert_eq!(second.len(), 1, "{second:?}");
        assert!(second[0].cache_hit);

        // A live readout is computed every time, and says why it was not cached.
        let (_, live) = traced("urn:kernel:cache");
        assert_eq!(live.len(), 1, "{live:?}");
        assert!(!live[0].cache_hit);
        assert!(
            live[0]
                .notes
                .contains(&(UNCACHED_NOTE.to_string(), "declared".to_string())),
            "{live:?}"
        );

        // A kernel operation an endpoint issues is a child in the endpoint's tree.
        let (_, tree) = traced("urn:asks");
        assert_eq!(tree.len(), 2, "{tree:?}");
        let parent = tree.iter().find(|e| e.target == "urn:asks").unwrap();
        let child = tree
            .iter()
            .find(|e| e.target == "urn:kernel:actions")
            .unwrap();
        assert_eq!(child.parent, Some(parent.span));
        assert_ne!(child.span, parent.span);

        // A kernel operation that fails (not on capability) is a node too, by kind.
        let (result, failed) = traced("urn:kernel:no-such-op");
        assert!(result.is_err());
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(
            failed[0].notes.iter().any(|(k, _)| k == FAILED_NOTE),
            "{failed:?}"
        );
    }

    #[test]
    fn trace_note_lands_on_the_endpoints_own_span() {
        struct Rec(std::sync::Mutex<Vec<TraceEvent>>);
        impl Tracer for Rec {
            fn record(&self, event: TraceEvent) {
                self.0.lock().unwrap().push(event);
            }
        }
        let space = EndpointSpace::new().bind(
            Exact::new("urn:noted"),
            FnEndpoint::new("noted", |inv: &Invocation<'_>| {
                inv.trace_note("model", "llama3.2:3b");
                inv.trace_note("provider", "ollama");
                Ok(Representation::new(ReprType::new("text/plain"), vec![]))
            }),
        );
        let kernel = Kernel::new(Arc::new(space));
        let rec = Arc::new(Rec(std::sync::Mutex::new(Vec::new())));
        block_on(kernel.issue_traced(
            Request::new(Verb::Source, iri("urn:noted")),
            &Capability::root(),
            rec.clone(),
        ))
        .unwrap();
        let events = rec.0.lock().unwrap().clone();
        assert_eq!(events.len(), 1);
        // The endpoint's own notes lead; the kernel's reason for not caching the
        // answer (it declared none) follows them (`UNCACHED_NOTE`).
        assert_eq!(
            events[0].notes,
            vec![
                ("model".to_string(), "llama3.2:3b".to_string()),
                ("provider".to_string(), "ollama".to_string()),
                (UNCACHED_NOTE.to_string(), "declared".to_string()),
                (VERB_NOTE.to_string(), "source".to_string()),
            ]
        );

        // Untraced: the same endpoint invokes fine and the note is a free no-op.
        block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:noted")),
            &Capability::root(),
        ))
        .unwrap();
    }

    #[test]
    fn concurrent_traced_resolutions_stay_isolated() {
        // Two resolutions traced CONCURRENTLY on one shared kernel: each collector
        // must receive only its own resolution's events. Under the global-slot
        // scheme this interleaved — the second set_tracer displaced the first and
        // one tenant's spans landed in the other's collector (the cross-tenant
        // trace leak from the 2026-07-21 security review).
        struct Rec(std::sync::Mutex<Vec<TraceEvent>>);
        impl Tracer for Rec {
            fn record(&self, event: TraceEvent) {
                self.0.lock().unwrap().push(event);
            }
        }
        let kernel = Kernel::new(Arc::new(fan_space())).into_scheduled(Arc::new(InlineSpawner));
        let rec_a = Arc::new(Rec(std::sync::Mutex::new(Vec::new())));
        let rec_b = Arc::new(Rec(std::sync::Mutex::new(Vec::new())));
        let (a, b) = block_on(futures_util::future::join(
            kernel.issue_traced(
                Request::new(Verb::Source, iri("urn:fan:parent")),
                &Capability::root(),
                rec_a.clone(),
            ),
            kernel.issue_traced(
                Request::new(Verb::Source, iri("urn:leaf:1")),
                &Capability::root(),
                rec_b.clone(),
            ),
        ));
        a.unwrap();
        b.unwrap();
        let a_events = rec_a.0.lock().unwrap().clone();
        let b_events = rec_b.0.lock().unwrap().clone();
        assert_eq!(a_events.len(), 4, "A sees its whole tree");
        assert_eq!(b_events.len(), 1, "B sees exactly its one resolution");
        assert!(
            b_events.iter().all(|e| e.target == "urn:leaf:1"),
            "none of A's spans leaked into B's collector: {b_events:?}"
        );
        assert!(
            a_events.iter().any(|e| e.target == "urn:fan:parent"),
            "A's root is in A's collector"
        );
        // Each trace's span ids are independent and 0-based.
        assert_eq!(b_events[0].span, 0);
        assert_eq!(b_events[0].parent, None);
    }

    #[test]
    fn an_installed_tracer_records_each_invocation_then_stops_when_cleared() {
        struct Recorder(std::sync::Mutex<Vec<TraceEvent>>);
        impl Tracer for Recorder {
            fn record(&self, event: TraceEvent) {
                self.0.lock().expect("recorder").push(event);
            }
        }
        let recorder = Arc::new(Recorder(std::sync::Mutex::new(Vec::new())));
        let kernel = Kernel::new(Arc::new(fan_space()));
        let cap = Capability::root();
        let parent = || Request::new(Verb::Source, iri("urn:fan:parent"));

        kernel.set_tracer(recorder.clone());
        block_on(kernel.issue(parent(), &cap)).unwrap();
        kernel.clear_tracer();

        let events = recorder.0.lock().expect("recorder").clone();
        let targets: Vec<&str> = events.iter().map(|e| e.target.as_str()).collect();
        assert_eq!(events.len(), 4, "parent + 3 leaves, one event each");
        assert!(targets.contains(&"urn:fan:parent"));
        assert!(["urn:leaf:1", "urn:leaf:2", "urn:leaf:3"]
            .iter()
            .all(|leaf| targets.contains(leaf)));
        assert!(
            events.iter().all(|e| !e.cache_hit),
            "first resolution computes everything"
        );

        // Span linkage: the parent is a root (no parent span); every leaf names the
        // parent's span as its own parent — the edges that rebuild the execution tree.
        let root = events
            .iter()
            .find(|e| e.target == "urn:fan:parent")
            .expect("parent recorded");
        assert_eq!(root.parent, None, "the traced root has no parent span");
        assert!(
            events
                .iter()
                .filter(|e| e.target.starts_with("urn:leaf:"))
                .all(|leaf| leaf.parent == Some(root.span)),
            "each fanned-out leaf links to the parent's span"
        );
        assert!(
            events.iter().all(|e| e.capability.is_none()),
            "under root authority every hop records capability = None"
        );

        // A cleared tracer records nothing for subsequent resolutions.
        block_on(kernel.issue(parent(), &cap)).unwrap();
        assert_eq!(recorder.0.lock().expect("recorder").len(), 4);
    }

    /// Ledger #750, C1: the readout's memory of rendered chains is bounded by the
    /// cache it describes. 2000 per-request corridors (a temporal corridor named for
    /// its instant — what `with_named_at` exists for) against a cache of 8 used to
    /// leave 2000 names behind, pruned only when someone read `urn:kernel:cache`.
    #[test]
    fn per_request_corridors_do_not_grow_the_scope_names_past_the_cache() {
        use crate::cache::{CacheBound, Lru};
        let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
            Exact::new("urn:doc:title"),
            FnEndpoint::new("title", |_| {
                Ok(Representation::new(ReprType::new("text/plain"), b"t".to_vec()).cacheable())
            }),
        )))
        .with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(8, 1 << 20))));
        let cap = Capability::root();
        for i in 0..2000 {
            let scope = Scope::empty().with_named(
                Iri::parse(format!("urn:ctx:time:{i}")).unwrap(),
                Arc::new(EndpointSpace::new()),
            );
            block_on(kernel.issue_in(
                Request::new(Verb::Source, Iri::parse("urn:doc:title").unwrap()),
                &cap,
                scope,
            ))
            .unwrap();
        }
        let cached = kernel.cache_len();
        let names = kernel.scope_names.lock().unwrap().len();
        assert!(cached <= 8, "the cache is bounded: {cached}");
        assert!(
            names <= 2 * 8 + SCOPE_NAMES_SLACK,
            "scope_names holds {names} entries for a cache of {cached}"
        );
        // And the readout still names every resident row's chain.
        let readout = block_on(kernel.issue(
            Request::new(Verb::Source, Iri::parse("urn:kernel:cache").unwrap()),
            &cap,
        ))
        .unwrap();
        let text = String::from_utf8(readout.bytes).unwrap();
        assert!(text.contains("urn:ctx:time:1999"), "{text}");
    }

    #[test]
    fn record_subtree_rebases_a_remote_subtree_under_the_mount() {
        struct Recorder(std::sync::Mutex<Vec<TraceEvent>>);
        impl Tracer for Recorder {
            fn record(&self, event: TraceEvent) {
                self.0.lock().expect("recorder").push(event);
            }
        }
        let recorder = Arc::new(Recorder(std::sync::Mutex::new(Vec::new())));
        let kernel = Kernel::new(Arc::new(fan_space()));
        kernel.set_tracer(recorder.clone());

        // A remote kernel's subtree: a root (parent None) with one child, in the
        // remote's own span namespace.
        let ev = |target: &str, span: u64, parent: Option<u64>| TraceEvent {
            target: target.to_string(),
            thread: "remote".to_string(),
            started: None,
            ended: None,
            cache_hit: false,
            span,
            parent,
            capability: None,
            notes: Vec::new(),
        };
        let remote = vec![
            ev("urn:remote:root", 0, None),
            ev("urn:remote:child", 1, Some(0)),
        ];
        // Forwarded from a local mount node whose span is 42, in a resolution traced
        // into the kernel's global tracer.
        let scope = kernel.global_scope();
        assert!(scope.is_some());
        Issuer::record_subtree(&kernel, Some(42), scope.as_ref(), remote);
        kernel.clear_tracer();

        let events = recorder.0.lock().expect("recorder").clone();
        assert_eq!(events.len(), 2);
        let root = events
            .iter()
            .find(|e| e.target == "urn:remote:root")
            .unwrap();
        let child = events
            .iter()
            .find(|e| e.target == "urn:remote:child")
            .unwrap();
        // The remote root is re-parented under the mount node; the child follows the
        // root's *re-based* span, not its original remote id.
        assert_eq!(
            root.parent,
            Some(42),
            "remote root re-parented under the mount"
        );
        assert_eq!(
            child.parent,
            Some(root.span),
            "child follows the re-based root"
        );
        assert_ne!(root.span, child.span, "distinct re-based span ids");
    }

    #[test]
    fn each_event_records_the_capability_it_ran_under() {
        struct Recorder(std::sync::Mutex<Vec<TraceEvent>>);
        impl Tracer for Recorder {
            fn record(&self, event: TraceEvent) {
                self.0.lock().expect("recorder").push(event);
            }
        }
        let recorder = Arc::new(Recorder(std::sync::Mutex::new(Vec::new())));
        let kernel = Kernel::new(Arc::new(fan_space()));
        // A scoped (non-root) authority — passed out of input order to prove the
        // recorded set is sorted (the fingerprint's stability property).
        let cap = Capability::scoped(["urn:cap:b", "urn:cap:a"]);

        kernel.set_tracer(recorder.clone());
        block_on(kernel.issue(Request::new(Verb::Source, iri("urn:fan:parent")), &cap)).unwrap();
        kernel.clear_tracer();

        let events = recorder.0.lock().expect("recorder").clone();
        assert!(!events.is_empty(), "the scoped resolution recorded events");
        assert!(
            events
                .iter()
                .all(|e| e.capability
                    == Some(vec!["urn:cap:a".to_string(), "urn:cap:b".to_string()])),
            "each hop names the sorted scope set it ran under — attenuation is visible"
        );
    }

    // ---- scope_sync: the sync-issue bridge -------------------------------

    /// A composite endpoint whose body is a SYNC closure on its own thread,
    /// issuing sub-requests through the blocking [`SyncIssuer`] — the shape
    /// every embedded evaluator (Steel, Python, JS) needs.
    struct SyncComposite;
    #[async_trait::async_trait]
    impl Endpoint for SyncComposite {
        async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
            let out = inv
                .scope_sync(|issuer| {
                    let a = issuer.source(&Iri::parse("urn:data:a").unwrap())?;
                    let upper = issuer.issue(
                        Request::new(Verb::Source, Iri::parse("urn:test:to-upper").unwrap())
                            .with_arg("in", ArgRef::Inline(a.bytes.clone())),
                    )?;
                    Ok(format!("{}!", String::from_utf8_lossy(&upper.bytes)))
                })
                .await??;
            Ok(Representation::new(ReprType::new("text/plain"), out.into_bytes()).cacheable())
        }
        fn name(&self) -> &str {
            "sync-composite"
        }
    }

    fn sync_scope_kernel(volatile_counter: Arc<AtomicU32>) -> Kernel {
        let space = EndpointSpace::new()
            .bind(
                Exact::new("urn:data:a"),
                FnEndpoint::new("a", move |_inv| {
                    // VOLATILE on purpose (no .cacheable()): each read is a new
                    // value, so anything derived from it must not be cached.
                    let n = volatile_counter.fetch_add(1, Ordering::SeqCst);
                    Ok(Representation::new(
                        ReprType::new("text/plain"),
                        format!("a{n}").into_bytes(),
                    ))
                }),
            )
            .bind(Exact::new("urn:test:to-upper"), builtins::to_upper())
            .bind(Exact::new("urn:demo:composite"), SyncComposite);
        Kernel::new(Arc::new(space))
    }

    #[test]
    fn a_sync_scope_issues_through_the_kernel() {
        let kernel = sync_scope_kernel(Arc::new(AtomicU32::new(0)));
        let cap = Capability::root();
        let rep =
            block_on(kernel.issue(Request::new(Verb::Source, iri("urn:demo:composite")), &cap))
                .unwrap();
        assert_eq!(rep.bytes, b"A0!");
    }

    /// The bridge preserves cache CORRECTNESS: the closure's sub-requests are
    /// dependencies of the composite, so a volatile dependency keeps the
    /// (nominally cacheable) composite OUT of the cache — same rule as
    /// `inv.issue` from async code.
    #[test]
    fn a_sync_scopes_volatile_dependency_defeats_the_composite_cache() {
        let counter = Arc::new(AtomicU32::new(0));
        let kernel = sync_scope_kernel(Arc::clone(&counter));
        let cap = Capability::root();
        let request = || Request::new(Verb::Source, iri("urn:demo:composite"));
        let first = block_on(kernel.issue(request(), &cap)).unwrap();
        let second = block_on(kernel.issue(request(), &cap)).unwrap();
        assert_eq!(first.bytes, b"A0!");
        assert_eq!(
            second.bytes, b"A1!",
            "recomputed — the volatile dependency crossed the bridge"
        );
    }

    /// Authority does not widen across the bridge: the closure's calls run
    /// under the MINTING invocation's capability, so a gated sub-resource
    /// stays gated.
    #[test]
    fn a_sync_scope_cannot_widen_authority() {
        struct GatedProbe;
        #[async_trait::async_trait]
        impl Endpoint for GatedProbe {
            async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
                let result = inv
                    .scope_sync(|issuer| issuer.source(&Iri::parse("urn:data:secret").unwrap()))
                    .await?;
                match result {
                    Ok(_) => Ok(Representation::new(
                        ReprType::new("text/plain"),
                        b"reached".to_vec(),
                    )),
                    Err(e) => Err(e),
                }
            }
            fn name(&self) -> &str {
                "gated-probe"
            }
        }
        let space = EndpointSpace::new()
            .bind(
                Exact::new("urn:data:secret"),
                FnEndpoint::new("secret", |_inv| {
                    Ok(Representation::new(
                        ReprType::new("text/plain"),
                        b"s3cr3t".to_vec(),
                    ))
                })
                .with_description(
                    Description::new("secret")
                        .verb(Verb::Source)
                        .requires("urn:cap:secret:read"),
                ),
            )
            .bind(Exact::new("urn:demo:probe"), GatedProbe);
        let kernel = Kernel::new(Arc::new(space));

        // Insufficient capability: the sub-request is denied INSIDE the scope.
        let narrow = Capability::scoped(["urn:cap:unrelated"]);
        let denied =
            block_on(kernel.issue(Request::new(Verb::Source, iri("urn:demo:probe")), &narrow));
        assert!(denied.is_err(), "the bridge must not widen authority");

        // Sufficient capability: the same probe reaches it.
        let held = Capability::scoped(["urn:cap:secret:read"]);
        let reached =
            block_on(kernel.issue(Request::new(Verb::Source, iri("urn:demo:probe")), &held))
                .unwrap();
        assert_eq!(reached.bytes, b"reached");
    }

    /// The handle is cloneable and Send: the closure may fan work across its
    /// OWN threads, each holding a clone; the drain serves them all.
    #[test]
    fn sync_issuer_clones_serve_multiple_threads() {
        struct Fanning;
        #[async_trait::async_trait]
        impl Endpoint for Fanning {
            async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
                let out = inv
                    .scope_sync(|issuer| {
                        let handles: Vec<_> = (0..2)
                            .map(|_| {
                                let issuer = issuer.clone();
                                std::thread::spawn(move || {
                                    issuer
                                        .issue(
                                            Request::new(
                                                Verb::Source,
                                                Iri::parse("urn:test:to-upper").unwrap(),
                                            )
                                            .with_arg("in", ArgRef::Inline(b"hi".to_vec())),
                                        )
                                        .map(|r| String::from_utf8_lossy(&r.bytes).into_owned())
                                })
                            })
                            .collect();
                        let mut parts: Vec<String> = Vec::new();
                        for h in handles {
                            parts.push(h.join().expect("worker thread")?);
                        }
                        Ok(parts.join("+"))
                    })
                    .await??;
                Ok(Representation::new(
                    ReprType::new("text/plain"),
                    out.into_bytes(),
                ))
            }
            fn name(&self) -> &str {
                "fanning"
            }
        }
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:test:to-upper"), builtins::to_upper())
            .bind(Exact::new("urn:demo:fanning"), Fanning);
        let kernel = Kernel::new(Arc::new(space));
        let rep = block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:demo:fanning")),
            &Capability::root(),
        ))
        .unwrap();
        assert_eq!(rep.bytes, b"HI+HI");
    }

    /// A panic in the closure surfaces as an ERROR from the scope — the
    /// kernel (and its executor) survive to serve the next request.
    #[test]
    fn a_panicking_sync_scope_is_an_error_not_a_poisoned_kernel() {
        struct Panicking;
        #[async_trait::async_trait]
        impl Endpoint for Panicking {
            async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
                let _: String = inv
                    .scope_sync(|_issuer| panic!("evaluator blew up"))
                    .await?;
                unreachable!("the scope must error")
            }
            fn name(&self) -> &str {
                "panicking"
            }
        }
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:test:to-upper"), builtins::to_upper())
            .bind(Exact::new("urn:demo:panic"), Panicking);
        let kernel = Kernel::new(Arc::new(space));
        let err = block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:demo:panic")),
            &Capability::root(),
        ))
        .unwrap_err();
        assert!(format!("{err}").contains("panicked"), "{err}");
        // The kernel still answers.
        let ok = block_on(
            kernel.issue(
                Request::new(Verb::Source, iri("urn:test:to-upper"))
                    .with_arg("in", ArgRef::Inline(b"alive".to_vec())),
                &Capability::root(),
            ),
        )
        .unwrap();
        assert_eq!(ok.bytes, b"ALIVE");
    }

    /// Detached invocations (no kernel) refuse the scope with a clean error.
    #[test]
    fn a_detached_invocation_refuses_a_sync_scope() {
        let request = Request::new(Verb::Source, iri("urn:x:y"));
        let bindings = crate::grammar::Bindings::default();
        let cap = Capability::root();
        let inv = Invocation::detached(&request, &bindings, &cap);
        let result: Result<()> = block_on(inv.scope_sync(|_issuer| ()));
        assert!(result.is_err());
    }

    // --- cache soundness (ledger #512) and the nesting budget (#513) ----------

    /// A stateful resource like `Cell`, minus the one line: its cacheable `Source`
    /// declares NO thread. Before 0.1.73 a write through the kernel left its cached
    /// read stale; the kernel now hangs the read from its own canonical target.
    struct UndeclaredCell {
        value: Mutex<Vec<u8>>,
        /// Shared with the test, so it can count reads after the cell is bound.
        reads: Arc<AtomicU32>,
    }

    impl UndeclaredCell {
        fn holding(value: &[u8]) -> (Self, Arc<AtomicU32>) {
            let reads = Arc::new(AtomicU32::new(0));
            let cell = UndeclaredCell {
                value: Mutex::new(value.to_vec()),
                reads: Arc::clone(&reads),
            };
            (cell, reads)
        }
    }

    #[async_trait::async_trait]
    impl Endpoint for UndeclaredCell {
        async fn invoke(&self, cx: &Invocation<'_>) -> Result<Representation> {
            match cx.request.verb {
                Verb::Source => {
                    self.reads.fetch_add(1, Ordering::SeqCst);
                    let value = self.value.lock().expect("cell").clone();
                    Ok(Representation::new(ReprType::new("text/plain"), value).cacheable())
                }
                Verb::Exists => {
                    self.reads.fetch_add(1, Ordering::SeqCst);
                    let present = !self.value.lock().expect("cell").is_empty();
                    Ok(Representation::new(
                        ReprType::new("text/plain"),
                        present.to_string().into_bytes(),
                    )
                    .cacheable())
                }
                Verb::Sink => {
                    *self.value.lock().expect("cell") = cx.inline_arg("content")?.to_vec();
                    Ok(Representation::new(
                        ReprType::new("text/plain"),
                        b"ok".to_vec(),
                    ))
                }
                other => Err(Error::Endpoint(format!("cell: unsupported {other:?}"))),
            }
        }
    }

    fn sink(target: &str, content: &[u8]) -> Request {
        Request::new(Verb::Sink, iri(target)).with_arg("content", ArgRef::Inline(content.to_vec()))
    }

    #[test]
    fn a_cacheable_read_hangs_from_its_own_canonical_target_without_declaring_it() {
        // `cutting_a_thread_invalidates_the_entry_that_declared_it`, with the manual
        // `.depends_on` REMOVED and the cut fired by a `Sink` through the kernel.
        // The proof of hole A's fix: the endpoint declares nothing, and the write
        // still invalidates the read.
        let (cell, reads) = UndeclaredCell::holding(b"v1");
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:data:undeclared"), cell),
        ));
        let cap = Capability::root();
        let read = || Request::new(Verb::Source, iri("urn:data:undeclared"));

        assert_eq!(block_on(kernel.issue(read(), &cap)).unwrap().bytes, b"v1");
        assert_eq!(block_on(kernel.issue(read(), &cap)).unwrap().bytes, b"v1");
        assert_eq!(
            reads.load(Ordering::SeqCst),
            1,
            "cached on the second issue"
        );
        assert!(kernel.is_cached(&read(), &cap));

        // The write cuts `urn:data:undeclared`; the read hangs from it, undeclared.
        block_on(kernel.issue(sink("urn:data:undeclared", b"v2"), &cap)).unwrap();
        assert!(
            !kernel.is_cached(&read(), &cap),
            "the write invalidated a read that declared no thread"
        );
        assert_eq!(block_on(kernel.issue(read(), &cap)).unwrap().bytes, b"v2");
        assert_eq!(reads.load(Ordering::SeqCst), 2);

        // The external half is the same thread: a watcher cutting the name.
        kernel.cut("urn:data:undeclared");
        assert!(!kernel.is_cached(&read(), &cap));
    }

    #[test]
    fn an_exists_answer_hangs_from_its_target_too() {
        let (cell, _reads) = UndeclaredCell::holding(b"");
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:data:maybe"), cell),
        ));
        let cap = Capability::root();
        let exists = || Request::new(Verb::Exists, iri("urn:data:maybe"));

        assert_eq!(
            block_on(kernel.issue(exists(), &cap)).unwrap().bytes,
            b"false"
        );
        assert!(kernel.is_cached(&exists(), &cap));
        block_on(kernel.issue(sink("urn:data:maybe", b"now"), &cap)).unwrap();
        assert!(
            !kernel.is_cached(&exists(), &cap),
            "the write invalidated the Exists answer"
        );
        assert_eq!(
            block_on(kernel.issue(exists(), &cap)).unwrap().bytes,
            b"true"
        );
    }

    #[test]
    fn a_composite_over_an_undeclared_read_is_cut_by_a_sink_to_the_read() {
        // Why the thread rides the REPRESENTATION and not only the stored entry:
        // the composite inherits it through the dependency record, so a write to
        // the leaf cuts the composite too. An entry-only edge would have closed
        // the hole at the leaf and reopened it one level up.
        let (cell, _reads) = UndeclaredCell::holding(b"hello");
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:data:leaf"), cell)
                .bind(Exact::new("urn:test:upcase-of"), UpcaseOf),
        ));
        let cap = Capability::root();
        let composite = || {
            Request::new(Verb::Source, iri("urn:test:upcase-of"))
                .with_arg("src", ArgRef::Reference(iri("urn:data:leaf")))
        };
        assert_eq!(
            block_on(kernel.issue(composite(), &cap)).unwrap().bytes,
            b"HELLO"
        );
        assert!(kernel.is_cached(&composite(), &cap));

        block_on(kernel.issue(sink("urn:data:leaf", b"bye"), &cap)).unwrap();
        assert!(
            !kernel.is_cached(&composite(), &cap),
            "the composite hangs from the leaf"
        );
        assert_eq!(
            block_on(kernel.issue(composite(), &cap)).unwrap().bytes,
            b"BYE"
        );
    }

    #[test]
    fn a_pure_function_gains_a_thread_it_never_needs_and_it_is_harmless() {
        // The stated cost of hole A's fix: a pure function of inline arguments
        // (`to_upper`, bound at a fixture name) now hangs from a thread nobody
        // will ever cut in practice. Cutting it is merely a recompute of the same
        // bytes.
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:test:to-upper"), builtins::to_upper()),
        ));
        let cap = Capability::root();
        let req = || {
            Request::new(Verb::Source, iri("urn:test:to-upper"))
                .with_arg("in", ArgRef::Inline(b"hi".to_vec()))
        };
        assert_eq!(block_on(kernel.issue(req(), &cap)).unwrap().bytes, b"HI");
        assert!(kernel.is_cached(&req(), &cap));
        kernel.cut("urn:test:to-upper");
        assert!(!kernel.is_cached(&req(), &cap));
        assert_eq!(block_on(kernel.issue(req(), &cap)).unwrap().bytes, b"HI");
    }

    #[test]
    fn meta_gains_no_automatic_thread() {
        // Meta is served from `describe()`, not from the resource's state: a write
        // to the resource does not change its description, so the write-cut must
        // not evict it. What would is a binding change (ledger #510), which has no
        // thread yet — stated, not closed here.
        let kernel = meta_kernel();
        let cap = Capability::root();
        let meta = || Request::new(Verb::Meta, iri("urn:test:to-upper"));
        block_on(kernel.issue(meta(), &cap)).unwrap();
        assert!(kernel.is_cached(&meta(), &cap));
        kernel.cut("urn:test:to-upper");
        assert!(
            kernel.is_cached(&meta(), &cap),
            "a description does not hang from the resource's own thread"
        );
    }

    // --- hole B: a failed sub-request is a dependency ---------------------------

    /// A resource that does not exist until something is sunk into it: `Source`
    /// is `NotFound` while empty, a cacheable read once written.
    struct MaybeCell {
        value: Mutex<Option<Vec<u8>>>,
    }

    #[async_trait::async_trait]
    impl Endpoint for MaybeCell {
        async fn invoke(&self, cx: &Invocation<'_>) -> Result<Representation> {
            match cx.request.verb {
                Verb::Source => match self.value.lock().expect("cell").clone() {
                    Some(value) => {
                        Ok(Representation::new(ReprType::new("text/plain"), value).cacheable())
                    }
                    None => Err(Error::NotFound("nothing here yet".to_string())),
                },
                Verb::Sink => {
                    *self.value.lock().expect("cell") = Some(cx.inline_arg("content")?.to_vec());
                    Ok(Representation::new(
                        ReprType::new("text/plain"),
                        b"ok".to_vec(),
                    ))
                }
                other => Err(Error::Endpoint(format!("cell: unsupported {other:?}"))),
            }
        }
    }

    /// A composite that sources `urn:data:optional` and, if that fails with an error
    /// the closure admits, returns a CACHEABLE fallback — the shape hole B is about.
    /// Counts its invocations so a test can tell "served from cache" from "ran".
    fn fallback_over(
        target: &'static str,
        admits: fn(&Error) -> bool,
        runs: Arc<AtomicU32>,
    ) -> crate::endpoint::AsyncFnEndpoint {
        crate::endpoint::AsyncFnEndpoint::new("fallback", move |inv: &Invocation<'_>| {
            let runs = Arc::clone(&runs);
            Box::pin(async move {
                runs.fetch_add(1, Ordering::SeqCst);
                match inv.source(&iri(target)).await {
                    Ok(repr) => Ok(repr),
                    Err(e) if admits(&e) => Ok(Representation::new(
                        ReprType::new("text/plain"),
                        b"fallback".to_vec(),
                    )
                    .cacheable()),
                    Err(e) => Err(e),
                }
            })
        })
    }

    #[test]
    fn a_composite_over_an_unresolved_name_hangs_from_that_name() {
        // Nothing is bound at `urn:data:absent`. The composite swallows the
        // `Unresolved` and caches a fallback — which now hangs from the absent
        // name, so whoever makes it appear (a watcher, a dynamic space) cuts it.
        let runs = Arc::new(AtomicU32::new(0));
        let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
            Exact::new("urn:test:fallback"),
            fallback_over(
                "urn:data:absent",
                |e| matches!(e, Error::Unresolved(_)),
                Arc::clone(&runs),
            ),
        )));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:test:fallback"));
        assert_eq!(
            block_on(kernel.issue(req(), &cap)).unwrap().bytes,
            b"fallback"
        );
        assert_eq!(
            block_on(kernel.issue(req(), &cap)).unwrap().bytes,
            b"fallback"
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the fallback is cached");

        kernel.cut("urn:data:absent");
        assert!(
            !kernel.is_cached(&req(), &cap),
            "the fallback hung from the missing name"
        );
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_composite_over_a_not_found_name_recomputes_when_a_sink_creates_it() {
        // The bound-but-absent case, end to end through the kernel: `NotFound` from
        // the endpoint, a cached fallback, a `Sink` that creates the resource — and
        // the composite recomputes and sees it.
        let runs = Arc::new(AtomicU32::new(0));
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(
                    Exact::new("urn:data:optional"),
                    MaybeCell {
                        value: Mutex::new(None),
                    },
                )
                .bind(
                    Exact::new("urn:test:fallback"),
                    fallback_over(
                        "urn:data:optional",
                        |e| matches!(e, Error::NotFound(_)),
                        Arc::clone(&runs),
                    ),
                ),
        ));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:test:fallback"));
        assert_eq!(
            block_on(kernel.issue(req(), &cap)).unwrap().bytes,
            b"fallback"
        );
        assert_eq!(
            block_on(kernel.issue(req(), &cap)).unwrap().bytes,
            b"fallback"
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the fallback is cached");

        block_on(kernel.issue(sink("urn:data:optional", b"created"), &cap)).unwrap();
        assert!(
            !kernel.is_cached(&req(), &cap),
            "the sink cut the fallback's thread"
        );
        assert_eq!(
            block_on(kernel.issue(req(), &cap)).unwrap().bytes,
            b"created"
        );
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    // --- ledger #1105: a write that RAN and failed cuts its target ----------------

    /// A cell whose writes CHANGE STATE AND THEN FAIL when `fail` is set — the shape of
    /// ikigai-script's `:runs`, which records a run even when the run fails. Its Sink
    /// and Delete declare `urn:cap:cell:write`, so the capability floor can refuse a
    /// write before it is dispatched; `writes` counts the writes that reached it.
    struct WriteThenFailCell {
        value: Mutex<Option<Vec<u8>>>,
        fail: bool,
        writes: Arc<AtomicU32>,
    }

    impl WriteThenFailCell {
        fn new(value: Option<&[u8]>, fail: bool, writes: &Arc<AtomicU32>) -> Self {
            WriteThenFailCell {
                value: Mutex::new(value.map(<[u8]>::to_vec)),
                fail,
                writes: Arc::clone(writes),
            }
        }
    }

    #[async_trait::async_trait]
    impl Endpoint for WriteThenFailCell {
        async fn invoke(&self, cx: &Invocation<'_>) -> Result<Representation> {
            let wrote = match cx.request.verb {
                Verb::Source => {
                    return match self.value.lock().expect("cell").clone() {
                        Some(value) => {
                            Ok(Representation::new(ReprType::new("text/plain"), value).cacheable())
                        }
                        None => Err(Error::NotFound("nothing here yet".to_string())),
                    }
                }
                Verb::Sink => {
                    *self.value.lock().expect("cell") = Some(cx.inline_arg("content")?.to_vec());
                    "sink"
                }
                Verb::Delete => {
                    *self.value.lock().expect("cell") = None;
                    "delete"
                }
                other => return Err(Error::Endpoint(format!("cell: unsupported {other:?}"))),
            };
            self.writes.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(Error::Endpoint(format!(
                    "the {wrote} changed state, then failed"
                )));
            }
            Ok(Representation::new(
                ReprType::new("text/plain"),
                b"ok".to_vec(),
            ))
        }

        fn describe(&self) -> Description {
            Description::new("cell")
                .action(crate::describe::ActionSpec::new(Verb::Source))
                .action(crate::describe::ActionSpec::new(Verb::Sink).requires("urn:cap:cell:write"))
                .action(
                    crate::describe::ActionSpec::new(Verb::Delete).requires("urn:cap:cell:write"),
                )
        }
    }

    /// The cell at `urn:data:optional` and a cacheable fallback over its `NotFound` at
    /// `urn:test:fallback`, in `space` so a test can wrap the space.
    fn write_then_fail_space(cell: WriteThenFailCell, runs: &Arc<AtomicU32>) -> EndpointSpace {
        EndpointSpace::new()
            .bind(Exact::new("urn:data:optional"), cell)
            .bind(
                Exact::new("urn:test:fallback"),
                fallback_over(
                    "urn:data:optional",
                    |e| matches!(e, Error::NotFound(_) | Error::Unresolved(_)),
                    Arc::clone(runs),
                ),
            )
    }

    fn delete(target: &str) -> Request {
        Request::new(Verb::Delete, iri(target))
    }

    /// Read `urn:test:fallback` twice and return the bytes, asserting the second read
    /// was served from the cache.
    fn read_cached_fallback(kernel: &Kernel, runs: &Arc<AtomicU32>) -> Vec<u8> {
        let req = || Request::new(Verb::Source, iri("urn:test:fallback"));
        let cap = Capability::root();
        let first = block_on(kernel.issue(req(), &cap)).unwrap().bytes;
        let before = runs.load(Ordering::SeqCst);
        assert_eq!(block_on(kernel.issue(req(), &cap)).unwrap().bytes, first);
        assert_eq!(
            runs.load(Ordering::SeqCst),
            before,
            "the composite is cached"
        );
        first
    }

    #[test]
    fn a_failed_sink_that_ran_cuts_its_target() {
        // The ledger #1105 reproduction: the Sink records state and THEN fails. Before,
        // the kernel cut only on success, so the cached fallback over the cell's
        // `NotFound` went on saying "fallback" over a cell that now holds a value.
        let (runs, writes) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let kernel = Kernel::new(Arc::new(write_then_fail_space(
            WriteThenFailCell::new(None, true, &writes),
            &runs,
        )));
        assert_eq!(read_cached_fallback(&kernel, &runs), b"fallback");

        let err =
            block_on(kernel.issue(sink("urn:data:optional", b"recorded"), &Capability::root()))
                .unwrap_err();
        assert!(matches!(err, Error::Endpoint(_)), "{err}");
        assert_eq!(writes.load(Ordering::SeqCst), 1, "the endpoint ran");
        assert!(
            !kernel.is_cached(
                &Request::new(Verb::Source, iri("urn:test:fallback")),
                &Capability::root()
            ),
            "a write that ran and failed cut its target's thread"
        );
        assert_eq!(read_cached_fallback(&kernel, &runs), b"recorded");
    }

    #[test]
    fn a_failed_delete_that_ran_cuts_its_target() {
        let (runs, writes) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let kernel = Kernel::new(Arc::new(write_then_fail_space(
            WriteThenFailCell::new(Some(b"old"), true, &writes),
            &runs,
        )));
        assert_eq!(read_cached_fallback(&kernel, &runs), b"old");

        block_on(kernel.issue(delete("urn:data:optional"), &Capability::root())).unwrap_err();
        assert_eq!(writes.load(Ordering::SeqCst), 1, "the endpoint ran");
        assert_eq!(
            read_cached_fallback(&kernel, &runs),
            b"fallback",
            "a delete that ran and failed cut its target's thread"
        );
    }

    #[test]
    fn a_successful_write_still_cuts_its_target() {
        for (verb, initial, after) in [
            (Verb::Sink, None, b"written".as_slice()),
            (
                Verb::Delete,
                Some(b"old".as_slice()),
                b"fallback".as_slice(),
            ),
        ] {
            let (runs, writes) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
            let kernel = Kernel::new(Arc::new(write_then_fail_space(
                WriteThenFailCell::new(initial, false, &writes),
                &runs,
            )));
            read_cached_fallback(&kernel, &runs);
            let write = match verb {
                Verb::Sink => sink("urn:data:optional", b"written"),
                _ => delete("urn:data:optional"),
            };
            block_on(kernel.issue(write, &Capability::root())).unwrap();
            assert_eq!(read_cached_fallback(&kernel, &runs), after, "{verb:?}");
        }
    }

    #[test]
    fn a_write_refused_before_dispatch_cuts_nothing() {
        // Only a caller that passed the declared capabilities can cut: every refusal the
        // kernel answers BEFORE invoking the endpoint leaves the cache alone, for both
        // mutating verbs.
        let writes_of = |verb: Verb| match verb {
            Verb::Sink => sink("urn:data:optional", b"never"),
            _ => delete("urn:data:optional"),
        };
        let still_cached = |kernel: &Kernel, why: &str| {
            assert!(
                kernel.is_cached(
                    &Request::new(Verb::Source, iri("urn:test:fallback")),
                    &Capability::root()
                ),
                "{why} cut the fallback"
            );
        };
        for verb in [Verb::Sink, Verb::Delete] {
            // The capability floor's `Denied`.
            let (runs, writes) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
            let kernel = Kernel::new(Arc::new(write_then_fail_space(
                WriteThenFailCell::new(None, true, &writes),
                &runs,
            )));
            read_cached_fallback(&kernel, &runs);
            let err =
                block_on(kernel.issue(writes_of(verb), &Capability::scoped(["urn:cap:other"])))
                    .unwrap_err();
            assert!(matches!(err, Error::Denied(_)), "{verb:?}: {err}");
            assert_eq!(
                writes.load(Ordering::SeqCst),
                0,
                "{verb:?}: the floor refused"
            );
            still_cached(&kernel, "a floor denial");

            // The limiter's `Unresolved`: the name is carved out ahead of the cell.
            let (runs, writes) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
            let kernel = Kernel::new(Arc::new(crate::space::Fallback::new(vec![
                Arc::new(crate::space::Limit::new("urn:data:optional")),
                Arc::new(write_then_fail_space(
                    WriteThenFailCell::new(None, true, &writes),
                    &runs,
                )),
            ])));
            assert_eq!(read_cached_fallback(&kernel, &runs), b"fallback");
            let err = block_on(kernel.issue(writes_of(verb), &Capability::root())).unwrap_err();
            assert!(matches!(err, Error::Unresolved(_)), "{verb:?}: {err}");
            assert_eq!(writes.load(Ordering::SeqCst), 0, "{verb:?}: limited");
            still_cached(&kernel, "a limiter");

            // An unresolved target: nothing is bound at the name at all.
            let runs = Arc::new(AtomicU32::new(0));
            let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
                Exact::new("urn:test:fallback"),
                fallback_over(
                    "urn:data:optional",
                    |e| matches!(e, Error::Unresolved(_)),
                    Arc::clone(&runs),
                ),
            )));
            read_cached_fallback(&kernel, &runs);
            let err = block_on(kernel.issue(writes_of(verb), &Capability::root())).unwrap_err();
            assert!(matches!(err, Error::Unresolved(_)), "{verb:?}: {err}");
            still_cached(&kernel, "an unresolved write");

            // `DepthExceeded`: the write is issued past the nesting budget.
            let (runs, writes) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
            let nested =
                crate::endpoint::AsyncFnEndpoint::new("nested", move |inv: &Invocation<'_>| {
                    Box::pin(async move {
                        let write = match inv.request.verb {
                            Verb::Sink => sink("urn:data:optional", b"never"),
                            _ => delete("urn:data:optional"),
                        };
                        inv.issue(write).await
                    })
                });
            let outer =
                crate::endpoint::AsyncFnEndpoint::new("outer", move |inv: &Invocation<'_>| {
                    Box::pin(async move {
                        inv.issue(Request::new(inv.request.verb, iri("urn:test:nested")))
                            .await
                    })
                });
            let kernel = Kernel::new(Arc::new(
                write_then_fail_space(WriteThenFailCell::new(None, true, &writes), &runs)
                    .bind(Exact::new("urn:test:nested"), nested)
                    .bind(Exact::new("urn:test:outer"), outer),
            ))
            .with_max_depth(1);
            read_cached_fallback(&kernel, &runs);
            let outer_write = match verb {
                Verb::Sink => sink("urn:test:outer", b"never"),
                _ => delete("urn:test:outer"),
            };
            let err = block_on(kernel.issue(outer_write, &Capability::root())).unwrap_err();
            assert!(
                matches!(err, Error::DepthExceeded { .. }),
                "{verb:?}: {err}"
            );
            assert_eq!(writes.load(Ordering::SeqCst), 0, "{verb:?}: too deep");
            still_cached(&kernel, "a depth refusal");
        }
    }

    // --- ledger #611: a failed sub-request carries its own dependencies ---------

    /// The tutorial spreadsheet's `formula:{ref}`, reduced: it reads the atom
    /// `urn:data:optional` and propagates the atom's `NotFound` with `?`, and answers
    /// a `NotFound` of its OWN when what the atom holds is not a formula (does not
    /// start with `=`). Either way the `NotFound` a caller sees names the COMPOSITE,
    /// while what would make it go away is a write to the atom.
    fn formula_over_the_cell() -> crate::endpoint::AsyncFnEndpoint {
        crate::endpoint::AsyncFnEndpoint::new("formula", |inv: &Invocation<'_>| {
            Box::pin(async move {
                let typed = inv.source(&iri("urn:data:optional")).await?;
                if !typed.bytes.starts_with(b"=") {
                    return Err(Error::NotFound("the cell holds no formula".to_string()));
                }
                Ok(Representation::new(ReprType::new("text/plain"), typed.bytes).cacheable())
            })
        })
    }

    /// The spreadsheet's shape: an atom, a composite over it, and a fallback over the
    /// composite's `NotFound` — the fallback counting its runs.
    fn sheet_kernel(runs: &Arc<AtomicU32>) -> Kernel {
        Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(
                    Exact::new("urn:data:optional"),
                    MaybeCell {
                        value: Mutex::new(None),
                    },
                )
                .bind(Exact::new("urn:test:formula"), formula_over_the_cell())
                .bind(
                    Exact::new("urn:test:fallback"),
                    fallback_over(
                        "urn:test:formula",
                        |e| matches!(e, Error::NotFound(_)),
                        Arc::clone(runs),
                    ),
                ),
        ))
    }

    #[test]
    fn a_fallback_over_a_composites_propagated_not_found_hangs_from_the_atom() {
        // `formula` is NotFound BECAUSE the atom is: the error it returns is the
        // atom's, propagated. Before ledger #611 the fallback hung from
        // `urn:test:formula` alone — a thread no write cuts — and a Sink on the atom
        // left it cached and wrong.
        let runs = Arc::new(AtomicU32::new(0));
        let kernel = sheet_kernel(&runs);
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:test:fallback"));
        assert_eq!(
            block_on(kernel.issue(req(), &cap)).unwrap().bytes,
            b"fallback"
        );
        assert!(kernel.is_cached(&req(), &cap), "the fallback is cached");
        let threads = block_on(kernel.issue(req(), &cap))
            .unwrap()
            .threads()
            .clone();
        assert!(
            threads.contains(&Thread::from("urn:data:optional")),
            "the fallback carries the atom's thread: {threads:?}"
        );

        block_on(kernel.issue(sink("urn:data:optional", b"=1+1"), &cap)).unwrap();
        assert!(
            !kernel.is_cached(&req(), &cap),
            "writing the atom cut the fallback over the composite"
        );
        assert_eq!(block_on(kernel.issue(req(), &cap)).unwrap().bytes, b"=1+1");
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_fallback_over_a_composites_own_not_found_hangs_from_what_it_read() {
        // The other half: the atom answers, and `formula` refuses what it holds with
        // a `NotFound` of its OWN. The atom's thread is on a SUCCESS this time — one
        // the failed invocation recorded and, before ledger #611, dropped at `?`.
        let runs = Arc::new(AtomicU32::new(0));
        let kernel = sheet_kernel(&runs);
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:test:fallback"));
        block_on(kernel.issue(sink("urn:data:optional", b"5"), &cap)).unwrap();
        assert_eq!(
            block_on(kernel.issue(req(), &cap)).unwrap().bytes,
            b"fallback"
        );
        assert!(kernel.is_cached(&req(), &cap));

        block_on(kernel.issue(sink("urn:data:optional", b"=A1*2"), &cap)).unwrap();
        assert!(
            !kernel.is_cached(&req(), &cap),
            "typing a formula into the cell cut the fallback"
        );
        assert_eq!(block_on(kernel.issue(req(), &cap)).unwrap().bytes, b"=A1*2");
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn an_atoms_own_not_found_is_still_a_dependency_under_its_name() {
        // 0.1.73's rule (R4.5) is unchanged by ledger #611: a fallback over an
        // ATOM's own NotFound hangs from the atom's name, and the failure adds no
        // spurious edge beyond it — an atom reads nothing, so it carries only itself.
        let runs = Arc::new(AtomicU32::new(0));
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(
                    Exact::new("urn:data:optional"),
                    MaybeCell {
                        value: Mutex::new(None),
                    },
                )
                .bind(
                    Exact::new("urn:test:fallback"),
                    fallback_over(
                        "urn:data:optional",
                        |e| matches!(e, Error::NotFound(_)),
                        Arc::clone(&runs),
                    ),
                ),
        ));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:test:fallback"));
        let fallback = block_on(kernel.issue(req(), &cap)).unwrap();
        let threads: Vec<&str> = fallback.threads().iter().map(Thread::as_str).collect();
        assert_eq!(threads, ["urn:data:optional", "urn:test:fallback"]);
        block_on(kernel.issue(sink("urn:data:optional", b"here"), &cap)).unwrap();
        assert!(!kernel.is_cached(&req(), &cap));
    }

    #[test]
    fn a_failure_carries_the_canonical_name_under_an_alias() {
        // R4.5's stated residue, closed: the fallback asks for the LOGICAL name, the
        // write-cut fires on the canonical one. The failed resolution knows the
        // canonical name and now hands it back, so the Sink reaches the fallback.
        let runs = Arc::new(AtomicU32::new(0));
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(
                    Exact::new("urn:example:data:optional"),
                    MaybeCell {
                        value: Mutex::new(None),
                    },
                )
                .bind(
                    Exact::new("urn:test:fallback"),
                    fallback_over(
                        "urn:data:optional",
                        |e| matches!(e, Error::NotFound(_)),
                        Arc::clone(&runs),
                    ),
                ),
        ))
        .with_aliases(Arc::new(
            crate::AliasTable::new().prefix("urn:data:", "urn:example:data:"),
        ));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:test:fallback"));
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert!(kernel.is_cached(&req(), &cap));
        block_on(kernel.issue(sink("urn:example:data:optional", b"here"), &cap)).unwrap();
        assert!(
            !kernel.is_cached(&req(), &cap),
            "a write through the canonical name cuts a fallback that asked for the logical one"
        );
    }

    #[test]
    fn a_failure_built_on_a_volatile_read_makes_the_fallback_volatile() {
        // A failure carries its expiry as well as its threads: the composite read
        // something volatile before it failed, so what the fallback rests on can
        // change with no cut at all, and the fallback must not be stored.
        let runs = Arc::new(AtomicU32::new(0));
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:data:volatile"), leaf_volatile())
                .bind(
                    Exact::new("urn:test:composite"),
                    crate::endpoint::AsyncFnEndpoint::new("composite", |inv: &Invocation<'_>| {
                        Box::pin(async move {
                            inv.source(&iri("urn:data:volatile")).await?;
                            Err(Error::NotFound("nothing today".to_string()))
                        })
                    }),
                )
                .bind(
                    Exact::new("urn:test:fallback"),
                    fallback_over(
                        "urn:test:composite",
                        |e| matches!(e, Error::NotFound(_)),
                        Arc::clone(&runs),
                    ),
                ),
        ));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:test:fallback"));
        block_on(kernel.issue(req(), &cap)).unwrap();
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert!(!kernel.is_cached(&req(), &cap));
        assert_eq!(runs.load(Ordering::SeqCst), 2, "recomputed on every read");
    }

    /// A leaf that answers `Always` — never cached, and makes whatever reads it volatile.
    fn leaf_volatile() -> FnEndpoint {
        FnEndpoint::new("volatile", |_inv: &Invocation<'_>| {
            Ok(Representation::new(
                ReprType::new("text/plain"),
                b"now".to_vec(),
            ))
        })
    }

    #[test]
    fn a_composite_built_on_a_denial_is_not_cached() {
        // A grant change has no thread, so a result built on a refusal must not be
        // cached at all — and it is not, whatever the composite declared. This is
        // the performance change of hole B's fix: every read of such a composite
        // now runs it (measured in the formalism's §10).
        let runs = Arc::new(AtomicU32::new(0));
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:gated"), Gated(Arc::new(AtomicU32::new(0))))
                .bind(
                    Exact::new("urn:test:fallback"),
                    fallback_over(
                        "urn:gated",
                        |e| matches!(e, Error::Denied(_)),
                        Arc::clone(&runs),
                    ),
                ),
        ));
        let narrow = Capability::root().attenuate(["urn:cap:other".to_string()]);
        let req = || Request::new(Verb::Source, iri("urn:test:fallback"));
        assert_eq!(
            block_on(kernel.issue(req(), &narrow)).unwrap().bytes,
            b"fallback"
        );
        assert_eq!(
            block_on(kernel.issue(req(), &narrow)).unwrap().bytes,
            b"fallback"
        );
        assert_eq!(
            runs.load(Ordering::SeqCst),
            2,
            "a result built on a denial is recomputed"
        );
        assert!(!kernel.is_cached(&req(), &narrow));
        assert_eq!(kernel.cache_len(), 0);
    }

    #[test]
    fn a_composite_built_on_any_other_failure_is_not_cached() {
        // Conservative by design: an `Endpoint` error (a timeout, an outage) names
        // nothing the kernel could hang a thread from, and not caching is never wrong.
        let runs = Arc::new(AtomicU32::new(0));
        let failing = FnEndpoint::new("failing", |_cx: &Invocation<'_>| {
            Err(Error::Endpoint("boom".to_string()))
        });
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:data:failing"), failing)
                .bind(
                    Exact::new("urn:test:fallback"),
                    fallback_over(
                        "urn:data:failing",
                        |e| matches!(e, Error::Endpoint(_)),
                        Arc::clone(&runs),
                    ),
                ),
        ));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:test:fallback"));
        block_on(kernel.issue(req(), &cap)).unwrap();
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        assert!(!kernel.is_cached(&req(), &cap));
    }

    #[test]
    fn a_conflict_is_never_stored_and_a_change_of_state_clears_it() {
        // A read that refuses while its state says no, and answers — cacheably — once
        // the state moves. The refusal must not be stored: the second request runs the
        // endpoint again (and is refused again, permanently, against the same state),
        // and the first request after the state changes sees the change.
        let runs = Arc::new(AtomicU32::new(0));
        let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gate = {
            let (runs, open) = (Arc::clone(&runs), Arc::clone(&open));
            FnEndpoint::new("gate", move |_cx: &Invocation<'_>| {
                runs.fetch_add(1, Ordering::SeqCst);
                if open.load(Ordering::SeqCst) {
                    Ok(
                        Representation::new(ReprType::new("text/plain"), b"open".to_vec())
                            .cacheable(),
                    )
                } else {
                    Err(Error::Conflict("the gate is shut".to_string()))
                }
            })
        };
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:test:gate"), gate),
        ));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:test:gate"));
        for _ in 0..2 {
            let err = block_on(kernel.issue(req(), &cap)).unwrap_err();
            assert!(matches!(err, Error::Conflict(_)), "got {err:?}");
            assert!(!err.is_transient());
        }
        assert_eq!(runs.load(Ordering::SeqCst), 2, "a refusal is re-invoked");
        assert!(!kernel.is_cached(&req(), &cap));
        assert_eq!(kernel.cache_len(), 0);

        open.store(true, Ordering::SeqCst);
        assert_eq!(block_on(kernel.issue(req(), &cap)).unwrap().bytes, b"open");
        assert_eq!(runs.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_composite_built_on_a_conflict_is_not_cached() {
        // R4.5 for the new variant: the state that refused is whatever the leaf
        // consulted, not the requested name, so there is no thread to hang from and
        // a fallback built on the refusal is recomputed every read.
        let runs = Arc::new(AtomicU32::new(0));
        let refusing = FnEndpoint::new("refusing", |_cx: &Invocation<'_>| {
            Err(Error::Conflict("not in a state to answer".to_string()))
        });
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:data:refusing"), refusing)
                .bind(
                    Exact::new("urn:test:fallback"),
                    fallback_over(
                        "urn:data:refusing",
                        |e| matches!(e, Error::Conflict(_)),
                        Arc::clone(&runs),
                    ),
                ),
        ));
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:test:fallback"));
        assert_eq!(
            block_on(kernel.issue(req(), &cap)).unwrap().bytes,
            b"fallback"
        );
        assert_eq!(
            block_on(kernel.issue(req(), &cap)).unwrap().bytes,
            b"fallback"
        );
        assert_eq!(
            runs.load(Ordering::SeqCst),
            2,
            "a result built on a conflict is recomputed"
        );
        assert!(!kernel.is_cached(&req(), &cap));
        assert_eq!(kernel.cache_len(), 0);
    }

    #[test]
    fn fan_out_records_failed_branches_by_the_same_rules() {
        // Two composites over a concurrent fan-out (a real spawner, so the spawned
        // path is the one exercised): one keeps a NotFound branch and hangs from
        // its name; the other keeps a Denied branch and is not cached at all.
        let runs = Arc::new(AtomicU32::new(0));
        let gatherer = |targets: &'static [&'static str], runs: Arc<AtomicU32>| {
            crate::endpoint::AsyncFnEndpoint::new("gather", move |inv: &Invocation<'_>| {
                let runs = Arc::clone(&runs);
                Box::pin(async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    let requests = targets
                        .iter()
                        .map(|t| Request::new(Verb::Source, iri(t)))
                        .collect();
                    let kept: Vec<u8> = inv
                        .fan_out(requests)
                        .await
                        .into_iter()
                        .filter_map(|r| r.ok())
                        .flat_map(|r| r.bytes)
                        .collect();
                    Ok(Representation::new(ReprType::new("text/plain"), kept).cacheable())
                })
            })
        };
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:data:a"), leaf("a"))
                .bind(
                    Exact::new("urn:data:optional"),
                    MaybeCell {
                        value: Mutex::new(None),
                    },
                )
                .bind(Exact::new("urn:gated"), Gated(Arc::new(AtomicU32::new(0))))
                .bind(
                    Exact::new("urn:test:over-missing"),
                    gatherer(&["urn:data:a", "urn:data:optional"], Arc::clone(&runs)),
                )
                .bind(
                    Exact::new("urn:test:over-denied"),
                    gatherer(&["urn:data:a", "urn:gated"], Arc::clone(&runs)),
                ),
        ))
        .into_scheduled(Arc::new(InlineSpawner));
        let narrow = Capability::root().attenuate(["urn:cap:other".to_string()]);

        let over_missing = || Request::new(Verb::Source, iri("urn:test:over-missing"));
        assert_eq!(
            block_on(kernel.issue(over_missing(), &narrow))
                .unwrap()
                .bytes,
            b"a"
        );
        assert!(
            kernel.is_cached(&over_missing(), &narrow),
            "a NotFound branch still caches"
        );
        block_on(kernel.issue(sink("urn:data:optional", b"b"), &narrow)).unwrap();
        assert!(
            !kernel.is_cached(&over_missing(), &narrow),
            "the fan-out hung from the missing branch's name"
        );
        assert_eq!(
            block_on(kernel.issue(over_missing(), &narrow))
                .unwrap()
                .bytes,
            b"ab"
        );

        let runs_before = runs.load(Ordering::SeqCst);
        let over_denied = || Request::new(Verb::Source, iri("urn:test:over-denied"));
        assert_eq!(
            block_on(kernel.issue(over_denied(), &narrow))
                .unwrap()
                .bytes,
            b"a"
        );
        assert_eq!(
            block_on(kernel.issue(over_denied(), &narrow))
                .unwrap()
                .bytes,
            b"a"
        );
        assert_eq!(
            runs.load(Ordering::SeqCst),
            runs_before + 2,
            "a Denied branch forbids caching"
        );
        assert!(!kernel.is_cached(&over_denied(), &narrow));
    }

    #[test]
    fn a_fan_out_branch_over_a_composites_not_found_hangs_from_the_atom() {
        // Ledger #611 on the spawned path: a branch's failure carries what it read
        // across the spawn, exactly as a sequential `issue` does.
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:data:a"), leaf("a"))
                .bind(
                    Exact::new("urn:data:optional"),
                    MaybeCell {
                        value: Mutex::new(None),
                    },
                )
                .bind(Exact::new("urn:test:formula"), formula_over_the_cell())
                .bind(
                    Exact::new("urn:test:gather"),
                    crate::endpoint::AsyncFnEndpoint::new("gather", |inv: &Invocation<'_>| {
                        Box::pin(async move {
                            let kept: Vec<u8> = inv
                                .fan_out(vec![
                                    Request::new(Verb::Source, iri("urn:data:a")),
                                    Request::new(Verb::Source, iri("urn:test:formula")),
                                ])
                                .await
                                .into_iter()
                                .filter_map(|r| r.ok())
                                .flat_map(|r| r.bytes)
                                .collect();
                            Ok(Representation::new(ReprType::new("text/plain"), kept).cacheable())
                        })
                    }),
                ),
        ))
        .into_scheduled(Arc::new(InlineSpawner));
        let cap = Capability::root();
        let gather = || Request::new(Verb::Source, iri("urn:test:gather"));
        assert_eq!(block_on(kernel.issue(gather(), &cap)).unwrap().bytes, b"a");
        assert!(kernel.is_cached(&gather(), &cap));
        block_on(kernel.issue(sink("urn:data:optional", b"=b"), &cap)).unwrap();
        assert!(
            !kernel.is_cached(&gather(), &cap),
            "the spawned branch carried the atom's thread home"
        );
        assert_eq!(
            block_on(kernel.issue(gather(), &cap)).unwrap().bytes,
            b"a=b"
        );
    }

    // --- the nesting budget (#513) ---------------------------------------------

    /// An endpoint that sources ITSELF, counting how deep it got.
    fn ouroboros(name: &'static str, runs: Arc<AtomicU32>) -> crate::endpoint::AsyncFnEndpoint {
        crate::endpoint::AsyncFnEndpoint::new("ouroboros", move |inv: &Invocation<'_>| {
            let runs = Arc::clone(&runs);
            Box::pin(async move {
                runs.fetch_add(1, Ordering::SeqCst);
                inv.source(&iri(name)).await
            })
        })
    }

    #[test]
    fn a_self_issuing_endpoint_is_refused_at_the_bound_and_the_trace_says_where() {
        let runs = Arc::new(AtomicU32::new(0));
        let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
            Exact::new("urn:self"),
            ouroboros("urn:self", Arc::clone(&runs)),
        )))
        .with_max_depth(3);
        let rec = Rec::new();
        let err = block_on(kernel.issue_traced(
            Request::new(Verb::Source, iri("urn:self")),
            &Capability::root(),
            rec.clone(),
        ))
        .unwrap_err();

        // Depths 0..=3 ran; the request for depth 4 was refused, typed and permanent.
        assert!(
            matches!(&err, Error::DepthExceeded { depth: 4, target } if target.as_str() == "urn:self"),
            "{err:?}"
        );
        assert!(!err.is_transient());
        assert_eq!(runs.load(Ordering::SeqCst), 4);
        assert_eq!(kernel.cache_len(), 0, "a refusal never reaches the store");

        // The trace holds the refusal, with the depth note, nothing run, and its
        // parent the invocation that asked for one level too many: spans 0..=3 were
        // the four that ran. Each of those four propagated the refusal, so each is a
        // FAILED node too (ledger #559, #20), chained root to leaf: the whole path
        // to the cycle, not only its last hop.
        let events = rec.events();
        assert_eq!(events.len(), 5, "{events:?}");
        for span in 0..=3u64 {
            let ran = events
                .iter()
                .find(|e| e.span == span)
                .expect("a node per run");
            assert_eq!(ran.parent, span.checked_sub(1), "{ran:?}");
            assert_eq!(
                ran.notes,
                vec![
                    (FAILED_NOTE.to_string(), "depth-exceeded".to_string()),
                    (VERB_NOTE.to_string(), "source".to_string()),
                ]
            );
        }
        let refusal = events.iter().find(|e| e.span == 4).expect("the refusal");
        assert_eq!(refusal.target, "urn:self");
        assert_eq!(
            refusal.notes,
            vec![
                (DEPTH_NOTE.to_string(), "4".to_string()),
                (VERB_NOTE.to_string(), "source".to_string()),
            ]
        );
        assert!(refusal.started.is_none() && refusal.ended.is_none());
        assert!(!refusal.cache_hit);
        assert_eq!(
            refusal.parent,
            Some(3),
            "the deepest invocation that ran asked for it"
        );
    }

    #[test]
    fn a_transclusion_cycle_is_refused_at_the_bound() {
        // Page A transcludes B, B transcludes A: the shape a compose endpoint
        // meets, and until now a stack overflow.
        let runs = Arc::new(AtomicU32::new(0));
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(
                    Exact::new("urn:page:a"),
                    ouroboros("urn:page:b", Arc::clone(&runs)),
                )
                .bind(
                    Exact::new("urn:page:b"),
                    ouroboros("urn:page:a", Arc::clone(&runs)),
                ),
        ))
        .with_max_depth(5);
        let err = block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:page:a")),
            &Capability::root(),
        ))
        .unwrap_err();
        // a(0) b(1) a(2) b(3) a(4) b(5) — then a at depth 6 is refused.
        assert!(
            matches!(&err, Error::DepthExceeded { depth: 6, target } if target.as_str() == "urn:page:a"),
            "{err:?}"
        );
        assert_eq!(runs.load(Ordering::SeqCst), 6);
    }

    #[test]
    fn a_chain_shorter_than_the_bound_is_unaffected_and_the_default_is_sixty_four() {
        // c1 sources c2 sources c3: three invocations at depths 0, 1, 2.
        let chain = |from: &'static str, to: Option<&'static str>| {
            crate::endpoint::AsyncFnEndpoint::new(from, move |inv: &Invocation<'_>| {
                Box::pin(async move {
                    let below = match to {
                        Some(next) => inv.source(&iri(next)).await?.bytes,
                        None => Vec::new(),
                    };
                    let mut bytes = inv.depth().to_string().into_bytes();
                    bytes.extend(below);
                    Ok(Representation::new(ReprType::new("text/plain"), bytes).cacheable())
                })
            })
        };
        let space = || {
            Arc::new(
                EndpointSpace::new()
                    .bind(Exact::new("urn:c1"), chain("c1", Some("urn:c2")))
                    .bind(Exact::new("urn:c2"), chain("c2", Some("urn:c3")))
                    .bind(Exact::new("urn:c3"), chain("c3", None)),
            )
        };
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:c1"));

        // A bound the chain fits under: unaffected, and the depths are what they say.
        let fits = Kernel::new(space()).with_max_depth(2);
        assert_eq!(block_on(fits.issue(req(), &cap)).unwrap().bytes, b"012");
        // One short: the deepest hop is refused, and the error names it.
        let tight = Kernel::new(space()).with_max_depth(1);
        let err = block_on(tight.issue(req(), &cap)).unwrap_err();
        assert!(
            matches!(&err, Error::DepthExceeded { depth: 2, target } if target.as_str() == "urn:c3"),
            "{err:?}"
        );
        // The default budget is DEFAULT_MAX_DEPTH: a self-sourcer runs 65 times.
        let runs = Arc::new(AtomicU32::new(0));
        let default = Kernel::new(Arc::new(EndpointSpace::new().bind(
            Exact::new("urn:self"),
            ouroboros("urn:self", Arc::clone(&runs)),
        )));
        let err =
            block_on(default.issue(Request::new(Verb::Source, iri("urn:self")), &cap)).unwrap_err();
        assert!(
            matches!(err, Error::DepthExceeded { depth, .. } if depth == DEFAULT_MAX_DEPTH + 1),
            "{err:?}"
        );
        assert_eq!(runs.load(Ordering::SeqCst), DEFAULT_MAX_DEPTH + 1);
        assert_eq!(DEFAULT_MAX_DEPTH, 64);
    }

    #[test]
    fn fan_out_branches_inherit_the_depth() {
        // A spawned branch is one deeper than the invocation that fanned out —
        // exactly as a sequential `issue` would be — so the budget holds across
        // the spawn: at bound 1 the branches run at depth 1; at bound 0 they are
        // refused, and the parent sees the typed error per branch.
        let depth_reporter = || {
            FnEndpoint::new("depth", |inv: &Invocation<'_>| {
                Ok(Representation::new(
                    ReprType::new("text/plain"),
                    inv.depth().to_string().into_bytes(),
                ))
            })
        };
        let spread = || {
            crate::endpoint::AsyncFnEndpoint::new("spread", |inv: &Invocation<'_>| {
                Box::pin(async move {
                    let results = inv
                        .fan_out(vec![
                            Request::new(Verb::Source, iri("urn:depth")),
                            Request::new(Verb::Source, iri("urn:depth")),
                        ])
                        .await;
                    let mut bytes = Vec::new();
                    for result in results {
                        match result {
                            Ok(repr) => bytes.extend(repr.bytes),
                            Err(Error::DepthExceeded { depth, .. }) => {
                                bytes.extend(format!("refused@{depth}").into_bytes())
                            }
                            Err(e) => return Err(e),
                        }
                        bytes.push(b',');
                    }
                    Ok(Representation::new(ReprType::new("text/plain"), bytes))
                })
            })
        };
        let build = |max_depth: u32| {
            Kernel::new(Arc::new(
                EndpointSpace::new()
                    .bind(Exact::new("urn:depth"), depth_reporter())
                    .bind(Exact::new("urn:spread"), spread()),
            ))
            .with_max_depth(max_depth)
            .into_scheduled(Arc::new(InlineSpawner))
        };
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:spread"));
        assert_eq!(
            block_on(build(1).issue(req(), &cap)).unwrap().bytes,
            b"1,1,"
        );
        assert_eq!(
            block_on(build(0).issue(req(), &cap)).unwrap().bytes,
            b"refused@1,refused@1,"
        );
    }

    #[test]
    fn a_depth_refusal_swallowed_into_a_fallback_is_not_cached() {
        // B.7's caching obligation, met through hole B rather than trivially: the
        // refusal itself never reaches the store, and a composite that catches it
        // and returns `.cacheable()` is forced uncacheable — so a shallower request
        // is never served a result that was computed at the bound.
        let runs = Arc::new(AtomicU32::new(0));
        let kernel = Kernel::new(Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:data:leaf"), leaf("x"))
                .bind(
                    Exact::new("urn:test:fallback"),
                    fallback_over(
                        "urn:data:leaf",
                        |e| matches!(e, Error::DepthExceeded { .. }),
                        Arc::clone(&runs),
                    ),
                ),
        ))
        .with_max_depth(0);
        let cap = Capability::root();
        let req = || Request::new(Verb::Source, iri("urn:test:fallback"));
        assert_eq!(
            block_on(kernel.issue(req(), &cap)).unwrap().bytes,
            b"fallback"
        );
        assert_eq!(
            block_on(kernel.issue(req(), &cap)).unwrap().bytes,
            b"fallback"
        );
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        assert_eq!(kernel.cache_len(), 0);
    }

    // ---- urn:kernel:bindings: the binding-change thread, and the floor memo ----
    use crate::grammar::Bindings;
    use crate::space::Resolved;

    /// A root whose bindings can change under a running kernel — the shape a
    /// discovery mount table or a module host has, which none of core's own spaces
    /// do. The kernel cannot see the swap; only the caller of `rebind` can say so.
    struct Swappable(RwLock<EndpointSpace>);
    impl Swappable {
        fn over(space: EndpointSpace) -> Arc<Self> {
            Arc::new(Swappable(RwLock::new(space)))
        }
        fn rebind(&self, space: EndpointSpace) {
            *self.0.write().expect("swappable lock") = space;
        }
    }
    impl Space for Swappable {
        fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
            self.0
                .read()
                .expect("swappable lock")
                .resolve(request, scope)
        }
        fn entries(&self) -> Option<Vec<SpaceEntry>> {
            self.0.read().expect("swappable lock").entries()
        }
    }

    /// A second endpoint to bind under `urn:test:to-upper`, distinguishable from
    /// `to-upper` by id in every face.
    fn shout() -> FnEndpoint {
        FnEndpoint::new("shout", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), b"!".to_vec()).cacheable())
        })
        .with_description(Description::new("shout").verb(Verb::Source))
    }

    #[test]
    fn a_binding_change_recomputes_every_self_description_face() {
        let root = Swappable::over(
            EndpointSpace::new().bind(Exact::new("urn:test:to-upper"), builtins::to_upper()),
        );
        let kernel = Kernel::with_meta_renderer(root.clone(), Arc::new(EchoIdRenderer));
        let cap = Capability::root();
        let text = |req: Request| -> Result<String> {
            block_on(kernel.issue(req, &cap)).map(|r| String::from_utf8(r.bytes).unwrap())
        };
        let catalog = || Request::new(Verb::Source, iri("urn:kernel:catalog"));
        let actions = || Request::new(Verb::Source, iri("urn:kernel:actions"));
        let meta = || Request::new(Verb::Meta, iri("urn:test:to-upper"));
        let validate = || {
            Request::new(Verb::Source, iri("urn:kernel:validate"))
                .with_arg(
                    "action",
                    ArgRef::Inline(b"urn:ikigai:endpoint:to-upper:action:source".to_vec()),
                )
                .with_arg("args", ArgRef::Inline(b"in=x".to_vec()))
        };

        // All four faces describe the first root, and all four are cached.
        assert!(text(catalog()).unwrap().lines().any(|l| l == "to-upper"));
        assert!(text(actions()).unwrap().contains("urn:test:to-upper"));
        assert_eq!(text(meta()).unwrap(), "to-upper");
        let report = text(validate()).unwrap();
        assert!(report.contains("sh:conforms true"), "{report}");
        for req in [catalog(), actions(), meta(), validate()] {
            assert!(
                kernel.is_cached(&req, &cap),
                "{} should be cached",
                req.target
            );
        }

        // The root changes under the kernel: the same name binds a different
        // endpoint, a new name appears, the old id is gone. The kernel cannot see
        // it — every face is still served from cache — which is exactly why the
        // party that changed the root has to say so.
        root.rebind(
            EndpointSpace::new()
                .bind(Exact::new("urn:test:to-upper"), shout())
                .bind(Exact::new("urn:test:echo"), builtins::echo()),
        );
        assert_eq!(
            text(meta()).unwrap(),
            "to-upper",
            "stale until the thread is cut"
        );
        assert!(kernel.is_cached(&catalog(), &cap));

        kernel.bindings_changed();

        // Every face is invalidated, recomputes, and SHOWS the new binding.
        for req in [catalog(), actions(), meta(), validate()] {
            assert!(
                !kernel.is_cached(&req, &cap),
                "{} should be invalidated",
                req.target
            );
        }
        let body = text(catalog()).unwrap();
        assert!(body.contains("shout") && body.contains("echo"), "{body}");
        assert!(!body.lines().any(|l| l == "to-upper"), "{body}");
        assert!(text(actions()).unwrap().contains("urn:test:echo"));
        assert_eq!(text(meta()).unwrap(), "shout");
        let err = text(validate()).unwrap_err();
        assert!(
            err.to_string().contains("no endpoint with id `to-upper`"),
            "{err}"
        );
    }

    #[test]
    fn a_transrepted_meta_face_hangs_from_the_bindings_thread_too() {
        // The canonical rendering is one face; a transrepted one is produced by a
        // sub-issue through a selected transreptor and re-marked cacheable. Both
        // are descriptions of a binding, so both go when the binding set changes.
        let kernel = meta_kernel();
        let cap = Capability::root();
        let rep = meta_as(&kernel, "urn:test:to-upper", "application/rdf+xml");
        assert!(rep.threads().contains(&Thread::from(BINDINGS_THREAD)));
        assert!(String::from_utf8(rep.bytes).unwrap().starts_with("RDFXML("));
        let req = || {
            Request::new(Verb::Meta, iri("urn:test:to-upper"))
                .with_arg("as", ArgRef::Inline(b"application/rdf+xml".to_vec()))
        };
        assert!(kernel.is_cached(&req(), &cap));
        kernel.bindings_changed();
        assert!(!kernel.is_cached(&req(), &cap));
    }

    #[test]
    fn the_resource_form_cuts_the_bindings_thread_and_the_floor_memo() {
        // `sink urn:kernel:cut urn:kernel:bindings` — the form for an endpoint or a
        // peer — is the same cut as `bindings_changed()`: the faces AND the memo go.
        let root = Swappable::over(
            EndpointSpace::new().bind(Exact::new("urn:test:to-upper"), builtins::to_upper()),
        );
        let kernel = Kernel::with_meta_renderer(root.clone(), Arc::new(EchoIdRenderer));
        let cap = Capability::root();
        let catalog = || Request::new(Verb::Source, iri("urn:kernel:catalog"));
        block_on(kernel.issue(catalog(), &cap)).unwrap();
        let upper = Request::new(Verb::Source, iri("urn:test:to-upper"))
            .with_arg("in", ArgRef::Inline(b"x".to_vec()));
        block_on(kernel.issue(upper, &cap)).unwrap();
        assert_eq!(kernel.floors.len(), 1, "to-upper's floor is memoized");

        root.rebind(EndpointSpace::new().bind(Exact::new("urn:test:to-upper"), shout()));
        block_on(kernel.issue(cut_request(BINDINGS_THREAD), &cap)).unwrap();

        assert!(!kernel.is_cached(&catalog(), &cap));
        assert_eq!(kernel.floors.len(), 0, "the memo goes with the thread");
        let body =
            String::from_utf8(block_on(kernel.issue(catalog(), &cap)).unwrap().bytes).unwrap();
        assert!(body.contains("shout"), "{body}");
    }

    #[test]
    fn an_ordinary_sink_does_not_cut_the_bindings_thread() {
        // A write changes STATE, not the binding set: the auto-cut fires on the
        // target's own thread, and the catalog and the memo stand.
        let cell = FnEndpoint::new("cell", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), b"ok".to_vec()).cacheable())
        })
        .with_description(Description::new("cell").verb(Verb::Source).verb(Verb::Sink));
        let space = EndpointSpace::new().bind(Exact::new("urn:test:cell"), cell);
        let kernel = Kernel::with_meta_renderer(Arc::new(space), Arc::new(EchoIdRenderer));
        let cap = Capability::root();
        let catalog = || Request::new(Verb::Source, iri("urn:kernel:catalog"));
        let read = || Request::new(Verb::Source, iri("urn:test:cell"));
        block_on(kernel.issue(catalog(), &cap)).unwrap();
        block_on(kernel.issue(read(), &cap)).unwrap();
        assert!(kernel.is_cached(&read(), &cap));
        assert_eq!(kernel.floors.len(), 1);

        let write = Request::new(Verb::Sink, iri("urn:test:cell"))
            .with_arg("content", ArgRef::Inline(b"v".to_vec()));
        block_on(kernel.issue(write, &cap)).unwrap();

        assert!(!kernel.is_cached(&read(), &cap), "the auto-cut still fires");
        assert!(
            kernel.is_cached(&catalog(), &cap),
            "a write changes state, not the binding set"
        );
        assert_eq!(kernel.floors.len(), 1, "the memo is untouched by a write");
    }

    /// Counts its own `describe()` calls — the per-request cost ledger #22 is
    /// about — and declares a floor, or not, as the test needs.
    struct Described {
        describes: Arc<AtomicU32>,
        requires: Option<&'static str>,
    }
    #[async_trait::async_trait]
    impl Endpoint for Described {
        async fn invoke(&self, _inv: &Invocation<'_>) -> Result<Representation> {
            Ok(Representation::new(ReprType::new("text/plain"), b"d".to_vec()).cacheable())
        }
        fn name(&self) -> &str {
            "described"
        }
        fn describe(&self) -> Description {
            self.describes.fetch_add(1, Ordering::SeqCst);
            let mut spec = crate::describe::ActionSpec::new(Verb::Source);
            if let Some(scope) = self.requires {
                spec = spec.requires(scope);
            }
            Description::new("described").action(spec)
        }
    }
    fn described(requires: Option<&'static str>) -> (Described, Arc<AtomicU32>) {
        let describes = Arc::new(AtomicU32::new(0));
        (
            Described {
                describes: describes.clone(),
                requires,
            },
            describes,
        )
    }

    #[test]
    fn the_floor_describes_an_endpoint_once_until_the_bindings_change() {
        let (endpoint, describes) = described(Some("urn:cap:demo:read"));
        let space = EndpointSpace::new().bind(Exact::new("urn:test:d"), endpoint);
        let kernel = Kernel::new(Arc::new(space));
        let holder = Capability::scoped(["urn:cap:demo:read"]);
        let other = Capability::scoped(["urn:cap:other"]);
        let req = || Request::new(Verb::Source, iri("urn:test:d"));
        for _ in 0..5 {
            block_on(kernel.issue(req(), &holder)).unwrap();
        }
        // A different capability is a different cache key but the same endpoint:
        // the memoized floor refuses it without describing again — the memo is
        // keyed by the endpoint, the cache by the authority, and neither leaks.
        let err = block_on(kernel.issue(req(), &other)).unwrap_err();
        assert!(matches!(err, Error::Denied(_)), "{err:?}");
        assert_eq!(
            describes.load(Ordering::SeqCst),
            1,
            "described once, floored six times"
        );
        kernel.bindings_changed();
        block_on(kernel.issue(req(), &holder)).unwrap();
        assert_eq!(
            describes.load(Ordering::SeqCst),
            2,
            "a binding change re-describes"
        );
    }

    /// An overlay that answers with a STAND-IN endpoint while a flag is set — the
    /// shape of throttle's over-budget substitute, whose contract is not the real
    /// endpoint's (ikigai-throttle #14 was the stand-in's description leaking the
    /// real one's absence of a floor).
    struct Switch {
        real: Arc<dyn Endpoint>,
        stand_in: Arc<dyn Endpoint>,
        over: AtomicBool,
    }
    impl Space for Switch {
        fn resolve(&self, request: &Request, _scope: &Scope) -> Resolution {
            if request.target.as_str() != "urn:test:limited" {
                return Resolution::Miss;
            }
            let endpoint = if self.over.load(Ordering::SeqCst) {
                &self.stand_in
            } else {
                &self.real
            };
            Resolution::Hit(Resolved::new(Arc::clone(endpoint), Bindings::default()))
        }
    }

    #[test]
    fn a_swapped_endpoint_is_floored_on_its_own_contract() {
        let (real, _) = described(None);
        let (stand_in, _) = described(Some("urn:cap:limited:admin"));
        let switch = Arc::new(Switch {
            real: Arc::new(real),
            stand_in: Arc::new(stand_in),
            over: AtomicBool::new(false),
        });
        let kernel = Kernel::new(switch.clone());
        let cap = Capability::scoped(["urn:cap:something"]);
        let req = || Request::new(Verb::Source, iri("urn:test:limited"));

        // The real endpoint is public: admitted, cached, and its floor memoized.
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert!(kernel.is_cached(&req(), &cap));
        assert_eq!(kernel.floors.len(), 1);

        // Over budget: the SAME request resolves to the stand-in, which declares a
        // scope this caller lacks. Identity is the endpoint, not the name, so the
        // stand-in gets its own entry and the memoized public floor is not applied
        // to it — and the cached representation, which the floor guards, is not
        // served around it either.
        switch.over.store(true, Ordering::SeqCst);
        let err = block_on(kernel.issue(req(), &cap)).unwrap_err();
        assert!(matches!(err, Error::Denied(_)), "{err:?}");
        assert_eq!(
            kernel.floors.len(),
            2,
            "one entry per endpoint, not per name"
        );

        // Back under budget: the real endpoint's entry still stands, still public.
        switch.over.store(false, Ordering::SeqCst);
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(kernel.floors.len(), 2);
    }

    /// A wrapper endpoint that delegates its contract, over a space that wraps
    /// the resolved endpoint in a FRESH `Arc` on every resolution — the shape of
    /// every ikigai-throttle governor today.
    struct Wrapped(Arc<dyn Endpoint>);
    #[async_trait::async_trait]
    impl Endpoint for Wrapped {
        async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
            self.0.invoke(inv).await
        }
        fn describe(&self) -> Description {
            self.0.describe()
        }
    }
    struct WrapEveryTime(EndpointSpace);
    impl Space for WrapEveryTime {
        fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
            self.0
                .resolve(request, scope)
                .map_endpoint(|inner| Arc::new(Wrapped(inner)) as Arc<dyn Endpoint>)
        }
    }

    #[test]
    fn a_per_resolution_wrapper_is_bounded_and_floored_correctly() {
        let (open, _) = described(None);
        let (gated, _) = described(Some("urn:cap:demo:read"));
        let inner = EndpointSpace::new()
            .bind(Exact::new("urn:test:open"), open)
            .bind(Exact::new("urn:test:gated"), gated);
        let kernel = Kernel::new(Arc::new(WrapEveryTime(inner)));
        let cap = Capability::scoped(["urn:cap:other"]);
        // Alternate two contracts through freshly allocated wrappers, each dropped
        // before the next is allocated — the pattern under which an allocator hands
        // the same address back. The memo's weak reservation is what keeps a gated
        // wrapper from ever being served an open one's floor; past the bound the
        // dead entries are swept and the addresses become reusable, legitimately.
        for i in 0..(FLOOR_MEMO_BOUND + 64) {
            let open =
                block_on(kernel.issue(Request::new(Verb::Source, iri("urn:test:open")), &cap));
            assert!(open.is_ok(), "iteration {i}: open is public");
            let gated =
                block_on(kernel.issue(Request::new(Verb::Source, iri("urn:test:gated")), &cap));
            assert!(
                matches!(gated, Err(Error::Denied(_))),
                "iteration {i}: gated stays gated: {gated:?}"
            );
        }
        assert!(
            kernel.floors.len() <= FLOOR_MEMO_BOUND,
            "the memo is bounded: {}",
            kernel.floors.len()
        );
    }

    /// `n` live endpoints, each counting its describes on one shared counter.
    fn live_endpoints(
        n: usize,
        requires: Option<&'static str>,
    ) -> (Vec<Arc<dyn Endpoint>>, Arc<AtomicU32>) {
        let describes = Arc::new(AtomicU32::new(0));
        let endpoints = (0..n)
            .map(|_| {
                Arc::new(Described {
                    describes: describes.clone(),
                    requires,
                }) as Arc<dyn Endpoint>
            })
            .collect();
        (endpoints, describes)
    }

    #[test]
    fn a_memo_over_its_bound_degrades_gracefully() {
        // ledger #791. Measured before the fix (release, 200 000 accesses after warmup):
        // one live endpoint over the bound took a random-access memo from no misses to
        // 10%, a round-robin one to EVERY access missing, and a live set one under the
        // bound beside a per-resolution wrapper swept the whole memo on every insert.
        let req = Request::new(Verb::Source, iri("urn:test:d"));
        let cap = Capability::root();

        // Round-robin over one more live endpoint than the bound: the old full clear
        // missed every time; evicting a quarter misses about a quarter of the time.
        let (endpoints, describes) = live_endpoints(FLOOR_MEMO_BOUND + 1, None);
        let memo = FloorMemo::default();
        for endpoint in &endpoints {
            memo.unsatisfied(endpoint, &req, &cap, None);
        }
        let before = describes.load(Ordering::SeqCst);
        let accesses = 4 * endpoints.len();
        for endpoint in endpoints.iter().cycle().take(accesses) {
            memo.unsatisfied(endpoint, &req, &cap, None);
        }
        let misses = (describes.load(Ordering::SeqCst) - before) as usize;
        assert!(
            misses * 2 < accesses,
            "{misses} of {accesses} round-robin accesses missed"
        );

        // A live set just under the bound beside a fresh endpoint per request: an
        // insert that does not sweep grows the memo by one (a fresh allocation never
        // lands on a reserved address), so `len` not growing is a sweep. The old memo
        // swept on every insert; now at least a quarter of the bound separates two.
        let (stable, _) = live_endpoints(FLOOR_MEMO_BOUND - 1, None);
        let memo = FloorMemo::default();
        for endpoint in &stable {
            memo.unsatisfied(endpoint, &req, &cap, None);
        }
        let inserts = 2 * FLOOR_MEMO_BOUND;
        let mut sweeps = 0;
        for _ in 0..inserts {
            let before = memo.len();
            let (fresh, _) = live_endpoints(1, None);
            memo.unsatisfied(&fresh[0], &req, &cap, None);
            if memo.len() <= before {
                sweeps += 1;
            }
            assert!(memo.len() <= FLOOR_MEMO_BOUND, "bounded: {}", memo.len());
        }
        assert!(
            sweeps <= inserts / (FLOOR_MEMO_BOUND - FLOOR_MEMO_LOW) + 1,
            "{sweeps} sweeps in {inserts} inserts"
        );
    }

    #[test]
    fn the_memo_stays_correct_while_endpoints_die_on_other_threads() {
        // The published critical annotation on the sweep claimed its `strong_count`
        // read races the endpoints' drops and can lose a live entry. This is a stress
        // test, not a proof: threads allocate an open or a gated endpoint, floor it
        // through ONE memo, and drop it, past the bound several times over, so sweeps
        // run while other threads drop endpoints, insert, and read long-lived ones.
        // What it would catch is the failure that matters — a wrong floor (an endpoint
        // served a dead one's contract at a reused address) or a panic. A removed live
        // entry is not a failure at all, only a re-describe; see `FloorMemo`.
        let memo = FloorMemo::default();
        let (open, _) = live_endpoints(1, None);
        let (gated, _) = live_endpoints(1, Some("urn:cap:demo:read"));
        let cap = Capability::scoped(["urn:cap:other"]);
        let threads = 8;
        let rounds = FLOOR_MEMO_BOUND;
        std::thread::scope(|scope| {
            for t in 0..threads {
                let (memo, open, gated, cap) = (&memo, &open[0], &gated[0], &cap);
                scope.spawn(move || {
                    let req = Request::new(Verb::Source, iri("urn:test:d"));
                    for i in 0..rounds {
                        let gate = (t + i) % 2 == 0;
                        let (fresh, _) = live_endpoints(1, gate.then_some("urn:cap:demo:read"));
                        let lacking = memo.unsatisfied(&fresh[0], &req, cap, None);
                        assert_eq!(lacking.is_some(), gate, "thread {t} round {i}: fresh");
                        drop(fresh);
                        assert!(
                            memo.unsatisfied(open, &req, cap, None).is_none(),
                            "open stays open"
                        );
                        assert!(
                            memo.unsatisfied(gated, &req, cap, None).is_some(),
                            "gated stays gated"
                        );
                    }
                });
            }
        });
        assert!(memo.len() <= FLOOR_MEMO_BOUND, "bounded: {}", memo.len());
    }

    // ── A contract that changes while it stays bound (ledger #1579) ──────────────

    /// What one [`Living`] endpoint currently declares: its id, and the scope its
    /// Source requires, if any.
    type Contract = Arc<Mutex<(&'static str, Option<&'static str>)>>;

    /// An endpoint whose CONTRACT changes while it stays bound, which is what a mount
    /// is when its peer narrows what it serves: nothing on the mounting side cuts the
    /// binding thread. `describe()` reads the current contract on every call, with the
    /// caching the test chose.
    struct Living {
        contract: Contract,
        caching: ContractCaching,
    }
    #[async_trait::async_trait]
    impl Endpoint for Living {
        async fn invoke(&self, _inv: &Invocation<'_>) -> Result<Representation> {
            Ok(Representation::new(ReprType::new("text/plain"), b"ok".to_vec()).cacheable())
        }
        fn name(&self) -> &str {
            "living"
        }
        fn describe(&self) -> Description {
            let (id, requires) = *self.contract.lock().expect("contract lock");
            let mut spec = crate::describe::ActionSpec::new(Verb::Source);
            if let Some(scope) = requires {
                spec = spec.requires(scope);
            }
            let mut description = Description::new(id).action(spec);
            description.contract_caching = self.caching;
            description
        }
    }

    /// A kernel with a settable clock over one [`Living`] endpoint at
    /// `urn:test:living`, first declaring id `v1` and no floor.
    fn living_kernel(caching: ContractCaching) -> (Kernel, TestClock, Contract) {
        let contract: Contract = Arc::new(Mutex::new(("v1", None)));
        let space = EndpointSpace::new().bind(
            Exact::new("urn:test:living"),
            Living {
                contract: contract.clone(),
                caching,
            },
        );
        let clock = TestClock::at(1_000_000);
        let kernel = Kernel::with_meta_renderer(Arc::new(space), Arc::new(EchoIdRenderer))
            .with_clock(Arc::new(clock.clone()));
        (kernel, clock, contract)
    }

    fn living_meta() -> Request {
        Request::new(Verb::Meta, iri("urn:test:living"))
    }

    fn text_of(kernel: &Kernel, request: Request) -> String {
        let rep = block_on(kernel.issue(request, &Capability::root())).unwrap();
        String::from_utf8(rep.bytes).unwrap()
    }

    #[test]
    fn a_static_contract_is_kept_until_the_bindings_change() {
        // The default, and the behavior ledger #1579 found: the clock moves an hour and
        // the description changes, and Meta still answers the old contract, because only
        // a cut of the binding thread invalidates it.
        let (kernel, clock, contract) = living_kernel(ContractCaching::UntilRebind);
        assert_eq!(text_of(&kernel, living_meta()), "v1");
        contract.lock().unwrap().0 = "v2";
        clock.set(1_000_000 + 3_600_000);
        assert_eq!(
            text_of(&kernel, living_meta()),
            "v1",
            "stale until a rebind"
        );
        kernel.bindings_changed();
        assert_eq!(text_of(&kernel, living_meta()), "v2");
    }

    #[test]
    fn a_bounded_contract_is_described_again_after_its_max_age() {
        let (kernel, clock, contract) =
            living_kernel(ContractCaching::MaxAge(std::time::Duration::from_secs(5)));
        assert_eq!(text_of(&kernel, living_meta()), "v1");
        assert!(kernel.is_cached(&living_meta(), &Capability::root()));
        contract.lock().unwrap().0 = "v2";
        // Inside the bound the cached answer stands.
        clock.set(1_004_999);
        assert_eq!(
            text_of(&kernel, living_meta()),
            "v1",
            "kept within the bound"
        );
        // Past it, the next Meta describes again and shows the change.
        clock.set(1_005_000);
        assert!(!kernel.is_cached(&living_meta(), &Capability::root()));
        assert_eq!(text_of(&kernel, living_meta()), "v2");
        // And the binding thread still cuts a bounded answer early.
        contract.lock().unwrap().0 = "v3";
        kernel.bindings_changed();
        assert_eq!(text_of(&kernel, living_meta()), "v3");
    }

    #[test]
    fn a_volatile_or_clockless_bounded_contract_is_never_kept() {
        let (kernel, _clock, contract) = living_kernel(ContractCaching::Volatile);
        assert_eq!(text_of(&kernel, living_meta()), "v1");
        assert!(!kernel.is_cached(&living_meta(), &Capability::root()));
        contract.lock().unwrap().0 = "v2";
        assert_eq!(text_of(&kernel, living_meta()), "v2");

        // A bound needs a clock to be measured against: without one, nothing is kept,
        // never kept forever.
        let contract: Contract = Arc::new(Mutex::new(("v1", None)));
        let space = EndpointSpace::new().bind(
            Exact::new("urn:test:living"),
            Living {
                contract: contract.clone(),
                caching: ContractCaching::MaxAge(std::time::Duration::from_secs(5)),
            },
        );
        let kernel = Kernel::with_meta_renderer(Arc::new(space), Arc::new(EchoIdRenderer));
        assert_eq!(text_of(&kernel, living_meta()), "v1");
        assert!(!kernel.is_cached(&living_meta(), &Capability::root()));
        contract.lock().unwrap().0 = "v2";
        assert_eq!(text_of(&kernel, living_meta()), "v2");
    }

    #[test]
    fn a_transrepted_meta_face_keeps_the_contract_bound_too() {
        // The other Meta path: a face the renderer cannot emit is transrepted from the
        // canonical Turtle and comes back cacheable on its own; the bound still applies.
        let contract: Contract = Arc::new(Mutex::new(("v1", None)));
        let space = EndpointSpace::new()
            .bind(
                Exact::new("urn:test:living"),
                Living {
                    contract: contract.clone(),
                    caching: ContractCaching::MaxAge(std::time::Duration::from_secs(5)),
                },
            )
            .bind(Exact::new("urn:rdf:transrept"), stub_rdf_transrept());
        let clock = TestClock::at(1_000_000);
        let kernel = Kernel::with_meta_renderer(Arc::new(space), Arc::new(TurtleishRenderer))
            .with_clock(Arc::new(clock.clone()));
        let face = || {
            String::from_utf8(meta_as(&kernel, "urn:test:living", "application/rdf+xml").bytes)
                .unwrap()
        };
        assert!(face().contains("\"v1\""));
        contract.lock().unwrap().0 = "v2";
        clock.set(1_004_999);
        assert!(face().contains("\"v1\""), "kept within the bound");
        clock.set(1_005_000);
        assert!(face().contains("\"v2\""), "described again past it");
    }

    #[test]
    fn the_floor_memo_honors_the_contract_bound() {
        // The floor is derived from the description too: a peer that starts requiring a
        // scope is enforced locally once the bound passes, not only after a rebind.
        let (kernel, clock, contract) =
            living_kernel(ContractCaching::MaxAge(std::time::Duration::from_secs(5)));
        let caller = Capability::scoped(["urn:cap:other"]);
        let read = || Request::new(Verb::Source, iri("urn:test:living"));
        block_on(kernel.issue(read(), &caller)).unwrap();
        contract.lock().unwrap().1 = Some("urn:cap:demo:read");
        clock.set(1_004_999);
        // Within the bound the memo stands; the cache would serve the read anyway, so
        // ask Exists, which the floor checks with the Source requires.
        let exists = || Request::new(Verb::Exists, iri("urn:test:living"));
        block_on(kernel.issue(exists(), &caller)).unwrap();
        clock.set(1_005_000);
        let err = block_on(kernel.issue(exists(), &caller)).unwrap_err();
        assert!(matches!(err, Error::Denied(_)), "{err:?}");

        // Volatile: never memoized, so the change is enforced on the next dispatch.
        let (kernel, _clock, contract) = living_kernel(ContractCaching::Volatile);
        block_on(kernel.issue(exists(), &caller)).unwrap();
        assert_eq!(kernel.floors.len(), 0, "a volatile floor is not memoized");
        contract.lock().unwrap().1 = Some("urn:cap:demo:read");
        let err = block_on(kernel.issue(exists(), &caller)).unwrap_err();
        assert!(matches!(err, Error::Denied(_)), "{err:?}");
    }

    #[test]
    fn every_face_built_from_a_bounded_contract_keeps_its_bound() {
        // The catalog, the manifold, validate and explain are derived from descriptions
        // too. Each is kept no longer than the bound of the contracts it read, and
        // describes the new contract after it.
        let (kernel, clock, contract) =
            living_kernel(ContractCaching::MaxAge(std::time::Duration::from_secs(5)));
        let root = Capability::root();
        // Validate is asked by a caller the new contract will refuse, so its report
        // changes with the contract (a conforming report names no contract).
        let caller = Capability::scoped(["urn:cap:other"]);
        let catalog = || Request::new(Verb::Source, iri("urn:kernel:catalog"));
        let actions = || {
            Request::new(Verb::Source, iri("urn:kernel:actions"))
                .with_arg("as", ArgRef::Inline(b"text/turtle".to_vec()))
        };
        let explain = || {
            Request::new(Verb::Source, iri("urn:kernel:explain"))
                .with_arg("target", ArgRef::Inline(b"urn:test:living".to_vec()))
                .with_arg("as", ArgRef::Inline(b"text/turtle".to_vec()))
        };
        let validate = || {
            Request::new(Verb::Source, iri("urn:kernel:validate"))
                .with_arg("endpoint", ArgRef::Inline(b"urn:test:living".to_vec()))
                .with_arg("verb", ArgRef::Inline(b"source".to_vec()))
        };
        let validated = || {
            let rep = block_on(kernel.issue(validate(), &caller)).unwrap();
            String::from_utf8(rep.bytes).unwrap()
        };
        let faces = [catalog, actions, explain];
        for face in faces {
            let body = text_of(&kernel, face());
            assert!(body.contains("v1"), "{}: {body}", face().target);
            assert!(
                kernel.is_cached(&face(), &root),
                "{} is cached",
                face().target
            );
        }
        assert!(validated().contains("sh:conforms true"));
        assert!(kernel.is_cached(&validate(), &caller));

        *contract.lock().unwrap() = ("v2", Some("urn:cap:demo:read"));
        clock.set(1_004_999);
        for face in faces {
            let kept = kernel.is_cached(&face(), &root);
            assert!(kept, "{} kept within the bound", face().target);
        }
        assert!(kernel.is_cached(&validate(), &caller));

        clock.set(1_005_000);
        for face in faces {
            assert!(
                !kernel.is_cached(&face(), &root),
                "{} expired",
                face().target
            );
            let body = text_of(&kernel, face());
            assert!(body.contains("v2"), "{}: {body}", face().target);
        }
        assert!(!kernel.is_cached(&validate(), &caller));
        let report = validated();
        assert!(report.contains("sh:conforms false"), "{report}");
    }

    // ── The cache-status probe over a mount (ledger #1884) ─────────────────────────

    /// What a [`Forwarded`] endpoint currently declares as `separator`'s default: a
    /// peer's contract, which can change while the name stays bound.
    type SeparatorDefault = Arc<Mutex<&'static str>>;

    /// A space shaped like ikigai-cli's `MountedRemote`: every resolution hands out a
    /// FRESH endpoint, so the floor memo (keyed by allocation) never hits, and a `Meta`
    /// RESOLUTION asks the peer at once (ledger #1146), which is what `metas` counts.
    struct Mountish {
        metas: AtomicU32,
        runs: Arc<AtomicU32>,
        default: SeparatorDefault,
        cacheable: bool,
        caching: ContractCaching,
    }
    impl Mountish {
        fn new(cacheable: bool, caching: ContractCaching) -> Arc<Self> {
            Arc::new(Mountish {
                metas: AtomicU32::new(0),
                runs: Arc::new(AtomicU32::new(0)),
                default: Arc::new(Mutex::new(" ")),
                cacheable,
                caching,
            })
        }
        fn metas(&self) -> u32 {
            self.metas.load(Ordering::SeqCst)
        }
        fn runs(&self) -> u32 {
            self.runs.load(Ordering::SeqCst)
        }
    }
    impl Space for Mountish {
        fn resolve(&self, request: &Request, _scope: &Scope) -> Resolution {
            if request.target.as_str() != "urn:mnt:peer:doc" {
                return Resolution::Miss;
            }
            if request.verb == Verb::Meta {
                self.metas.fetch_add(1, Ordering::SeqCst);
            }
            let endpoint = Forwarded {
                runs: self.runs.clone(),
                default: *self.default.lock().expect("default lock"),
                cacheable: self.cacheable,
                caching: self.caching,
            };
            Resolution::Hit(Resolved::new(Arc::new(endpoint), Bindings::default()))
        }
    }

    /// The endpoint a [`Mountish`] resolves to: declares `separator` with the peer's
    /// current default, answers `[separator]`, and counts its runs.
    struct Forwarded {
        runs: Arc<AtomicU32>,
        default: &'static str,
        cacheable: bool,
        caching: ContractCaching,
    }
    #[async_trait::async_trait]
    impl Endpoint for Forwarded {
        async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            let separator = inv.inline_str("separator")?;
            let answer = Representation::new(
                ReprType::new("text/plain"),
                format!("[{separator}]").into_bytes(),
            );
            Ok(if self.cacheable {
                answer.cacheable()
            } else {
                answer
            })
        }
        fn describe(&self) -> Description {
            let mut description = Description::new("forwarded")
                .verb(Verb::Source)
                .input(crate::describe::ArgSpec::new("separator").default_value(self.default));
            description.contract_caching = self.caching;
            description
        }
    }

    fn mounted_read() -> Request {
        Request::new(Verb::Source, iri("urn:mnt:peer:doc"))
    }

    fn mounted_read_with(separator: &str) -> Request {
        mounted_read().with_arg("separator", ArgRef::Inline(separator.as_bytes().to_vec()))
    }

    /// Ledger #1884. ikigai-cli's `Resolver::issue_as` probes `is_cached` before every
    /// read, and since 0.1.105 the probe read the declared defaults through a `Meta`
    /// resolution, which a mount answers by asking its peer: one peer round trip per hot
    /// read (on 0.1.106: ten `Meta`s for ten reads). The probe now asks only for a name
    /// the kernel has not served, so the first read reads the contract and no other does.
    #[test]
    fn a_hot_mounted_read_does_not_ask_the_peer_from_the_cache_probe() {
        const N: u32 = 10;
        let space = Mountish::new(false, ContractCaching::UntilRebind);
        let kernel = Kernel::new(space.clone());
        let root = Capability::root();
        for _ in 0..N {
            // The resolver's order: probe, then issue.
            assert!(!kernel.is_cached(&mounted_read(), &root), "never cached");
            let answer = block_on(kernel.issue(mounted_read(), &root)).unwrap();
            assert_eq!(answer.bytes, b"[ ]", "the declared default is filled");
        }
        assert_eq!(
            space.runs(),
            N,
            "an uncacheable answer is computed every time"
        );
        assert_eq!(
            space.metas(),
            1,
            "only the first probe reads the contract by a Meta resolution"
        );
    }

    /// Ledger #1884, the agreement half: the probe prefills exactly what the issue path
    /// served the name with, so it keys a defaulted read and its spelled-out twin as the
    /// one entry they are, from either side, and a caller's own value as another entry.
    /// A binding change forgets what the probe knew.
    #[test]
    fn the_probe_keys_a_mounted_read_as_the_issue_path_served_it() {
        let root = Capability::root();
        let space = Mountish::new(true, ContractCaching::UntilRebind);
        let kernel = Kernel::new(space.clone());
        assert!(!kernel.is_cached(&mounted_read(), &root));
        assert_eq!(space.metas(), 1, "a name never served is read by a Meta");
        block_on(kernel.issue(mounted_read(), &root)).unwrap();
        assert!(kernel.is_cached(&mounted_read(), &root), "keyed as served");
        assert!(
            kernel.is_cached(&mounted_read_with(" "), &root),
            "the spelled-out twin is the same entry"
        );
        assert!(
            !kernel.is_cached(&mounted_read_with(","), &root),
            "a caller's own value is another entry"
        );
        block_on(kernel.issue(mounted_read_with(" "), &root)).unwrap();
        assert_eq!(space.runs(), 1, "served from the one entry");
        assert_eq!(
            space.metas(),
            1,
            "and no probe after the first asked the peer"
        );

        // Served only spelled out: the probe still knows the name's defaults.
        let space = Mountish::new(true, ContractCaching::UntilRebind);
        let kernel = Kernel::new(space.clone());
        block_on(kernel.issue(mounted_read_with(" "), &root)).unwrap();
        assert!(kernel.is_cached(&mounted_read(), &root));
        assert_eq!(space.metas(), 0);

        // The peer changes the default while the name stays bound: the next served read
        // keys under the new one, and the probe follows it from there.
        *space.default.lock().unwrap() = ",";
        assert_eq!(
            block_on(kernel.issue(mounted_read(), &root)).unwrap().bytes,
            b"[,]"
        );
        assert!(kernel.is_cached(&mounted_read(), &root));
        assert!(kernel.is_cached(&mounted_read_with(","), &root));
        assert_eq!(space.metas(), 0);

        kernel.bindings_changed();
        assert_eq!(
            kernel.probes.len(),
            0,
            "a binding change clears the probe memo"
        );
        let _ = kernel.is_cached(&mounted_read(), &root);
        assert_eq!(
            space.metas(),
            1,
            "so the next probe reads the contract again"
        );
    }

    #[test]
    fn old_resolution_must_not_restore_probe_defaults_after_bindings_changed() {
        use std::sync::mpsc;
        struct Paused {
            mount: Arc<Mountish>,
            started: Mutex<Option<mpsc::Sender<()>>>,
            resume: Mutex<mpsc::Receiver<()>>,
        }
        impl Space for Paused {
            fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
                let result = self.mount.resolve(request, scope);
                if request.verb == Verb::Source {
                    let started = self.started.lock().unwrap().take();
                    if let Some(started) = started {
                        started.send(()).unwrap();
                        self.resume.lock().unwrap().recv().unwrap();
                    }
                }
                result
            }
        }
        let mount = Mountish::new(true, ContractCaching::UntilRebind);
        let (started_tx, started_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let kernel = Arc::new(Kernel::new(Arc::new(crate::Threaded::new(
            Arc::new(Paused {
                mount: mount.clone(),
                started: Mutex::new(Some(started_tx)),
                resume: Mutex::new(resume_rx),
            }),
            "urn:test:probe-space",
        ))));
        let old_kernel = kernel.clone();
        let old = std::thread::spawn(move || {
            block_on(old_kernel.issue(mounted_read(), &Capability::root())).unwrap()
        });
        started_rx.recv().unwrap();
        *mount.default.lock().unwrap() = ",";
        kernel.cut("urn:test:probe-space");
        kernel.bindings_changed();
        assert_eq!(
            block_on(kernel.issue(mounted_read(), &Capability::root()))
                .unwrap()
                .bytes,
            b"[,]"
        );
        resume_tx.send(()).unwrap();
        assert_eq!(old.join().unwrap().bytes, b"[ ]");
        assert!(
            kernel.is_cached(&mounted_read(), &Capability::root()),
            "probe must use the new default"
        );
    }

    /// The probe memo keeps a contract no longer than the description allows: a
    /// volatile one is never kept, so every probe reads it, and a bounded one is read
    /// again once its bound runs out on the kernel's clock.
    #[test]
    fn the_probe_memo_honors_the_contract_caching_bound() {
        let root = Capability::root();
        let space = Mountish::new(false, ContractCaching::Volatile);
        let kernel = Kernel::new(space.clone());
        for _ in 0..3 {
            let _ = kernel.is_cached(&mounted_read(), &root);
            block_on(kernel.issue(mounted_read(), &root)).unwrap();
        }
        assert_eq!(
            space.metas(),
            3,
            "a volatile contract is read on every probe"
        );
        assert_eq!(kernel.probes.len(), 0);

        let space = Mountish::new(
            false,
            ContractCaching::MaxAge(std::time::Duration::from_secs(5)),
        );
        let clock = TestClock::at(1_000_000);
        let kernel = Kernel::new(space.clone()).with_clock(Arc::new(clock.clone()));
        block_on(kernel.issue(mounted_read(), &root)).unwrap();
        clock.set(1_004_999);
        let _ = kernel.is_cached(&mounted_read(), &root);
        assert_eq!(space.metas(), 0, "kept within the bound");
        clock.set(1_005_000);
        let _ = kernel.is_cached(&mounted_read(), &root);
        assert_eq!(space.metas(), 1, "read again once the bound runs out");
    }

    /// Every crate-private wrapper of one endpoint passes `Endpoint::meta_failure` through
    /// (ledger #4079), one per wrapper kind; the public ones (`Confine`, `Threaded` and a
    /// dynamic space's) are pinned end to end in `tests/meta_failure.rs`.
    #[test]
    fn crate_private_wrappers_pass_meta_failure_through() {
        struct Down;
        #[async_trait::async_trait]
        impl Endpoint for Down {
            async fn invoke(&self, _inv: &Invocation<'_>) -> Result<Representation> {
                Err(Error::Unavailable("down".into()))
            }
            fn meta_failure(&self) -> Option<Error> {
                Some(Error::Unavailable("down".into()))
            }
            fn checks_arguments_remotely(&self) -> bool {
                true
            }
        }
        let inner: Arc<dyn Endpoint> = Arc::new(Down);
        let projected = crate::forward::Projected {
            inner: Arc::clone(&inner),
            description: Description::new("projected"),
        };
        let settling = SettleReferences {
            inner: Arc::clone(&inner),
            pending: Vec::new(),
        };
        let stored = Representation::new(ReprType::new("text/plain"), b"old".to_vec()).into_body();
        let revalidating = Revalidate {
            inner: Arc::clone(&inner),
            offer: Arc::new(crate::cache::Offer::for_test(stored)),
        };
        let wrappers: [(&str, &dyn Endpoint); 3] = [
            ("Projected", &projected),
            ("SettleReferences", &settling),
            ("Revalidate", &revalidating),
        ];
        for (kind, wrapper) in wrappers {
            assert!(
                matches!(wrapper.meta_failure(), Some(Error::Unavailable(_))),
                "{kind} hides the inner endpoint's Meta failure"
            );
            // And `Endpoint::checks_arguments_remotely` (ledger #5328): a wrapped mount is
            // still checked by its peer, never by this kernel against a stale copy.
            assert!(
                wrapper.checks_arguments_remotely(),
                "{kind} hides that the inner endpoint's arguments are checked remotely"
            );
        }
        // And over an endpoint that can describe itself, each answers `None`.
        let fine: Arc<dyn Endpoint> = Arc::new(crate::builtins::echo());
        assert!(SettleReferences {
            inner: fine,
            pending: Vec::new()
        }
        .meta_failure()
        .is_none());
        let fine: Arc<dyn Endpoint> = Arc::new(crate::builtins::echo());
        assert!(!SettleReferences {
            inner: fine,
            pending: Vec::new()
        }
        .checks_arguments_remotely());
    }
}

#[cfg(test)]
mod overlapping_miss_tests {
    use super::*;
    use futures::{channel::oneshot, executor::block_on, task::noop_waker};
    use std::{
        future::Future,
        sync::Mutex,
        task::{Context, Poll},
    };

    fn setup() -> (Kernel, Arc<Mutex<Vec<oneshot::Receiver<()>>>>) {
        let gates = Arc::new(Mutex::new(Vec::<oneshot::Receiver<()>>::new()));
        let endpoint_gates = gates.clone();
        let endpoint = crate::AsyncFnEndpoint::new("gate", move |_| {
            let receiver = endpoint_gates.lock().unwrap().remove(0);
            Box::pin(async move {
                receiver
                    .await
                    .map_err(|_| Error::Endpoint("gate failed".into()))?;
                Ok(
                    Representation::new(crate::ReprType::new("text/plain"), b"ok".to_vec())
                        .cacheable(),
                )
            })
        });
        let space = crate::EndpointSpace::new().bind(
            crate::UriTemplate::parse("urn:gate:{id}").unwrap(),
            endpoint,
        );
        (Kernel::new(Arc::new(space)), gates)
    }

    fn request(id: &str) -> Request {
        Request::new(
            Verb::Source,
            crate::Iri::parse(format!("urn:gate:{id}")).unwrap(),
        )
    }

    fn gate(gates: &Mutex<Vec<oneshot::Receiver<()>>>) -> oneshot::Sender<()> {
        let (sender, receiver) = oneshot::channel();
        gates.lock().unwrap().push(receiver);
        sender
    }

    fn pending<F: Future>(future: std::pin::Pin<&mut F>) {
        let waker = noop_waker();
        assert!(matches!(
            future.poll(&mut Context::from_waker(&waker)),
            Poll::Pending
        ));
    }

    #[test]
    fn same_key_overlaps_and_hit_does_not() {
        let (kernel, gates) = setup();
        let kernel = kernel
            .with_overlap_counting(true)
            .with_cache_policy(Arc::new(crate::Lru::default()));
        let first_gate = gate(&gates);
        let second_gate = gate(&gates);
        let cap = Capability::root();
        let mut first = Box::pin(kernel.issue(request("a"), &cap));
        let mut second = Box::pin(kernel.issue(request("a"), &cap));
        pending(first.as_mut());
        pending(second.as_mut());
        assert_eq!(kernel.cache.counts().miss_overlapping, 1);
        let inspect = Request::new(Verb::Source, crate::Iri::parse("urn:kernel:cache").unwrap());
        let readout = block_on(kernel.issue(inspect, &cap)).unwrap();
        // The cache readout itself also misses on its first lookup.
        let readout = std::str::from_utf8(&readout.bytes).unwrap();
        assert!(
            readout
                .lines()
                .any(|line| line == "  overlapping misses  1 (of 3 misses)"),
            "{readout}"
        );
        first_gate.send(()).unwrap();
        block_on(first).unwrap();
        let before = kernel.cache.counts();
        block_on(kernel.issue(request("a"), &cap)).unwrap();
        assert_eq!(
            kernel.cache.counts(),
            crate::CacheCounts {
                hits: before.hits + 1,
                ..before
            }
        );
        second_gate.send(()).unwrap();
        block_on(second).unwrap();
    }

    #[test]
    fn default_kernel_does_not_count_overlapping_misses() {
        let (kernel, gates) = setup();
        let _first_gate = gate(&gates);
        let _second_gate = gate(&gates);
        let cap = Capability::root();
        let mut first = std::pin::pin!(kernel.issue(request("a"), &cap));
        let mut second = std::pin::pin!(kernel.issue(request("a"), &cap));
        pending(first.as_mut());
        pending(second.as_mut());
        let counts = kernel.cache.counts();
        assert_eq!(counts.miss_never, 2);
        assert_eq!(counts.miss_overlapping, 0);
        let inspect = Request::new(Verb::Source, crate::Iri::parse("urn:kernel:cache").unwrap());
        let readout = block_on(kernel.issue(inspect, &cap)).unwrap();
        assert!(std::str::from_utf8(&readout.bytes).unwrap().lines().any(|line| {
            line == "  overlapping misses  not counted (enable with Kernel::with_overlap_counting(true))"
        }));
    }

    #[test]
    fn different_keys_do_not_overlap() {
        let (kernel, gates) = setup();
        let kernel = kernel.with_overlap_counting(true);
        let first_gate = gate(&gates);
        let second_gate = gate(&gates);
        let cap = Capability::root();
        let mut first = Box::pin(kernel.issue(request("a"), &cap));
        let mut second = Box::pin(kernel.issue(request("b"), &cap));
        pending(first.as_mut());
        pending(second.as_mut());
        assert_eq!(kernel.cache.counts().miss_overlapping, 0);
        first_gate.send(()).unwrap();
        second_gate.send(()).unwrap();
        block_on(first).unwrap();
        block_on(second).unwrap();
    }

    #[test]
    fn failure_releases_key() {
        let (kernel, gates) = setup();
        let kernel = kernel.with_overlap_counting(true);
        let first_gate = gate(&gates);
        let second_gate = gate(&gates);
        let cap = Capability::root();
        drop(first_gate);
        assert!(block_on(kernel.issue(request("a"), &cap)).is_err());
        let mut second = Box::pin(kernel.issue(request("a"), &cap));
        pending(second.as_mut());
        assert_eq!(kernel.cache.counts().miss_overlapping, 0);
        second_gate.send(()).unwrap();
        block_on(second).unwrap();
    }

    #[test]
    fn cancellation_releases_key() {
        let (kernel, gates) = setup();
        let kernel = kernel.with_overlap_counting(true);
        let _first_gate = gate(&gates);
        let second_gate = gate(&gates);
        let cap = Capability::root();
        let mut first = Box::pin(kernel.issue(request("a"), &cap));
        pending(first.as_mut());
        drop(first);
        let mut second = Box::pin(kernel.issue(request("a"), &cap));
        pending(second.as_mut());
        assert_eq!(kernel.cache.counts().miss_overlapping, 0);
        second_gate.send(()).unwrap();
        block_on(second).unwrap();
    }
}

#[cfg(test)]
mod leaf_registry_tests {
    use super::*;

    /// An opaque wrapper, built afresh for every resolution (an access log's shape).
    struct Wrap(Arc<dyn Endpoint>);

    #[async_trait::async_trait]
    impl Endpoint for Wrap {
        async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
            self.0.invoke(inv).await
        }
        fn name(&self) -> &str {
            self.0.name()
        }
    }

    struct Fresh(Arc<dyn Space>);

    impl Space for Fresh {
        fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
            self.0
                .resolve(request, scope)
                .map_endpoint(|e| Arc::new(Wrap(e)) as Arc<dyn Endpoint>)
        }
    }

    const CELLS: usize = 200;

    /// A cell's changeable answer.
    type Value = Arc<std::sync::Mutex<&'static str>>;

    /// `CELLS` instances at `urn:leaf:{i}`, each answering its own changeable value, and
    /// `urn:filler:{i}` made once each and kept live. The sweep evicts whichever entries
    /// come first in the registry's map order, so a test watches many cells and acts on
    /// those the sweep forgot (at a quarter of the registry per sweep, some always are).
    struct Cells {
        cells: Vec<(Arc<dyn Endpoint>, Value)>,
        made: std::sync::Mutex<std::collections::HashMap<String, Arc<dyn Endpoint>>>,
    }

    impl Cells {
        fn new() -> Arc<Self> {
            let cells = (0..CELLS)
                .map(|_| {
                    let value = Arc::new(std::sync::Mutex::new("v1"));
                    let v = Arc::clone(&value);
                    let cell: Arc<dyn Endpoint> =
                        Arc::new(crate::FnEndpoint::new("cell", move |_| {
                            Ok(Representation::new(
                                crate::ReprType::new("text/plain"),
                                v.lock().unwrap().as_bytes().to_vec(),
                            )
                            .cacheable())
                        }));
                    (cell, value)
                })
                .collect();
            Arc::new(Cells {
                cells,
                made: Default::default(),
            })
        }
    }

    impl Space for Cells {
        fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
            let target = request.target.as_str();
            let endpoint = match target.strip_prefix("urn:leaf:") {
                Some(i) => Arc::clone(&self.cells[i.parse::<usize>().unwrap()].0),
                None => Arc::clone(
                    self.made
                        .lock()
                        .unwrap()
                        .entry(target.to_string())
                        .or_insert_with(|| {
                            // Uncacheable, so the fillers fill the leaf registry and
                            // never push the cells' entries out of the cache.
                            Arc::new(crate::FnEndpoint::new("filler", |_| {
                                Ok(Representation::new(
                                    crate::ReprType::new("text/plain"),
                                    b"f".to_vec(),
                                ))
                            }))
                        }),
                ),
            };
            crate::EndpointSpace::new()
                .bind_arc(crate::Exact::new(target), endpoint)
                .resolve(request, scope)
        }
    }

    fn read(kernel: &Kernel, target: &str) -> Vec<u8> {
        futures::executor::block_on(kernel.issue(
            Request::new(Verb::Source, Iri::parse(target).unwrap()),
            &Capability::root(),
        ))
        .unwrap()
        .bytes
    }

    #[test]
    fn a_sweep_that_evicts_a_live_instance_cuts_what_hangs_from_its_old_token() {
        // An identity is never forgotten while answers that hang from it are still cached:
        // a reload after the instance is re-identified under a new token reaches only the
        // new token's thread, so the sweep's evictions are cut too (`Registry::retired`).
        // Here the registry is filled directly, so the cut waits for the reload.
        let cells = Cells::new();
        let kernel = Kernel::new(Arc::clone(&cells) as Arc<dyn Space>).with_leaf_key(true);
        for i in 0..CELLS {
            // The first sighting: a chain key, hanging from the cell's first token.
            assert_eq!(read(&kernel, &format!("urn:leaf:{i}")), b"v1");
        }
        let mut fillers: Vec<Arc<dyn Endpoint>> = Vec::new();
        while cells
            .cells
            .iter()
            .all(|(cell, _)| kernel.leaf_ids.knows(cell))
        {
            for _ in 0..1100 {
                let f: Arc<dyn Endpoint> = Arc::new(crate::builtins::echo());
                kernel.leaf_ids.identify_once(&f);
                fillers.push(f);
            }
            assert!(fillers.len() < 20 * 1100, "never evicted");
        }
        let mut evicted = 0;
        for (i, (cell, value)) in cells.cells.iter().enumerate() {
            if kernel.leaf_ids.knows(cell) {
                continue;
            }
            evicted += 1;
            kernel.leaf_ids.identify_once(cell); // re-identified under a new token
            *value.lock().unwrap() = "v2";
            kernel.endpoint_reloaded(cell);
            assert!(
                kernel.leaf_ids.take_retired().is_empty(),
                "the reload cut them"
            );
            assert_eq!(
                read(&kernel, &format!("urn:leaf:{i}")),
                b"v2",
                "what the instance computed before the sweep is not served after a reload"
            );
        }
        assert!(evicted > 0);
    }

    #[test]
    fn a_sweep_that_evicts_a_live_instance_cuts_its_old_token_through_the_kernel() {
        // The same, with every identification made by the kernel's own reads: the cut
        // happens when the sweep does, so an evicted instance changed in place recomputes
        // even before any reload says so.
        let cells = Cells::new();
        let kernel = Kernel::new(Arc::clone(&cells) as Arc<dyn Space>).with_leaf_key(true);
        for i in 0..CELLS {
            assert_eq!(read(&kernel, &format!("urn:leaf:{i}")), b"v1");
        }
        let mut filler = 0;
        while cells
            .cells
            .iter()
            .all(|(cell, _)| kernel.leaf_ids.knows(cell))
        {
            for _ in 0..1100 {
                read(&kernel, &format!("urn:filler:{filler}"));
                filler += 1;
            }
            assert!(filler < 20 * 1100, "never evicted");
        }
        assert!(
            kernel.leaf_ids.take_retired().is_empty(),
            "the kernel took and cut them"
        );
        let mut evicted = 0;
        for (i, (cell, value)) in cells.cells.iter().enumerate() {
            if kernel.leaf_ids.knows(cell) {
                // Not forgotten, so not cut: still served from the cache.
                *value.lock().unwrap() = "v2";
                assert_eq!(read(&kernel, &format!("urn:leaf:{i}")), b"v1");
                continue;
            }
            evicted += 1;
            *value.lock().unwrap() = "v2";
            assert_eq!(read(&kernel, &format!("urn:leaf:{i}")), b"v2");
        }
        assert!(evicted > 0);
    }

    #[test]
    fn a_declared_grant_does_not_register_an_instance_only_its_resolution_holds() {
        // The kernel's `answering` copy, taken only when grants are declared, is one more
        // strong count on the same instance: it is discounted (`Peeled::is_held_elsewhere`),
        // or every request would register a fresh wrapper and churn the registry.
        let leaf = crate::FnEndpoint::new("leaf", |_| {
            Ok(Representation::new(crate::ReprType::new("text/plain"), b"v".to_vec()).cacheable())
        });
        let doors: Arc<dyn Space> =
            Arc::new(crate::EndpointSpace::new().bind(crate::Exact::new("urn:leaf"), leaf));
        let kernel = Kernel::new(Arc::new(Fresh(Arc::clone(&doors))) as Arc<dyn Space>)
            .with_leaf_key(true)
            .with_grants(&Capability::root(), [("urn:other:", ["urn:cap:x"])]);
        for i in 0..50 {
            let scope = Scope::empty().with_named(
                Iri::parse(format!("urn:ctx:{i}")).unwrap(),
                Arc::new(crate::EndpointSpace::new()),
            );
            futures::executor::block_on(kernel.issue_in(
                Request::new(Verb::Source, Iri::parse("urn:leaf").unwrap()),
                &Capability::root(),
                scope,
            ))
            .unwrap();
        }
        assert_eq!(kernel.leaf_ids.len(), 0);
    }

    #[test]
    fn an_instance_only_its_resolution_holds_never_enters_the_leaf_registry() {
        // Ledger #4844: such an instance is gone when the resolution ends, so registering
        // it would only grow the registry (and take its write lock) once per request.
        let leaf = crate::FnEndpoint::new("leaf", |_| {
            Ok(Representation::new(crate::ReprType::new("text/plain"), b"v".to_vec()).cacheable())
        });
        let doors: Arc<dyn Space> =
            Arc::new(crate::EndpointSpace::new().bind(crate::Exact::new("urn:leaf"), leaf));
        for root in [
            Arc::new(Fresh(Arc::clone(&doors))) as Arc<dyn Space>,
            Arc::new(crate::Threaded::new(
                Arc::new(Fresh(Arc::clone(&doors))),
                "urn:route",
            )),
        ] {
            let kernel = Kernel::new(root).with_leaf_key(true);
            for _ in 0..3 {
                futures::executor::block_on(kernel.issue(
                    Request::new(Verb::Source, Iri::parse("urn:leaf").unwrap()),
                    &Capability::root(),
                ))
                .unwrap();
            }
            assert_eq!(kernel.leaf_ids.len(), 0);
        }
        // A bound instance does enter it.
        let kernel = Kernel::new(doors).with_leaf_key(true);
        futures::executor::block_on(kernel.issue(
            Request::new(Verb::Source, Iri::parse("urn:leaf").unwrap()),
            &Capability::root(),
        ))
        .unwrap();
        assert_eq!(kernel.leaf_ids.len(), 1);
    }
}
