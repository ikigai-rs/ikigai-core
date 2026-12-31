//! **Spaces that change while the kernel runs** (ledger #2006): a space that gains
//! and loses doors without the kernel's root being replaced, and a space that lives
//! for one request or one session.
//!
//! These use the same threading mechanism as [`Threaded`]: a space that resolves through an inner
//! space and records both hits and misses against the space's own thread (a dependency
//! the kernel records, not a declared golden thread). Cutting that
//! thread invalidates the cached answers that depend on those resolutions, with no
//! cache-walking code in the space.
//!
//! - **A transient or session space** is a `Threaded` over a fixed inner space, with a
//!   thread named for the session ([`Threaded::session`],
//!   `urn:iki:space:session:{id}`). The host injects it as a corridor for the
//!   session's requests; ending the session is cutting its thread. Nothing else needs
//!   freeing: the corridor is dropped with the last request that carried it.
//! - **A swappable space** ([`Swappable`]) holds host-built doors and replaces, cuts,
//!   and reports them together.
//! - **A dynamic space** ([`DynamicSpace`]) uses `Swappable` to install doors rebuilt
//!   from a **declaration resource** (the Turtle `urn:kernel:topology`
//!   emits, in the `ik:` arrangement vocabulary). The mechanism is NetKernel's
//!   DynamicSpaceAccessor: the dynamic part is a space INSIDE a fixed host space, so the
//!   kernel's root never changes.
//!
//! # Why the rebuild happens outside resolution
//!
//! [`Space::resolve`] is synchronous and holds no issuer, so unlike NetKernel's
//! accessor this space cannot re-read its declaration when a request arrives. The host
//! reads it instead, when the declaration's golden thread is cut: the kernel already
//! reports that through a [`CutListener`](crate::CutListener), so the host's loop is
//! "wait for a cut, re-read, validate, swap". Core has no runtime, so core supplies the
//! pieces and a future the host awaits ([`DynamicSpace::drive`]); the host spawns it.
//!
//! # The coarse cut
//!
//! Every answer the dynamic space serves hangs from a thread the SPACE owns
//! ([`DynamicSpace::thread`], named like the space), not from the declaration's. A
//! successful swap cuts it, so no cached answer computed under the old doors survives
//! the change; a refused edit cuts nothing, because the old doors stay in force. That
//! is version one: any change cuts every answer the space served (the finer cut, per
//! door, is ledger #2034).
//!
//! **An answer that fell THROUGH the space is cut too** (ledger #3916). A resolution
//! that reached the space and missed it, and was answered by a space consulted after
//! it, depends on the space binding nothing for that name: a swap that adds a door
//! there shadows it. So the space reports its miss to the kernel's resolution record
//! and the kernel hangs the answer from the space's thread, exactly as if the space had
//! served it. A TOTAL miss carries the threads on its `Unresolved` to the composite
//! that catches it, so a fallback cached over the absence hangs from them too.
//!
//! **And so is an answer resolved inside a FRAME the space built.** A level or a
//! confinement's corridor in the declaration is consulted directly by resolution
//! inside it, never through the dynamic space. A sub-request resolved there is also
//! keyed by the frame's name, which a swap may keep while it changes the frame's
//! doors. So every frame the space builds carries its thread (`Framed`).
//!
//! The rule: **an arrangement change drops every cached entry whose resolution reached
//! the changed space: a hit, a miss, or a frame the space built.** A miss adds a thread
//! and nothing else: the answer is as cacheable as before, and stays cached until a swap.
//!
//! # Authority
//!
//! There is no capability for changing a dynamic space. The authority to change it is
//! the authority to WRITE its declaration, which the declaration's own store already
//! gates; the host reads the declaration under whatever capability it hands
//! [`DynamicSpace::refresh`].

use std::sync::{Arc, RwLock};

use async_trait::async_trait;

#[cfg(feature = "declare")]
use crate::capability::Capability;
use crate::content::ContentId;
use crate::declare::{build_threaded, DeclarationError, Registry};
use crate::describe::{ArgSpec, Description};
use crate::endpoint::{BoxFuture, Endpoint, Invocation};
use crate::error::{Error, Result};
use crate::grammar::Bindings;
use crate::iri::{escape_iri_fragment, Iri, IriError};
use crate::kernel::{Clock, Kernel, BINDINGS_THREAD};
use crate::repr::{ReprType, Representation, Thread, Time};
use crate::request::Request;
use crate::space::{
    answered, space_iri, EndpointSpace, Resolution, Resolved, Scope, Space, SpaceEntry,
};
use crate::topology::{escape_literal, SpaceKind, Topology};

/// Where a session space is named, and its thread with it: `urn:iki:space:session:`.
/// See [`Threaded::session`].
pub const SESSION_PREFIX: &str = "urn:iki:space:session:";

/// Where a dynamic space is named, and its thread with it: `urn:iki:space:dynamic:`.
/// See [`DynamicSpace::new`].
pub const DYNAMIC_PREFIX: &str = "urn:iki:space:dynamic:";

/// **A space that tracks hits and misses on one golden thread.** It resolves through
/// `inner` and wraps each hit's endpoint so the answer depends on `thread`
/// ([`Invocation::depends_on`]). A miss also makes an answer reached by falling
/// through, or a composite that catches the resulting unresolved error, depend on
/// the thread. A host changing its own mutable inner space must cut the thread and
/// call [`Kernel::bindings_changed`]; to replace an entire space use [`Swappable`].
///
/// Transparent otherwise: its [`entries`](Space::entries) and
/// [`topology`](Space::topology) are the inner space's, and a hit keeps everything the
/// inner resolution reported ([`Resolution::map_endpoint`]). A limiter's hit records
/// the thread like a miss, because a limiter is never invoked.
///
/// # Its name is its own, never the inner space's
///
/// A `Threaded` claims no identity unless it is given one ([`named`](Self::named),
/// [`session`](Self::session)). Forwarding the inner space's would be a false claim:
/// an answer cached through the bare inner space does not hang from the thread, and a
/// corridor sharing its name would be served that answer and keep it past the cut.
///
/// ```
/// use std::sync::Arc;
/// use futures::executor::block_on;
/// use ikigai_core::{
///     Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType, Representation,
///     Request, Scope, Space, Threaded, Verb,
/// };
///
/// let doors = Arc::new(EndpointSpace::new().bind(
///     Exact::new("urn:example:greeting"),
///     FnEndpoint::new("greeting", |_| {
///         Ok(Representation::new(ReprType::new("text/plain"), b"hello".to_vec()).cacheable())
///     }),
/// ));
/// let kernel = Kernel::new(Arc::new(EndpointSpace::new()));
/// let cap = Capability::root();
/// // One session: its own corridor, named (and threaded) for the session.
/// let session: Arc<dyn Space> = Arc::new(Threaded::session("s-42", doors).unwrap());
/// let scope = || Scope::empty().with(Arc::clone(&session));
/// let read = || Request::new(Verb::Source, Iri::parse("urn:example:greeting").unwrap());
///
/// block_on(kernel.issue_in(read(), &cap, scope())).unwrap();
/// assert!(kernel.is_cached_in(&read(), &cap, &scope()));
///
/// // The session ends: cut its thread, and what it served is gone.
/// kernel.cut("urn:iki:space:session:s-42");
/// assert!(!kernel.is_cached_in(&read(), &cap, &scope()));
/// ```
///
/// # Changing what it binds
///
/// To change what it wraps, use [`Swappable`]. If your host changes bindings behind its own mutable `Threaded`, do these in order:
///
/// 1. Swap the inner bindings in the host-managed space so new resolutions see them.
/// 2. Call [`Kernel::cut`] with this space's [thread](Self::thread) to invalidate
///    cached hits and answers that depended on its misses. That includes answers that
///    fell through to a later space and composites that caught an [`Error::Unresolved`].
/// 3. Call [`Kernel::bindings_changed`] so the manifold and catalog recompute on
///    their next read. This notification does not invalidate those cached answers,
///    and cutting the space's thread alone does not refresh the binding inventory.
///
/// ```
/// use std::sync::{Arc, Mutex};
/// use futures::executor::block_on;
/// use ikigai_core::{
///     AsyncFnEndpoint, Capability, EndpointSpace, Error, Exact, Fallback, FnEndpoint, Iri,
///     Kernel, ReprType, Representation, Request, Resolution, Scope, Space, SpaceEntry,
///     Threaded, Verb,
/// };
///
/// #[derive(Default)]
/// struct Mount(Mutex<EndpointSpace>);
///
/// impl Space for Mount {
///     fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
///         self.0.lock().unwrap().resolve(request, scope)
///     }
///
///     fn entries(&self) -> Option<Vec<SpaceEntry>> {
///         self.0.lock().unwrap().entries()
///     }
/// }
///
/// const THREAD: &str = "urn:example:mount";
/// const GREETING: &str = "urn:example:greeting";
/// const NOTE: &str = "urn:example:note";
/// const PAGE: &str = "urn:example:page";
///
/// fn answer(bytes: &[u8]) -> Representation {
///     Representation::new(ReprType::new("text/plain"), bytes.to_vec()).cacheable()
/// }
///
/// let page = AsyncFnEndpoint::new("page", |inv| {
///     Box::pin(async move {
///         match inv.source(&Iri::parse(NOTE).unwrap()).await {
///             Ok(note) => Ok(answer(&note.bytes)),
///             Err(Error::Unresolved(_)) => Ok(answer(b"no note")),
///             Err(other) => Err(other),
///         }
///     })
/// });
/// let later = EndpointSpace::new()
///     .bind(
///         Exact::new(GREETING),
///         FnEndpoint::new("fallback", |_| Ok(answer(b"fallback"))),
///     )
///     .bind(Exact::new(PAGE), page);
/// let mount = Arc::new(Mount::default());
/// let kernel = Kernel::new(Arc::new(Fallback::new(vec![
///     Arc::new(Threaded::new(mount.clone(), THREAD)),
///     Arc::new(later),
/// ])));
/// let cap = Capability::root();
/// let source = |target| Request::new(Verb::Source, Iri::parse(target).unwrap());
/// let get = |target| block_on(kernel.issue(source(target), &cap)).unwrap().bytes;
///
/// assert_eq!(get(GREETING), b"fallback");
/// assert_eq!(get(PAGE), b"no note");
/// assert!(kernel.is_cached(&source(GREETING), &cap));
/// assert!(kernel.is_cached(&source(PAGE), &cap));
///
/// // Swap the bindings, invalidate affected reads, then refresh the inventory.
/// *mount.0.lock().unwrap() = EndpointSpace::new()
///     .bind(
///         Exact::new(GREETING),
///         FnEndpoint::new("greeting", |_| Ok(answer(b"hello"))),
///     )
///     .bind(Exact::new(NOTE), FnEndpoint::new("note", |_| Ok(answer(b"new note"))));
/// kernel.cut(THREAD);
/// kernel.bindings_changed();
///
/// assert_eq!(get(GREETING), b"hello");
/// assert_eq!(get(PAGE), b"new note");
/// ```
pub struct Threaded {
    inner: Arc<dyn Space>,
    thread: Thread,
    id: Option<Iri>,
}

impl Threaded {
    /// Track hits and misses in `inner` on `thread`. Anonymous: inject it with
    /// [`Scope::with`] for a one-request corridor, or name it.
    pub fn new(inner: Arc<dyn Space>, thread: impl Into<Thread>) -> Self {
        Threaded {
            inner,
            thread: thread.into(),
            id: None,
        }
    }

    /// A **session space**: `inner`, named and threaded `urn:iki:space:session:{id}`
    /// ([`SESSION_PREFIX`]), so each session is its own cache partition and its own
    /// thread, and nothing is shared across sessions. Ending the session is cutting
    /// that thread, including cached answers that fell through it in that session's
    /// cache partition. `id` is escaped as an IRI fragment
    /// ([`escape_iri_fragment`](crate::escape_iri_fragment)); refused only when the
    /// result is still not an IRI.
    pub fn session(id: &str, inner: Arc<dyn Space>) -> std::result::Result<Self, IriError> {
        let name = Iri::parse(format!("{SESSION_PREFIX}{}", escape_iri_fragment(id)))?;
        Ok(Threaded {
            inner,
            thread: Thread::new(name.as_str()),
            id: Some(name),
        })
    }

    /// Claim an identity for this space (builder) — a claim, same name ⇒ same doors
    /// AND the same thread; see [`Space::id`].
    pub fn named(mut self, id: Iri) -> Self {
        self.id = Some(id);
        self
    }

    /// The thread that tracks this space's hits and misses.
    pub fn thread(&self) -> &Thread {
        &self.thread
    }
}

impl Space for Threaded {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        let resolution = thread_resolution(self.inner.resolve(request, scope), &self.thread);
        answered(resolution, &self.id)
    }

    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        self.inner.entries()
    }

    fn enumerate(&self) -> crate::Enumeration {
        self.inner.enumerate()
    }

    fn id(&self) -> Option<Iri> {
        self.id.clone()
    }

    /// The inner space's structure: a `Threaded` adds no door and removes none. A
    /// named `Threaded` over an anonymous inner space names the node; over a named one,
    /// the inner space's own name stays (it is what the node's doors are).
    fn topology(&self) -> Topology {
        let node = self.inner.topology();
        match (&node.id, &self.id) {
            (None, Some(id)) => node.with_id(Some(id.clone())),
            _ => node,
        }
    }
}

/// Wrap `endpoint` so its answer also hangs from each of `threads`: what the kernel
/// does with the threads of the spaces a resolution MISSED on its way to the
/// space that answered ([`MissRecord`]).
pub(crate) fn hang_from(endpoint: Arc<dyn Endpoint>, threads: Vec<Thread>) -> Arc<dyn Endpoint> {
    threads.into_iter().fold(endpoint, |inner, thread| {
        Arc::new(ThreadedEndpoint { inner, thread }) as Arc<dyn Endpoint>
    })
}

/// What the resolution in progress on this OS thread recorded of the changeable spaces
/// it reached: see [`MissRecord`].
#[derive(Default)]
struct Walk {
    /// The threads of the spaces it reached and missed.
    missed: Vec<Thread>,
    /// The threads of every changeable space it reached, hit or miss (ledger #4795).
    reached: Vec<Thread>,
}

thread_local! {
    /// The record of the resolution in progress on this OS thread; `None` when no
    /// kernel is recording. Resolution is synchronous ([`Space::resolve`] cannot
    /// await), so one resolution never interleaves with another on the same thread.
    static MISSED: std::cell::RefCell<Option<Walk>> =
        const { std::cell::RefCell::new(None) };
}

/// **The kernel's record of which changeable spaces a resolution consulted and
/// missed** (ledger #3916). A dynamic space hangs every answer it SERVES from its
/// thread; an answer that fell THROUGH it, to a space consulted later, depends on it
/// just as much — on its NOT binding the name — so a swap that adds a door shadowing
/// that name must drop the answer too. Nothing in a [`Resolution::Miss`] can carry
/// that, so the space reports its miss here and the kernel hangs the answer that was
/// eventually found from each thread reported ([`hang_from`]). The answer stays as
/// cacheable as it was: a miss only adds a thread.
///
/// Beside the misses it keeps every changeable space the walk REACHED, hit or miss
/// (ledger #4795): a hidden existence-sensitive refusal answers as a miss, so it must
/// depend on what a miss of that name walks through, and a hit's own route cannot say
/// that once a space decorates the endpoint with a type of its own.
///
/// Begun around one resolution; [`finish`](Self::finish) hands back what was
/// recorded. Nested records (a resolution run from inside another's) save and restore
/// the outer one, on unwind too.
pub(crate) struct MissRecord {
    previous: Option<Walk>,
}

impl MissRecord {
    pub(crate) fn begin() -> Self {
        MissRecord {
            previous: MISSED.with(|missed| missed.replace(Some(Walk::default()))),
        }
    }

    /// The threads recorded since [`begin`](Self::begin): those of the spaces missed,
    /// then those of every space reached, each list holding a thread once, in the
    /// order they were consulted.
    pub(crate) fn finish(self) -> (Vec<Thread>, Vec<Thread>) {
        MISSED.with(|missed| {
            missed
                .borrow_mut()
                .as_mut()
                .map(|walk| {
                    (
                        std::mem::take(&mut walk.missed),
                        std::mem::take(&mut walk.reached),
                    )
                })
                .unwrap_or_default()
        })
    }
}

impl Drop for MissRecord {
    fn drop(&mut self) {
        let previous = self.previous.take();
        MISSED.with(|missed| *missed.borrow_mut() = previous);
    }
}

/// Report that the resolution in progress reached a space hanging from `thread`, and
/// whether it missed there; a no-op when no kernel is recording.
fn record_reached(thread: &Thread, miss: bool) {
    MISSED.with(|missed| {
        if let Some(walk) = missed.borrow_mut().as_mut() {
            if miss && !walk.missed.contains(thread) {
                walk.missed.push(thread.clone());
            }
            if !walk.reached.contains(thread) {
                walk.reached.push(thread.clone());
            }
        }
    });
}

/// **A frame a dynamic space built** (ledger #3916, round 2): the enclosed space of a
/// [`Level`](crate::Level), or the corridor of a [`Confine`](crate::Confine), in a
/// declaration the space bound. Resolution inside a frame consults the frame's space
/// DIRECTLY ([`Scope::consulted`]), never the dynamic space around it, and a sub-request
/// resolved there is keyed by the frame's NAME, which a swap may keep while it changes
/// the frame's doors. So the frame carries the space's thread itself: every answer
/// resolved inside it hangs from that thread, hit or miss, exactly as one served by
/// the space does, and a swap cuts it. Everything else is the frame's own space —
/// identity, entries, structure — so the declaration builds and renders as before.
///
/// A dynamic space wraps frames through `declare::build_threaded`; hosts building
/// their own frames can wrap them with [`Swappable::frame`].
pub(crate) struct Framed {
    inner: Arc<dyn Space>,
    thread: Thread,
}

impl Framed {
    pub(crate) fn around(inner: Arc<dyn Space>, thread: Thread) -> Arc<dyn Space> {
        Arc::new(Framed { inner, thread })
    }
}

impl Space for Framed {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        thread_resolution(self.inner.resolve(request, scope), &self.thread)
    }

    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        self.inner.entries()
    }

    fn enumerate(&self) -> crate::Enumeration {
        self.inner.enumerate()
    }

    fn id(&self) -> Option<Iri> {
        self.inner.id()
    }

    fn topology(&self) -> Topology {
        self.inner.topology()
    }
}

/// Wrap a hit or record a miss so the eventual answer hangs from `thread`.
fn thread_resolution(resolution: Resolution, thread: &Thread) -> Resolution {
    if matches!(&resolution, Resolution::Miss)
        || matches!(&resolution, Resolution::Hit(hit) if hit.endpoint.is_limiter())
    {
        // A fall-through or a limited name depends on this space's bindings.
        record_reached(thread, true);
    } else {
        // A hit: what a miss of this name would have fallen through (ledger #4795).
        record_reached(thread, false);
    }
    resolution.map_endpoint(|endpoint| {
        Arc::new(ThreadedEndpoint {
            inner: endpoint,
            thread: thread.clone(),
        })
    })
}

/// An endpoint whose answer additionally hangs from one thread. Forwards everything
/// else, so the door it stands at describes, confines and names itself as before.
struct ThreadedEndpoint {
    inner: Arc<dyn Endpoint>,
    thread: Thread,
}

#[async_trait]
impl Endpoint for ThreadedEndpoint {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        inv.depends_on(self.thread.clone());
        self.inner.invoke(inv).await
    }

    /// The body face too, so a streamed answer streams through the space (ledger #2513):
    /// without it the default collected the inner endpoint's stream on the way.
    async fn invoke_body(&self, inv: &Invocation<'_>) -> Result<Representation<crate::Body>> {
        inv.depends_on(self.thread.clone());
        self.inner.invoke_body(inv).await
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

    fn forwards(&self) -> Option<crate::Forward> {
        self.inner.forwards()
    }

    fn meta_failure(&self) -> Option<crate::Error> {
        self.inner.meta_failure()
    }

    fn checks_arguments_remotely(&self) -> bool {
        self.inner.checks_arguments_remotely()
    }

    fn confinement(&self) -> Option<Topology> {
        self.inner.confinement()
    }

    /// The one wrapper the leaf key sees through (ledger #4844): it adds a route
    /// dependency and nothing else, so its thread is attached to each delivery instead
    /// of to a leaf's stored answer.
    fn route_hop(&self) -> Option<crate::leaf::RouteHop<'_>> {
        Some(crate::leaf::RouteHop {
            inner: &self.inner,
            thread: &self.thread,
        })
    }
}

/// A host's own rule a candidate arrangement must pass before it binds — for
/// instance "every path to `urn:pay:*` passes the audit overlay", as a SPARQL ASK
/// over the candidate's [`to_turtle`](Topology::to_turtle) that the host's function
/// reads from a query resource. Core cannot run SPARQL, so the RULE is the host's
/// resource and only the call is code. `Err(why)` refuses the candidate.
pub type SpaceCheck =
    Arc<dyn Fn(Topology) -> BoxFuture<std::result::Result<(), String>> + Send + Sync>;

/// Why a candidate declaration did not bind. The old doors stay in force, and
/// [`DynamicSpace::status`] reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DynamicRefusal {
    /// The declaration could not be read (not found, denied, not UTF-8 text …).
    Unreadable {
        /// What went wrong, as the read reported it.
        reason: String,
    },
    /// The declaration is not one [`build`](crate::build) accepts: it names the node and why.
    Declaration(DeclarationError),
    /// The declaration holds a level that seals names. A running kernel's seal table is
    /// fixed when it is built, so a level that arrived later could not have its seals
    /// enforced: every request through it would be refused as an unregistered sealing
    /// level. Refused here instead, where it is one clear refusal.
    SealingLevel {
        /// The level.
        node: String,
    },
    /// The host's [`SpaceCheck`] refused the candidate.
    Check {
        /// The host's reason.
        reason: String,
    },
}

impl DynamicRefusal {
    /// The node the refusal names, when it names one.
    pub fn node(&self) -> Option<&str> {
        match self {
            DynamicRefusal::Declaration(error) => declaration_node(error),
            DynamicRefusal::SealingLevel { node } => Some(node),
            _ => None,
        }
    }
}

/// The node a declaration error names, when it names one.
fn declaration_node(error: &DeclarationError) -> Option<&str> {
    match error {
        DeclarationError::Malformed { node, .. } => node.as_deref(),
        DeclarationError::UnknownEndpoint { door, .. } => Some(door),
        DeclarationError::Opaque { node, .. }
        | DeclarationError::Rewrite { node }
        | DeclarationError::Chain { node }
        | DeclarationError::Confine { node }
        | DeclarationError::Dynamic { node }
        | DeclarationError::Swappable { node }
        | DeclarationError::Pattern { node, .. }
        | DeclarationError::TooLarge { node, .. } => Some(node),
        _ => None,
    }
}

impl std::fmt::Display for DynamicRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DynamicRefusal::Unreadable { reason } => {
                write!(f, "the declaration could not be read: {reason}")
            }
            DynamicRefusal::Declaration(error) => write!(f, "{error}"),
            DynamicRefusal::SealingLevel { node } => write!(
                f,
                "<{node}> is a level that seals names: a running kernel's seals are fixed \
                 when it is built, so a dynamic space cannot add one"
            ),
            DynamicRefusal::Check { reason } => write!(f, "the host's check refused it: {reason}"),
        }
    }
}

impl std::error::Error for DynamicRefusal {}

/// Where a swappable space and its thread are named.
pub const SWAPPABLE_PREFIX: &str = "urn:iki:space:swappable:";

/// A snapshot of swaps performed on a space.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SwapStatus {
    /// The space's fixed name.
    pub space: Iri,
    /// Number of swaps since construction.
    pub swaps: u64,
    /// Time of the last swap: from the space's own clock ([`Swappable::with_clock`]) when
    /// it has one, else from the clock of the kernel passed to `swap`; `None` before the
    /// first swap or when neither has a clock.
    pub swapped_at: Option<Time>,
}

/// A swap observer installed once on a kernel.
pub type SwapObserver = dyn Fn(SwapEvent) + Send + Sync;

/// A swap notification delivered to the kernel's observer.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SwapEvent {
    /// The space and swap count and time.
    pub status: SwapStatus,
    /// Declaration digest for a dynamic bind; absent for a Rust-built space.
    pub declaration_digest: Option<ContentId>,
}

// A poisoned lock means a panic while this state was being replaced; the state is
// still whole (each field is replaced, never left half-written), so every access
// below enters a poisoned lock with `unwrap_or_else(|e| e.into_inner())`.
struct SwapState {
    inner: Arc<dyn Space>,
    status: SwapStatus,
    dynamic: Option<DynamicStatus>,
}

/// A named space whose host can replace its doors in one operation.
///
/// Each swap replaces the inner space, cuts this space's thread, and reports the
/// binding change to the supplied kernel. If mounted in another kernel, the host
/// must also cut this thread and call `bindings_changed` in that kernel.
/// Wrap each named level or confinement frame built inside the space with `frame`.
///
/// A level that seals names, swapped in after the kernel is built, refuses every request
/// through it (it fails closed, with a message about an overlay that does not forward
/// [`Space::topology`]); `DynamicSpace` refuses such a declaration up front.
///
/// # Authority
///
/// Whoever holds this space can swap it. No capability or wire operation can do so.
///
/// ```
/// use std::sync::Arc;
/// use ikigai_core::{EndpointSpace, Kernel, Space, Swappable};
///
/// let space = Arc::new(Swappable::new("roots"));
/// let kernel = Kernel::new(space.clone());
/// let old = space.swap(&kernel, Arc::new(EndpointSpace::new()));
/// assert!(old.entries().unwrap().is_empty());
/// assert_eq!(space.status().swaps, 1);
/// assert_eq!(space.id().unwrap().as_str(), "urn:iki:space:swappable:roots");
/// ```
pub struct Swappable {
    id: Iri,
    thread: Thread,
    clock: Option<Arc<dyn Clock>>,
    state: Arc<RwLock<SwapState>>,
}

impl Swappable {
    /// Create an empty space named `urn:iki:space:swappable:{name}`.
    ///
    /// # Panics
    ///
    /// If `name` is not one or more colon-separated segments of lowercase ASCII
    /// letters, digits, and hyphens, as with [`DynamicSpace::new`].
    pub fn new(name: &str) -> Self {
        Self::named(space_iri(&format!("swappable:{name}")))
    }
    fn named(id: Iri) -> Self {
        Self {
            thread: Thread::new(id.as_str()),
            clock: None,
            state: Arc::new(RwLock::new(SwapState {
                inner: Arc::new(EndpointSpace::new()),
                status: SwapStatus {
                    space: id.clone(),
                    swaps: 0,
                    swapped_at: None,
                },
                dynamic: None,
            })),
            id,
        }
    }
    /// Set the initial space before sharing, without counting a swap.
    pub fn with_initial(mut self, inner: Arc<dyn Space>) -> Self {
        Arc::get_mut(&mut self.state)
            .expect("unshared builder")
            .get_mut()
            // A poisoned lock is safe to enter: see `SwapState`.
            .unwrap_or_else(|e| e.into_inner())
            .inner = inner;
        self
    }
    /// Set the clock used to timestamp swaps.
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }
    /// The thread cut on each swap.
    pub fn thread(&self) -> &Thread {
        &self.thread
    }
    /// The current swap snapshot.
    pub fn status(&self) -> SwapStatus {
        self.state
            .read()
            // A poisoned lock is safe to enter: see `SwapState`.
            .unwrap_or_else(|e| e.into_inner())
            .status
            .clone()
    }
    /// Wrap a named level or confinement's inner space so its answers are cut on swap.
    pub fn frame(&self, inner: Arc<dyn Space>) -> Arc<dyn Space> {
        Framed::around(inner, self.thread.clone())
    }
    fn inner(&self) -> Arc<dyn Space> {
        self.state
            .read()
            // A poisoned lock is safe to enter: see `SwapState`.
            .unwrap_or_else(|e| e.into_inner())
            .inner
            .clone()
    }
    /// Replace the inner space, cut its thread, and report changed bindings. Returns the old space.
    pub fn swap(&self, kernel: &Kernel, next: Arc<dyn Space>) -> Arc<dyn Space> {
        self.swap_with(kernel, next, None, |_| {})
    }
    fn swap_with(
        &self,
        kernel: &Kernel,
        next: Arc<dyn Space>,
        digest: Option<ContentId>,
        after: impl FnOnce(&SwapStatus),
    ) -> Arc<dyn Space> {
        // ★ OPEN BOTH THREADS THE SWAP CHANGES, BEFORE IT (ledger #4724): the space's own,
        // and the bindings thread, which the catalog, the manifold and every description
        // hang from. Both cuts below land inside this one bracket, and it closes when this
        // frame ends, after the later of them has propagated: on every path, a panic
        // included (the bracket then cuts both itself). A caller that refuses a candidate
        // (`DynamicSpace` validates before it calls this) never opens: nothing changed, so a
        // slow host check does not hold back readers of either thread.
        // Then the coarse cut: nothing the old doors served survives, and the faces derived
        // from the bindings (catalog, manifold, Meta, the floor memo) recompute. A request
        // already resolved finishes on the old doors; the cache declines to store an
        // answer computed across the cut. The lock is released before the cut, and the
        // observer runs last, after the bracket closes. See `SwapState` for why a
        // poisoned lock is safe to enter.
        let _open = kernel.open_changes_on(vec![self.thread.clone(), Thread::new(BINDINGS_THREAD)]);
        let (old, status) = {
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            let old = std::mem::replace(&mut state.inner, next);
            state.status.swaps += 1;
            let count = state.status.swaps;
            if let Some(dynamic) = &mut state.dynamic {
                dynamic.in_force = digest;
                dynamic.installs = count;
            }
            // The space's own clock, read once. `swapped_at` falls back to the kernel's
            // clock; `DynamicStatus::installed_at` does not: it stays on the space's own
            // clock only, so a dynamic space with no clock shows no install instant.
            let own = self.clock.as_ref().map(|clock| clock.now());
            state.status.swapped_at = own.or_else(|| kernel.now());
            if let Some(dynamic) = &mut state.dynamic {
                dynamic.installed_at = own;
                dynamic.refusal = None;
            }
            (old, state.status.clone())
        };
        after(&status);
        kernel.cut(self.thread.clone());
        kernel.bindings_changed();
        drop(_open);
        kernel.report_swap(SwapEvent {
            status,
            declaration_digest: digest,
        });
        old
    }
}
impl Space for Swappable {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        answered(
            thread_resolution(self.inner().resolve(request, scope), &self.thread),
            &Some(self.id.clone()),
        )
    }
    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        self.inner().entries()
    }

    fn enumerate(&self) -> crate::Enumeration {
        self.inner().enumerate()
    }
    fn id(&self) -> Option<Iri> {
        Some(self.id.clone())
    }
    fn topology(&self) -> Topology {
        Topology::new(SpaceKind::Swappable)
            .with_id(Some(self.id.clone()))
            .child(self.inner().topology())
    }
}

/// What a [`DynamicSpace`] reports about itself: what is in force, and the last
/// refusal. A snapshot; [`DynamicSpace::status`] and the space's status resource
/// (`{space}:status`) read it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DynamicStatus {
    /// The space's fixed name.
    pub space: Iri,
    /// The declaration resource it is built from.
    pub declaration: Iri,
    /// The digest of the declaration text now in force, or `None` while the space is
    /// empty because nothing has bound yet (fail closed).
    pub in_force: Option<ContentId>,
    /// How many declarations have bound since the space was made: `0` while it is
    /// empty, and the version number of the arrangement in force otherwise.
    pub installs: u64,
    /// When the arrangement in force bound, by the space's clock
    /// ([`DynamicSpace::with_clock`]); `None` without a clock or before anything bound.
    pub installed_at: Option<Time>,
    /// The last refusal since the arrangement in force bound, and the digest of what
    /// was refused when there was text to digest. Cleared by the next bind.
    pub refusal: Option<(DynamicRefusal, Option<ContentId>)>,
}

/// **A space whose doors are rebuilt from a declaration resource while the kernel
/// runs** (ledger #2006). It delegates resolution, [`entries`](Space::entries) and
/// [`topology`](Space::topology) to its CURRENT inner space and threads every answer
/// it serves from [`thread`](Self::thread), so a successful swap cuts everything the
/// old doors served, and every answer a resolution found further out after it reached
/// this space and missed (the new doors might shadow it), and every answer resolved
/// inside a level or corridor its declaration built: the COARSE cut of version one, where any change invalidates every
/// answer the space served and a refused change invalidates nothing (the finer cut, per
/// door, is ledger #2034). The mechanism is NetKernel's DynamicSpaceAccessor: the
/// dynamic part is a space inside a fixed host space, so the kernel's root never
/// changes.
///
/// # The host reads the declaration, outside resolution
///
/// [`Space::resolve`] is synchronous and holds no issuer, so this space cannot re-read
/// its declaration when a request arrives. The host does, when the declaration's thread
/// is cut (`drive`, behind the `declare` feature, is that loop as a future, over a
/// [`CutListener`](crate::CutListener); core has no runtime, so the host spawns it).
/// There is no capability for changing the space: the authority is the grant to WRITE
/// its declaration, which the declaration's own store enforces.
///
/// # Its name is FIXED, and the coarse cut keeps that honest
///
/// A space's name is a cache claim — same name, same doors ([`Space::id`]) — and a
/// dynamic space's doors change. It keeps one name, `urn:iki:space:dynamic:{name}`,
/// across every version anyway, because every answer served under the old doors hangs
/// from its thread and the swap cuts that thread: no entry from before a change
/// survives it, so no request is ever served an answer from doors that are gone.
/// (Naming each version instead would change every scope fingerprint on each edit and
/// leave the old version's entries in the cache until evicted.)
///
/// # Validate before bind; fail closed
///
/// A candidate binds only when [`build`](crate::build) accepts it (unknown endpoint names, opaque
/// spaces, closures, the host's seals — [`Registry::sealing`] — each refused naming the
/// node), it holds no level that seals names ([`DynamicRefusal::SealingLevel`]), and
/// the host's [`SpaceCheck`] passes it. Anything refused keeps the current inner space
/// and is reported in the [status](Self::status). The space starts EMPTY: until a
/// declaration binds, every name answers [`Unresolved`](Error::Unresolved), never the
/// wrong doors. A later read that fails is a refusal like any other and keeps the
/// doors in force; to empty the space, bind a declaration that binds nothing.
///
/// One rebuilder per space: binds are not serialized against each other, so two
/// concurrent installs (two loops, say) end with whichever committed last.
///
/// # Status
///
/// The space answers one name of its own, `{space}:status` ([`status_iri`](Self::status_iri)):
/// what is in force, how many declarations have bound, and the last refusal, as
/// `text/plain` or (`as=text/turtle`) Turtle. Uncacheable: it is live state. It is
/// answered ahead of the inner space, so no declaration can shadow it.
///
/// ```
/// use std::sync::Arc;
/// use futures::executor::block_on;
/// use ikigai_core::{
///     Capability, DynamicSpace, EndpointSpace, Error, Exact, FnEndpoint, Iri, Kernel, Registry,
///     ReprType, Representation, Request, Space, Verb,
/// };
///
/// let hello = Arc::new(FnEndpoint::new("hello", |_| {
///     Ok(Representation::new(ReprType::new("text/plain"), b"hi".to_vec()).cacheable())
/// }));
/// let mut registry = Registry::new();
/// registry.register(hello.clone()).unwrap();
/// let dynamic = Arc::new(DynamicSpace::new(
///     "demo",
///     Iri::parse("urn:example:decl:demo").unwrap(),
///     registry,
/// ));
/// let kernel = Kernel::new(dynamic.clone());
/// let cap = Capability::root();
/// let read = || Request::new(Verb::Source, Iri::parse("urn:example:hello").unwrap());
///
/// // Empty until something binds: fail closed.
/// assert!(matches!(block_on(kernel.issue(read(), &cap)), Err(Error::Unresolved(_))));
///
/// // Bind an arrangement (here built in code; a host reads it from the declaration).
/// let doors = EndpointSpace::new().bind_arc(Exact::new("urn:example:hello"), hello);
/// block_on(dynamic.install_topology(&kernel, &doors.topology())).unwrap();
/// assert_eq!(block_on(kernel.issue(read(), &cap)).unwrap().bytes, b"hi");
/// assert!(kernel.is_cached(&read(), &cap));
/// assert_eq!(dynamic.status().installs, 1);
///
/// // Bind one without the door: it is gone, and so is what it served.
/// block_on(dynamic.install_topology(&kernel, &EndpointSpace::new().topology())).unwrap();
/// assert!(!kernel.is_cached(&read(), &cap));
/// assert!(matches!(block_on(kernel.issue(read(), &cap)), Err(Error::Unresolved(_))));
/// ```
pub struct DynamicSpace {
    id: Iri,
    thread: Thread,
    swappable: Swappable,
    status_iri: Iri,
    declaration: Iri,
    registry: Registry,
    check: Option<SpaceCheck>,
    status_endpoint: Arc<dyn Endpoint>,
    /// What the next bind runs between its swap and its cut, in this crate's own tests.
    #[cfg(test)]
    after_swap: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl DynamicSpace {
    /// An EMPTY dynamic space named `urn:iki:space:dynamic:{name}`
    /// ([`DYNAMIC_PREFIX`]), built from `declaration` against `registry`'s endpoints
    /// and seals. Nothing is read here: bind with
    /// [`install_topology`](Self::install_topology), or (behind the `declare` feature,
    /// which brings the Turtle parser) `install`, `refresh` or the `drive` loop.
    ///
    /// # Panics
    ///
    /// When `name` is not one or more `:`-separated segments of `a-z`, `0-9` and `-`
    /// (the rule [`space_iri`](crate::space_iri) holds module names to): it is a name in
    /// the host's own code or configuration, refused where it is written.
    pub fn new(name: &str, declaration: Iri, registry: Registry) -> Self {
        let id = space_iri(&format!("dynamic:{name}"));
        let status_iri =
            Iri::parse(format!("{}:status", id.as_str())).expect("a space name plus `:status`");
        let status = DynamicStatus {
            space: id.clone(),
            declaration: declaration.clone(),
            in_force: None,
            installs: 0,
            installed_at: None,
            refusal: None,
        };
        let swappable = Swappable::named(id.clone());
        swappable
            .state
            .write()
            // A poisoned lock is safe to enter: see `SwapState`.
            .unwrap_or_else(|e| e.into_inner())
            .dynamic = Some(status);
        DynamicSpace {
            thread: Thread::new(id.as_str()),
            status_endpoint: Arc::new(StatusEndpoint {
                state: Arc::clone(&swappable.state),
            }),
            swappable,
            id,
            status_iri,
            declaration,
            registry,
            check: None,
            #[cfg(test)]
            after_swap: std::sync::Mutex::new(None),
        }
    }

    /// Run `check` on every candidate after core's own refusals and before it binds
    /// (builder); see [`SpaceCheck`].
    pub fn with_check(mut self, check: SpaceCheck) -> Self {
        self.check = Some(check);
        self
    }

    /// Stamp each bind with `clock`'s time in the status (builder).
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.swappable.clock = Some(clock);
        self
    }

    /// The thread every answer this space serves hangs from — named like the space,
    /// cut by every successful bind. An answer found by a space consulted after this
    /// one, by a resolution that reached this space and missed it, hangs from it too.
    pub fn thread(&self) -> &Thread {
        &self.thread
    }

    /// The declaration resource this space is built from.
    pub fn declaration(&self) -> &Iri {
        &self.declaration
    }

    /// The name of this space's status resource: `{space}:status`.
    pub fn status_iri(&self) -> &Iri {
        &self.status_iri
    }

    /// What is in force, and the last refusal.
    pub fn status(&self) -> DynamicStatus {
        self.swappable
            .state
            .read()
            // A poisoned lock is safe to enter: see `SwapState`.
            .unwrap_or_else(|e| e.into_inner())
            .dynamic
            .as_ref()
            .expect("dynamic status")
            .clone()
    }

    /// **Bind a declaration's Turtle** — parse it (`Topology::from_turtle`), validate
    /// it, and swap it in; behind the `declare` feature. A refusal keeps the doors in
    /// force, is recorded in the status with the text's digest, and is returned.
    #[cfg(feature = "declare")]
    pub async fn install(
        &self,
        kernel: &Kernel,
        declaration: &str,
    ) -> std::result::Result<(), DynamicRefusal> {
        let digest = ContentId::of(declaration.as_bytes());
        match Topology::from_turtle(declaration) {
            Ok(topology) => self.bind(kernel, &topology, digest).await,
            Err(error) => Err(self.refuse(DynamicRefusal::Declaration(error), Some(digest))),
        }
    }

    /// **Bind an arrangement already in hand** — validate it and swap it in. Its
    /// digest in the status is over its rendered Turtle. A refusal keeps the doors in
    /// force, is recorded in the status, and is returned.
    pub async fn install_topology(
        &self,
        kernel: &Kernel,
        topology: &Topology,
    ) -> std::result::Result<(), DynamicRefusal> {
        let digest = ContentId::of(topology.to_turtle().as_bytes());
        self.bind(kernel, topology, digest).await
    }

    /// **Read the declaration through the kernel and bind it** — the step a host takes
    /// at start and on each cut of the declaration's thread; behind the `declare`
    /// feature. The read is a `Source` of [`declaration`](Self::declaration) under
    /// `capability`, which is the space's read authority, and it re-hangs the reader on
    /// the declaration's thread, so the next write to it is heard. A failed read is a
    /// refusal ([`DynamicRefusal::Unreadable`]): at start the space stays empty.
    #[cfg(feature = "declare")]
    pub async fn refresh(
        &self,
        kernel: &Kernel,
        capability: &Capability,
    ) -> std::result::Result<(), DynamicRefusal> {
        let read = Request::new(crate::verb::Verb::Source, self.declaration.clone());
        let bytes = match kernel.issue(read, capability).await {
            Ok(representation) => representation.bytes,
            Err(error) => {
                return Err(self.refuse(
                    DynamicRefusal::Unreadable {
                        reason: error.to_string(),
                    },
                    None,
                ))
            }
        };
        match String::from_utf8(bytes) {
            Ok(text) => self.install(kernel, &text).await,
            Err(error) => {
                let digest = ContentId::of(error.as_bytes());
                Err(self.refuse(
                    DynamicRefusal::Unreadable {
                        reason: format!("not UTF-8 text: {}", error.utf8_error()),
                    },
                    Some(digest),
                ))
            }
        }
    }

    /// **The rebuild loop, as a future the host spawns** (core has no runtime); behind
    /// the `declare` feature. It listens on the declaration's thread
    /// ([`Kernel::listen`], so `capability` must grant
    /// [`CAP_LISTEN`](crate::CAP_LISTEN)), [refreshes](Self::refresh) once, and then
    /// refreshes after every batch of cuts — a batch that reports dropped events
    /// refreshes too, since one read catches up whatever was missed. Listening starts
    /// BEFORE the first read, so a write between the two is not lost.
    ///
    /// It runs until it is dropped, and returns only the error that stopped it: the
    /// listen refused. A refused declaration does not stop it (it is in the status).
    ///
    /// ⚠ A listener under a capability other than root hears a cut only when an entry
    /// cached under that capability rests on the thread
    /// ([`listen`](crate::listen)'s authority rule). The first read caches one when the
    /// declaration's representation is cacheable; a declaration served uncacheable is
    /// never heard under a narrowed capability, and the host must refresh on its own
    /// signal instead.
    #[cfg(feature = "declare")]
    pub async fn drive(&self, kernel: &Kernel, capability: &Capability) -> Error {
        let spec = crate::listen::ListenSpec::new().exact(self.declaration.as_str());
        let listener = match kernel.listen(spec, capability) {
            Ok(listener) => listener,
            Err(error) => return error,
        };
        loop {
            // A refusal is recorded in the status; the loop goes on waiting.
            let _ = self.refresh(kernel, capability).await;
            let _ = listener.wait().await;
        }
    }

    /// Validate `topology` and, when it passes, swap it in and cut what the old doors
    /// served; otherwise record the refusal.
    async fn bind(
        &self,
        kernel: &Kernel,
        topology: &Topology,
        digest: ContentId,
    ) -> std::result::Result<(), DynamicRefusal> {
        let inner = match self.prepare(topology) {
            Ok(inner) => inner,
            Err(refusal) => return Err(self.refuse(refusal, Some(digest))),
        };
        if let Some(check) = &self.check {
            if let Err(reason) = check(topology.clone()).await {
                return Err(self.refuse(DynamicRefusal::Check { reason }, Some(digest)));
            }
        }
        #[cfg(test)]
        let after_swap = self.after_swap.lock().map(|mut hook| hook.take());
        self.swappable.swap_with(kernel, inner, Some(digest), |_| {
            #[cfg(test)]
            if let Ok(Some(hook)) = after_swap {
                hook();
            }
        });
        Ok(())
    }

    /// Core's refusals, in order: [`build`](crate::build)'s (which runs the host's seals), then a
    /// level that seals names.
    fn prepare(&self, topology: &Topology) -> std::result::Result<Arc<dyn Space>, DynamicRefusal> {
        // Every level and corridor the declaration builds carries this space's thread, so
        // what is resolved inside one is cut by the next swap (ledger #3916, round 2).
        let inner = build_threaded(topology, &self.registry, Some(self.thread.clone()))
            .map_err(DynamicRefusal::Declaration)?;
        if let Some(node) = sealing_level(topology) {
            return Err(DynamicRefusal::SealingLevel { node });
        }
        Ok(inner)
    }

    /// Record `refusal` in the status, keeping the doors in force; hand it back.
    fn refuse(&self, refusal: DynamicRefusal, digest: Option<ContentId>) -> DynamicRefusal {
        let mut state = self
            .swappable
            .state
            .write()
            // A poisoned lock is safe to enter: see `SwapState`.
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.dynamic.as_mut().expect("dynamic status").refusal = Some((refusal.clone(), digest));
        refusal
    }

    /// The current inner space.
    fn inner(&self) -> Arc<dyn Space> {
        self.swappable.inner()
    }
}

/// The first level in `topology` that seals a prefix, by name. Walks with a stack;
/// [`build`](crate::build) has already bounded the tree.
fn sealing_level(topology: &Topology) -> Option<String> {
    let mut stack = vec![topology];
    while let Some(node) = stack.pop() {
        if let SpaceKind::Level { seals, .. } = &node.kind {
            if !seals.is_empty() {
                return Some(
                    node.id
                        .as_ref()
                        .map_or_else(String::new, |id| id.as_str().to_string()),
                );
            }
        }
        if let SpaceKind::EndpointSpace { doors } = &node.kind {
            stack.extend(doors.iter().filter_map(|d| d.confined.as_deref()));
        }
        stack.extend(node.children.iter());
    }
    None
}

impl Space for DynamicSpace {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        if request.target == self.status_iri {
            return Resolution::Hit(
                Resolved::new(Arc::clone(&self.status_endpoint), Bindings::new())
                    .with_answered_by(self.id.clone()),
            );
        }
        self.swappable.resolve(request, scope)
    }

    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        let mut entries = vec![SpaceEntry::new(
            self.status_iri.as_str(),
            self.status_endpoint.name(),
        )];
        entries.extend(self.inner().entries().unwrap_or_default());
        Some(entries)
    }

    fn enumerate(&self) -> crate::Enumeration {
        let mut listing = self.inner().enumerate();
        listing.entries.insert(
            0,
            SpaceEntry::new(self.status_iri.as_str(), self.status_endpoint.name()),
        );
        listing
    }

    fn id(&self) -> Option<Iri> {
        Some(self.id.clone())
    }

    fn topology(&self) -> Topology {
        Topology::new(SpaceKind::Dynamic {
            declaration: self.declaration.clone(),
        })
        .with_id(Some(self.id.clone()))
        .child(self.inner().topology())
    }
}

/// The endpoint a dynamic space answers `{space}:status` with.
struct StatusEndpoint {
    state: Arc<RwLock<SwapState>>,
}

#[async_trait]
impl Endpoint for StatusEndpoint {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        let status = self
            .state
            .read()
            // A poisoned lock is safe to enter: see `SwapState`.
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .dynamic
            .as_ref()
            .expect("dynamic status")
            .clone();
        let face = match inv.request.args.get("as") {
            Some(crate::arg::ArgRef::Inline(bytes)) => std::str::from_utf8(bytes)
                .map(str::trim)
                .unwrap_or("")
                .to_string(),
            _ => "text/plain".to_string(),
        };
        match face.as_str() {
            "text/plain" => Ok(Representation::new(
                ReprType::new("text/plain").with_param("charset", "utf-8"),
                status_text(&status).into_bytes(),
            )),
            "text/turtle" => Ok(Representation::new(
                ReprType::new("text/turtle").with_param("charset", "utf-8"),
                status_turtle(&status).into_bytes(),
            )),
            other => Err(Error::InvalidArgument {
                name: "as".to_string(),
                detail: format!(
                    "`{other}` is not a face of `{}` (text/plain, text/turtle)",
                    inv.request.target.as_str()
                ),
            }),
        }
    }

    fn name(&self) -> &str {
        "dynamic-space-status"
    }

    fn describe(&self) -> Description {
        Description::new("dynamic-space-status")
            .title("A dynamic space's status")
            .summary(
                "What a dynamic space has in force: the digest of the declaration that bound, \
                 how many have bound, and the last refusal and why. Live state, uncacheable.",
            )
            .input(
                ArgSpec::new("as")
                    .summary("response face")
                    .one_of(["text/plain", "text/turtle"])
                    .default_value("text/plain"),
            )
            .output("text/plain;charset=utf-8")
            .output("text/turtle")
    }
}

/// The status's text face: one `key: value` line each (pinned in `tests/dynamic.rs`).
fn status_text(status: &DynamicStatus) -> String {
    let mut out = format!(
        "space: {}\ndeclaration: {}\n",
        status.space.as_str(),
        status.declaration.as_str()
    );
    match &status.in_force {
        Some(digest) => out += &format!("in force: {digest}\n"),
        None => out += "in force: nothing (the space is empty)\n",
    }
    out += &format!("installs: {}\n", status.installs);
    if let Some(at) = status.installed_at {
        out += &format!("installed at: {} ms since the Unix epoch\n", at.as_millis());
    }
    match &status.refusal {
        Some((refusal, digest)) => {
            out += &format!("refused: {refusal}\n");
            if let Some(node) = refusal.node() {
                out += &format!("refused at: {node}\n");
            }
            if let Some(digest) = digest {
                out += &format!("refused digest: {digest}\n");
            }
        }
        None => out += "refused: nothing since the last bind\n",
    }
    out
}

/// The status's Turtle face: statements about the space, in the `ik:` vocabulary.
fn status_turtle(status: &DynamicStatus) -> String {
    let mut out = format!(
        "@prefix ik: <https://ikigai-rs.dev/ns#> .\n\
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\n\
         <{}> a ik:DynamicSpace ;\n    ik:declaration <{}> ;\n    ik:installs \"{}\"^^xsd:nonNegativeInteger",
        status.space.as_str(),
        status.declaration.as_str(),
        status.installs
    );
    if let Some(digest) = &status.in_force {
        out += &format!(" ;\n    ik:inForce \"{digest}\"");
    }
    if let Some((refusal, _)) = &status.refusal {
        out += &format!(
            " ;\n    ik:refusal \"{}\"",
            escape_literal(&refusal.to_string())
        );
    }
    out += " .\n";
    out
}

#[cfg(test)]
mod tests {
    //! The one schedule nothing outside the crate can reach: a whole computation between a
    //! bind's swap and its cut (`tests/concurrency_cases.rs`, case 4 for a space swap).
    use super::*;
    use crate::{AsyncFnEndpoint, Capability, Exact, Fallback, FnEndpoint, Verb};
    use futures::executor::block_on;

    #[test]
    fn framed_and_dynamic_forward_enumeration_gaps() {
        struct Partial;
        impl Space for Partial {
            fn resolve(&self, _: &Request, _: &Scope) -> Resolution {
                Resolution::Miss
            }
            fn entries(&self) -> Option<Vec<SpaceEntry>> {
                Some(vec![SpaceEntry::new("urn:test:door", "door")])
            }
            fn enumerate(&self) -> crate::Enumeration {
                crate::Enumeration::complete(self.entries().unwrap()).with_gap(crate::Gap::new(
                    crate::GapReason::Failed(crate::UnresolvedReason::Timeout),
                    Some("urn:test:peer".into()),
                ))
            }
        }
        let expected = Partial.enumerate();
        let framed = Framed::around(Arc::new(Partial), Thread::new("urn:test:thread"));
        assert_eq!(framed.enumerate(), expected);
        let dynamic = DynamicSpace::new("test", iri("urn:test:decl"), Registry::new());
        dynamic.swappable.state.write().unwrap().inner = framed;
        let listing = dynamic.enumerate();
        assert_eq!(listing.gaps, expected.gaps);
        assert_eq!(&listing.entries[1..], expected.entries);
        assert_eq!(listing.entries[0].pattern, dynamic.status_iri.as_str());
    }

    fn iri(s: &str) -> Iri {
        Iri::parse(s).unwrap()
    }

    fn source(target: &str) -> Request {
        Request::new(Verb::Source, iri(target))
    }

    fn text(body: &str) -> Representation {
        Representation::new(ReprType::new("text/plain"), body.as_bytes().to_vec())
    }

    fn door(name: &'static str) -> Arc<FnEndpoint> {
        Arc::new(FnEndpoint::new(name, move |_| Ok(text(name).cacheable())))
    }

    fn arrangement(a: &Arc<FnEndpoint>, b: &Arc<FnEndpoint>) -> Topology {
        EndpointSpace::new()
            .bind_arc(Exact::new("urn:test:a"), Arc::clone(a) as _)
            .bind_arc(Exact::new("urn:test:b"), Arc::clone(b) as _)
            .topology()
    }

    /// `e` reads `a`, then `b`, from a `DynamicSpace` whose one bind swaps `a0, b0` for
    /// `a1, b1`; inside that bind, between the swap and its cut, `e` is read at the top on
    /// another thread. Its answer, and whether the cache held it, at that moment.
    fn e_between_the_swap_and_its_cut(retries: Option<u32>) -> (Representation, bool) {
        let doors = ["a0", "b0", "a1", "b1"].map(door);
        let mut registry = Registry::new();
        for d in &doors {
            registry
                .register(Arc::clone(d) as Arc<dyn Endpoint>)
                .unwrap();
        }
        let dynamic = Arc::new(DynamicSpace::new("test", iri("urn:test:decl"), registry));
        let e = AsyncFnEndpoint::new("e", |inv| {
            Box::pin(async move {
                let a = inv.source(&iri("urn:test:a")).await?;
                let b = inv.source(&iri("urn:test:b")).await?;
                Ok(text(&format!(
                    "e[{}, {}]",
                    String::from_utf8_lossy(&a.bytes),
                    String::from_utf8_lossy(&b.bytes)
                ))
                .cacheable())
            })
        });
        let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![
            Arc::new(EndpointSpace::new().bind(Exact::new("urn:test:e"), e)),
            dynamic.clone(),
        ]));
        let kernel = Kernel::new(root);
        let kernel = Arc::new(match retries {
            Some(n) => kernel.with_cut_retries(n),
            None => kernel,
        });
        let cap = Capability::root();
        block_on(dynamic.install_topology(&kernel, &arrangement(&doors[0], &doors[1]))).unwrap();
        // `a0` is read and stored before the change, as in `swap_cut_schedules.rs`.
        assert_eq!(
            block_on(kernel.issue(source("urn:test:a"), &cap))
                .unwrap()
                .bytes,
            b"a0"
        );

        let window: Arc<std::sync::Mutex<Option<(Representation, bool)>>> = Arc::default();
        *dynamic.after_swap.lock().unwrap() = Some(Box::new({
            let (kernel, window) = (Arc::clone(&kernel), Arc::clone(&window));
            move || {
                // On its own thread: `bind` is itself running under `block_on`.
                let seen = std::thread::spawn(move || {
                    let cap = Capability::root();
                    let answer = block_on(kernel.issue(source("urn:test:e"), &cap)).unwrap();
                    (answer, kernel.is_cached(&source("urn:test:e"), &cap))
                })
                .join()
                .unwrap();
                *window.lock().unwrap() = Some(seen);
            }
        }));
        block_on(dynamic.install_topology(&kernel, &arrangement(&doors[2], &doors[3]))).unwrap();
        assert_eq!(kernel.open_changes(), 0);
        let quiet = block_on(kernel.issue(source("urn:test:e"), &cap)).unwrap();
        assert_eq!(quiet.bytes, b"e[a1, b1]");
        assert!(!quiet.crossed_cut());
        let seen = window.lock().unwrap().take();
        seen.expect("the hook ran inside the bind")
    }

    #[test]
    fn case_4_a_computation_between_a_binds_swap_and_its_cut_is_refused_under_the_marker() {
        let (answer, stored) = e_between_the_swap_and_its_cut(Some(2));
        assert_eq!(answer.bytes, b"e[a0, b1]", "the hit on `a0`, then `b1`");
        assert!(answer.crossed_cut(), "never returned unmarked");
        assert_eq!(answer.crossed_cut_attempts(), Some(3));
        assert!(!stored, "never stored");
    }

    #[test]
    fn case_4_negative_control_without_the_marker_the_mixed_answer_passes_and_is_stored() {
        let (answer, stored) = e_between_the_swap_and_its_cut(None);
        assert_eq!(answer.bytes, b"e[a0, b1]");
        assert!(!answer.crossed_cut(), "nothing marks it");
        assert!(
            stored,
            "it passed the store's check, until the late cut evicts it"
        );
    }
}
