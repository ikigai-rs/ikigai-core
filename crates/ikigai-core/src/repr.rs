use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};

use crate::body::Body;
use crate::content::ContentId;
use crate::hashing::{feed_bytes, feed_str};
use crate::media::{media_type_essence, push_parameter_value};
use crate::thread_set::ThreadSet;

/// A **golden thread**: a named validity token a cached representation can depend
/// on.
///
/// A thread has identity but no representation — it names a piece of state whose
/// change should invalidate caches. Cutting a thread ([`Kernel::cut`](crate::Kernel::cut))
/// invalidates every cached representation that depended on it, directly or
/// transitively through composition. By convention a thread's name is the IRI of
/// the state it tracks (e.g. `urn:file:notes.txt`, `urn:person:alice`), so a
/// `Sink` that mutates a resource — or an external watcher — cuts the thread named
/// after it.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct Thread(String);

impl Thread {
    /// A thread with the given name.
    pub fn new(name: impl Into<String>) -> Self {
        Thread(name.into())
    }

    /// The thread's name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for Thread {
    fn from(s: String) -> Self {
        Thread(s)
    }
}

impl From<&str> for Thread {
    fn from(s: &str) -> Self {
        Thread(s.to_string())
    }
}

impl fmt::Display for Thread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A representation type: a media type plus canonicalized parameters.
///
/// Parameters (e.g. `charset`, parse format) are part of the type so the cache
/// never conflates, say, a UTF-8 decode with a Latin-1 decode of the same bytes.
/// Parameters are stored sorted, giving a single canonical form.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Debug)]
pub struct ReprType {
    /// The media type, e.g. `text/turtle`.
    pub media_type: String,
    /// Canonicalized parameters (sorted by key).
    //
    // No `skip_serializing_if`: it would omit an empty map, which a
    // non-self-describing binary codec (postcard, used by the IPC wire) can't
    // round-trip. `default` still fills a missing field in self-describing formats.
    #[serde(default)]
    pub params: BTreeMap<String, String>,
}

impl ReprType {
    /// A representation type with no parameters.
    pub fn new(media_type: impl Into<String>) -> Self {
        ReprType {
            media_type: media_type.into(),
            params: BTreeMap::new(),
        }
    }

    /// Add or replace a parameter by case-insensitive name (builder style).
    pub fn with_param(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let mut key = key.into();
        key.make_ascii_lowercase();
        self.params
            .retain(|name, _| !name.eq_ignore_ascii_case(&key));
        self.params.insert(key, value.into());
        self
    }

    /// The canonical string form with sorted parameters and quoted values where needed.
    /// The essence and the names and charset value from `params` are ASCII-lowercased.
    pub fn canonical(&self) -> String {
        let mut s = media_type_essence(&self.media_type);
        // Preserve any parameters already included in the media_type field.
        if let Some(start) = self.media_type.find(';') {
            s.push_str(&self.media_type[start..]);
        }
        let mut params: Vec<_> = self
            .params
            .iter()
            .map(|(name, value)| (name.to_ascii_lowercase(), value))
            .collect();
        params.sort_unstable();
        for (name, value) in params {
            s.push(';');
            s.push_str(&name);
            s.push('=');
            if name == "charset" {
                push_parameter_value(&mut s, &value.to_ascii_lowercase());
            } else {
                push_parameter_value(&mut s, value);
            }
        }
        s
    }
}

impl fmt::Display for ReprType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical())
    }
}

/// An absolute instant, milliseconds since the Unix epoch.
///
/// A temporal corridor uses `Time` for [knowledge time](https://github.com/ikigai-rs/ikigai-core/blob/main/docs/design/time.md#knowledge-time-and-subject-time)
/// (the instant the world is read as of).
///
/// The kernel's notion of "now" is supplied by an injected [`Clock`](crate::Clock)
/// rather than read from the system directly, so pure resolution stays
/// deterministic for replay; a [`Time`] is just the value such a clock returns and
/// the deadline an [`Expiry::At`] is measured against. Plain `u64` millis: cheap,
/// `Ord`, serializable, and host-agnostic (system time natively, `Date.now()` in a
/// browser).
#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default, Serialize, Deserialize,
)]
pub struct Time(pub u64);

impl Time {
    /// A time from milliseconds since the Unix epoch.
    pub fn from_millis(millis: u64) -> Self {
        Time(millis)
    }

    /// Milliseconds since the Unix epoch.
    pub fn as_millis(self) -> u64 {
        self.0
    }

    /// This time advanced by `millis` (saturating), e.g. a `max-age` deadline
    /// computed as `now.plus_millis(max_age * 1000)`.
    pub fn plus_millis(self, millis: u64) -> Self {
        Time(self.0.saturating_add(millis))
    }
}

/// How long a representation stays valid in the cache.
///
/// A lattice from most- to least-volatile: [`Always`](Expiry::Always) (never
/// cached) › [`At`](Expiry::At) (cached until a deadline) › [`Never`](Expiry::Never)
/// (permanently cacheable). Time-based validity rides alongside golden threads —
/// an `At` entry is valid only while *both* its deadline is in the future and its
/// threads are uncut.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Expiry {
    /// Always expired — never cached. The safe default: an endpoint must opt in
    /// to caching (mirroring NetKernel, where a response with no expiry is volatile).
    #[default]
    Always,
    /// Cached until an absolute deadline (e.g. an HTTP `Cache-Control: max-age`
    /// turned into `now + max-age`). Evaluated against the kernel's injected
    /// [`Clock`](crate::Clock); a kernel with no clock cannot honor a deadline, so
    /// it declines to cache such a result rather than risk serving it forever.
    At(Time),
    /// Never expires — permanently cacheable. Correct for a pure function of
    /// content-addressed inputs, where the request identity fully determines the result.
    Never,
}

impl Expiry {
    /// The more restrictive (sooner-expiring) of two expiries — the cache *meet*.
    /// [`Always`](Expiry::Always) dominates (any volatile part makes the whole
    /// volatile); an [`At`](Expiry::At) deadline beats [`Never`](Expiry::Never);
    /// two deadlines take the earlier. Used to combine a result's own expiry with
    /// its dependencies', so a composite is never fresher than its most volatile part.
    pub fn most_restrictive(self, other: Expiry) -> Expiry {
        use Expiry::*;
        match (self, other) {
            (Always, _) | (_, Always) => Always,
            (At(a), At(b)) => At(a.min(b)),
            (At(t), Never) | (Never, At(t)) => At(t),
            (Never, Never) => Never,
        }
    }
}

/// Why an endpoint's answer is held uncached by this kernel.
///
/// Kernel-local diagnostic metadata, not serialized or part of representation
/// identity. Dependencies and other kernel causes are reported separately.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum UncachedReason {
    /// The endpoint itself declared the answer uncacheable (the default).
    Declared,
    /// A peer's answer, held here uncached because the peer's cuts do not reach
    /// this kernel. The peer may itself have declared the answer cacheable.
    Mounted,
}

/// The cache **provenance** an upstream pipe stage hands to the next: the expiry
/// and golden threads of whatever produced this request's *input*.
///
/// The kernel folds it into the result's effective cacheability via
/// [`issue_with_incoming`](crate::Kernel::issue_with_incoming), so cacheability
/// flows down a pipeline — `source <X> | transform` is no more cacheable than `X`,
/// and cutting `X`'s thread invalidates the transformed result too. A transform
/// that is itself a pure function of its input (e.g. RDF transreption) thus
/// *inherits* its source's cacheability rather than asserting its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provenance {
    /// The upstream representation's expiry.
    pub expiry: Expiry,
    /// The upstream representation's golden threads.
    pub threads: BTreeSet<Thread>,
}

impl Provenance {
    /// The provenance of an upstream representation: its expiry and threads.
    pub fn new(expiry: Expiry, threads: BTreeSet<Thread>) -> Self {
        Provenance { expiry, threads }
    }

    /// Whether this upstream limits the answer it feeds at all. One that never expires
    /// and hangs from nothing folds to nothing, so it is the same as no upstream.
    pub(crate) fn contributes(&self) -> bool {
        self.expiry != Expiry::Never || !self.threads.is_empty()
    }
}

/// What an ORIGIN says identifies the version of an answer it gave: an entity tag, a
/// last-modified date, or both (ledger #2534). Opaque to the kernel, which only keeps it
/// with the cached entry and hands it back to the endpoint when that entry expires by
/// time ([`Invocation::stale`](crate::Invocation::stale)), so the endpoint can ask the
/// origin "has it changed?" instead of fetching the body again.
///
/// Not the body's own [`Replay::validator`](crate::Replay::validator), which is a content id the
/// kernel computes: this one is the origin's, in whatever form the origin speaks (an
/// HTTP `ETag` / `Last-Modified` pair, a database row version in `etag`), and nothing
/// in core parses it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct OriginValidator {
    /// An opaque version tag (an HTTP entity tag, quotes and weak prefix included).
    pub etag: Option<String>,
    /// When the origin says the answer last changed, as the origin wrote it.
    pub last_modified: Option<String>,
}

/// The answer a time-expired cache entry offers its endpoint for revalidation
/// ([`Invocation::stale`](crate::Invocation::stale)): the origin validator it was stored
/// with and the type of the stored body. The body itself stays in the cache: an endpoint
/// that answers [`Representation::revalidated`] gets it served without producing it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stale {
    /// The origin validator the stored representation carries.
    pub validator: OriginValidator,
    /// The stored representation's type.
    pub repr_type: ReprType,
}

/// A typed value produced by an endpoint.
///
/// The body type `B` defaults to today's buffer, `Vec<u8>`, the way `HashMap` defaults
/// its hasher: every `Representation` written without a parameter is
/// `Representation<Vec<u8>>`, with the same constructors, the same public `bytes` field
/// and the same encoding on every wire. Stream-aware code says
/// [`Representation<Body>`](crate::Body) (ledger #2237): its `bytes` field holds a
/// [`Body`](crate::Body), which may be a buffer, a body that can be read again, or a
/// one-shot stream.
///
/// ★ **A default type parameter does not drive inference in an expression.**
/// `Representation::new(..)` infers because `new` exists only on
/// `impl Representation<Vec<u8>>`; a method shared by every body type (`cacheable`,
/// `with_expiry`, `depends_on`, …) infers from its receiver. The one shape that needs an
/// annotation is a bare path with nothing to infer from, e.g.
/// `let f = Representation::cacheable;` (E0282): write `Representation::<Vec<u8>>::cacheable`
/// or call it on a value. In a TYPE position (`-> Representation`, `Vec<Representation>`,
/// a turbofish `from_bytes::<Representation>`) the default applies as always.
///
/// The serde derive bounds the body by `Serialize`/`Deserialize`, so
/// `Representation<Vec<u8>>` encodes byte-for-byte as it did before the parameter existed
/// (`tests/repr_body_param.rs` pins postcard and JSON against 0.1.112) and
/// `Representation<Body>` does not encode at all.
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Representation<B = Vec<u8>> {
    /// The representation type.
    pub repr_type: ReprType,
    /// The representation's bytes: a `Vec<u8>` by default, a [`Body`](crate::Body) in
    /// `Representation<Body>`.
    pub bytes: B,
    /// Cache validity; defaults to [`Expiry::Always`] (uncacheable).
    #[serde(default)]
    pub expiry: Expiry,
    /// Golden threads this representation depends on (its cache *provenance*),
    /// what it carries about its origin, and an optional uncached reason.
    ///
    /// The threads are set by [`depends_on`](Representation::depends_on) and grown by
    /// the kernel, which unions in the threads of every sub-resource resolved while
    /// producing it — so a composite inherits its parts' threads and cutting any of them
    /// invalidates it. Kernel-local: **not serialized** (cache validity is a per-kernel
    /// concern, not part of a representation crossing a wire) and **not part of
    /// representation identity** (see the manual `PartialEq`).
    ///
    /// Shared, not owned: a cache hit clones the representation, and since 0.1.73
    /// every cacheable `Source`/`Exists` answer carries at least one thread (its own
    /// canonical target), so an owned set would cost a tree-node and a string
    /// allocation on every hit. `None` is the empty set and no origin, which is what
    /// every freshly built representation starts as — no allocation until a thread is
    /// declared or inherited. Measured: the second cut of hole A took the ~7 %
    /// hit-path cost of the first cut back down (formalism §10).
    ///
    /// The origin's validator ([`validated_by`](Representation::validated_by), ledger
    /// #2534) rides behind the same pointer rather than in a field of its own: a
    /// representation is held on every frame of a deep resolution, and the 65-deep chain
    /// test has next to no stack to spare for it to grow (ledger #2538).
    #[serde(skip)]
    facts: Option<Arc<Facts>>,
}

/// What a representation carries for the kernel and never across a wire: its golden
/// threads, its [`Origin`], and an endpoint-supplied uncached reason.
///
/// The threads are a shared [`ThreadSet`] (ledger #4581): a composite over one sub-request
/// holds its child's set plus its own name, not a copy of everything beneath it. The
/// public face, [`Representation::threads`]'s `&BTreeSet<Thread>`, is built from it the
/// first time it is asked for and kept beside it (`public`), so only a caller of that
/// accessor pays for it. Every change to `threads` resets `public`.
#[derive(Clone, Debug, Default)]
struct Facts {
    threads: ThreadSet,
    /// The cone's set for these threads (ledger #4681), built only when the kernel's cone
    /// validity is on. `None` says nothing when the threads are non-empty: the set was
    /// never built, or a later `depends_on` made it stale.
    cone: Option<Arc<crate::cone::ConeSet>>,
    public: OnceLock<BTreeSet<Thread>>,
    origin: Origin,
    uncached_reason: Option<UncachedReason>,
    /// The attempts made when the kernel returned this answer marked as computed across a
    /// change it depends on (ledger #4724, `Kernel::with_cut_retries`); `None` when unmarked.
    crossed_cut: Option<u32>,
}

/// What a representation carries about its origin (ledger #2534): the origin's
/// validator, kept with a cached entry so an entry that expires by time can be
/// revalidated through its endpoint rather than evicted; and whether it is a
/// [`revalidated`](Representation::revalidated) answer — not an answer at all but the
/// endpoint's word that the stale answer it was offered is still valid until the
/// deadline in `expiry`. The kernel never hands one of those back to a caller.
#[derive(Clone, Debug, Default)]
struct Origin {
    validator: Option<OriginValidator>,
    revalidated: bool,
}

impl Origin {
    fn is_empty(&self) -> bool {
        self.validator.is_none() && !self.revalidated
    }
}

/// The thread set of a representation that depends on nothing — what
/// [`Representation::threads`] hands back for `None`, so callers see one type.
static NO_THREADS: BTreeSet<Thread> = BTreeSet::new();

// Threads are cache provenance, not content: two representations with the same
// type and bytes are equal regardless of how their validity was tracked. (Also
// keeps wire round-trips equal, since `facts` is `serde(skip)`.)
impl<B: PartialEq> PartialEq for Representation<B> {
    fn eq(&self, other: &Self) -> bool {
        self.repr_type == other.repr_type
            && self.bytes == other.bytes
            && self.expiry == other.expiry
    }
}

impl<B: Eq> Eq for Representation<B> {}

impl Representation<Vec<u8>> {
    /// Build a representation from a type and bytes (uncacheable by default).
    pub fn new(repr_type: ReprType, bytes: impl Into<Vec<u8>>) -> Self {
        Representation {
            repr_type,
            bytes: bytes.into(),
            expiry: Expiry::Always,
            facts: None,
        }
    }

    /// The content address of this representation (its type and bytes together).
    pub fn content_id(&self) -> ContentId {
        let mut h = blake3::Hasher::new();
        feed_str(&mut h, "ikigai.repr.v0");
        feed_str(&mut h, &self.repr_type.canonical());
        feed_bytes(&mut h, &self.bytes);
        ContentId::from_hasher(h)
    }

    /// The endpoint's answer to a revalidation offer ([`Invocation::stale`]): the stale
    /// representation it was offered is **still valid until `until`** (ledger #2534). It
    /// carries no body; the kernel keeps the stored one, moves its deadline to `until`,
    /// serves it, and traces the step as revalidated
    /// ([`TraceState::Revalidated`](crate::TraceState::Revalidated)). The stored entry's
    /// origin validator is kept unless this answer carries one
    /// ([`validated_by`](Representation::validated_by)), which replaces it.
    ///
    /// Only an answer to an offer: an endpoint that answers this when it was offered
    /// nothing has no stored body to stand for, and the kernel refuses the answer.
    ///
    /// [`Invocation::stale`]: crate::Invocation::stale
    pub fn revalidated(until: Time) -> Self {
        let mut answer = Representation::new(ReprType::new(""), Vec::new());
        answer.expiry = Expiry::At(until);
        answer.facts = Some(Arc::new(Facts {
            threads: ThreadSet::new(),
            cone: None,
            public: OnceLock::new(),
            origin: Origin {
                validator: None,
                revalidated: true,
            },
            uncached_reason: None,
            crossed_cut: None,
        }));
        answer
    }

    /// This representation with its buffer as a [`Body::Bytes`] (no copy), keeping its
    /// type, expiry and threads.
    pub fn into_body(self) -> Representation<Body> {
        self.map_body(Body::from)
    }
}

impl Representation<Body> {
    /// Build a representation from a type and a [`Body`] (uncacheable by default).
    ///
    /// ```
    /// use ikigai_core::{Body, ReprType, Representation};
    ///
    /// let streamed = Representation::from_body(
    ///     ReprType::new("application/octet-stream"),
    ///     Body::once(futures::stream::iter([Ok(bytes::Bytes::from_static(b"chunk"))])),
    /// );
    /// assert!(streamed.bytes.is_one_shot());
    /// ```
    pub fn from_body(repr_type: ReprType, body: impl Into<Body>) -> Self {
        Representation {
            repr_type,
            bytes: body.into(),
            expiry: Expiry::Always,
            facts: None,
        }
    }

    /// Collect the body into a buffer under `max_bytes` ([`Body::collect`]: refused with
    /// `OverBudget` past the bound, never truncated), keeping the type, expiry and threads.
    pub async fn collect(self, max_bytes: usize) -> crate::Result<Representation> {
        let Representation {
            repr_type,
            bytes,
            expiry,
            facts,
        } = self;
        let bytes = bytes.collect(max_bytes).await?;
        Ok(Representation {
            repr_type,
            bytes: Vec::from(bytes),
            expiry,
            facts,
        })
    }

    /// Collect the body into a buffer under a run's byte pool ([`Body::collect_within`]:
    /// drawn as it is read, refused with `OverBudget` past the pool, never truncated),
    /// keeping the type, expiry and threads. What the kernel's bytes entry points do, and
    /// what an endpoint that buffers a body does through
    /// [`Invocation::collect`](crate::Invocation::collect).
    pub async fn collect_within(
        self,
        budget: &crate::MemoryBudget,
    ) -> crate::Result<Representation> {
        let Representation {
            repr_type,
            bytes,
            expiry,
            facts,
        } = self;
        let bytes = bytes.collect_within(budget).await?;
        Ok(Representation {
            repr_type,
            bytes: Vec::from(bytes),
            expiry,
            facts,
        })
    }

    /// The buffer, without awaiting, when the body is one: the kernel's bytes entry points
    /// take this path first, so the common case adds no async frame per nesting level
    /// (measured: the boxed async collect alone cost about 2 KiB of stack per level in a
    /// debug build). A buffer is handed over as it is, drawing on no budget: it is
    /// already in memory (ledger #2238). `Err(self)` for a streamed body, which the caller
    /// collects.
    pub(crate) fn into_buffer(self) -> std::result::Result<Representation, Self> {
        let Representation {
            repr_type,
            bytes,
            expiry,
            facts,
        } = self;
        match bytes {
            Body::Bytes(bytes) => Ok(Representation {
                repr_type,
                bytes: Vec::from(bytes),
                expiry,
                facts,
            }),
            other => Err(Representation {
                repr_type,
                bytes: other,
                expiry,
                facts,
            }),
        }
    }

    /// This answer with its buffer copied into a `Vec`, keeping its type, expiry and
    /// threads: what a cache hit hands a buffer caller. `None` when the body is not a
    /// buffer.
    pub(crate) fn copied(&self) -> Option<Representation> {
        Some(Representation {
            repr_type: self.repr_type.clone(),
            bytes: self.bytes.as_bytes()?.to_vec(),
            expiry: self.expiry,
            facts: self.facts.clone(),
        })
    }

    /// A second handle on this answer when its body can be read again (what the cache
    /// keeps and serves); `None` for a one-shot body.
    pub(crate) fn share(&self) -> Option<Representation<Body>> {
        Some(Representation {
            repr_type: self.repr_type.clone(),
            bytes: self.bytes.share()?,
            expiry: self.expiry,
            facts: self.facts.clone(),
        })
    }
}

impl From<Representation> for Representation<Body> {
    fn from(representation: Representation) -> Self {
        representation.into_body()
    }
}

impl<B> Representation<B> {
    /// Whether the kernel returned this answer **marked**: computed across a change to
    /// something it depends on, so it may equal no sequential evaluation (ledger #4724,
    /// `docs/design/validate-and-retry.md` §3). Set only on a kernel built with
    /// [`with_cut_retries`](crate::Kernel::with_cut_retries), and only on the answer to the
    /// outermost request, after its retries ran out or when it could not be retried. A
    /// stored answer is never marked, so a hit never carries it. Kernel-local: not
    /// serialized, and not part of the representation's identity.
    pub fn crossed_cut(&self) -> bool {
        self.crossed_cut_attempts().is_some()
    }

    /// How many attempts the kernel made before it returned this answer marked
    /// ([`crossed_cut`](Self::crossed_cut)); `None` when it is unmarked.
    pub fn crossed_cut_attempts(&self) -> Option<u32> {
        self.facts.as_deref().and_then(|facts| facts.crossed_cut)
    }

    /// Mark this answer as crossed after `attempts` attempts.
    pub(crate) fn mark_crossed(&mut self, attempts: u32) {
        Arc::make_mut(self.facts.get_or_insert_with(Default::default)).crossed_cut = Some(attempts);
    }

    /// The same representation over another body (builder): `f` maps the body, and the
    /// type, expiry and golden threads are kept as they are.
    pub fn map_body<C>(self, f: impl FnOnce(B) -> C) -> Representation<C> {
        Representation {
            repr_type: self.repr_type,
            bytes: f(self.bytes),
            expiry: self.expiry,
            facts: self.facts,
        }
    }

    /// Mark this representation permanently cacheable ([`Expiry::Never`]).
    pub fn cacheable(mut self) -> Self {
        self.expiry = Expiry::Never;
        self
    }

    /// Mark this representation cacheable until an absolute deadline
    /// ([`Expiry::At`]). The kernel serves it from cache only while its injected
    /// [`Clock`](crate::Clock) reads before `deadline` (and its golden threads are
    /// uncut); a clockless kernel declines to cache it.
    pub fn cacheable_until(mut self, deadline: Time) -> Self {
        self.expiry = Expiry::At(deadline);
        self
    }

    /// Set the expiry explicitly (builder).
    pub fn with_expiry(mut self, expiry: Expiry) -> Self {
        self.expiry = expiry;
        self
    }

    /// Hold this answer uncached for the given reason (builder).
    ///
    /// Sets [`Expiry::Always`]. A mount forwarding a peer's answer uses
    /// [`UncachedReason::Mounted`] because cuts on the peer cannot invalidate this
    /// kernel's cache. Plain uncacheable answers still report `declared`.
    /// The reason survives body conversions and cloning, but never crosses a wire.
    ///
    /// ```
    /// use ikigai_core::{Expiry, ReprType, Representation, UncachedReason};
    /// let peer = Representation::new(ReprType::new("text/plain"), b"hello".to_vec())
    ///     .cacheable();
    /// let held = peer.with_uncached_reason(UncachedReason::Mounted);
    /// assert_eq!(held.expiry, Expiry::Always);
    /// assert_eq!(held.uncached_reason(), Some(UncachedReason::Mounted));
    /// ```
    pub fn with_uncached_reason(mut self, reason: UncachedReason) -> Self {
        self.expiry = Expiry::Always;
        Arc::make_mut(self.facts.get_or_insert_with(Default::default)).uncached_reason =
            Some(reason);
        self
    }

    /// The endpoint's reason for an uncacheable answer. `None` when the answer's
    /// expiry allows caching; otherwise defaults to [`UncachedReason::Declared`].
    pub fn uncached_reason(&self) -> Option<UncachedReason> {
        (self.expiry == Expiry::Always).then(|| {
            self.facts
                .as_deref()
                .and_then(|facts| facts.uncached_reason)
                .unwrap_or(UncachedReason::Declared)
        })
    }

    /// Declare that this representation depends on a golden [`Thread`] (builder).
    ///
    /// When it is cached, cutting that thread invalidates it. A handler reading
    /// mutable state names the thread for that state (conventionally its IRI) and
    /// cuts it on write; an external watcher cuts it on change. Threads also
    /// propagate up through composition automatically, so a composer need only
    /// resolve its parts.
    pub fn depends_on(mut self, thread: impl Into<Thread>) -> Self {
        // Copy-on-write: facts shared with a cache entry are cloned before they change;
        // the set itself is persistent, so growing it shares what it held.
        let thread = thread.into();
        let facts = Arc::make_mut(self.facts.get_or_insert_with(Default::default));
        facts.threads = facts.threads.with_name(thread.as_str());
        // The cone's set no longer names every thread: drop it, and the kernel flattens.
        facts.cone = None;
        facts.public = OnceLock::new();
        self
    }

    /// Attach the origin's validator for this answer (builder; ledger #2534): an
    /// entity tag, a last-modified date, or both. When the answer is cached with an
    /// [`At`](Expiry::At) deadline and that deadline passes (and every golden thread it
    /// hangs from still stands), the kernel does not evict it: it invokes the endpoint
    /// again with the stale answer offered ([`Invocation::stale`](crate::Invocation::stale)),
    /// and an endpoint that answers [`revalidated`](Representation::revalidated) has the
    /// stored body served under the new deadline. An answer whose deadline is already
    /// at or before now can also be stored for revalidation: it is stale from the
    /// start, so every read asks the endpoint. Admission and cache bounds still apply.
    pub fn validated_by(mut self, validator: OriginValidator) -> Self {
        Arc::make_mut(self.facts.get_or_insert_with(Default::default))
            .origin
            .validator = Some(validator);
        self
    }

    /// The origin validator attached with [`validated_by`](Representation::validated_by).
    pub fn origin_validator(&self) -> Option<&OriginValidator> {
        self.facts.as_deref()?.origin.validator.as_ref()
    }

    /// Whether this is a [`revalidated`](Representation::revalidated) answer: no body,
    /// only "the stale answer is still valid until this answer's deadline".
    pub fn is_revalidated(&self) -> bool {
        self.facts
            .as_deref()
            .is_some_and(|facts| facts.origin.revalidated)
    }

    /// The golden threads this representation depends on: the full closure, by name.
    ///
    /// Built from the shared set the first time it is asked for, and kept, so a second
    /// call on the same representation (or a clone of it) costs nothing (ledger #4581).
    pub fn threads(&self) -> &BTreeSet<Thread> {
        self.facts.as_deref().map_or(&NO_THREADS, |facts| {
            facts.public.get_or_init(|| facts.threads.to_btree())
        })
    }

    /// The shared thread set (kernel use): what the kernel unions and stores without
    /// building the public face.
    pub(crate) fn thread_set(&self) -> &ThreadSet {
        static EMPTY: ThreadSet = ThreadSet::new();
        self.facts.as_deref().map_or(&EMPTY, |facts| &facts.threads)
    }

    /// The cone's set for this answer's threads, when the kernel built one (ledger #4681).
    pub(crate) fn cone(&self) -> Option<&Arc<crate::cone::ConeSet>> {
        self.facts.as_deref().and_then(|facts| facts.cone.as_ref())
    }

    /// How many sets (nodes) and child references (edges) this answer's cone set holds,
    /// each set counted once; `None` without one (ledger #4681, Step 4's memory readout).
    /// For tests and measurement only.
    #[doc(hidden)]
    pub fn cone_shape(&self) -> Option<(usize, usize)> {
        self.cone().map(|set| set.nodes_and_edges())
    }

    /// Install the cone's set (kernel use), beside the threads it names.
    pub(crate) fn with_cone(mut self, cone: Arc<crate::cone::ConeSet>) -> Self {
        Arc::make_mut(self.facts.get_or_insert_with(Default::default)).cone = Some(cone);
        self
    }

    /// Replace the thread set (kernel use: install the effective set after
    /// unioning in dependency threads). An empty set is stored as nothing.
    pub(crate) fn with_threads(mut self, threads: ThreadSet) -> Self {
        let origin = self
            .facts
            .as_deref()
            .map(|facts| facts.origin.clone())
            .unwrap_or_default();
        let uncached_reason = self
            .facts
            .as_deref()
            .and_then(|facts| facts.uncached_reason);
        self.facts =
            (!threads.is_empty() || !origin.is_empty() || uncached_reason.is_some()).then(|| {
                Arc::new(Facts {
                    threads,
                    cone: None,
                    public: OnceLock::new(),
                    origin,
                    uncached_reason,
                    crossed_cut: None,
                })
            });
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncached_reason_is_local_metadata_preserved_with_the_body_and_threads() {
        let plain = Representation::new(ReprType::new("text/plain"), b"hello".to_vec());
        let mounted = plain.clone().with_uncached_reason(UncachedReason::Mounted);
        assert_eq!(plain.uncached_reason(), Some(UncachedReason::Declared));
        assert_eq!(mounted, plain);
        assert_eq!(mounted.content_id(), plain.content_id());
        let wire = postcard::to_stdvec(&mounted).unwrap();
        assert_eq!(wire, postcard::to_stdvec(&plain).unwrap());
        let decoded: Representation = postcard::from_bytes(&wire).unwrap();
        assert_eq!(decoded.uncached_reason(), Some(UncachedReason::Declared));
        let converted = mounted
            .into_body()
            .with_threads(ThreadSet::new())
            .into_buffer()
            .unwrap();
        assert_eq!(converted.uncached_reason(), Some(UncachedReason::Mounted));
        assert_eq!(converted.cacheable().uncached_reason(), None);
    }

    #[test]
    fn canonical_sorts_params() {
        let t = ReprType::new("text/plain")
            .with_param("charset", "utf-8")
            .with_param("boundary", "x");
        assert_eq!(t.canonical(), "text/plain;boundary=x;charset=utf-8");
    }

    #[test]
    fn canonical_quotes_and_escapes_parameter_values() {
        let media = ReprType::new("text/example")
            .with_param("empty", "")
            .with_param("label", "Red; Blue")
            .with_param("marker", "A\"B\\C");
        let expected = r#"text/example;empty="";label="Red; Blue";marker="A\"B\\C""#;
        assert_eq!(media.to_string(), expected);
        assert!(crate::media_types_agree(
            &media.to_string(),
            r#"Text/Example; MARKER="A\"B\\\C"; LABEL="Red; Blue"; EMPTY="""#,
        ));
    }

    #[test]
    fn canonical_media_type_and_parameter_names_are_case_insensitive() {
        let mixed = ReprType::new("Text/Example")
            .with_param("CHARSET", "UTF-8")
            .with_param("LABEL", "Red");
        let lower = ReprType::new("text/example")
            .with_param("charset", "utf-8")
            .with_param("label", "Red");
        assert_eq!(mixed.canonical(), lower.canonical());
    }

    #[test]
    fn with_param_replaces_the_same_name_across_case() {
        let media = ReprType::new("text/example")
            .with_param("LEVEL", "one")
            .with_param("level", "two");
        assert_eq!(media.canonical(), "text/example;level=two");
        assert_eq!(media.params.len(), 1);
    }

    #[test]
    fn type_is_part_of_identity() {
        let utf8 = Representation::new(
            ReprType::new("text/plain").with_param("charset", "utf-8"),
            b"hi".to_vec(),
        );
        let latin1 = Representation::new(
            ReprType::new("text/plain").with_param("charset", "latin-1"),
            b"hi".to_vec(),
        );
        assert_ne!(utf8.content_id(), latin1.content_id());
        assert_eq!(utf8.content_id(), utf8.clone().content_id());
    }
}
