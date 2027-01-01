use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::arg::ArgRef;
use crate::capability::Capability;
use crate::describe::Description;
use crate::error::{Error, Result};
use crate::grammar::Bindings;
use crate::iri::Iri;
use crate::outcome::Persistence;
use crate::repr::{Expiry, Representation, Thread, Time};
use crate::request::Request;
use crate::select::{ActionMatch, TransreptionPolicy, TransreptionStep};
use crate::space::{Scope, Space};
use crate::thread_set::ThreadSet;
use crate::uncached::{DepKind, VolatileDeps};
use crate::verb::Verb;

/// Lets an endpoint issue sub-requests back through the kernel. Implemented by
/// the [`Kernel`](crate::Kernel); a detached [`Invocation`] has no issuer, so
/// `source`/`issue` are unavailable when testing an endpoint in isolation.
// clippy 1.99's `double_must_use` fires inside the code `#[async_trait]` GENERATES for an async trait
// method: the macro marks the boxed-future return `#[must_use]`, and a pinned boxed `Future` is
// already must-use. The attribute is the macro's, not ours, so the lint has nothing here to fix;
// scoped to this trait (its generated methods) rather than the crate, so it covers nothing we write.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait Issuer: Send + Sync {
    /// Resolve and evaluate a sub-request.
    async fn issue(&self, request: Request, capability: &Capability) -> Result<Representation>;

    /// Like [`issue`](Issuer::issue), but carrying the issuing invocation's trace
    /// `parent` span — so a recorded execution links each sub-request to the node
    /// that issued it (the tree the `trace` command renders). The default ignores it
    /// and delegates to `issue`; the kernel overrides it to thread the span. `parent`
    /// is `None` outside tracing, so this is free off the trace path.
    async fn issue_with_parent(
        &self,
        request: Request,
        capability: &Capability,
        parent: Option<u64>,
    ) -> Result<Representation> {
        let _ = parent;
        self.issue(request, capability).await
    }

    /// Like [`issue_with_parent`](Issuer::issue_with_parent), additionally carrying
    /// the [`TraceScope`](crate::TraceScope) of the resolution this sub-request
    /// belongs to — so concurrent traced resolutions on one shared kernel each
    /// record into their *own* collector, never a neighbor's. The default drops the
    /// scope and delegates (a detached or remote issuer has no trace to record
    /// into); the kernel overrides it. `trace` is `None` off the trace path.
    async fn issue_scoped(
        &self,
        request: Request,
        capability: &Capability,
        parent: Option<u64>,
        trace: Option<crate::TraceScope>,
    ) -> Result<Representation> {
        let _ = trace;
        self.issue_with_parent(request, capability, parent).await
    }

    /// Like [`issue_scoped`](Issuer::issue_scoped), additionally carrying the
    /// **resolution chain** ([`Scope`]) the sub-request must resolve in — the
    /// corridors injected ahead of the root, and whether the root is in the chain
    /// at all. The kernel overrides it to resolve in exactly that chain; that is
    /// what makes a confined endpoint's sub-requests confined and an injected
    /// corridor visible to every sub-request of the request it was injected for.
    ///
    /// **The default honors the empty chain and refuses every other.** An empty
    /// scope delegates to `issue_scoped`, so every issuer written before this
    /// method existed behaves exactly as it did. A non-empty scope is refused with
    /// [`Error::Endpoint`] rather than dropped: an issuer that cannot carry the
    /// chain (a detached one, a module host bridge, anything that forwards over a
    /// wire that has no field for it) would otherwise resolve the sub-request in
    /// the plain root chain — inside a confinement that looked like it held, under
    /// a corridor the host believed was in force — on the branch that reads like
    /// success. Refusing names the hole. Override it to carry the chain.
    async fn issue_in_scope(
        &self,
        request: Request,
        capability: &Capability,
        parent: Option<u64>,
        trace: Option<crate::TraceScope>,
        scope: Scope,
    ) -> Result<Representation> {
        if !scope.is_empty() {
            return Err(Error::Endpoint(format!(
                "sub-request for {} carries a resolution scope ({scope}) this issuer \
                 cannot honor — it implements only the plain `issue` seam — so it was \
                 refused rather than resolved outside the scope",
                request.target
            )));
        }
        self.issue_scoped(request, capability, parent, trace).await
    }

    /// Like [`issue_in_scope`](Issuer::issue_in_scope), additionally carrying the
    /// **nesting depth** the sub-request runs at — one deeper than the invocation
    /// that issued it — so the kernel can refuse it past its budget
    /// ([`Kernel::with_max_depth`](crate::Kernel::with_max_depth)) with
    /// [`Error::DepthExceeded`] instead of recursing until the stack dies. This is
    /// the seam [`Invocation`] calls; the kernel overrides it.
    ///
    /// **The default drops the depth and delegates** to `issue_in_scope`, so every
    /// issuer written before this method existed keeps compiling and behaving as it
    /// did. That is a deliberate asymmetry with `issue_in_scope`'s refusal of a
    /// chain it cannot carry: a dropped chain resolves a request *somewhere it should
    /// not*, silently; a dropped depth only stops counting at this issuer, and the
    /// count resumes at zero on the far side. The budget therefore bounds nesting
    /// **within one kernel**: it does not cross a module host bridge that implements
    /// only `issue`, and it does not cross the wire (`ikigai-wire`'s `Call` has no
    /// field for it), so two peers that mount each other remain unbounded by it.
    /// Carrying it further is a protocol decision, not a default.
    async fn issue_at_depth(
        &self,
        request: Request,
        capability: &Capability,
        parent: Option<u64>,
        trace: Option<crate::TraceScope>,
        scope: Scope,
        depth: u32,
    ) -> Result<Representation> {
        let _ = depth;
        self.issue_in_scope(request, capability, parent, trace, scope)
            .await
    }

    /// Like [`issue_at_depth`](Issuer::issue_at_depth), additionally returning the
    /// [`Dependencies`] the sub-request's own resolution recorded **when it failed**.
    /// This is the seam [`Invocation`] calls.
    ///
    /// A success needs no second channel: its expiry and dependency set travel on the
    /// [`Representation`]. A failure has nowhere to put them, and before this seam
    /// they were lost at the `?` that returned the error. That mattered for exactly
    /// one shape: a composite whose `NotFound` came from something IT read. A caller
    /// that caught that `NotFound` and cached a fallback hung it from the composite's
    /// name alone, a thread nobody cuts, so a later write to the atom underneath left
    /// the fallback cached and wrong (ledger #611). With the failure's own
    /// dependencies carried back, the fallback hangs from the atom too.
    ///
    /// **The default carries nothing** and delegates to `issue_at_depth`, so every
    /// issuer written before this method existed behaves exactly as it did: the
    /// failure is recorded under the requested name only. The kernel overrides it. An
    /// issuer that forwards over a wire (a module host bridge, a remote peer) keeps
    /// the default until its protocol has a field for the set; the residue is the old
    /// rule, which is the conservative-enough one it always was.
    async fn issue_recording(
        &self,
        request: Request,
        capability: &Capability,
        parent: Option<u64>,
        trace: Option<crate::TraceScope>,
        scope: Scope,
        depth: u32,
    ) -> (Result<Representation>, Dependencies) {
        let result = self
            .issue_at_depth(request, capability, parent, trace, scope, depth)
            .await;
        (result, Dependencies::none())
    }

    /// Like [`issue_recording`](Issuer::issue_recording), additionally carrying the run's
    /// [`IssueContext`](crate::IssueContext): its shared retry pool and its deadline (ledger
    /// #1546). This is the seam [`Invocation`] calls; the kernel overrides it.
    ///
    /// **The default drops the context and delegates**, so every issuer written before
    /// this method existed behaves exactly as it did, on the reasoning of
    /// [`issue_at_depth`](Issuer::issue_at_depth): a dropped context restarts the count on
    /// the far side rather than resolving anything somewhere it should not. Beyond such an
    /// issuer (a module host bridge, a wire that has no field for it yet) the sub-request
    /// runs with a fresh pool minted from its own capability and no deadline. Carrying it
    /// further is a protocol decision: wire v9's `IssueWith` is where it crosses.
    #[allow(clippy::too_many_arguments)] // the full seam: every fact of a sub-request, named
    async fn issue_in_context(
        &self,
        request: Request,
        capability: &Capability,
        parent: Option<u64>,
        trace: Option<crate::TraceScope>,
        scope: Scope,
        depth: u32,
        context: crate::run::IssueContext,
    ) -> (Result<Representation>, Dependencies) {
        let _ = context;
        self.issue_recording(request, capability, parent, trace, scope, depth)
            .await
    }

    /// [`issue_in_context`](Issuer::issue_in_context), answering with a body that may be
    /// streamed (ledger #2237): the seam [`Invocation::issue_body`] calls. The kernel
    /// overrides it to hand over the answer's body as the endpoint produced it.
    ///
    /// **The default delegates and wraps the buffer** as [`Body::Bytes`](crate::Body::Bytes),
    /// so every issuer written before bodies existed answers a body request correctly,
    /// with the collected answer it would have given anyway.
    #[allow(clippy::too_many_arguments)] // the full seam, as `issue_in_context`
    async fn issue_body_in_context(
        &self,
        request: Request,
        capability: &Capability,
        parent: Option<u64>,
        trace: Option<crate::TraceScope>,
        scope: Scope,
        depth: u32,
        context: crate::run::IssueContext,
    ) -> (Result<Representation<crate::Body>>, Dependencies) {
        let (result, carried) = self
            .issue_in_context(request, capability, parent, trace, scope, depth, context)
            .await;
        (result.map(Representation::into_body), carried)
    }

    /// Merge a subtree of [`TraceEvent`](crate::TraceEvent)s produced by *another*
    /// kernel — a remote one reached through a mounted `RemoteSpace` — into `trace`,
    /// the [`TraceScope`](crate::TraceScope) of the resolution that forwarded the
    /// request, re-based under `parent` (the span of the invocation that forwarded
    /// it). The default ignores them (a detached or remote issuer has no trace to
    /// merge into); the kernel overrides it to re-map the span ids and record.
    /// Reached by an endpoint through [`Invocation::record_subtree`].
    ///
    /// **The subtree goes to `trace`, never to a tracer the issuer holds globally.**
    /// A resolution traced per call ([`Kernel::issue_traced`](crate::Kernel::issue_traced),
    /// what a wire server runs per connection) records into its own collector, and a
    /// remote's spans are part of that resolution — sending them to the kernel's
    /// global tracer instead would hand one tenant's remote execution to whatever
    /// collector another tenant or the operator installed (ledger #750, B1). `None`
    /// is "not being traced" and records nothing.
    fn record_subtree(
        &self,
        parent: Option<u64>,
        trace: Option<&crate::TraceScope>,
        spans: Vec<crate::TraceEvent>,
    ) {
        let _ = (parent, trace, spans);
    }

    /// The current time per the issuer's injected [`Clock`](crate::Clock), or
    /// `None` if it has none: the issuer's **operational** time. An endpoint computing a
    /// time-based deadline (e.g. `now + max-age`) reads it through [`Invocation::now`]
    /// (where a corridor's pinned instant comes first), and the run's time left through
    /// [`Invocation::operational_now`] (where nothing else does). Default `None`.
    fn now(&self) -> Option<Time> {
        None
    }

    /// The body stored under content id `id` in the issuer's content store (ledger #2240):
    /// the seam [`Invocation::content_body`] resolves an
    /// [`ArgRef::Content`] through, inside the invocation whose request carries it. The
    /// default has no store and refuses with [`Error::Unsupported`]; the kernel answers
    /// from the store a host installed
    /// ([`Kernel::with_content_store`](crate::Kernel::with_content_store)), and with
    /// [`Error::NotFound`] when nothing is held under `id`.
    ///
    /// An invocation reads through [`content_for`](Self::content_for).
    ///
    /// ⚠ This bypasses the scope (ledger #2965): it answers whoever holds the content, and
    /// asks nothing of the caller. It is for host code only. Never call it on behalf of a
    /// caller or a peer, who could then read content another party delivered.
    fn content(&self, id: &crate::ContentId) -> Result<crate::Body> {
        Err(Error::Unsupported {
            verb: None,
            detail: format!("content {id} names a value, and this issuer has no content store"),
        })
    }

    /// [`content`](Self::content) as `capability` may read it (ledger #2965): what
    /// [`Invocation::content_body`] resolves through. Content held for someone else answers
    /// exactly as content that is not there, [`Error::NotFound`]. The default fails closed
    /// for an issuer that has not said otherwise: only root reads.
    fn content_for(&self, id: &crate::ContentId, capability: &Capability) -> Result<crate::Body> {
        let body = self.content(id)?;
        if capability.is_root() {
            Ok(body)
        } else {
            Err(Error::NotFound(format!("no content is held under {id}")))
        }
    }

    /// The argument names the host's doors add (ledger #5328,
    /// [`Kernel::with_transport_arguments`](crate::Kernel::with_transport_arguments)): what
    /// [`Invocation::transport_arguments`] reads. The default, for an issuer that is not a
    /// kernel, registers none.
    fn transport_arguments(&self) -> Option<&crate::TransportArguments> {
        None
    }

    /// The issuer's spill facility and how many bytes `capability` may write to it in one
    /// spill (ledger #2372): the seam `urn:stream:spill` reaches the kernel's
    /// ([`Kernel::with_spill`](crate::Kernel::with_spill),
    /// [`Kernel::with_stream_spill`](crate::Kernel::with_stream_spill)) through. The
    /// default has none and refuses with [`Error::Unsupported`], naming "no spill facility".
    fn spill(&self, capability: &Capability) -> Result<(Arc<dyn crate::Spill>, u64)> {
        let _ = capability;
        Err(Error::Unsupported {
            verb: None,
            detail: "this issuer has no spill facility".into(),
        })
    }

    /// Plan a chain of transreptors converting media type `from` → `to` over the
    /// issuer's mounted spaces (see [`select_transreptor`](crate::select_transreptor)).
    /// The default offers none — a detached or remote issuer can't enumerate spaces; the
    /// kernel overrides it to select over its root. An endpoint reads it through
    /// [`Invocation::select_transreptor`].
    fn select_transreptor(&self, from: &str, to: &str) -> Option<Vec<TransreptionStep>> {
        let _ = (from, to);
        None
    }

    /// Find endpoints whose required inputs are satisfiable by the RDF classes in `present`
    /// (see [`select_action`](crate::select_action)) — "given these typed entities, what can
    /// I do with them?" The default offers none (a detached or remote issuer can't enumerate
    /// spaces); the kernel overrides it. An endpoint reads it through
    /// [`Invocation::select_action`].
    fn select_action(&self, present: &[&str]) -> Vec<ActionMatch> {
        let _ = present;
        Vec::new()
    }

    /// [`select_transreptor`](Issuer::select_transreptor) **in a resolution chain**
    /// — the plan among what `scope` can resolve, which is what an endpoint's
    /// sub-requests in that chain could actually run. The kernel overrides it
    /// ([`Kernel::select_transreptor_in`](crate::Kernel::select_transreptor_in));
    /// [`Invocation::select_transreptor`] reads it with the invocation's own chain.
    ///
    /// **The default honors the empty chain and offers nothing in every other.**
    /// An empty scope delegates to `select_transreptor`, so an issuer written before
    /// this method existed behaves exactly as it did; a non-empty scope gets `None`
    /// rather than the root's plan — an issuer that cannot select in the chain must
    /// not offer a step the chain cannot then resolve (the same fail-closed shape as
    /// [`issue_in_scope`](Issuer::issue_in_scope), which would refuse the step
    /// anyway). Override it to select in the chain.
    fn select_transreptor_in(
        &self,
        from: &str,
        to: &str,
        scope: &Scope,
    ) -> Option<Vec<TransreptionStep>> {
        if !scope.is_empty() {
            return None;
        }
        self.select_transreptor(from, to)
    }

    /// [`select_action`](Issuer::select_action) **in a resolution chain** — the
    /// manifold of what `scope` can resolve. The kernel overrides it
    /// ([`Kernel::select_action_in`](crate::Kernel::select_action_in));
    /// [`Invocation::select_action`] reads it with the invocation's own chain.
    ///
    /// **The default honors the empty chain and offers nothing in every other**,
    /// for the reason [`select_transreptor_in`](Issuer::select_transreptor_in)
    /// gives: an offer the chain cannot resolve is the over-offer the manifold
    /// exists to prevent. Override it to select in the chain.
    fn select_action_in(&self, present: &[&str], scope: &Scope) -> Vec<ActionMatch> {
        if !scope.is_empty() {
            return Vec::new();
        }
        self.select_action(present)
    }

    /// [`select_transreptor_in`](Issuer::select_transreptor_in) under an explicit
    /// [`TransreptionPolicy`] — the seam a caller consents to a lossy edge through.
    /// The kernel overrides it
    /// ([`Kernel::select_transreptor_in_with`](crate::Kernel::select_transreptor_in_with));
    /// [`Invocation::select_transreptor_with`] reads it with the invocation's own chain.
    ///
    /// **The default honors the lossless policy and offers nothing under any other.**
    /// A lossless-only policy is exactly `select_transreptor_in`, so an issuer written
    /// before this method existed answers as it did; a policy that admits lossy edges
    /// gets `None`, because an issuer that cannot see the declarations cannot vouch
    /// that a plan it offers is the one the caller consented to — fail closed, as
    /// `select_transreptor_in` does for a chain it cannot select in.
    fn select_transreptor_in_with(
        &self,
        from: &str,
        to: &str,
        scope: &Scope,
        policy: &TransreptionPolicy,
    ) -> Option<Vec<TransreptionStep>> {
        if policy.allows_lossy() {
            return None;
        }
        self.select_transreptor_in(from, to, scope)
    }

    /// [`select_action_in`](Issuer::select_action_in) beside how long its answer may
    /// stand (ledger #5548): the bound of every description or listing the walk FAILED to
    /// read. A door whose description timed out is missing from the matches; the
    /// matches hold no longer than that failure does, [`Persistence::ThisWalk`] for a
    /// passing one and [`Persistence::For`] for one an authority bounded.
    /// [`Persistence::UntilRebind`] when nothing failed. The ordinary cache bound of a door
    /// that WAS described is not in it. [`Invocation::select_action`] reads it and meets
    /// it into the expiry of its answer.
    ///
    /// The default wraps [`select_action_in`](Issuer::select_action_in) and reports no
    /// bound, so an issuer written before this method existed answers as it did. The
    /// kernel overrides it. A wrapper that forwards the selection methods to an inner
    /// issuer must forward these `_bounded` forms too: otherwise the default answers for
    /// it, and the bound of what the inner walk failed to read is lost without a word.
    fn select_action_in_bounded(
        &self,
        present: &[&str],
        scope: &Scope,
    ) -> (Vec<ActionMatch>, Persistence) {
        (
            self.select_action_in(present, scope),
            Persistence::UntilRebind,
        )
    }

    /// [`select_transreptor_in`](Issuer::select_transreptor_in) beside how long its
    /// answer, "no plan" included, may stand: the bound
    /// [`select_action_in_bounded`](Issuer::select_action_in_bounded) describes (ledger
    /// #5548). The default wraps `select_transreptor_in` and reports no bound; the kernel
    /// overrides it. [`Invocation::select_transreptor`] reads it.
    fn select_transreptor_in_bounded(
        &self,
        from: &str,
        to: &str,
        scope: &Scope,
    ) -> (Option<Vec<TransreptionStep>>, Persistence) {
        (
            self.select_transreptor_in(from, to, scope),
            Persistence::UntilRebind,
        )
    }

    /// [`select_transreptor_in_with`](Issuer::select_transreptor_in_with) beside how
    /// long its answer may stand, as
    /// [`select_transreptor_in_bounded`](Issuer::select_transreptor_in_bounded) (ledger
    /// #5548). The default wraps `select_transreptor_in_with` and reports no bound; the
    /// kernel overrides it. [`Invocation::select_transreptor_with`] reads it.
    fn select_transreptor_in_with_bounded(
        &self,
        from: &str,
        to: &str,
        scope: &Scope,
        policy: &TransreptionPolicy,
    ) -> (Option<Vec<TransreptionStep>>, Persistence) {
        (
            self.select_transreptor_in_with(from, to, scope, policy),
            Persistence::UntilRebind,
        )
    }
}

/// A pinned, boxed, `Send` future — the unit of work a [`Spawner`] runs.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Runs futures concurrently on the host's executor. Injected into the kernel like
/// [`Clock`](crate::Clock) — via [`Kernel::into_scheduled`](crate::Kernel::into_scheduled)
/// — and object-safe so it can be a trait object; `ikigai-scheduler` implements it.
/// With no spawner, [`Invocation::fan_out`] falls back to sequential resolution, so
/// the kernel stays runtime-free and single-threaded by default.
pub trait Spawner: Send + Sync {
    /// Spawn `task` to run concurrently; the returned future resolves when it
    /// completes, so a caller can join several spawned tasks — **parking**, not
    /// blocking, until they finish (which is what keeps re-entrant fan-out from
    /// pinning a thread while its children run).
    fn spawn(&self, task: BoxFuture<()>) -> BoxFuture<()>;

    /// How many spawned tasks can make progress **simultaneously** — this executor's
    /// achievable concurrency, and only that. It is **not** a queue depth, not a count
    /// of tasks outstanding or completed, and not how many branches a caller intends to
    /// dispatch: it is how many of them would actually be running at one instant if the
    /// caller handed over more work than the executor can carry at once.
    ///
    /// A caller reads it to *size* a fan-out — to know how much concurrency a shared
    /// downstream (an inference backend, a rate-limited API) will really see — so an
    /// honest small answer is worth more than a flattering large one.
    ///
    /// **A single-threaded executor answers `Some(1)`, never `None`.** An executor that
    /// runs one task to completion before the next has width 1, and saying so is the
    /// entire point of this accessor. That covers the inline case as well as the
    /// threaded one: a spawner that returns the task's own future to be polled
    /// cooperatively on the calling thread interleaves nothing when the work inside
    /// blocks, so its width is 1, not the number of tasks handed to it.
    ///
    /// `None` means **unknown** — reserved for a spawner that genuinely cannot answer
    /// (an elastic or remote pool whose size is not observable). It is not a shorthand
    /// for "small". Returning it forces the caller to guess, and the damaging guess is
    /// the likely one: read as "wide", a serialized workload gets routed to a batching
    /// backend and runs slower than sequencing it would have.
    ///
    /// Defaulted to `None` so every existing implementor keeps compiling untouched;
    /// override it wherever the number is known. This is a **read**, deliberately: the
    /// kernel never drives the scheduler, which lives above it and stays runtime-free
    /// (see [`SchedulerReporter`](crate::SchedulerReporter)), so there is no setter and
    /// no resize — a host that changes its executor's width reports the new number here.
    fn width(&self) -> Option<usize> {
        None
    }
}

/// The context handed to an endpoint when it is invoked.
///
/// All input arrives here — the request, the grammar-captured bindings, and the
/// authorizing capability — and, when the kernel is driving, the ability to
/// issue sub-requests via [`Invocation::source`] / [`Invocation::issue`].
/// Endpoints take no ambient authority.
///
/// ## No public path takes a capability
///
/// [`Capability::root`](crate::Capability::root) and
/// [`Capability::scoped`](crate::Capability::scoped) are public, so any code in the
/// process can *construct* a capability of any strength. What makes in-process
/// non-escalation structural is that an endpoint has no way to hand one to an
/// issuer: every sub-request form on this type — [`issue`](Self::issue) and
/// [`source`](Self::source) (this invocation's capability, verbatim),
/// [`issue_attenuated`](Self::issue_attenuated) and
/// [`source_attenuated`](Self::source_attenuated) (a meet, strictly weaker),
/// [`fan_out`](Self::fan_out) (a clone per spawned request) — routes through a
/// **private** `issue_under(request, capability)`, and nothing public takes a
/// capability. That privacy is the visibility half of `docs/formalism/README.md`
/// R2.2, and this block pins it: it fails to compile with E0624, *method
/// `issue_under` is private*, and for no other reason. ⚠ Stable rustdoc checks only that
/// it fails, not the `E0624` on the fence (the code check is nightly-only): "for no
/// other reason" is held by a standalone compile of this snippet, which reports exactly
/// that one error (rustc 1.99.0, 2026-10-14). Recheck that way after editing it.
///
/// ```compile_fail,E0624
/// use ikigai_core::{Bindings, Capability, Invocation, Iri, Request, Verb};
///
/// let request = Request::new(Verb::Source, Iri::parse("urn:x").unwrap());
/// let bindings = Bindings::new();
/// let weak = Capability::scoped(["urn:cap:read"]);
/// let inv = Invocation::detached(&request, &bindings, &weak);
///
/// // An endpoint holding a weak capability can construct a strong one…
/// let strong = Capability::root();
/// // …and has no way to issue under it. `issue_under` is private.
/// let _ = inv.issue_under(Request::new(Verb::Source, Iri::parse("urn:y").unwrap()), &strong);
/// ```
pub struct Invocation<'a> {
    /// The request being served.
    pub request: &'a Request,
    /// Variables captured by the grammar that resolved this request.
    pub bindings: &'a Bindings,
    /// The capability authorizing invocation.
    pub capability: &'a Capability,
    issuer: Option<&'a dyn Issuer>,
    /// Concurrency context for [`fan_out`](Invocation::fan_out): the host's spawner
    /// and an *owned* issuer handle (so a spawned sub-request can re-enter the kernel
    /// without borrowing this invocation). Both present only on a
    /// [`scheduled`](crate::Kernel::into_scheduled) kernel; otherwise fan-out is
    /// sequential.
    spawner: Option<Arc<dyn Spawner>>,
    issuer_arc: Option<Arc<dyn Issuer>>,
    /// An explicitly attached source of "now", overriding the issuer's. Set only by
    /// [`with_clock`](Invocation::with_clock) — the kernel never sets it, because a
    /// kernel-driven invocation already reads the kernel's clock through its issuer.
    clock: Option<Arc<dyn crate::Clock>>,
    /// An explicitly attached **operational** clock (ledger #1916), the detached test seam
    /// for [`operational_now`](Invocation::operational_now). Set only by
    /// [`with_operational_clock`](Invocation::with_operational_clock), and read only when
    /// there is no issuer: a kernel-issued run's time is always the kernel's.
    operational_clock: Option<Arc<dyn crate::Clock>>,
    /// This invocation's trace span, when the kernel is recording — so a sub-request
    /// it issues is linked to this node as its parent. `None` off the trace path.
    span: Option<u64>,
    /// The trace scope this invocation records into, when the kernel is recording —
    /// threaded into every sub-request so concurrent traced resolutions on one
    /// shared kernel stay isolated. `None` off the trace path.
    trace: Option<crate::TraceScope>,
    /// The resolution chain this invocation's request was resolved in, inherited
    /// by every sub-request it issues. Set by the kernel; the only change an
    /// endpoint can make to it is [`confine`](Invocation::confine), which narrows.
    scope: Scope,
    /// How deeply this invocation is nested: 0 for a request the host issued, one
    /// more for each sub-request between it and this one. Set by the kernel, read
    /// by every sub-request form to hand the kernel `depth + 1`, and the number the
    /// kernel's budget ([`Kernel::with_max_depth`](crate::Kernel::with_max_depth))
    /// is checked against. Private: an endpoint cannot reset it, for the reason it
    /// cannot set its own chain or its own authority.
    depth: u32,
    /// The run's retry pool and deadline (ledger #1546), inherited by every sub-request.
    /// Set by the kernel; the only changes an endpoint can make are
    /// [`with_retries`](Invocation::with_retries) and
    /// [`with_not_after`](Invocation::with_not_after), which narrow.
    run: crate::run::IssueContext,
    /// The host's delegation for the target this invocation was resolved at (ledger
    /// #3769, [`Kernel::with_grants`](crate::Kernel::with_grants)), set by the kernel only.
    /// Kept across reborrows and [`confine`](Invocation::confine) (the same endpoint, the
    /// same binding); never inherited by a sub-request, which gets its own target's.
    grant: Option<Arc<crate::grant::Grant>>,
    /// Everything the endpoint records while it runs, shared by every reborrow of
    /// this invocation. See [`Recorded`].
    recorded: Arc<Recorded>,
}

/// The recording side of an [`Invocation`]: what the endpoint accumulated while it
/// ran, for the kernel to drain once it returns.
///
/// Held behind an `Arc` so that a reborrow ([`Invocation::with_bindings`]) shares
/// it rather than starting a fresh set. That is the whole difference between a
/// reborrow and a copy: a sub-request issued through the reborrowed handle is a
/// dependency of the **same** invocation, so its expiry and its dependency set
/// reach the kernel whichever handle the endpoint happened to use. A per-reborrow
/// set would drop them on the floor when the reborrow died — silently, and on the
/// branch that looks like success, which is the shape this type exists to avoid.
#[derive(Default)]
struct Recorded {
    /// Facts the endpoint attached to its own span via
    /// [`Invocation::trace_note`]; drained by the kernel into the
    /// [`TraceEvent`](crate::TraceEvent) once the invocation completes. Only
    /// collected while tracing (no cost, no growth off the trace path).
    trace_notes: Mutex<Vec<(String, String)>>,
    nothing_written: AtomicBool,
    deps: Mutex<Deps>,
    /// Union of the dependency sets of every sub-resource resolved during this
    /// invocation — so the kernel can propagate them onto the result. Shared, not copied
    /// (ledger #4581): the first sub-request's set is taken by reference, and each later
    /// one is a persistent union.
    dep_threads: Mutex<ThreadSet>,
    /// Cone validity (ledger #4681), recorded only when the kernel turned it on
    /// ([`Invocation::recording_cones`]): the sets of the sub-answers that carry one, and
    /// the threads this invocation adds that no sub-answer's set names (a miss's name, what
    /// a failure carried, `depends_on`, a sub-answer without a set, flattened).
    cone_recording: AtomicBool,
    dep_cones: Mutex<Vec<Arc<crate::cone::ConeSet>>>,
    dep_own: Mutex<Vec<Thread>>,
    /// The stale answer the kernel offers for revalidation (ledger #2534): set only when
    /// this request's cache entry expired by time and carries an origin validator. Here
    /// rather than on the invocation, which every nesting level holds a copy of, so the
    /// invocation does not grow for it; shared by every reborrow (they serve the same
    /// request), never by a sub-request.
    stale: std::sync::OnceLock<Arc<crate::repr::Stale>>,
    /// The time until which a FAILURE of this invocation may be cached (ledger #2657),
    /// when the endpoint stated one ([`Invocation::failure_expires_at`]). Read by the
    /// kernel only if the endpoint then answers an error.
    failure_until: Mutex<Option<Time>>,
    own_bound: AtomicBool,
    // These veto only an own-bound failure. A successful fallback can still depend
    // on a cached refusal until its expiry.
    limit_hit: AtomicBool,
    initial_refusals: std::sync::OnceLock<(u64, u64, u64)>,
    derived_deadline: Mutex<Option<Time>>,
    /// The deepest nesting level any sub-request of this invocation reached (ledger
    /// #3792), absolute; `0` before the first. The kernel subtracts the invocation's own
    /// depth to get the depth its result consumed, which is stored with the cache entry.
    reach: AtomicU32,
    /// Set when a depth refusal occurred anywhere in this invocation's computation: a
    /// sub-request refused with [`Error::DepthExceeded`], or a sub-answer whose own
    /// computation met one, whether or not the endpoint propagated it (ledger #4581).
    /// What [`Kernel::with_clean_reuse`](crate::Kernel::with_clean_reuse) reads.
    unclean: AtomicBool,
    /// World time was read from a clock not fixed at the keyed corridor instant.
    live_clock: AtomicBool,
    /// It issued a sub-request, or read the resolution chain through selection (ledger
    /// #4844): what makes a run not a leaf. Set on every recorded sub-request,
    /// whatever its outcome, and by `select_transreptor*` and `select_action`.
    reached_out: AtomicBool,
    /// What the run read of its context without a sub-request (ledger #4855): the pinned
    /// clock and the grant, as [`ContextReads`](crate::ContextReads) bits.
    context_reads: std::sync::atomic::AtomicU8,
    /// The consulted-prefix shadow (ledger #4984), recorded only when the kernel turned
    /// it on ([`Invocation::recording_prefix`]): the chain members each sub-answer was
    /// a function of, and whether one of them needed its whole chain.
    prefix_recording: AtomicBool,
    consulted: Mutex<crate::prefix::Consulting>,
    /// It read its resolution chain through selection (`select_transreptor*`,
    /// `select_action`): selection walks every member, so its answer needs the whole
    /// chain (ledger #4984).
    selected: AtomicBool,
}

/// What a resolution depended on before it FAILED: the meet of its sub-requests'
/// expiries and the union of their dependency sets, plus every golden thread its
/// endpoint declared with [`Invocation::depends_on`], plus the thread named after its own
/// canonical target — the set a success carries on its [`Representation`], for the
/// case that has no representation to carry it.
///
/// Returned beside the error by [`Issuer::issue_recording`], and folded by the
/// issuing [`Invocation`] into its own dependency record, so a composite that
/// catches a failed sub-request's `NotFound` and returns a fallback hangs from what
/// the failure depended on as well as from the name it asked for (ledger #611).
///
/// ```
/// use ikigai_core::{Dependencies, Expiry};
///
/// // What an issuer that cannot say reports: no edges, no limit.
/// let none = Dependencies::none();
/// assert!(none.threads.is_empty());
/// assert_eq!(none.expiry, Expiry::Never);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Dependencies {
    /// The meet of the failed resolution's dependency expiries — `Never` when it
    /// read nothing, `Always` when something it read was volatile or refused.
    pub expiry: Expiry,
    /// The dependency set it hung from before it failed.
    pub threads: BTreeSet<Thread>,
    /// When the failure ITSELF is cached until a stated time (ledger #2657, negative
    /// caching): the endpoint answered it with an expiry
    /// ([`Invocation::failure_expires_at`]) and the kernel stored it, so it is served
    /// unchanged until then or until a cut of one of [`threads`](Self::threads). A
    /// caller that catches such a failure stays cacheable until this time instead of
    /// becoming uncacheable at once. `None` for every other failure, which is never
    /// cached.
    pub failure_until: Option<Time>,
    /// The deepest nesting level the resolution reached (ledger #3792), absolute: its
    /// own depth, the depth of every sub-request below it, and for a sub-request served
    /// from the cache, that depth plus the entry's recorded depth consumed. Written by the
    /// kernel on success as well as on failure, so the issuing invocation knows how deep
    /// what it read went. `0` when the issuer cannot say: the issuing invocation then
    /// counts the sub-request's own depth, which is all a non-kernel issuer that restarts
    /// the count ([`Issuer::issue_at_depth`]) can be charged for.
    pub(crate) reach: u32,
    /// Whether no depth refusal occurred anywhere in the resolution, including inside
    /// the computation of every cached entry it was served from (ledger #4581). Written
    /// by the kernel beside `reach`; `true` when the issuer cannot say, and the issuing
    /// invocation still marks itself unclean on a `DepthExceeded` it is handed.
    pub(crate) clean: bool,
    /// The members of the chain the resolution was issued in that its answer was a
    /// function of, in consulted order (ledger #4984, the consulted-prefix shadow): its
    /// chain's first `R` members, by [`MemberId`](crate::space::MemberId). Written by the
    /// kernel only with [`Kernel::with_prefix_shadow`](crate::Kernel::with_prefix_shadow)
    /// on, and only for an answer that does not need the whole chain; `None` means
    /// EXACT (the whole chain, or the issuer cannot say), so a reader may only ever
    /// count it as more.
    pub(crate) consulted: Option<Arc<[crate::space::MemberId]>>,
}

impl Dependencies {
    /// No dependencies: no edges and no limit ([`Expiry::Never`], the meet's
    /// identity). What an issuer that cannot say reports.
    pub fn none() -> Self {
        Dependencies {
            expiry: Expiry::Never,
            threads: BTreeSet::new(),
            failure_until: None,
            reach: 0,
            clean: true,
            consulted: None,
        }
    }
}

impl Default for Dependencies {
    /// [`Dependencies::none`] — not `Expiry::default()`, which is `Always`.
    fn default() -> Self {
        Dependencies::none()
    }
}

/// What the sub-requests of one invocation did to its cacheability: the meet of
/// their expiries, and — for the ones that made it `Always` — their names, so the
/// kernel can say WHY a composite was not cached ([`crate::UNCACHED_NOTE`]). One
/// lock for both, taken once per sub-request as the expiry alone always was.
struct Deps {
    expiry: Expiry,
    volatile: VolatileDeps,
}

impl Default for Deps {
    /// No dependencies impose no limit: `Never`, the meet's identity — not
    /// `Expiry::default()`, which is `Always`.
    fn default() -> Self {
        Deps {
            expiry: Expiry::Never,
            volatile: VolatileDeps::default(),
        }
    }
}

impl Deps {
    fn meet(&mut self, expiry: Expiry) {
        self.expiry = self.expiry.most_restrictive(expiry);
    }
}

impl Recorded {
    /// Record the outcome of one sub-request for `requested` as a dependency of the
    /// invocation — **whether or not it succeeded**.
    ///
    /// A success contributes its expiry and its dependency set, as ever. A failure
    /// contributes too, by error class, because an endpoint that catches the failure
    /// and returns a cacheable fallback is otherwise cached with nothing to invalidate
    /// it — hole B of [#512](http://localhost:1062/l/default/item/512):
    ///
    /// - [`Error::Unresolved`] / [`Error::NotFound`]: a thread named after the missing
    ///   resource, so a `Sink` that later creates it (or a watcher that sees it appear)
    ///   cuts every composite built on its absence. The name is the one the kernel
    ///   reports for `Unresolved` — canonical, after every rewrite the kernel applied
    ///   — and the name that was *requested* for `NotFound`, which carries no IRI of
    ///   its own; under an alias those can differ, and a `Sink` through the alias
    ///   cuts the canonical one. The kernel closes that gap from the other side: a
    ///   `NotFound` its own resolution returned carries the canonical name in
    ///   `carried` (below).
    ///
    ///   **And the failure's own dependencies** (`carried`, from
    ///   [`Issuer::issue_recording`]): the threads the failed resolution hung from
    ///   before it failed, and the meet of their expiries. When the `NotFound` came
    ///   from a COMPOSITE — `formula:{ref}` is `NotFound` because `input:{ref}` is, or
    ///   because what `input:{ref}` holds is not a formula — the thread on the
    ///   requested name alone is one no write cuts, and a fallback over it went
    ///   silently stale when the atom underneath was written (ledger #611). An ATOM
    ///   whose absence is another name's state names that thread itself with
    ///   [`Invocation::depends_on`], and it arrives here the same way (ledger #1079).
    ///   `carried` is honored for these two errors ONLY: the arms below drop it. An
    ///   `Unresolved` the kernel returned itself never reached an endpoint, so it
    ///   carries nothing; one an endpoint propagated carries what that endpoint read.
    /// - [`Error::Denied`]: [`Expiry::Always`]. A grant change has no thread, so a
    ///   result built on a refusal must not be cached at all.
    /// - A failure the kernel CACHED until a stated time (`carried.failure_until`,
    ///   ledger #2657): an `At` that time, met with what the failure depended on, and
    ///   its threads — the failing resource's own among them, so a cut on it drops
    ///   this answer with the cached failure. The failure is served unchanged until
    ///   then, so a fallback built on it is exactly as fresh as the failure is, and
    ///   recomputes when it expires. Never for `Denied`, which has no thread to cut.
    /// - Every other error (`Endpoint`, `Timeout`, `Unavailable`, `DepthExceeded`,
    ///   `Conflict`, a bad argument): `Always` as well, conservatively — the kernel
    ///   cannot name what would make the failure go away, and not caching is never
    ///   wrong. For `DepthExceeded` this is the paper's B.7 obligation: a refusal at
    ///   the bound is never served to a shallower request, even wrapped in a fallback.
    ///   For [`Error::Conflict`] a thread would look tempting — a change of state is
    ///   what clears it — but the state that refused is whatever the endpoint
    ///   consulted, not the name that was requested (a move conflicts on the board's
    ///   cells, not on the move's own IRI), so a thread on `requested` is one no write
    ///   would ever cut.
    ///
    /// Whatever the outcome, the sub-request issued at depth `at` reached at least `at`,
    /// and as deep as the kernel says it went (`carried.reach`, ledger #3792): the depth
    /// this invocation's result consumes is the greatest of them. And whatever the
    /// outcome, a depth refusal, or a sub-answer that was not clean, makes this
    /// invocation not clean (ledger #4581), even when the endpoint catches it.
    fn record<B>(
        &self,
        requested: &Iri,
        result: &Result<Representation<B>>,
        carried: Dependencies,
        at: u32,
    ) {
        self.reached_out.store(true, Ordering::Relaxed);
        self.reach
            .fetch_max(carried.reach.max(at), Ordering::Relaxed);
        if self.prefix_recording.load(Ordering::Relaxed) {
            self.consulted
                .lock()
                .expect("consulted lock")
                .absorb(carried.consulted.as_deref());
        }
        if !carried.clean || matches!(result, Err(Error::DepthExceeded { .. })) {
            self.unclean.store(true, Ordering::Relaxed);
        }
        match result {
            Ok(representation) => {
                let mut deps = self.deps.lock().expect("deps lock");
                deps.meet(representation.expiry);
                if representation.expiry == Expiry::Always {
                    deps.volatile.note(DepKind::Volatile, requested);
                }
                drop(deps);
                // Inherit the sub-resource's dependency set so cutting any of them
                // invalidates this (composite) result too.
                let mut threads = self.dep_threads.lock().expect("dep threads lock");
                *threads = threads.union(representation.thread_set());
                drop(threads);
                if self.cone_recording.load(Ordering::Relaxed) {
                    match representation.cone() {
                        Some(set) => self.dep_cones.lock().expect("cones lock").push(set.clone()),
                        None if !representation.thread_set().is_empty() => self
                            .dep_own
                            .lock()
                            .expect("cone own lock")
                            .extend(representation.threads().iter().cloned()),
                        None => {}
                    }
                }
            }
            Err(Error::Unresolved(canonical)) => {
                let name = Thread::from(canonical.as_str());
                self.record_miss(requested, name, carried);
            }
            Err(Error::NotFound(_)) => {
                let name = Thread::from(requested.as_str());
                self.record_miss(requested, name, carried);
            }
            Err(error) => {
                if matches!(
                    error,
                    Error::OverBudget { .. }
                        | Error::Timeout(_)
                        | Error::GaveUp { .. }
                        | Error::DepthExceeded { .. }
                ) {
                    self.limit_hit.store(true, Ordering::Relaxed);
                }
                let kind = match error {
                    Error::Denied(_) => DepKind::Denied,
                    _ => DepKind::Failed,
                };
                let cached = match carried.failure_until {
                    Some(until) if kind == DepKind::Failed => {
                        Expiry::At(until).most_restrictive(carried.expiry)
                    }
                    _ => Expiry::Always,
                };
                let mut deps = self.deps.lock().expect("deps lock");
                deps.meet(cached);
                if cached == Expiry::Always {
                    deps.volatile.note(kind, requested);
                    return;
                }
                drop(deps);
                let mut threads = self.dep_threads.lock().expect("dep threads lock");
                *threads = threads.with_names(&carried.threads);
                drop(threads);
                self.note_own(carried.threads.iter().cloned());
            }
        }
    }

    /// Thread names this invocation adds itself, for the cone (only while it records).
    fn note_own(&self, names: impl IntoIterator<Item = Thread>) {
        if self.cone_recording.load(Ordering::Relaxed) {
            self.dep_own.lock().expect("cone own lock").extend(names);
        }
    }

    /// The invocation read a body attached under a nonce id (ledger #2239): its answer
    /// can never be asked for again, so it is made uncacheable, and the note says why.
    fn one_shot(&self, id: &crate::ContentId) {
        let mut deps = self.deps.lock().expect("deps lock");
        deps.meet(Expiry::Always);
        if let Ok(name) = Iri::parse(id.to_string()) {
            deps.volatile.note(DepKind::OneShot, &name);
        }
    }

    /// A miss (`Unresolved` / `NotFound`): an edge on the missing `name`, and
    /// whatever the failed resolution itself depended on (`carried`) — its threads,
    /// and its expiry met into this invocation's, as a success's would be.
    fn record_miss(&self, requested: &Iri, name: Thread, carried: Dependencies) {
        if carried.expiry != Expiry::Never {
            let mut deps = self.deps.lock().expect("deps lock");
            deps.meet(carried.expiry);
            if carried.expiry == Expiry::Always {
                deps.volatile.note(DepKind::Volatile, requested);
            }
        }
        let mut threads = self.dep_threads.lock().expect("dep threads lock");
        *threads = threads
            .with_name(name.as_str())
            .with_names(&carried.threads);
        drop(threads);
        self.note_own(std::iter::once(name).chain(carried.threads.iter().cloned()));
    }
}

impl<'a> Invocation<'a> {
    /// Assert that this invocation made no change to the target's state.
    ///
    /// A dispatched `Sink` or `Delete` normally invalidates cached reads of its
    /// target, even on failure. An endpoint may call this when it knows the whole
    /// invocation wrote nothing, for example when returning a recorded replay.
    /// The assertion applies on success and failure and is shared by reborrows,
    /// but not by sub-requests. It cannot be withdrawn, so call it only where the
    /// endpoint returns without writing (the replay's return point), never before a
    /// write that might partly apply. Incorrectly asserting it can leave reads stale.
    pub fn nothing_written(&self) {
        self.recorded.nothing_written.store(true, Ordering::Relaxed);
    }

    pub(crate) fn wrote_nothing(&self) -> bool {
        self.recorded.nothing_written.load(Ordering::Relaxed)
    }

    /// A context with no kernel attached: `source`/`issue` are unavailable.
    /// Useful for invoking an endpoint directly in tests.
    ///
    /// ## ★ Nothing fills in the bindings for you
    ///
    /// `bindings` is whatever the caller passes, and the caller is a test, so the
    /// usual value is `Bindings::default()` — **empty**. Template capture happens
    /// during resolution: [`Kernel::issue`](crate::Kernel::issue) matches the target
    /// against the grammars in scope and hands the endpoint whatever the matching
    /// [`Grammar`](crate::Grammar) captured. A detached invocation skips that step
    /// entirely, so an endpoint bound to `urn:thing:{app}` invoked detached sees no
    /// `app`, and behaves exactly as it would for the bare `urn:thing` — silently,
    /// on the branch that reads like success.
    ///
    /// That has already cost a session a failing test that looked like an invalidation
    /// bug: the endpoint was reading the right layers, the test was resolving an IRI
    /// with an `{app}` segment in it, and the binding was never there to be read.
    /// If the behavior under test depends on a captured variable, state it:
    ///
    /// ```
    /// # use ikigai_core::{Bindings, Capability, Invocation, Iri, Request, Verb};
    /// # let request = Request::new(Verb::Source, Iri::parse("urn:thing:cms-web").unwrap());
    /// # let capability = Capability::root();
    /// let mut bindings = Bindings::new();
    /// bindings.insert("app", "cms-web"); // the grammar would have captured this
    /// let inv = Invocation::detached(&request, &bindings, &capability);
    /// assert_eq!(inv.bindings.get("app"), Some("cms-web"));
    /// ```
    ///
    /// The IRI is not the source of truth here and writing it out in full does not
    /// help: the endpoint reads `inv.bindings`, not the target's text.
    pub fn detached(
        request: &'a Request,
        bindings: &'a Bindings,
        capability: &'a Capability,
    ) -> Self {
        Invocation {
            request,
            bindings,
            capability,
            issuer: None,
            spawner: None,
            issuer_arc: None,
            clock: None,
            operational_clock: None,
            span: None,
            trace: None,
            scope: Scope::empty(),
            depth: 0,
            run: crate::run::IssueContext::new(),
            grant: None,
            recorded: Arc::new(Recorded::default()),
        }
    }

    /// A context backed by an issuer, enabling sub-requests (`source`/`issue`).
    ///
    /// The kernel builds these with itself as the issuer. It's also the seam a
    /// dynamically-loaded **module** uses: a module shim runs its endpoint with a
    /// *host-backed* issuer, so the endpoint's `inv.source`/`inv.issue` resolve
    /// against the host kernel (its cache, its other spaces) across the module
    /// boundary — the endpoint code is unchanged, only the issuer is remote.
    pub fn with_issuer(
        request: &'a Request,
        bindings: &'a Bindings,
        capability: &'a Capability,
        issuer: &'a dyn Issuer,
    ) -> Self {
        Invocation {
            request,
            bindings,
            capability,
            issuer: Some(issuer),
            spawner: None,
            issuer_arc: None,
            clock: None,
            operational_clock: None,
            span: None,
            trace: None,
            scope: Scope::empty(),
            depth: 0,
            run: crate::run::IssueContext::new(),
            grant: None,
            recorded: Arc::new(Recorded::default()),
        }
    }

    /// **The same invocation, with different [`bindings`](Self::bindings).** A
    /// reborrow — every handle to the kernel comes across, and what the sub-context
    /// records is recorded against this invocation.
    ///
    /// ## Why it has to exist in core
    ///
    /// `bindings` is a shared reference, so an endpoint that dispatches to more than
    /// one *target* had no way to say "same invocation, different captures". The only
    /// public constructor that takes bindings is [`detached`](Self::detached), and
    /// detached is not a substitute: it drops the issuer, the spawner, the owned
    /// issuer handle, the clock, the span and the trace scope, severing the endpoint
    /// from the kernel. So the workaround for a missing reborrow was to keep the
    /// bindings you already had.
    ///
    /// That is exactly what `ikigai-throttle`'s `Failover` did: candidate 2 was
    /// invoked with **candidate 1's** grammar captures. When the candidates match
    /// different grammars (`urn:x/{id}` against `urn:x/{name}`), candidate 2 reads
    /// `None` for its own variable and behaves as it would for the bare target —
    /// silently, on the branch that looks like success. Benign only because failover
    /// targets happen to be mirrors in practice.
    ///
    /// ## What comes across
    ///
    /// Everything: the request, the capability, the issuer, the spawner and owned
    /// issuer handle used by [`fan_out`](Self::fan_out), an attached clock, the trace
    /// span and scope. And the *recording* side is **shared, not copied** — a
    /// sub-request issued through the reborrow is a dependency of this invocation, so
    /// its expiry and dependency set reach the kernel from either handle. A copy
    /// would have lost them when the reborrow dropped, which is the same silent shape
    /// this method exists to close.
    ///
    /// The returned invocation borrows `self`, so it cannot outlive the endpoint's
    /// own context — which is the point: it is a view, not a second life.
    ///
    /// ```
    /// # use ikigai_core::{Bindings, Capability, Invocation, Iri, Request, Verb};
    /// # let request = Request::new(Verb::Source, Iri::parse("urn:x/7").unwrap());
    /// # let capability = Capability::root();
    /// let mut first = Bindings::new();
    /// first.insert("id", "7");
    /// let inv = Invocation::detached(&request, &first, &capability);
    ///
    /// let mut second = Bindings::new();
    /// second.insert("name", "seven"); // the NEXT candidate's grammar captured this
    /// let candidate = inv.with_bindings(&second);
    ///
    /// assert_eq!(candidate.bindings.get("name"), Some("seven"));
    /// assert_eq!(candidate.bindings.get("id"), None); // not candidate 1's captures
    /// assert_eq!(inv.bindings.get("id"), Some("7")); // and the original is untouched
    /// ```
    pub fn with_bindings<'b>(&'b self, bindings: &'b Bindings) -> Invocation<'b> {
        Invocation {
            request: self.request,
            bindings,
            capability: self.capability,
            issuer: self.issuer,
            spawner: self.spawner.clone(),
            issuer_arc: self.issuer_arc.clone(),
            clock: self.clock.clone(),
            operational_clock: self.operational_clock.clone(),
            span: self.span,
            trace: self.trace.clone(),
            scope: self.scope.clone(),
            depth: self.depth,
            run: self.run.clone(),
            // Shared, deliberately: see the doc above. The reborrow records INTO
            // this invocation, not beside it.
            grant: self.grant.clone(),
            recorded: Arc::clone(&self.recorded),
        }
    }

    /// **The same invocation, confined to `space`.** A reborrow like
    /// [`with_bindings`](Self::with_bindings) — every handle to the kernel comes
    /// across and the recording side is shared — whose sub-requests resolve in the
    /// chain [`Scope::confined`] describes: everything the host injected, then
    /// `space` where the root used to be, and **no root**. A sub-request for
    /// anything the chain does not bind is [`Error::Unresolved`], never
    /// [`Error::Denied`], and the root endpoint it would have reached is never
    /// entered. This is the trapdoor: the paper's point is that a denial is a
    /// decision that can be misconfigured, while an unresolvable identifier has
    /// nowhere to go.
    ///
    /// `name` is the corridor's identity for the cache — see [`Scope`] on what
    /// naming claims — so two confinements naming the same `name` share cached
    /// answers and must therefore bind the same doors.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use std::sync::atomic::{AtomicU32, Ordering};
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     AsyncFnEndpoint, Capability, EndpointSpace, Error, Exact, FnEndpoint, Iri, Kernel,
    ///     ReprType, Representation, Request, Verb,
    /// };
    ///
    /// // A root with a secret in it, counting how often it is entered.
    /// let reached = Arc::new(AtomicU32::new(0));
    /// let secret = {
    ///     let reached = Arc::clone(&reached);
    ///     FnEndpoint::new("secret", move |_| {
    ///         reached.fetch_add(1, Ordering::SeqCst);
    ///         Ok(Representation::new(ReprType::new("text/plain"), b"s3cr3t".to_vec()))
    ///     })
    /// };
    /// // An endpoint that confines ITSELF to a corridor holding one document, then
    /// // reads through the confined handle.
    /// let extractor = AsyncFnEndpoint::new("extract", |inv| {
    ///     Box::pin(async move {
    ///         let document = Arc::new(EndpointSpace::new().bind(
    ///             Exact::new("urn:doc:1"),
    ///             FnEndpoint::new("doc", |_| {
    ///                 Ok(Representation::new(ReprType::new("text/plain"), b"the document".to_vec()))
    ///             }),
    ///         ));
    ///         // A new handle, severed from the root; `inv` itself is untouched.
    ///         let confined = inv.confine(Iri::parse("urn:ctx:doc:1").unwrap(), document);
    ///
    ///         // What the corridor binds resolves…
    ///         let doc = confined.source(&Iri::parse("urn:doc:1").unwrap()).await?;
    ///         assert_eq!(doc.bytes, b"the document");
    ///         // …and a root-bound name is unresolvable: not denied, nowhere to go.
    ///         let err = confined.source(&Iri::parse("urn:data:secret").unwrap()).await.unwrap_err();
    ///         assert!(matches!(err, Error::Unresolved(ref t) if t.as_str() == "urn:data:secret"));
    ///         Ok(doc)
    ///     })
    /// });
    /// let kernel = Kernel::new(Arc::new(
    ///     EndpointSpace::new()
    ///         .bind(Exact::new("urn:data:secret"), secret)
    ///         .bind(Exact::new("urn:extract"), extractor),
    /// ));
    ///
    /// let out = block_on(kernel.issue(
    ///     Request::new(Verb::Source, Iri::parse("urn:extract").unwrap()),
    ///     &Capability::root(),
    /// ))
    /// .unwrap();
    /// assert_eq!(out.bytes, b"the document");
    /// // Even under ROOT authority, the secret endpoint was never entered.
    /// assert_eq!(reached.load(Ordering::SeqCst), 0);
    /// ```
    ///
    /// ## Why this is the only chain-changing operation an endpoint gets
    ///
    /// It narrows, structurally. Relative to the chain this invocation runs in,
    /// the confined chain resolves nothing differently except what the **root**
    /// (or an earlier confinement) would have answered: `space` sits behind every
    /// corridor the host injected, so it
    /// cannot shadow one, and the root's doors are exactly what confinement
    /// exists to remove. Earlier confinements are dropped, host corridors kept: a
    /// confinement inside a confinement is a fresh one, so the outer confined
    /// corridor is neither reachable nor ahead of `space`, and dropping it only
    /// removes reach. The worst outcome of calling it is an `Unresolved`. The
    /// widening counterpart — injecting a corridor ahead of the root, with the
    /// root still present — is [`Kernel::issue_in`](crate::Kernel::issue_in),
    /// reachable only by whoever holds the kernel, for the same reason a
    /// sub-request's *authority* is taken from the kernel and never from its
    /// caller (see `issue_under` in this file): a corridor placed innermost can
    /// stand in for any door, for every sub-request below it.
    ///
    /// [`Confine`](crate::Confine) is this, as an endpoint decorator.
    pub fn confine<'b>(&'b self, name: Iri, space: Arc<dyn Space>) -> Invocation<'b> {
        Invocation {
            request: self.request,
            bindings: self.bindings,
            capability: self.capability,
            issuer: self.issuer,
            spawner: self.spawner.clone(),
            issuer_arc: self.issuer_arc.clone(),
            clock: self.clock.clone(),
            operational_clock: self.operational_clock.clone(),
            span: self.span,
            trace: self.trace.clone(),
            scope: self.scope.clone().confined(name, space),
            depth: self.depth,
            run: self.run.clone(),
            grant: self.grant.clone(),
            recorded: Arc::clone(&self.recorded),
        }
    }

    /// The resolution chain this invocation runs in — what its sub-requests
    /// resolve against. Empty (nothing injected, root present) for every plain
    /// [`Kernel::issue`](crate::Kernel::issue); [`severed`](Scope::is_severed)
    /// inside a [`confine`](Self::confine).
    ///
    /// # Crate-private: an endpoint uses its scope only by issuing requests into it
    ///
    /// **Opacity** (ledger #3866). What an endpoint requests, the value it returns and
    /// how long that value is valid must not depend on the scope itself, only on what
    /// its requests into the scope answer. The kernel's semantics require it: the
    /// cache keys an answer on the REQUEST chain's fingerprint (corridor names, the
    /// severed flag, the level stack), so an endpoint that could read anything else
    /// about its scope (a corridor's live space, its address, a clock the name stands
    /// for) could return a cacheable answer the key does not cover, and the kernel
    /// would serve it to another scope that shares the key. Through 0.3.x this method
    /// was public and handed endpoint code the resolved [`Scope`], with its levels, its
    /// live corridors ([`Scope::spaces`], which also let an endpoint dispatch past a
    /// corridor door's capability floor) and its printed form. Now only the kernel
    /// reads it.
    ///
    /// What an endpoint still has: [`now`](Self::now), and
    /// [`clock_pinned`](Self::clock_pinned) for whether that time is a temporal
    /// corridor's; and [`crossing_contexts`](Self::crossing_contexts), the names of the
    /// corridors marked as crossing a mount, which the key covers too (ledger #5659). A test that must see the chain uses `ikigai_core::testkit::scope`,
    /// behind the `testkit` feature, which is not API.
    ///
    /// From outside the crate it fails to compile with E0624, *method `scope` is
    /// private*:
    ///
    /// ```compile_fail,E0624
    /// use ikigai_core::{Bindings, Capability, Invocation, Iri, Request, Verb};
    ///
    /// let request = Request::new(Verb::Source, Iri::parse("urn:x").unwrap());
    /// let bindings = Bindings::new();
    /// let cap = Capability::root();
    /// let inv = Invocation::detached(&request, &bindings, &cap);
    ///
    /// // An endpoint cannot read the chain it runs in.
    /// let _ = inv.scope();
    /// ```
    #[cfg_attr(not(feature = "testkit"), allow(dead_code))] // the kernel reads the field; the testkit door reads this
    pub(crate) fn scope(&self) -> &Scope {
        &self.scope
    }

    /// Whether the time [`now`](Self::now) reads is a **temporal corridor's**: `true` when
    /// the resolution chain carries a clock that a corridor injected with
    /// [`Scope::with_named_at`] derived, `false` when it carries none and `now` falls back
    /// to the kernel's clock (or to a clock attached with [`with_clock`](Self::with_clock),
    /// which this does not report).
    ///
    /// This, [`pinned_now`](Self::pinned_now) and
    /// [`crossing_contexts`](Self::crossing_contexts) are the facts about its scope an
    /// endpoint may read besides the time, and all three are **covered by the cache key**
    /// (the marked names as that method says). For the clock: a clock
    /// reaches a chain only beside the corridor it is derived from, and the chain's
    /// fingerprint hashes that corridor's name AND the instant its clock read at
    /// injection (ledger #3869, see [`Scope::with_named_at`]). So an answer cached under
    /// a pinned chain is never served to a chain with no temporal corridor, with a
    /// different one, or with the same name at another instant. An endpoint uses it to declare an as-of answer [`cacheable`](Representation::cacheable)
    /// and a live one not. What `clock_pinned` covers is the corridor, not the time `now`
    /// reads: a cacheable answer computes from [`pinned_now`](Self::pinned_now), which
    /// can differ from `now` under a corridor whose clock ticks (ledger #4551):
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     Capability, EndpointSpace, Exact, FixedClock, FnEndpoint, Iri, Kernel, ReprType,
    ///     Representation, Request, Scope, Verb,
    /// };
    ///
    /// let stamp = FnEndpoint::new("stamp", |inv| {
    ///     let text = |t: u64| Representation::new(ReprType::new("text/plain"), t.to_string().into_bytes());
    ///     Ok(match inv.pinned_now() {
    ///         // As of an instant: a pure function of the context, computed from the
    ///         // instant the key covers (`pinned_now`, never `now`: see `pinned_now`).
    ///         Some(then) if inv.clock_pinned() => text(then.as_millis()).cacheable(),
    ///         // Live: not cacheable.
    ///         _ => text(inv.now().map_or(0, |t| t.as_millis())),
    ///     })
    /// });
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(Exact::new("urn:stamp"), stamp)))
    ///     .with_clock(Arc::new(FixedClock::at(2_000)));
    /// let cap = Capability::root();
    /// let stamp = || Request::new(Verb::Source, Iri::parse("urn:stamp").unwrap());
    /// let as_of = Scope::empty().with_named_at(
    ///     Iri::parse("urn:ctx:time:then").unwrap(),
    ///     Arc::new(EndpointSpace::new()),
    ///     Arc::new(FixedClock::at(1_000)),
    /// );
    ///
    /// assert_eq!(block_on(kernel.issue_in(stamp(), &cap, as_of.clone())).unwrap().bytes, b"1000");
    /// assert!(kernel.is_cached_in(&stamp(), &cap, &as_of));
    /// // The live chain is another key: the pinned answer is not served to it.
    /// assert_eq!(block_on(kernel.issue(stamp(), &cap)).unwrap().bytes, b"2000");
    /// assert!(!kernel.is_cached(&stamp(), &cap));
    /// ```
    pub fn clock_pinned(&self) -> bool {
        self.read_context(crate::leaf::ContextReads::TEMPORAL);
        self.scope.clock().is_some()
    }

    /// Attach the host's delegation for this invocation's target (set by the kernel at
    /// dispatch, ledger #3769). Crate-private: an endpoint that could set its own grant
    /// could mint authority.
    pub(crate) fn with_grant(mut self, grant: Option<Arc<crate::grant::Grant>>) -> Self {
        self.grant = grant;
        self
    }

    /// The **pinned instant** alone: the one the resolution chain's innermost temporal
    /// corridor read when it was injected ([`Scope::with_named_at`]), or `None` when no
    /// corridor in the chain pinned time. Unlike [`now`](Self::now) it never falls back:
    /// not to a clock attached with [`with_clock`](Self::with_clock), not to the kernel's
    /// clock. So an endpoint can tell "as of this instant" from "live" and use the time
    /// accordingly: the SPARQL `NOW()` rewrite in `ikigai-store`, say, may cache an answer
    /// computed at a pinned instant and must not cache one computed at the live time
    /// (ledger #4285).
    ///
    /// Like [`clock_pinned`](Self::clock_pinned), it is **covered by the cache key**: this
    /// is the instant the chain's fingerprint hashes beside the corridor's name (ledger
    /// #3869), so an answer computed from it is never served to a chain that pins another
    /// instant or none. Nested corridors pin the innermost one's instant.
    ///
    /// **Use this to compute a cacheable as-of answer.**
    /// The two can name different instants under a corridor:
    /// - a corridor's clock that **ticks** keeps moving in `now`, which reads it again on
    ///   every call ([`Scope::now`]), while this stays at the instant it read at
    ///   injection, the one the key covers;
    /// - a clock attached with [`with_clock`](Self::with_clock) wins over both in `now`.
    ///
    /// With a [`FixedClock`](crate::FixedClock) corridor and no attached clock they agree;
    /// every corridor the engine's `as-of=` builds is one. A ticking clock is a live
    /// dependency, so its answer is recomputed even if the endpoint declares it cacheable:
    ///
    /// ```
    /// use std::sync::Arc;
    /// use std::sync::atomic::{AtomicU64, Ordering};
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     Capability, Clock, EndpointSpace, Exact, FixedClock, FnEndpoint, Iri, Kernel, ReprType,
    ///     Representation, Request, Scope, Time, Verb,
    /// };
    ///
    /// /// A corridor clock that ticks: it reads whatever `tick` holds.
    /// struct Ticking(Arc<AtomicU64>);
    /// impl Clock for Ticking {
    ///     fn now(&self) -> Time {
    ///         Time::from_millis(self.0.load(Ordering::SeqCst))
    ///     }
    /// }
    /// fn text(t: Time) -> Representation {
    ///     Representation::new(ReprType::new("text/plain"), t.as_millis().to_string().into_bytes())
    /// }
    /// let kernel = Kernel::new(Arc::new(
    ///     EndpointSpace::new()
    ///         // Right: the instant the key covers.
    ///         .bind(
    ///             Exact::new("urn:pinned"),
    ///             FnEndpoint::new("pinned", |inv| Ok(text(inv.pinned_now().unwrap()).cacheable())),
    ///         )
    ///         // A live reading, which the kernel will not cache.
    ///         .bind(
    ///             Exact::new("urn:now"),
    ///             FnEndpoint::new("now", |inv| Ok(text(inv.now().unwrap()).cacheable())),
    ///         ),
    /// ))
    /// .with_clock(Arc::new(FixedClock::at(9_000)));
    /// let cap = Capability::root();
    /// let source = |name: &str| Request::new(Verb::Source, Iri::parse(name).unwrap());
    ///
    /// let tick = Arc::new(AtomicU64::new(1_000));
    /// // Injected at 1000: the key covers 1000.
    /// let corridor = Scope::empty().with_named_at(
    ///     Iri::parse("urn:ctx:time:then").unwrap(),
    ///     Arc::new(EndpointSpace::new()),
    ///     Arc::new(Ticking(Arc::clone(&tick))),
    /// );
    /// tick.store(1_005, Ordering::SeqCst); // the corridor's clock moves on
    ///
    /// let read = |name| block_on(kernel.issue_in(source(name), &cap, corridor.clone())).unwrap();
    /// assert_eq!(read("urn:pinned").bytes, b"1000");
    /// assert_eq!(read("urn:now").bytes, b"1005", "not the instant the key covers");
    ///
    /// // Only the pinned reading is cached. The live reading follows the clock.
    /// tick.store(1_009, Ordering::SeqCst);
    /// assert!(kernel.is_cached_in(&source("urn:pinned"), &cap, &corridor));
    /// assert!(!kernel.is_cached_in(&source("urn:now"), &cap, &corridor));
    /// assert_eq!(read("urn:now").bytes, b"1009");
    /// assert_eq!(read("urn:pinned").bytes, b"1000");
    /// ```
    ///
    /// The plain case, branching on whether there is a pinned instant at all:
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     Capability, EndpointSpace, Exact, FixedClock, FnEndpoint, Iri, Kernel, ReprType,
    ///     Representation, Request, Scope, Verb,
    /// };
    ///
    /// let stamp = FnEndpoint::new("stamp", |inv| {
    ///     let answer = |t: Option<u64>| {
    ///         let text = t.map_or("none".to_string(), |t| t.to_string());
    ///         Representation::new(ReprType::new("text/plain"), text.into_bytes())
    ///     };
    ///     Ok(match inv.pinned_now() {
    ///         // As of an instant the key covers: cacheable.
    ///         Some(then) => answer(Some(then.as_millis())).cacheable(),
    ///         // Live time: answered, never cached.
    ///         None => answer(inv.now().map(|t| t.as_millis())),
    ///     })
    /// });
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(Exact::new("urn:stamp"), stamp)))
    ///     .with_clock(Arc::new(FixedClock::at(2_000)));
    /// let cap = Capability::root();
    /// let stamp = || Request::new(Verb::Source, Iri::parse("urn:stamp").unwrap());
    /// let corridor = |name: &str, at: u64| {
    ///     Scope::empty().with_named_at(
    ///         Iri::parse(name).unwrap(),
    ///         Arc::new(EndpointSpace::new()),
    ///         Arc::new(FixedClock::at(at)),
    ///     )
    /// };
    ///
    /// // No corridor: the kernel's clock is live time, not a pinned instant.
    /// assert_eq!(block_on(kernel.issue(stamp(), &cap)).unwrap().bytes, b"2000");
    /// assert!(!kernel.is_cached(&stamp(), &cap));
    ///
    /// // A corridor: its instant.
    /// let then = corridor("urn:ctx:time:then", 1_000);
    /// assert_eq!(block_on(kernel.issue_in(stamp(), &cap, then.clone())).unwrap().bytes, b"1000");
    /// assert!(kernel.is_cached_in(&stamp(), &cap, &then));
    ///
    /// // Nested corridors: the innermost's.
    /// let nested = then.stack(&corridor("urn:ctx:time:later", 3_000));
    /// assert_eq!(block_on(kernel.issue_in(stamp(), &cap, nested)).unwrap().bytes, b"3000");
    /// ```
    pub fn pinned_now(&self) -> Option<Time> {
        self.read_context(crate::leaf::ContextReads::TEMPORAL);
        self.scope.instant()
    }

    /// The **names** of the contexts this request runs in that cross a mount
    /// ([`Scope::with_crossing`], ledger #5659), in stacking order, outermost first. What a
    /// mount sends its peer: names, never a space, and never the name of a corridor the
    /// host injected unmarked. Empty when the request runs in none, and for an invocation
    /// the kernel did not build.
    ///
    /// Reading this records nothing on the run, and needs not: an answer computed in a
    /// chain with a marked corridor is keyed by that chain, whose fingerprint hashes which
    /// corridors are marked and where; it hangs from each marked corridor's thread, whether
    /// or not the endpoint reads this; it never takes the leaf key; and the consulted-prefix
    /// shadow hashes the marked names into every prefix of such a chain, as it hashes the
    /// pinned instant (`docs/design/consulted-prefix-key.md`).
    pub fn crossing_contexts(&self) -> Vec<Iri> {
        self.scope.crossing().cloned().collect()
    }

    /// Attach the resolution chain the request was resolved in (set by the
    /// kernel), so sub-requests resolve in the same chain. Crate-private on
    /// purpose: a public setter would let an endpoint hand a widening chain to its
    /// own sub-requests, which is the one thing [`confine`](Self::confine) is
    /// shaped to make impossible.
    ///
    /// That is the visibility half of `docs/formalism/README.md` R7.5 ("no endpoint
    /// can set its own chain"), and this block pins it: from outside the crate it
    /// fails to compile with E0624, *method `with_scope` is private*, and for no
    /// other reason. ⚠ Stable rustdoc checks only that it fails, not the `E0624` on the
    /// fence: "for no other reason" is held by a standalone compile of this snippet,
    /// which reports exactly that one error (rustc 1.99.0, 2026-10-14).
    ///
    /// ```compile_fail,E0624
    /// use ikigai_core::{Bindings, Capability, Invocation, Iri, Request, Scope, Verb};
    ///
    /// let request = Request::new(Verb::Source, Iri::parse("urn:x").unwrap());
    /// let bindings = Bindings::new();
    /// let cap = Capability::root();
    /// let inv = Invocation::detached(&request, &bindings, &cap);
    ///
    /// // An endpoint cannot hand its sub-requests a chain of its own choosing.
    /// let _ = inv.with_scope(Scope::empty());
    /// ```
    pub(crate) fn with_scope(mut self, scope: Scope) -> Self {
        self.scope = scope;
        self
    }

    /// How deeply this invocation is nested: 0 for a request the host issued, and
    /// one more for each sub-request between that and this one. Every sub-request
    /// this invocation issues — through [`issue`](Self::issue), [`source`](Self::source),
    /// the attenuated forms, [`fan_out`](Self::fan_out) across a spawn, or a
    /// [`scope_sync`](Self::scope_sync) bridge — runs at `depth() + 1`, and the
    /// kernel refuses one past its budget
    /// ([`Kernel::with_max_depth`](crate::Kernel::with_max_depth)) with
    /// [`Error::DepthExceeded`]. A detached invocation is at 0.
    pub fn depth(&self) -> u32 {
        self.depth
    }

    /// Attach the nesting depth (set by the kernel, from the depth it was asked to
    /// run the request at). Crate-private for the reason [`with_scope`](Self::with_scope)
    /// is: an endpoint that could reset its depth could reset the budget.
    pub(crate) fn with_depth(mut self, depth: u32) -> Self {
        self.depth = depth;
        self
    }

    /// Attach the run's context (set by the kernel, admitted against this request's
    /// capability). Crate-private for the reason [`with_depth`](Self::with_depth) is: an
    /// endpoint that could replace its pool could refill it.
    pub(crate) fn with_run(mut self, run: crate::run::IssueContext) -> Self {
        // Snapshot before the endpoint can spend anything or state a failure bound.
        self.recorded
            .initial_refusals
            .set(run.pool_refusals())
            .expect("one run per invocation");
        // An invocation's own context never carries its issuer's grant: the grant a
        // sub-request of THIS invocation names is this one's (ledger #4856).
        self.run = run.with_issuer_grant(None);
        self
    }

    /// `run` as a sub-request of this invocation carries it (ledger #4856): naming this
    /// invocation's own grant as the issuer's, which is what `urn:kernel:grant` answers.
    /// The grant comes from this invocation's crate-private state, set by the kernel at
    /// dispatch, never from the request or anything an endpoint can set.
    fn issuing_run(&self, run: crate::run::IssueContext) -> crate::run::IssueContext {
        run.with_issuer_grant(self.grant.clone())
    }

    /// The run's **retry pool** (ledger #1546): how many failed requests may still be
    /// re-issued anywhere in this resolution tree. `None` on a kernel with no retry budget
    /// ([`Kernel::with_retry_budget`](crate::Kernel::with_retry_budget)) and on a detached
    /// invocation, and then an overlay keeps its own `attempts`, today's behavior.
    ///
    /// What an overlay does with it: on a failure whose
    /// [class](crate::Error::class) it may repeat (transient, for an
    /// [idempotent](crate::Verb::is_idempotent) verb; retry-after, when the delay fits
    /// [`time_left`](Self::time_left)), it calls [`RetryBudget::try_spend`](crate::RetryBudget::try_spend)
    /// and re-issues only on `true`; otherwise it returns the error it received, unchanged,
    /// so the ancestor that holds the authority can decide.
    pub fn retry_budget(&self) -> Option<&crate::RetryBudget> {
        self.run.retry_budget()
    }

    /// The run's **byte pool** (ledger #2238): how many more bytes this resolution tree may
    /// buffer, collecting streamed bodies into memory. Always present on an invocation the
    /// kernel built (the kernel mints it from the capability's
    /// `urn:cap:stream:memory:<bytes>` grant under the host's ceiling); `None` on a
    /// [`detached`](Self::detached) one, where [`collect`](Self::collect) uses
    /// [`DEFAULT_STREAM_MEMORY`](crate::DEFAULT_STREAM_MEMORY).
    pub fn memory_budget(&self) -> Option<&crate::MemoryBudget> {
        self.run.memory_budget()
    }

    /// Collect `body` into one buffer **under the run's byte pool**
    /// ([`Body::collect_within`](crate::Body::collect_within)): a streamed body is drawn as
    /// it is read and refused with [`Error::OverBudget`] past the pool, never truncated; a
    /// buffer is handed over as it is. How an endpoint that must hold a whole body (a
    /// parser, a non-incremental transreptor) buffers it, so that buffering anywhere in a
    /// run counts against one budget.
    ///
    /// ```
    /// use futures::executor::block_on;
    /// use ikigai_core::{Bindings, Body, Capability, Invocation, Iri, Request, Verb};
    ///
    /// let request = Request::new(Verb::Source, Iri::parse("urn:x").unwrap());
    /// let (bindings, capability) = (Bindings::new(), Capability::root());
    /// let inv = Invocation::detached(&request, &bindings, &capability);
    /// let small = inv.with_memory_limit(3);
    /// let body = || Body::once(futures::stream::iter([Ok(ikigai_core::Bytes::from_static(b"four"))]));
    /// assert!(matches!(
    ///     block_on(small.collect(body())),
    ///     Err(ikigai_core::Error::OverBudget { .. })
    /// ));
    /// assert_eq!(block_on(inv.collect(body())).unwrap(), &b"four"[..]);
    /// ```
    pub async fn collect(&self, body: crate::Body) -> Result<bytes::Bytes> {
        match self.run.memory_budget() {
            Some(budget) => body.collect_within(budget).await,
            None => {
                let budget = crate::MemoryBudget::new(crate::DEFAULT_STREAM_MEMORY);
                body.collect_within(&budget).await
            }
        }
    }

    /// The run's **deadline** on the kernel clock (ledger #1546, decision 7), set by the door
    /// that issued the run ([`Kernel::issue_with_context`](crate::Kernel::issue_with_context))
    /// and inherited, never extended, by every sub-request. `None` when no door set one. The
    /// kernel does not enforce it; a budgeted endpoint bounds its own work by it.
    pub fn not_after(&self) -> Option<Time> {
        self.run.not_after()
    }

    /// How long the run has left: [`not_after`](Self::not_after) less
    /// [`operational_now`](Self::operational_now), zero once it has passed. `None` without a
    /// deadline, **and also** `None` on a kernel built without
    /// [`with_clock`](crate::Kernel::with_clock), which has nothing to measure a deadline
    /// against: an endpoint there sees `not_after()` but never `time_left()`. Code that must
    /// enforce a deadline, and so must tell those two apart, asks
    /// [`time_left_checked`](Self::time_left_checked).
    ///
    /// ★ **Measured on the operational clock, not on [`now`](Self::now)** (ledger #1916,
    /// `docs/design/time.md`). The deadline is an instant on the kernel's clock, so it is
    /// measured on that clock: a temporal corridor's pinned instant neither lengthens it (a
    /// pinned past) nor exhausts it (a pinned future), and a clock attached with
    /// [`with_clock`](Self::with_clock) (the world-time override) does not move it. Before
    /// 0.5.0 it was measured on `now()`, which reads a corridor's instant first.
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use std::time::Duration;
    /// # use ikigai_core::{Bindings, Capability, FixedClock, Invocation, Iri, Request, Time, Verb};
    /// # let request = Request::new(Verb::Source, Iri::parse("urn:x").unwrap());
    /// # let bindings = Bindings::new();
    /// # let capability = Capability::root();
    /// let inv = Invocation::detached(&request, &bindings, &capability)
    ///     .with_operational_clock(Arc::new(FixedClock::at(1_000)));
    /// assert_eq!(inv.time_left(), None, "no deadline");
    /// // An endpoint may shorten its run's deadline for what it issues, never extend it.
    /// let tight = inv.with_not_after(Time::from_millis(1_400));
    /// assert_eq!(tight.time_left(), Some(Duration::from_millis(400)));
    /// let later = tight.with_not_after(Time::from_millis(9_000));
    /// assert_eq!(later.not_after(), Some(Time::from_millis(1_400)));
    /// let past = inv.with_not_after(Time::from_millis(10));
    /// assert_eq!(past.time_left(), Some(Duration::ZERO));
    /// ```
    pub fn time_left(&self) -> Option<std::time::Duration> {
        self.time_left_checked().ok().flatten()
    }

    /// [`time_left`](Self::time_left) for code that must **enforce** the deadline: `Ok(None)`
    /// when the run has no deadline, `Ok(Some(left))` when it has one and a clock to measure
    /// it, and [`Error::Unsupported`]` { verb: None, .. }` when it has a deadline but no
    /// operational clock, so a bounded piece of work refuses before it starts instead of
    /// running unbounded. A missing clock is never replaced by the system's.
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use std::time::Duration;
    /// # use ikigai_core::{Bindings, Capability, Error, FixedClock, Invocation, Iri, Request, Time, Verb};
    /// # let request = Request::new(Verb::Source, Iri::parse("urn:x").unwrap());
    /// # let bindings = Bindings::new();
    /// # let capability = Capability::root();
    /// let clockless = Invocation::detached(&request, &bindings, &capability);
    /// assert!(matches!(clockless.time_left_checked(), Ok(None)), "no deadline, nothing to enforce");
    /// let bounded = clockless.with_not_after(Time::from_millis(1_400));
    /// assert_eq!(bounded.time_left(), None);
    /// assert!(matches!(bounded.time_left_checked(), Err(Error::Unsupported { verb: None, .. })));
    /// let measured = bounded.with_operational_clock(Arc::new(FixedClock::at(1_000)));
    /// assert_eq!(measured.time_left_checked().unwrap(), Some(Duration::from_millis(400)));
    /// ```
    pub fn time_left_checked(&self) -> Result<Option<std::time::Duration>> {
        let Some(deadline) = self.not_after() else {
            return Ok(None);
        };
        let now = self.operational_now().ok_or_else(|| Error::Unsupported {
            verb: None,
            detail: format!(
                "the run has a deadline ({} ms) and the host configured no clock to measure it",
                deadline.as_millis()
            ),
        })?;
        if now >= deadline {
            self.recorded.limit_hit.store(true, Ordering::Relaxed);
        }
        Ok(Some(std::time::Duration::from_millis(
            deadline.as_millis().saturating_sub(now.as_millis()),
        )))
    }

    /// The run's whole context, for an endpoint that forwards a request to another kernel
    /// and must carry it (a mount over wire v9): its pool's
    /// [`remaining`](crate::RetryBudget::remaining) count and its deadline are what crosses.
    pub fn issue_context(&self) -> &crate::IssueContext {
        &self.run
    }

    /// Whether every body attached to this request can be opened again, without taking,
    /// opening, or reading any body. A retry or failover overlay can check this before
    /// re-issuing the request.
    ///
    /// Returns `false` for an attached [`Body::Once`](crate::Body::Once), even after
    /// [`content_body`](Self::content_body) has taken it. Buffered and
    /// [`Body::Replay`](crate::Body::Replay) attachments return `true`, including a
    /// replay body without a validator. With no attachment carried by this request,
    /// returns `true`; an attachment inherited in the run but absent from the request's
    /// arguments does not count.
    ///
    /// This checks attached bodies only. It does not resolve referenced resources or
    /// content-store entries, or promise that re-issuing the operation is otherwise safe.
    pub fn attachments_reopenable(&self) -> bool {
        self.run.attached().is_none_or(|attached| {
            attached.is_reopenable()
                || !self
                    .request
                    .args
                    .values()
                    .any(|value| matches!(value, ArgRef::Content(id) if id == attached.id()))
        })
    }

    /// **The same invocation, with at most `retries` re-issues left for what it issues**:
    /// a reborrow like [`with_bindings`](Self::with_bindings) whose sub-requests draw from a
    /// child of this run's pool, limited to `retries` and spending from the pool above too.
    /// Narrowing only; with no pool (a kernel with no retry budget) there is nothing to narrow
    /// and the reborrow has none either. The form "the leaf retries only if the parent says
    /// so" takes in code: `inv.with_retries(0)` before issuing a parent-owned operation.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     AsyncFnEndpoint, Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType,
    ///     Representation, Request, Verb,
    /// };
    ///
    /// let leaf = FnEndpoint::new("leaf", |inv| {
    ///     let left = inv.retry_budget().map(|p| p.remaining()).unwrap_or(99);
    ///     Ok(Representation::new(ReprType::new("text/plain"), left.to_string().into_bytes()))
    /// });
    /// // A parent that keeps the retry authority for itself.
    /// let parent = AsyncFnEndpoint::new("parent", |inv| {
    ///     Box::pin(async move {
    ///         inv.with_retries(0).source(&Iri::parse("urn:leaf").unwrap()).await
    ///     })
    /// });
    /// let kernel = Kernel::new(Arc::new(
    ///     EndpointSpace::new()
    ///         .bind(Exact::new("urn:leaf"), leaf)
    ///         .bind(Exact::new("urn:parent"), parent),
    /// ))
    /// .with_retry_budget(0, 3);
    /// let read = |t: &str| Request::new(Verb::Source, Iri::parse(t).unwrap());
    /// let root = Capability::root();
    /// assert_eq!(block_on(kernel.issue(read("urn:leaf"), &root)).unwrap().bytes, b"3");
    /// assert_eq!(block_on(kernel.issue(read("urn:parent"), &root)).unwrap().bytes, b"0");
    /// ```
    pub fn with_retries(&self, retries: u32) -> Invocation<'_> {
        let mut run = self.run.clone();
        if run.retry_budget().is_some() {
            run = run.with_retry_limit(retries);
        }
        self.reborrow_with_run(run)
    }

    /// Reborrow with at most `requests` sub-requests remaining, shared with the parent.
    pub fn with_request_limit(&self, requests: u64) -> Invocation<'_> {
        self.reborrow_with_run(self.run.clone().with_request_limit(requests))
    }

    /// The remaining number of sub-requests in this run, if a pool is present.
    pub fn requests_remaining(&self) -> Option<u64> {
        self.run.requests_remaining()
    }

    /// **The same invocation, with its run's byte pool no larger than `bytes`**: a reborrow
    /// like [`with_retries`](Self::with_retries) whose [`collect`](Self::collect) and
    /// sub-requests draw on a child pool of at most `bytes` that also draws from the
    /// run's. Narrowing only. On a detached invocation it mints a pool of `bytes`.
    pub fn with_memory_limit(&self, bytes: u64) -> Invocation<'_> {
        let run = self.run.clone().with_memory_limit(bytes);
        self.reborrow_with_run(run)
    }

    /// **The same invocation, with its run's deadline no later than `deadline`**: a
    /// reborrow like [`with_bindings`](Self::with_bindings) whose sub-requests, and its own
    /// [`not_after`](Self::not_after), see the earlier of the two. Narrowing only.
    pub fn with_not_after(&self, deadline: Time) -> Invocation<'_> {
        // A reborrow can be gone by the time the kernel checks the failure.
        let mut earliest = self
            .recorded
            .derived_deadline
            .lock()
            .expect("deadline lock");
        *earliest = Some(earliest.map_or(deadline, |d| d.min(deadline)));
        let run = self.run.clone().with_not_after(deadline);
        self.reborrow_with_run(run)
    }

    /// A reborrow carrying `run`, sharing everything else (the recording side included).
    fn reborrow_with_run(&self, run: crate::run::IssueContext) -> Invocation<'_> {
        Invocation {
            request: self.request,
            bindings: self.bindings,
            capability: self.capability,
            issuer: self.issuer,
            spawner: self.spawner.clone(),
            issuer_arc: self.issuer_arc.clone(),
            clock: self.clock.clone(),
            operational_clock: self.operational_clock.clone(),
            span: self.span,
            trace: self.trace.clone(),
            scope: self.scope.clone(),
            depth: self.depth,
            run,
            grant: self.grant.clone(),
            recorded: Arc::clone(&self.recorded),
        }
    }

    /// Attach an explicit source of "now", so [`now`](Self::now) answers without an
    /// issuer to read it from.
    ///
    /// **This exists for the detached case.** A kernel-driven invocation already has a
    /// clock — the kernel's, reached through its issuer — and the kernel does not call
    /// this. What had no answer at all was
    /// [`detached`](Self::detached): `now()` is the issuer's clock, a detached
    /// invocation has no issuer, so an endpoint that stamps its output from the kernel
    /// clock returned `None` in every detached test. Silently, and on the branch that
    /// reads like success — which is the part that cost something. By 2026-08-23
    /// `ikigai-browse` had five endpoints stamping `derived_at` from `now()` and not one
    /// test that had ever seen them produce a timestamp.
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use ikigai_core::{Bindings, Capability, FixedClock, Invocation, Iri, Request, Verb};
    /// # let request = Request::new(Verb::Source, Iri::parse("urn:example").unwrap());
    /// # let bindings = Bindings::default();
    /// # let capability = Capability::root();
    /// let inv = Invocation::detached(&request, &bindings, &capability)
    ///     .with_clock(Arc::new(FixedClock::at(1_700_000_000_000)));
    /// assert_eq!(inv.now().map(|t| t.as_millis()), Some(1_700_000_000_000));
    /// ```
    ///
    /// An explicitly attached clock **wins over the corridor and issuer clocks**,
    /// but its time is not part of the cache key, even for a fixed clock.
    ///
    /// It does not make the detached test the *better* one. A detached invocation skips
    /// grammar-driven argument routing and kernel-side capability enforcement, so an
    /// endpoint exercised only that way is exercised only in part; the fuller test is a
    /// real [`Kernel`](crate::Kernel) with [`with_clock`](crate::Kernel::with_clock),
    /// and [`FixedClock`](crate::FixedClock) is there to make that one cheap too. This
    /// is here so that reaching for the kernel clock never costs an endpoint author its
    /// unit tests — the outcome that pushes an author toward `SystemTime::now()`, which
    /// is both unmockable and not wasm-clean.
    pub fn with_clock(mut self, clock: Arc<dyn crate::Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Attach an explicit **operational** clock, so
    /// [`operational_now`](Self::operational_now) and [`time_left`](Self::time_left) answer
    /// on an invocation with no issuer (ledger #1916).
    ///
    /// **A detached test seam, with its own precedence.** It is read only when the
    /// invocation has no issuer: an issuer's clock (the kernel's) always wins, and an issuer
    /// without a clock stays without one. So it cannot change a kernel-issued run's
    /// deadline accounting, which [`with_clock`](Self::with_clock) (the world-time override,
    /// which wins over the issuer for [`now`](Self::now)) must not do either and no longer
    /// does. The two are independent: neither one answers for the other.
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use ikigai_core::{Bindings, Capability, FixedClock, Invocation, Iri, Request, Time, Verb};
    /// # let request = Request::new(Verb::Source, Iri::parse("urn:x").unwrap());
    /// # let bindings = Bindings::new();
    /// # let capability = Capability::root();
    /// let inv = Invocation::detached(&request, &bindings, &capability)
    ///     .with_clock(Arc::new(FixedClock::at(5)))
    ///     .with_operational_clock(Arc::new(FixedClock::at(1_000)));
    /// assert_eq!(inv.now(), Some(Time::from_millis(5)), "world time");
    /// assert_eq!(inv.operational_now(), Some(Time::from_millis(1_000)), "operational time");
    /// ```
    pub fn with_operational_clock(mut self, clock: Arc<dyn crate::Clock>) -> Self {
        self.operational_clock = Some(clock);
        self
    }

    /// **The stale answer offered for revalidation** (ledger #2534), when there is one:
    /// this request's cache entry expired by time, every thread in its dependency set
    /// still stands, and it was stored with an [`OriginValidator`](crate::OriginValidator)
    /// ([`Representation::validated_by`]). The endpoint may ask its origin whether that
    /// version is still current and, if it is, answer
    /// [`Representation::revalidated`] with the new deadline: the kernel then serves the
    /// stored body without the endpoint producing it again. Any other answer replaces
    /// the entry as a fresh computation would.
    ///
    /// `None` on every other invocation, including every sub-request this one issues: a
    /// cut entry is never offered (a cut says the content changed), nor is one without a
    /// validator.
    ///
    /// ```
    /// # use ikigai_core::{Bindings, Capability, Invocation, Iri, OriginValidator, ReprType, Request, Stale, Verb};
    /// # let request = Request::new(Verb::Source, Iri::parse("urn:example").unwrap());
    /// # let bindings = Bindings::default();
    /// # let capability = Capability::root();
    /// let validator = OriginValidator { etag: Some("\"v1\"".into()), last_modified: None };
    /// let inv = Invocation::detached(&request, &bindings, &capability).with_stale(Stale {
    ///     validator: validator.clone(),
    ///     repr_type: ReprType::new("text/plain"),
    /// });
    /// assert_eq!(inv.stale().map(|stale| &stale.validator), Some(&validator));
    /// ```
    pub fn stale(&self) -> Option<&crate::repr::Stale> {
        self.recorded.stale.get().map(Arc::as_ref)
    }

    /// Offer a stale answer for revalidation (builder): what the kernel does when a
    /// time-expired entry carries an origin validator, and what a hermetic test of a
    /// revalidating endpoint does by hand ([`stale`](Self::stale)).
    ///
    /// Once per invocation: an invocation already offered something keeps that offer.
    pub fn with_stale(self, stale: crate::repr::Stale) -> Self {
        let _ = self.recorded.stale.set(Arc::new(stale));
        self
    }

    /// [`with_stale`](Self::with_stale) from the kernel's side: the offer the cache
    /// made, if it made one. By reference rather than a builder: a builder's by-value invocation is one more
    /// copy of it in the issue path's frame, which every nesting level pays for.
    pub(crate) fn offer(&self, offer: Option<&crate::cache::Offer>) {
        if let Some(offer) = offer {
            let _ = self.recorded.stale.set(Arc::clone(&offer.stale));
        }
    }

    /// Attach this invocation's trace span (set by the kernel when recording), so
    /// sub-requests issued from it link to this node as their parent.
    pub(crate) fn with_span(mut self, span: Option<u64>) -> Self {
        self.span = span;
        self
    }

    /// Attach the trace scope this invocation belongs to (set by the kernel when
    /// recording), threaded into sub-requests so they record into the same trace.
    pub(crate) fn with_trace(mut self, trace: Option<crate::TraceScope>) -> Self {
        self.trace = trace;
        self
    }

    /// Attach the concurrency context — the injected [`Spawner`] and an owned
    /// [`Issuer`] handle — so [`fan_out`](Self::fan_out) can spawn sub-requests
    /// concurrently. Set by the kernel when it has been made schedulable via
    /// [`Kernel::into_scheduled`](crate::Kernel::into_scheduled).
    pub(crate) fn with_concurrency(
        mut self,
        spawner: Option<Arc<dyn Spawner>>,
        issuer_arc: Option<Arc<dyn Issuer>>,
    ) -> Self {
        self.spawner = spawner;
        self.issuer_arc = issuer_arc;
        self
    }

    /// This invocation's trace span, or `None` when the kernel isn't recording. An
    /// endpoint that forwards to another kernel checks this to decide whether to
    /// trace the forward, then passes it — via [`record_subtree`](Self::record_subtree)
    /// — as the parent to re-base the returned spans under.
    pub fn trace_span(&self) -> Option<u64> {
        self.span
    }

    /// Attach a `key = value` fact to this invocation's own trace span — e.g. the
    /// LLM facade noting `model` / `provider` it resolved to, or the HTTP client
    /// noting the redirect hops it followed. A no-op unless this resolution is
    /// being traced, so it is free on the hot path; notes land on the
    /// [`TraceEvent`](crate::TraceEvent) the kernel records for this node.
    /// The kernel reserves `verb`, `depends-on`, and `depends-on-more`; these
    /// keys are ignored here.
    pub fn trace_note(&self, key: impl Into<String>, value: impl Into<String>) {
        if self.trace.is_none() {
            return;
        }
        let key = key.into();
        if matches!(
            key.as_str(),
            crate::VERB_NOTE | crate::DEPENDS_ON_NOTE | crate::DEPENDS_ON_MORE_NOTE
        ) {
            return;
        }
        self.recorded
            .trace_notes
            .lock()
            .expect("trace notes lock")
            .push((key, value.into()));
    }

    /// Drain the notes recorded during this invocation (kernel-side, at
    /// trace-record time).
    pub(crate) fn take_trace_notes(&self) -> Vec<(String, String)> {
        std::mem::take(&mut self.recorded.trace_notes.lock().expect("trace notes lock"))
    }

    /// Merge a subtree of [`TraceEvent`](crate::TraceEvent)s from another kernel into
    /// this invocation's trace, re-based under this node — so a resolution forwarded
    /// to a remote kernel (through a mounted `RemoteSpace`) shows the remote's
    /// execution stitched under the mount, not collapsed into one node. Recorded
    /// into THIS resolution's trace — a per-call one stays per call. A no-op off the
    /// trace path or when detached.
    pub fn record_subtree(&self, spans: Vec<crate::TraceEvent>) {
        if let Some(issuer) = self.issuer {
            issuer.record_subtree(self.span, self.trace.as_ref(), spans);
        }
    }

    /// The bytes of an inline argument, or an error if absent / not inline.
    ///
    /// A by-value input the contract gives a default (`ArgSpec::default_value`) is never
    /// absent here when the kernel dispatched the request: the kernel injects the declared
    /// default before it builds the invocation (ledger #19), so this reads it.
    pub fn inline_arg(&self, name: &str) -> Result<&[u8]> {
        match self.request.args.get(name) {
            Some(ArgRef::Inline(bytes)) => Ok(bytes),
            // A stored value cannot be lent as inline bytes (ledger #2240): the endpoint
            // reads it as a body.
            Some(ArgRef::Content(id)) => Err(Error::InvalidArgument {
                name: name.to_string(),
                detail: format!(
                    "expected an inline value, got content {id}: read it with `content_body`"
                ),
            }),
            Some(_) => Err(Error::InvalidArgument {
                name: name.to_string(),
                detail: "expected an inline value".to_string(),
            }),
            None => Err(Error::MissingArgument(name.to_string())),
        }
    }

    /// An inline argument decoded as UTF-8.
    pub fn inline_str(&self, name: &str) -> Result<&str> {
        std::str::from_utf8(self.inline_arg(name)?).map_err(|_| Error::InvalidArgument {
            name: name.to_string(),
            detail: "not valid UTF-8".to_string(),
        })
    }

    /// The bytes of an optional inline argument: `Ok(None)` only when it is absent
    /// (ledger #4370, `docs/design/optional-arguments.md`).
    ///
    /// A present inline value is `Ok(Some(..))`, an empty one included, and its bytes may
    /// be anything. A `Reference` or `Content` argument (an attached or stored body) is
    /// refused with [`Error::InvalidArgument`] naming `name`: it is not resolved, fetched
    /// or consumed. Read a body with [`content_body`](Self::content_body).
    ///
    /// Only [`Error::MissingArgument`] from [`inline_arg`](Self::inline_arg) becomes
    /// `None`; every other error propagates unchanged, so `.unwrap_or(default)` on the
    /// result picks the default for absence alone, unlike `inline_arg(name).ok()`.
    ///
    /// A by-value input the contract gives a default (`ArgSpec::default_value`) is
    /// injected before the kernel dispatches the request, so it reads as present here:
    /// `None` describes the invocation, not necessarily the caller's original request.
    ///
    /// ```
    /// use ikigai_core::{ArgRef, Bindings, Capability, Invocation, Iri, Request, Verb};
    ///
    /// let bindings = Bindings::new();
    /// let capability = Capability::root();
    /// let request = Request::new(Verb::Source, Iri::parse("urn:example").unwrap())
    ///     .with_arg("raw", ArgRef::Inline(vec![0xff]));
    /// let inv = Invocation::detached(&request, &bindings, &capability);
    ///
    /// assert_eq!(inv.optional_arg("raw")?, Some(&b"\xff"[..]));
    /// assert_eq!(inv.optional_arg("absent")?, None);
    /// # Ok::<(), ikigai_core::Error>(())
    /// ```
    pub fn optional_arg(&self, name: &str) -> Result<Option<&[u8]>> {
        absent_as_none(self.inline_arg(name))
    }

    /// An optional inline argument decoded as UTF-8: `Ok(None)` only when it is absent
    /// (ledger #4370, `docs/design/optional-arguments.md`).
    ///
    /// A present inline value is `Ok(Some(..))`, an empty one included. A value that is
    /// not valid UTF-8, a `Reference`, or a `Content` argument (an attached or stored
    /// body) is refused with [`Error::InvalidArgument`] naming `name`; a reference is not
    /// resolved and a body is not fetched or consumed.
    ///
    /// Only [`Error::MissingArgument`] from [`inline_str`](Self::inline_str) becomes
    /// `None`; every other error propagates unchanged. So a default is chosen only after
    /// a successful read, where `inline_str(name).ok()` or `.unwrap_or(default)` would
    /// also choose it for a value it could not read:
    ///
    /// ```
    /// use ikigai_core::{ArgRef, Bindings, Capability, Error, Invocation, Iri, Request, Verb};
    ///
    /// fn format<'a>(inv: &'a Invocation<'_>) -> Result<&'a str, Error> {
    ///     Ok(inv.optional_str("format")?.unwrap_or("text"))
    /// }
    ///
    /// let bindings = Bindings::new();
    /// let capability = Capability::root();
    /// let absent = Request::new(Verb::Source, Iri::parse("urn:example").unwrap());
    /// let inv = Invocation::detached(&absent, &bindings, &capability);
    /// assert_eq!(format(&inv)?, "text");
    ///
    /// let invalid = Request::new(Verb::Source, Iri::parse("urn:example").unwrap())
    ///     .with_arg("format", ArgRef::Inline(vec![0xff]));
    /// let inv = Invocation::detached(&invalid, &bindings, &capability);
    /// assert!(matches!(format(&inv), Err(Error::InvalidArgument { name, .. }) if name == "format"));
    /// # Ok::<(), Error>(())
    /// ```
    ///
    /// A by-value input the contract gives a default (`ArgSpec::default_value`) is
    /// injected before the kernel dispatches the request, so it reads as present here:
    /// `None` describes the invocation, not necessarily the caller's original request.
    pub fn optional_str(&self, name: &str) -> Result<Option<&str>> {
        absent_as_none(self.inline_str(name))
    }

    /// Issue a sub-request through the kernel, recording it as a dependency of
    /// this invocation's result so expiry propagates. Errors if detached.
    ///
    /// **A failed sub-request is recorded too.** `Unresolved` and `NotFound` record a
    /// dependency named after the missing resource, so a fallback built on its
    /// absence is cut when it appears; `Denied` and every other error make this
    /// invocation's result uncacheable — unless the failure was cached until a stated
    /// time ([`failure_expires_at`](Self::failure_expires_at), ledger #2657), which
    /// keeps this result cacheable until that time. An endpoint that catches an error and
    /// returns `.cacheable()` therefore gets exactly the cacheability its inputs
    /// warrant — which, for a swallowed denial, is none. The rules and the reason
    /// for each are on `Recorded::record` in this file.
    ///
    /// The sub-request runs one nesting level deeper than this invocation
    /// ([`depth`](Self::depth)); past the kernel's budget it is refused with
    /// [`Error::DepthExceeded`].
    ///
    /// **A depth refusal says "not computed within the budget", never "absent" or
    /// "false".** An endpoint that catches one and answers anyway (a fallback, a
    /// default, the refusal written into its value) gets three things:
    ///
    /// - **Its answer is never cached**, whatever it returns. A caught `DepthExceeded`
    ///   makes this invocation's result uncacheable, as every caught failure without a
    ///   stated expiry does, and the answers that read it inherit that.
    /// - **Its answer is not clean**, and neither is any answer built on it: the
    ///   computation met a refusal, so clean reuse
    ///   ([`Kernel::with_clean_reuse`](crate::Kernel::with_clean_reuse), on by default since
    ///   0.5.7) never serves it at a depth other than the one it was computed at. Since it
    ///   is never stored, it is never served at all.
    /// - **With clean reuse on, the same request at the same depth can answer
    ///   differently, depending on what is cached.** The sub-request that was refused
    ///   cold may later be served from a clean cache entry computed at a shallower depth,
    ///   and then it is not refused: the catching endpoint sees the real answer and
    ///   returns what a cold evaluation with enough depth would. Each answer is either
    ///   the cold one at this budget or the one with enough depth, never a stale or wrong
    ///   value, but which one you get is not fixed. With clean reuse off, every answer is
    ///   the cold one.
    ///
    /// So branch on a depth refusal only where either answer is acceptable to your
    /// caller. Where "could not be computed" must not read as a negative (an existence
    /// check, a permission decision, a count), propagate the error instead of answering.
    /// `tests/clean_reuse.rs` pins both halves:
    /// `a_composite_that_catches_a_depth_refusal_is_never_stored` and
    /// `with_the_switch_on_an_answer_that_catches_a_refusal_depends_on_what_is_cached`.
    ///
    /// The sub-request runs under **this invocation's own capability**, unchanged.
    /// To narrow it first — the shape a module wants when it is about to resolve a
    /// caller-supplied IRI — use
    /// [`issue_attenuated`](Self::issue_attenuated).
    pub async fn issue(&self, request: Request) -> Result<Representation> {
        self.issue_under(request, self.capability).await
    }

    /// Issue a sub-request under a **strictly weaker** authority: this invocation's
    /// capability [`attenuate`](crate::Capability::attenuate)d to `scopes`.
    ///
    /// `Root` narrows to exactly `scopes`; a scoped capability narrows to the
    /// intersection. There is no widening counterpart and there must never be one —
    /// see the note on `issue_under` in this file for why that is load-bearing — so
    /// the worst outcome of calling this is a refusal further down.
    ///
    /// ## What it is for
    ///
    /// A module that dereferences a **caller-supplied** IRI is resolving a target it
    /// did not choose, with every scope its caller happens to hold. Dropping the ones
    /// the module does not need turns "the caller named `urn:secret:prod-db` and my
    /// caller can read secrets" from an exfiltration into a `Denied`. The narrowing is
    /// voluntary: the module still holds `self.capability` and can still call
    /// [`issue`](Self::issue), so this defends the module's *downstream*, not the
    /// module itself. That is the only thing an in-process, self-applied restriction
    /// can honestly claim.
    ///
    /// ## Content the caller delivered
    ///
    /// A sub-request reads content held for its caller (ledger #2965,
    /// [`MemoryContentStore::put_for`](crate::MemoryContentStore::put_for)) only when `scopes`
    /// name the caller's principal ([`principal_scope`](crate::principal_scope)): the narrowed
    /// capability then acts as the same party. Scopes that leave the principal out drop it, so
    /// the sub-request fails closed and the id answers [`Error::NotFound`].
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use futures::executor::block_on;
    /// # use ikigai_core::{
    /// #     builtins, ArgRef, Capability, EndpointSpace, Exact, Iri, Kernel, Request, Verb,
    /// # };
    /// # let space = EndpointSpace::new().bind(Exact::new("urn:fn:toUpper"), builtins::to_upper());
    /// # let kernel = Kernel::new(Arc::new(space));
    /// // Held by the caller, but not something this module's sub-requests need.
    /// let caller = Capability::root().attenuate(["urn:cap:secret:read", "urn:cap:fs:read"]);
    /// let narrowed = caller.attenuate(["urn:cap:fs:read"]);
    /// assert!(!narrowed.allows("urn:cap:secret:read"));
    /// // …and asking for it back does not bring it back.
    /// assert!(!narrowed
    ///     .attenuate(["urn:cap:secret:read"])
    ///     .allows("urn:cap:secret:read"));
    /// ```
    pub async fn issue_attenuated<I, S>(
        &self,
        request: Request,
        scopes: I,
    ) -> Result<Representation>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let attenuated = self.capability.attenuate(scopes);
        self.issue_under(request, &attenuated).await
    }

    /// The authority the host delegated to the target this invocation was resolved at
    /// ([`Kernel::with_grants`](crate::Kernel::with_grants), ledger #3769), if any: what
    /// [`issue_granted`](Self::issue_granted) would issue under. `None` for an endpoint
    /// no grant covers, for one a confinement answered, and for any invocation the kernel
    /// did not build.
    ///
    /// Reading it is recorded ([`ContextReads`](crate::ContextReads), ledger #4855): with
    /// [`Kernel::with_leaf_key`](crate::Kernel::with_leaf_key) on, the answer is keyed by
    /// the grant this request got (none after a confinement, the space-reported name when
    /// a space rewrote it), so it is shared only with a request that got an equal one.
    pub fn grant(&self) -> Option<&Capability> {
        self.read_context(crate::leaf::ContextReads::GRANT);
        self.grant.as_deref().map(crate::grant::Grant::capability)
    }

    /// Issue a sub-request under the authority **the host delegated to this endpoint's
    /// binding** ([`Kernel::with_grants`](crate::Kernel::with_grants)) instead of under the
    /// caller's capability (ledger #3769; `docs/design/sub-request-authority.md` Part B).
    ///
    /// It takes **no capability**: the authority comes from the kernel's table, keyed on the
    /// canonical target this invocation was resolved at, never from the endpoint or the
    /// request. Exactly one authority is in effect, the grant, and it **replaces** the
    /// caller's rather than joining it: the sub-request holds nothing the caller held that
    /// the grant does not. Where no grant covers this binding it is refused with
    /// [`Error::Denied`], never a fallback to the caller's capability (a fallback would
    /// turn "the host forgot to wire the grant" into a call that succeeded under an
    /// authority the code did not intend).
    ///
    /// Recorded as a dependency exactly as [`issue`](Self::issue) records one. The answer
    /// is cached under the grant's fingerprint, as any capability's is. On the trace, the
    /// sub-request's event carries the grant as its capability, [`GRANTED_NOTE`] naming
    /// the delegation (the host's prefix) and [`GRANTED_FOR_NOTE`] the caller's authority.
    ///
    /// ⚠ The caller still chooses what this endpoint does with the grant. Pass typed
    /// arguments into a delegated sub-request, never interpolated caller strings, and
    /// delegate only to a door that enforces its own effect boundary.
    ///
    /// [`GRANTED_NOTE`]: crate::GRANTED_NOTE
    /// [`GRANTED_FOR_NOTE`]: crate::GRANTED_FOR_NOTE
    pub async fn issue_granted(&self, request: Request) -> Result<Representation> {
        // Whether there is a grant is chain context, read even when the answer is a refusal
        // (ledger #4844, [`grant`](Self::grant)).
        self.recorded.reached_out.store(true, Ordering::Relaxed);
        let Some(grant) = self.grant.clone() else {
            return Err(Error::Denied(
                format!(
                    "no grant is bound to `{}`: the host delegated no authority to this endpoint",
                    self.request.target
                )
                .into(),
            ));
        };
        let trace = self.trace.as_ref().map(|trace| {
            let mut notes = vec![(crate::GRANTED_NOTE.to_string(), grant.prefix().to_string())];
            match self.capability.scopes() {
                None => notes.push((crate::GRANTED_FOR_NOTE.to_string(), "root".to_string())),
                Some(held) => notes.extend(
                    held.iter()
                        .map(|scope| (crate::GRANTED_FOR_NOTE.to_string(), scope.clone())),
                ),
            }
            trace.delegated(self.span, notes)
        });
        self.issue_under_traced(request, grant.capability(), trace)
            .await
    }

    /// `SOURCE` `target` under this endpoint's delegated grant
    /// ([`issue_granted`](Self::issue_granted)).
    pub async fn source_granted(&self, target: &Iri) -> Result<Representation> {
        self.issue_granted(Request::new(Verb::Source, target.clone()))
            .await
    }

    /// The one place a sub-request's authority is chosen.
    ///
    /// ★ **This is private, and that is a security property, not an oversight.**
    /// [`Capability::root`](crate::Capability::root) and
    /// [`Capability::scoped`](crate::Capability::scoped) are both public — any code in
    /// the process can *construct* a capability value of any strength. What makes
    /// in-process non-escalation structural is that an endpoint has no way to hand one
    /// to an issuer: `Invocation` owns the only reachable path to the kernel and never
    /// offers to take a capability. A public `issue_under` would hand every endpoint
    /// root authority in one line. Any future authority-carrying form must therefore
    /// take the authority **from the kernel**, never from its caller.
    async fn issue_under(
        &self,
        request: Request,
        capability: &Capability,
    ) -> Result<Representation> {
        self.issue_under_traced(request, capability, self.trace.clone())
            .await
    }

    /// [`issue_under`](Self::issue_under), recording into `trace` (this invocation's own,
    /// or a delegated view of it). Private for the same reason.
    async fn issue_under_traced(
        &self,
        request: Request,
        capability: &Capability,
        trace: Option<crate::TraceScope>,
    ) -> Result<Representation> {
        let issuer = self
            .issuer
            .ok_or_else(|| Error::Endpoint("sub-requests require a kernel context".to_string()))?;
        // Kept for the failure record: `NotFound` carries no IRI, and the request
        // is moved into the issuer. One clone per sub-request, on the path whose
        // floor is a cache hit two orders of magnitude dearer.
        let requested = request.target.clone();
        let (result, carried) = issuer
            .issue_in_context(
                request,
                capability,
                self.span,
                trace,
                self.scope.clone(),
                self.depth + 1,
                self.issuing_run(self.run.clone()),
            )
            .await;
        // Recorded on BOTH branches — a failure is a dependency too (see
        // `Recorded::record`): the endpoint may catch it and return a cacheable
        // fallback, and that fallback must hang from something — from the name it
        // asked for AND from what the failure itself read (`carried`).
        self.recorded
            .record(&requested, &result, carried, self.depth + 1);
        result
    }

    /// Issue a sub-request and take its answer's body **as the endpoint produced it**
    /// (ledger #2237): a buffer, a body that can be read again, or a one-shot stream,
    /// never collected on the way. Recorded as a dependency exactly as
    /// [`issue`](Self::issue) records one, under this invocation's own capability and one
    /// nesting level deeper.
    ///
    /// ★ **The dependency is recorded when the answer arrives, not when the body has been
    /// read.** A stream that fails part-way while this endpoint reads it fails this
    /// endpoint's read, and the endpoint returns that error: nothing built on it is
    /// stored: a stream's failure is not one its endpoint stated an expiry for
    /// ([`failure_expires_at`](Self::failure_expires_at)) unless it says so.
    pub async fn issue_body(&self, request: Request) -> Result<Representation<crate::Body>> {
        self.issue_body_in(request, self.run.clone()).await
    }

    /// [`issue_body`](Self::issue_body) under `run`, a context derived from this
    /// invocation's own (one with a body attached, [`transrept`](Self::transrept)).
    async fn issue_body_in(
        &self,
        request: Request,
        run: crate::run::IssueContext,
    ) -> Result<Representation<crate::Body>> {
        let issuer = self
            .issuer
            .ok_or_else(|| Error::Endpoint("sub-requests require a kernel context".to_string()))?;
        let requested = request.target.clone();
        let (result, carried) = issuer
            .issue_body_in_context(
                request,
                self.capability,
                self.span,
                self.trace.clone(),
                self.scope.clone(),
                self.depth + 1,
                self.issuing_run(run),
            )
            .await;
        self.recorded
            .record(&requested, &result, carried, self.depth + 1);
        result
    }

    /// `SOURCE` another resource as a body ([`issue_body`](Self::issue_body)), recording it
    /// as a dependency.
    pub async fn source_body(&self, target: &Iri) -> Result<Representation<crate::Body>> {
        self.issue_body(Request::new(Verb::Source, target.clone()))
            .await
    }

    /// The argument names the host's doors add, as the kernel running this invocation
    /// registered them (ledger #5328,
    /// [`Kernel::with_transport_arguments`](crate::Kernel::with_transport_arguments)).
    /// `None` when detached or under an issuer that registers none. A mount reads it to
    /// drop its own host's door names that the peer does not declare before it forwards.
    pub fn transport_arguments(&self) -> Option<&crate::TransportArguments> {
        self.issuer.and_then(|issuer| issuer.transport_arguments())
    }

    /// The spill facility and the bytes this invocation's capability may write to it
    /// ([`Issuer::spill`]), for `urn:stream:spill` (ledger #2372). Detached, there is none.
    pub(crate) fn spill(&self) -> Result<(Arc<dyn crate::Spill>, u64)> {
        match self.issuer {
            Some(issuer) => issuer.spill(self.capability),
            None => Err(Error::Unsupported {
                verb: None,
                detail: "a detached invocation has no spill facility".into(),
            }),
        }
    }

    /// Mark this invocation one-shot when its request carries the content id of a body
    /// attached under a NONCE (ledger #2402): such a request can never be asked for again,
    /// so its answer is not stored whether or not the endpoint reads the body, and the
    /// uncached note names the content. The kernel calls it once, before invoking.
    pub(crate) fn note_one_shot_attachment(&self) {
        let Some(attached) = self.run.attached() else {
            return;
        };
        let carried = self
            .request
            .args
            .values()
            .any(|value| matches!(value, ArgRef::Content(id) if id == attached.id()));
        if attached.is_nonce() && carried {
            self.recorded.one_shot(attached.id());
        }
    }

    /// The body behind argument `name` (ledger #2237), whichever way it was supplied: an
    /// inline value as [`Body::Bytes`](crate::Body::Bytes); a reference through
    /// [`source_body`](Self::source_body), recorded as a dependency like any sub-request;
    /// a content id ([`ArgRef::Content`]) from a body a plan attached to this request
    /// ([`transrept`](Self::transrept)), else from the kernel's content store (ledger
    /// #2240, [`Kernel::with_content_store`](crate::Kernel::with_content_store)). A Sink
    /// that can take large content reads it this way.
    ///
    /// A content id resolves only here, inside the invocation whose request carries it:
    /// there is no name to read one by. With no store installed it is
    /// [`Error::Unsupported`]; with one that holds nothing under the id, or holds it for
    /// someone this invocation's capability does not act for (ledger #2965,
    /// [`MemoryContentStore::put_for`](crate::MemoryContentStore::put_for)),
    /// [`Error::NotFound`]. [`inline_arg`](Self::inline_arg) keeps refusing it, since it
    /// cannot hand out a stored body as inline bytes.
    ///
    /// ```
    /// use futures::executor::block_on;
    /// use ikigai_core::{ArgRef, Bindings, Capability, Invocation, Iri, Request, Verb};
    ///
    /// let request = Request::new(Verb::Sink, Iri::parse("urn:x").unwrap())
    ///     .with_arg("content", ArgRef::Inline(b"hello".to_vec()));
    /// let (bindings, capability) = (Bindings::new(), Capability::root());
    /// let inv = Invocation::detached(&request, &bindings, &capability);
    /// let body = block_on(inv.content_body("content")).unwrap();
    /// assert_eq!(body.as_bytes().unwrap(), &b"hello"[..]);
    /// ```
    pub async fn content_body(&self, name: &str) -> Result<crate::Body> {
        match self.request.args.get(name) {
            Some(ArgRef::Inline(bytes)) => {
                Ok(crate::Body::from(bytes::Bytes::copy_from_slice(bytes)))
            }
            Some(ArgRef::Reference(target)) => {
                let target = target.clone();
                Ok(self.source_body(&target).await?.bytes)
            }
            Some(ArgRef::Content(id)) => {
                // A body the run attached for this very request (a plan's incremental
                // step, ledger #2239): resolved here, inside the invocation that carries
                // its id, and nowhere else.
                if let Some(attached) = self.run.attached() {
                    if let Some(body) = attached.body_for(id) {
                        if attached.is_nonce() {
                            self.recorded.one_shot(id);
                        }
                        return body.ok_or_else(|| {
                            Error::Conflict(format!(
                                "argument `{name}` names one-shot content {id}, already read once"
                            ))
                        });
                    }
                }
                // Otherwise the kernel's content store (ledger #2240), still only for the
                // id this invocation's own request carries, and only as far as its
                // capability may read (ledger #2965).
                match self.issuer {
                    Some(issuer) => issuer.content_for(id, self.capability),
                    None => Err(Error::Unsupported {
                        verb: None,
                        detail: format!(
                            "argument `{name}` names content {id}, and a detached invocation \
                             has no content store to resolve it"
                        ),
                    }),
                }
            }
            None => Err(Error::MissingArgument(name.to_string())),
        }
    }

    /// Run a transreption **plan** over `input` ([`select_transreptor`](Self::select_transreptor)
    /// plans it): each step is issued as a sub-request, recorded as a dependency like any
    /// other, with `as` set to the step's target type, and its answer is the next step's
    /// input (ledger #2239).
    ///
    /// How a step is handed its input depends on the step:
    ///
    /// - An [`incremental`](crate::TransreptionStep::incremental) step is handed the body
    ///   **as it is, uncollected**: a buffer inline, anything streamed by content id
    ///   (`content=b3:…`), attached to that one request and resolved only by its
    ///   invocation ([`content_body`](Self::content_body)). The id is the bytes' digest
    ///   when the body knows it (a [`Replay`](crate::Replay) with a validator), so the step
    ///   is cached on it; otherwise it is a nonce, and the step's answer is never stored
    ///   (the uncached note says `one-shot content`).
    /// - Any other step is handed the body collected, under the run's byte budget
    ///   ([`collect`](Self::collect)), inline, exactly as before bodies existed.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     AsyncFnEndpoint, Body, Bytes, Capability, EndpointSpace, Exact, Iri, Kernel, ReprType,
    ///     Representation, Request, Verb,
    /// };
    ///
    /// // A page that decodes a streamed body through whatever plan reaches `text/plain`:
    /// // here the kernel's own incremental `urn:stream:text`, never collected on the way.
    /// let page = AsyncFnEndpoint::new("page", |inv| {
    ///     Box::pin(async move {
    ///         let chunks = [Ok(Bytes::from_static(b"caf\xc3")), Ok(Bytes::from_static(b"\xa9"))];
    ///         let streamed = Representation::from_body(
    ///             ReprType::new("application/octet-stream"),
    ///             Body::once(futures::stream::iter(chunks)),
    ///         );
    ///         let plan = inv
    ///             .select_transreptor("application/octet-stream", "text/plain")
    ///             .expect("urn:stream:text is a kernel builtin");
    ///         assert!(plan[0].incremental);
    ///         let text = inv.transrept(streamed, &plan).await?;
    ///         Ok(Representation::new(text.repr_type.clone(), inv.collect(text.bytes).await?.to_vec()))
    ///     })
    /// });
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(Exact::new("urn:page"), page)));
    /// let read = Request::new(Verb::Source, Iri::parse("urn:page").unwrap());
    /// let answer = block_on(kernel.issue(read, &Capability::root())).unwrap();
    /// assert_eq!(answer.bytes, "café".as_bytes());
    /// ```
    pub async fn transrept(
        &self,
        input: Representation<crate::Body>,
        plan: &[crate::TransreptionStep],
    ) -> Result<Representation<crate::Body>> {
        let mut current = input;
        for step in plan {
            let target = Iri::parse(&step.endpoint).map_err(|e| {
                Error::Endpoint(format!("bad transreptor IRI `{}`: {e}", step.endpoint))
            })?;
            let request = Request::new(Verb::Source, target)
                .with_arg("as", ArgRef::Inline(step.to.clone().into_bytes()));
            current = match current.bytes {
                crate::Body::Bytes(bytes) => {
                    let request = request.with_arg("content", ArgRef::Inline(Vec::from(bytes)));
                    self.issue_body(request).await?
                }
                streamed if step.incremental => {
                    let (id, nonce) = attachment_id(&streamed);
                    let request = request.with_arg("content", ArgRef::Content(id));
                    let run = self.run.clone().with_attached(id, streamed, nonce);
                    self.issue_body_in(request, run).await?
                }
                streamed => {
                    let bytes = self.collect(streamed).await?;
                    let request = request.with_arg("content", ArgRef::Inline(Vec::from(bytes)));
                    self.issue_body(request).await?
                }
            };
        }
        Ok(current)
    }

    /// Hang this invocation's answer from `thread`, **whether the endpoint succeeds
    /// or fails** (ledger #1079).
    ///
    /// On success it is the same edge as [`Representation::depends_on`]: the answer,
    /// and every composite built on it, is cut when `thread` is. The point is the
    /// failure. An atom whose `NotFound` is ANOTHER name's state (a version that is
    /// absent until its script is published, which cuts the script's thread and never
    /// the version's IRI) has no representation to carry that edge, and before this a
    /// failure carried only its sub-requests' threads and its own name. A composite that
    /// caught the `NotFound` and cached a fallback then hung from nothing the publish
    /// cut, and served the fallback forever. Declared here, the thread rides the failure
    /// to whoever catches it.
    ///
    /// ★ **Only a miss is ever cached on it.** A caller folds a failure's threads into
    /// its own record for [`Error::NotFound`] and [`Error::Unresolved`] alone, the two
    /// errors the kernel already records as dependencies; `Denied`, `Timeout`,
    /// `DepthExceeded`, `Conflict` and every other error still make anything built on
    /// them uncacheable, whatever threads the endpoint attached (a grant change or a
    /// transient fault has no thread to cut, so a thread would be a promise nobody
    /// keeps). Calling this is never a reason a refusal is cached.
    ///
    /// Recorded on this invocation, so it is a no-op on a
    /// [`detached`](Self::detached) one, and calling it twice for one thread is calling
    /// it once.
    ///
    /// ```
    /// use std::sync::{Arc, Mutex};
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     AsyncFnEndpoint, Capability, EndpointSpace, Error, Exact, FnEndpoint, Iri, Kernel,
    ///     ReprType, Representation, Request, Verb,
    /// };
    ///
    /// let published = Arc::new(Mutex::new(false));
    /// let state = published.clone();
    /// // The atom: absent until the script is published, and it says what that depends on.
    /// let version = FnEndpoint::new("version", move |inv| {
    ///     inv.depends_on("urn:demo:script:s");
    ///     match *state.lock().unwrap() {
    ///         true => Ok(Representation::new(ReprType::new("text/plain"), b"v1".to_vec()).cacheable()),
    ///         false => Err(Error::NotFound("not published".into())),
    ///     }
    /// });
    /// // A composite that caches a fallback over the atom's NotFound.
    /// let latest = AsyncFnEndpoint::new("latest", |inv| {
    ///     Box::pin(async move {
    ///         match inv.source(&Iri::parse("urn:demo:version").unwrap()).await {
    ///             Err(Error::NotFound(_)) => Ok(Representation::new(
    ///                 ReprType::new("text/plain"),
    ///                 b"fallback".to_vec(),
    ///             )
    ///             .cacheable()),
    ///             other => other,
    ///         }
    ///     })
    /// });
    /// let kernel = Kernel::new(Arc::new(
    ///     EndpointSpace::new()
    ///         .bind(Exact::new("urn:demo:version"), version)
    ///         .bind(Exact::new("urn:demo:latest"), latest),
    /// ));
    /// let read = || Request::new(Verb::Source, Iri::parse("urn:demo:latest").unwrap());
    /// let root = Capability::root();
    /// assert_eq!(block_on(kernel.issue(read(), &root)).unwrap().bytes, b"fallback");
    /// assert!(kernel.is_cached(&read(), &root));
    ///
    /// // Publishing writes the state and cuts the script's thread: the fallback goes.
    /// *published.lock().unwrap() = true;
    /// kernel.cut("urn:demo:script:s");
    /// assert!(!kernel.is_cached(&read(), &root));
    /// assert_eq!(block_on(kernel.issue(read(), &root)).unwrap().bytes, b"v1");
    /// ```
    pub fn depends_on(&self, thread: impl Into<Thread>) {
        let thread = thread.into();
        let mut threads = self.recorded.dep_threads.lock().expect("dep threads lock");
        *threads = threads.with_name(thread.as_str());
        drop(threads);
        self.recorded.note_own(std::iter::once(thread));
    }

    /// Record that the run read `fact` of its context (ledger #4855).
    fn read_context(&self, fact: crate::leaf::ContextReads) {
        self.recorded
            .context_reads
            .fetch_or(fact.bits(), Ordering::Relaxed);
    }

    /// What this run read of its context (ledger #4855). Kernel use.
    pub(crate) fn context_reads(&self) -> crate::leaf::ContextReads {
        crate::leaf::ContextReads::from_bits(self.recorded.context_reads.load(Ordering::Relaxed))
    }

    /// Whether this invocation issued a sub-request or read its resolution chain through
    /// selection (ledger #4844): false makes this run's answer a leaf answer. Kernel use.
    pub(crate) fn reached_out(&self) -> bool {
        self.recorded.reached_out.load(Ordering::Relaxed)
    }

    /// Record what each sub-answer consulted of its chain from here on (ledger #4984):
    /// kernel use, when its consulted-prefix shadow is on.
    pub(crate) fn recording_prefix(&self, on: bool) {
        self.recorded.prefix_recording.store(on, Ordering::Relaxed);
    }

    /// What this invocation's sub-answers consulted, each as members of the chain it
    /// was issued in, and whether this run needs its whole chain (a sub-answer that
    /// did, or a selection). Taken, once, by the kernel (ledger #4984).
    pub(crate) fn take_consulted(&self) -> crate::prefix::Consulting {
        let mut consulted =
            std::mem::take(&mut *self.recorded.consulted.lock().expect("consulted lock"));
        if self.recorded.selected.load(Ordering::Relaxed) {
            consulted.exact = true;
        }
        consulted
    }

    /// Record the cone's parts from here on (ledger #4681): kernel use, when its cone
    /// validity is on.
    pub(crate) fn recording_cones(&self, on: bool) {
        self.recorded.cone_recording.store(on, Ordering::Relaxed);
    }

    /// What this invocation recorded for the cone: its sub-answers' sets, and the threads
    /// it adds itself. Cloned, as [`dependency_threads`](Self::dependency_threads) is.
    pub(crate) fn cone_parts(&self) -> (Vec<Arc<crate::cone::ConeSet>>, Vec<Thread>) {
        (
            self.recorded.dep_cones.lock().expect("cones lock").clone(),
            self.recorded.dep_own.lock().expect("cone own lock").clone(),
        )
    }

    /// `SOURCE` another resource — dereference a by-reference argument — recording
    /// it as a dependency.
    pub async fn source(&self, target: &Iri) -> Result<Representation> {
        self.issue(Request::new(Verb::Source, target.clone())).await
    }

    /// `SOURCE` another resource under a **strictly weaker** authority — this
    /// invocation's capability narrowed to `scopes` — recording it as a dependency.
    ///
    /// The [`issue_attenuated`](Self::issue_attenuated) form of
    /// [`source`](Self::source), and the shape that case usually wants: a module
    /// dereferencing an IRI its caller named should be reaching for read authority
    /// over one family and nothing else.
    pub async fn source_attenuated<I, S>(&self, target: &Iri, scopes: I) -> Result<Representation>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.issue_attenuated(Request::new(Verb::Source, target.clone()), scopes)
            .await
    }

    /// Record that this run read its resolution chain through selection: it reached out,
    /// it needs its whole chain (ledger #4984), and its answer hangs from
    /// [`BINDINGS_THREAD`](crate::BINDINGS_THREAD) (ledger #5409). What a selection finds,
    /// "nothing" included, is a function of the set of bindings, so a change to that set
    /// (a cut of the thread) drops the answer; and a failure the endpoint answers after
    /// selecting carries the thread to the composite that catches it, as
    /// [`depends_on`](Self::depends_on) does.
    ///
    /// And the selection's `bound` (ledger #5548): how long what the walk FAILED to read
    /// may stand, met into this invocation's dependency expiry as a sub-request's would
    /// be. A passing failure ([`Persistence::ThisWalk`]) makes the answer uncacheable,
    /// and the uncached reason names [`BINDINGS_THREAD`](crate::BINDINGS_THREAD) as the
    /// failed read; a bound ([`Persistence::For`]) becomes a deadline on the kernel's
    /// clock (none on a kernel without one, which keeps nothing). A failure the endpoint
    /// answers after selecting carries the same expiry to the composite that catches it.
    fn record_selection(&self, bound: Persistence) {
        self.recorded.reached_out.store(true, Ordering::Relaxed);
        self.recorded.selected.store(true, Ordering::Relaxed);
        self.depends_on(crate::kernel::BINDINGS_THREAD);
        let expiry = match bound {
            Persistence::UntilRebind => return,
            Persistence::ThisWalk => Expiry::Always,
            Persistence::For(caching) => caching.expiry_at(self.operational_now()),
        };
        let mut deps = self.recorded.deps.lock().expect("deps lock");
        deps.meet(expiry);
        if expiry == Expiry::Always {
            if let Ok(bindings) = Iri::parse(crate::kernel::BINDINGS_THREAD) {
                deps.volatile.note(DepKind::Failed, &bindings);
            }
        }
    }

    /// Plan a transreptor chain converting media type `from` → `to` over what
    /// **this invocation's resolution chain** can resolve — the same chain its
    /// sub-requests run in — or `None` if there's no kernel
    /// context (detached) or no chain exists. The endpoint then issues each
    /// [`TransreptionStep`] — piping the bytes in as `content` and setting `as` to
    /// the step's target — to run the conversion. This is the seam
    /// content-negotiation and octet-stream sniff-and-dispatch build on: "find me a
    /// way from type A to type B," then drive it through the kernel like any
    /// sub-request.
    ///
    /// An endpoint does not have to know it is confined to get an honest plan:
    /// inside a [`confine`](Self::confine) the plan names only transreptors the
    /// severed chain reaches, and under a host-injected corridor a transreptor the
    /// corridor shadows is the one named — exactly what the step would resolve to.
    ///
    /// **What the answer then depends on** (ledger #5409): the selection's result,
    /// "no plan" included, is a function of every binding the chain holds, so the answer
    /// this invocation returns hangs from [`BINDINGS_THREAD`](crate::BINDINGS_THREAD), as
    /// every `Meta` answer does. A binding change ([`Swappable::swap`](crate::Swappable::swap),
    /// a dynamic space's install, [`Kernel::bindings_changed`](crate::Kernel::bindings_changed))
    /// drops it, and a `NotFound` or `Unresolved` answered after selecting carries the
    /// thread to the composite that catches it.
    ///
    /// And on what the walk FAILED to read (ledger #5548): a door whose description timed
    /// out, a peer's bounded "not found", a space that could not list its doors. The
    /// answer holds no longer than that failure: a passing one makes it uncacheable (the
    /// uncached reason reads `failed urn:kernel:bindings`), a bounded one expires it at
    /// that bound on the kernel's clock, and a failure answered after selecting carries
    /// the same expiry to the composite that catches it. The ordinary cache bound of a
    /// door that was described is not folded in: a selection over healthy doors holds
    /// until the bindings change.
    pub fn select_transreptor(&self, from: &str, to: &str) -> Option<Vec<TransreptionStep>> {
        let Some(issuer) = self.issuer else {
            self.record_selection(Persistence::UntilRebind);
            return None;
        };
        let (plan, bound) = issuer.select_transreptor_in_bounded(from, to, &self.scope);
        self.record_selection(bound);
        plan
    }

    /// [`select_transreptor`](Self::select_transreptor) under an explicit
    /// [`TransreptionPolicy`] — how an endpoint that has its caller's consent (an
    /// `lossy=allow` argument of its own, say) plans through a declared projection.
    /// The plan reports each lossy step; the endpoint decides what to tell its caller.
    ///
    /// **What the answer then depends on** (ledger #5409): the selection's result,
    /// "no plan" included, is a function of every binding the chain holds, so the answer
    /// this invocation returns hangs from [`BINDINGS_THREAD`](crate::BINDINGS_THREAD), as
    /// every `Meta` answer does. A binding change ([`Swappable::swap`](crate::Swappable::swap),
    /// a dynamic space's install, [`Kernel::bindings_changed`](crate::Kernel::bindings_changed))
    /// drops it, and a `NotFound` or `Unresolved` answered after selecting carries the
    /// thread to the composite that catches it.
    ///
    /// And on what the walk FAILED to read (ledger #5548): a door whose description timed
    /// out, a peer's bounded "not found", a space that could not list its doors. The
    /// answer holds no longer than that failure: a passing one makes it uncacheable (the
    /// uncached reason reads `failed urn:kernel:bindings`), a bounded one expires it at
    /// that bound on the kernel's clock, and a failure answered after selecting carries
    /// the same expiry to the composite that catches it. The ordinary cache bound of a
    /// door that was described is not folded in: a selection over healthy doors holds
    /// until the bindings change.
    pub fn select_transreptor_with(
        &self,
        from: &str,
        to: &str,
        policy: &TransreptionPolicy,
    ) -> Option<Vec<TransreptionStep>> {
        let Some(issuer) = self.issuer else {
            self.record_selection(Persistence::UntilRebind);
            return None;
        };
        let (plan, bound) =
            issuer.select_transreptor_in_with_bounded(from, to, &self.scope, policy);
        self.record_selection(bound);
        plan
    }

    /// Find endpoints whose required inputs are satisfiable by the RDF classes in `present`
    /// — the actions available given a set of typed entities (see
    /// [`select_action`](crate::select_action)) — among what **this invocation's
    /// resolution chain** can resolve. Empty if there's no
    /// kernel context (detached). The seed of layer action-inference: a layer endpoint
    /// can surface "what you can do with what's on the canvas," then issue the chosen
    /// one — and inside a [`confine`](Self::confine) the list never names a root-only
    /// action the confined sub-request could not then resolve.
    ///
    /// **What the answer then depends on** (ledger #5409): the selection's result,
    /// "an empty list" included, is a function of every binding the chain holds, so the answer
    /// this invocation returns hangs from [`BINDINGS_THREAD`](crate::BINDINGS_THREAD), as
    /// every `Meta` answer does. A binding change ([`Swappable::swap`](crate::Swappable::swap),
    /// a dynamic space's install, [`Kernel::bindings_changed`](crate::Kernel::bindings_changed))
    /// drops it, and a `NotFound` or `Unresolved` answered after selecting carries the
    /// thread to the composite that catches it.
    ///
    /// And on what the walk FAILED to read (ledger #5548): a door whose description timed
    /// out, a peer's bounded "not found", a space that could not list its doors. The
    /// answer holds no longer than that failure: a passing one makes it uncacheable (the
    /// uncached reason reads `failed urn:kernel:bindings`), a bounded one expires it at
    /// that bound on the kernel's clock, and a failure answered after selecting carries
    /// the same expiry to the composite that catches it. The ordinary cache bound of a
    /// door that was described is not folded in: a selection over healthy doors holds
    /// until the bindings change.
    pub fn select_action(&self, present: &[&str]) -> Vec<ActionMatch> {
        let Some(issuer) = self.issuer else {
            self.record_selection(Persistence::UntilRebind);
            return Vec::new();
        };
        let (matches, bound) = issuer.select_action_in_bounded(present, &self.scope);
        self.record_selection(bound);
        matches
    }

    /// Resolve `requests` **concurrently**, returning their results in request order.
    ///
    /// On a [`scheduled`](crate::Kernel::into_scheduled) kernel each sub-request is
    /// spawned as its own task and the join *parks* — so a re-entrant fan-out (e.g.
    /// `compose` expanding several `$a{}` markers) never holds a thread while its
    /// children run, and a child can run on the thread the parent released. Without a
    /// spawner it falls back to sequential [`issue`](Self::issue) — the kernel's
    /// default single-threaded behavior. Either way each result's expiry and
    /// dependency set are recorded as dependencies of this invocation, exactly like `issue`
    /// — the failed branches included, by the same rules — and every branch runs
    /// one nesting level deeper than this invocation.
    pub async fn fan_out(&self, requests: Vec<Request>) -> Vec<Result<Representation>> {
        let (Some(spawner), Some(issuer)) = (&self.spawner, &self.issuer_arc) else {
            // Sequential fallback: same order, same dependency recording as `issue`.
            let mut results = Vec::with_capacity(requests.len());
            for request in requests {
                results.push(self.issue(request).await);
            }
            return results;
        };

        // Spawn each sub-request into its own slot, then join (parking) on all.
        // The slot keeps the requested target beside the result, for the failure
        // record (`NotFound` carries no IRI of its own).
        type Slot = Arc<Mutex<Option<(Result<Representation>, Dependencies)>>>;
        let slots: Vec<Slot> = requests
            .iter()
            .map(|_| Arc::new(Mutex::new(None)))
            .collect();
        let targets: Vec<Iri> = requests.iter().map(|r| r.target.clone()).collect();
        let joins: Vec<BoxFuture<()>> = requests
            .into_iter()
            .zip(&slots)
            .map(|(request, slot)| {
                let issuer = Arc::clone(issuer);
                let capability = self.capability.clone();
                let slot = Arc::clone(slot);
                // Carry this invocation's span AND trace scope across the spawn, so
                // each spawned sub-request links to this node as its parent and
                // records into this resolution's own trace — that's what lets the
                // recorded events reconstruct the real (concurrent) execution tree
                // without bleeding into a concurrently-traced neighbor.
                let parent = self.span;
                let trace = self.trace.clone();
                // …and the resolution chain: a spawned sub-request is still a
                // sub-request of this invocation, so a confinement it runs in
                // holds across the spawn.
                let scope = self.scope.clone();
                // …and the nesting depth: a spawned branch is one deeper than
                // this invocation, exactly as a sequential `issue` would be.
                let depth = self.depth + 1;
                // …and the run: one pool and one deadline across the spawn, carrying
                // this invocation's grant as the issuer's (ledger #4856).
                let run = self.issuing_run(self.run.clone());
                spawner.spawn(Box::pin(async move {
                    let outcome = issuer
                        .issue_in_context(request, &capability, parent, trace, scope, depth, run)
                        .await;
                    *slot.lock().expect("fan-out slot") = Some(outcome);
                }))
            })
            .collect();
        futures_util::future::join_all(joins).await;

        // Collect in order; record each branch as a dependency — the failed ones
        // too, by the same rules as `issue` (see `Recorded::record`).
        let mut results = Vec::with_capacity(slots.len());
        for (slot, requested) in slots.into_iter().zip(&targets) {
            let (result, carried) = slot
                .lock()
                .expect("fan-out slot")
                .take()
                .expect("spawned fan-out task completed");
            self.recorded
                .record(requested, &result, carried, self.depth + 1);
            results.push(result);
        }
        results
    }

    /// Run a **synchronous** closure on its own thread, giving it a cloneable,
    /// `'static`, blocking [`SyncIssuer`] whose calls are served by THIS
    /// invocation — the bridge every embedded evaluator needs.
    ///
    /// The problem this solves: [`issue`](Self::issue) is async and borrows the
    /// invocation, but a sync embedded runtime (a Steel `register_fn` builtin,
    /// a Python callable under the GIL, a JS threadsafe function) needs a
    /// `Send + Sync + 'static` handle it can call BLOCKING, and a naive
    /// `block_on` inside would nest executors and deadlock. ikigai-lisp proved
    /// the working shape — a dedicated thread plus a channel the async side
    /// drains — and this is that bridge, in core, for every consumer.
    ///
    /// Mechanics: `f` runs on a fresh thread holding a [`SyncIssuer`]; each
    /// `issuer.issue(req)` crosses a channel and is served here via
    /// [`issue`](Self::issue) — so capability attenuation and enforcement,
    /// cache dependency recording, and trace parentage are all
    /// EXACTLY as if the endpoint had issued the sub-request itself. The scope
    /// returns when `f` does (all issuer clones dropped ⇒ the drain ends).
    /// Sub-requests are served one at a time, in arrival order.
    ///
    /// A panic in `f` surfaces as an error, not a poisoned kernel. Requires a
    /// kernel context (errors when detached) and real threads (unavailable
    /// under wasm — module endpoints there use the host-call seam instead).
    #[cfg(not(target_family = "wasm"))]
    pub async fn scope_sync<R, F>(&self, f: F) -> Result<R>
    where
        R: Send + 'static,
        F: FnOnce(SyncIssuer) -> R + Send + 'static,
    {
        use futures_util::StreamExt;
        if self.issuer.is_none() {
            return Err(Error::Endpoint(
                "sub-requests require a kernel context".to_string(),
            ));
        }
        let (tx, mut rx) = futures_channel::mpsc::unbounded::<SyncCall>();
        let handle = std::thread::Builder::new()
            .name("ikigai-sync-scope".to_string())
            .spawn(move || f(SyncIssuer { tx }))
            .map_err(|e| Error::Endpoint(format!("sync scope thread failed to start: {e}")))?;
        // Serve the closure's sub-requests until every issuer clone is gone —
        // which is when `f` has returned (or unwound). Each one goes through
        // `self.issue`, so this invocation records it as a dependency.
        while let Some(call) = rx.next().await {
            let result = self.issue(call.request).await;
            // A dropped receiver just means the closure gave up waiting; the
            // dependency accounting above already happened, so nothing to undo.
            let _ = call.reply.send(result);
        }
        // The channel closed, so `f` is done; this join is immediate.
        handle
            .join()
            .map_err(|_| Error::Endpoint("sync scope panicked".to_string()))
    }

    /// The current time **as this invocation should see it**, or `None` if nothing
    /// supplies one. In order: a clock attached with [`with_clock`](Self::with_clock)
    /// (what a caller stated beats what it inherited); then the **resolution
    /// chain's** clock — the one a temporal corridor derived at injection
    /// ([`Scope::with_named_at`]), so an endpoint resolved as-of a pinned instant
    /// reads that instant here as well as through `urn:time:now`, without knowing
    /// which seam it used; then the issuer's — the kernel's injected
    /// [`Clock`](crate::Clock).
    ///
    /// A [`detached`](Self::detached) invocation with none of the three has no time
    /// — which is the honest answer, not a fallback to the system clock: reading
    /// the wall clock behind the caller's back is what makes resolution
    /// non-replayable, and core does it in exactly one place, inside
    /// [`SystemClock`](crate::SystemClock), where a host opts into it by name.
    ///
    /// Reading time here prevents the kernel from caching this answer or any answer
    /// built on it, unless the corridor's clock is fixed and the reading is the
    /// pinned instant covered by the cache key. A ticking corridor is live even
    /// when it happens to read the same instant. An attached clock is not keyed,
    /// even if fixed. For cacheable as-of data use [`pinned_now`](Self::pinned_now).
    pub fn now(&self) -> Option<Time> {
        let now = self.world_time();
        if now.is_some() {
            if self.clock.is_none()
                && self.scope.clock().is_some_and(|clock| clock.is_fixed())
                && now == self.scope.instant()
            {
                // The corridor's pinned instant: a read of the corridor (ledger #4855).
                self.read_context(crate::leaf::ContextReads::TEMPORAL);
            } else {
                self.recorded.live_clock.store(true, Ordering::Relaxed);
            }
        }
        now
    }

    fn world_time(&self) -> Option<Time> {
        self.clock
            .as_ref()
            .map(|clock| clock.now())
            .or_else(|| self.scope.now())
            .or_else(|| self.issuer.and_then(|issuer| issuer.now()))
    }

    /// The **operational** time (ledger #1916, `docs/design/time.md`): the instant on the
    /// clock the host gave the kernel ([`Kernel::with_clock`](crate::Kernel::with_clock)),
    /// the one the run's [`not_after`](Self::not_after) and cache expiry are judged on.
    /// `None` when there is no such clock: never the system's, and never a corridor's.
    ///
    /// The issuer's clock answers whenever there is an issuer, even when it has none; only
    /// an invocation with no issuer reads a clock attached with
    /// [`with_operational_clock`](Self::with_operational_clock). Neither a temporal
    /// corridor's pinned instant nor [`with_clock`](Self::with_clock) reaches it: those are
    /// the **world** time [`now`](Self::now) reads, the instant the world is read as of.
    /// Reading operational time does not affect cacheability. It is for admission,
    /// budgets and expiry, with one exception for answer contents: a **time-bucketed**
    /// answer depends only on the current period, such as today's date or the current
    /// minute. Outside a pinned corridor it may compute that period from operational
    /// time if it declares [`cacheable_until`](crate::Representation::cacheable_until)
    /// at the period's end. The kernel judges expiry on the same clock, so it will
    /// not serve the answer after that end. Inside a pinned corridor, compute the
    /// period from [`pinned_now`](Self::pinned_now) and declare it fully cacheable.
    /// Content not bounded by a period, such as a running elapsed time or countdown,
    /// must use [`now`](Self::now) and remain uncached.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    /// use futures::executor::block_on;
    /// use ikigai_core::{Capability, Clock, EndpointSpace, Exact, FnEndpoint, Iri,
    ///     Kernel, ReprType, Representation, Request, Time, Verb};
    ///
    /// #[derive(Clone)]
    /// struct TestClock(Arc<AtomicU64>);
    /// impl Clock for TestClock {
    ///     fn now(&self) -> Time { Time::from_millis(self.0.load(Ordering::SeqCst)) }
    /// }
    /// let clock = TestClock(Arc::new(AtomicU64::new(60_001)));
    /// let calls = Arc::new(AtomicUsize::new(0));
    /// let counted = Arc::clone(&calls);
    /// let minute = FnEndpoint::new("minute", move |inv| {
    ///     counted.fetch_add(1, Ordering::SeqCst);
    ///     let now = inv.operational_now().expect("the kernel has a clock");
    ///     let minute = now.as_millis() / 60_000;
    ///     let end = Time::from_millis((minute + 1) * 60_000);
    ///     Ok(Representation::new(ReprType::new("text/plain"), minute.to_string())
    ///         .cacheable_until(end))
    /// });
    /// let kernel = Kernel::new(Arc::new(
    ///     EndpointSpace::new().bind(Exact::new("urn:minute"), minute),
    /// )).with_clock(Arc::new(clock.clone()));
    /// let read = || block_on(kernel.issue(
    ///     Request::new(Verb::Source, Iri::parse("urn:minute").unwrap()),
    ///     &Capability::root(),
    /// )).unwrap().bytes;
    /// assert_eq!(read(), b"1");
    /// clock.0.store(119_999, Ordering::SeqCst);
    /// assert_eq!(read(), b"1");
    /// assert_eq!(calls.load(Ordering::SeqCst), 1);
    /// clock.0.store(120_000, Ordering::SeqCst);
    /// assert_eq!(read(), b"2");
    /// assert_eq!(calls.load(Ordering::SeqCst), 2);
    /// ```
    pub fn operational_now(&self) -> Option<Time> {
        match self.issuer {
            Some(issuer) => issuer.now(),
            None => self.operational_clock.as_ref().map(|clock| clock.now()),
        }
    }

    /// **State how long a failure of this invocation may be cached** (negative
    /// caching, ledger #2657): if the endpoint then answers an error, the kernel
    /// stores that error until `until` and serves it unchanged to every repeat of the
    /// request, instead of invoking the endpoint again. An upstream's 500 with a
    /// `Retry-After`, a refused fetch held off for a bounded while: the failure is
    /// recomputed on schedule, not on every read.
    ///
    /// What it buys is the CALLER's cacheability. A composite that catches a failed
    /// sub-request and returns a fallback is uncacheable while the failure is not
    /// cached, because nothing could say when the failure goes away; a failure cached
    /// until `T` says exactly that, so the composite is cached until `T` (or earlier,
    /// as its other dependencies say) and recomputes then.
    ///
    /// The rules are an expiring answer's:
    ///
    /// - The kernel clamps `until` to its ceiling
    ///   ([`Kernel::with_failure_ceiling`](crate::Kernel::with_failure_ceiling), five
    ///   minutes unless the host says otherwise), so a misbehaving origin cannot pin a
    ///   failure for days.
    /// - A cut of a thread the failed invocation hung from — its own target's among
    ///   them — drops the cached failure at once.
    /// - Nothing the invocation read may have been volatile, and the kernel needs a
    ///   clock; otherwise the failure is not cached, as before.
    /// - A [`Denied`](Error::Denied), [`NotFound`](Error::NotFound),
    ///   [`Unresolved`](Error::Unresolved) or [`DepthExceeded`](Error::DepthExceeded)
    ///   answer is never cached this way: a denial has no thread to cut, a miss
    ///   already hangs its caller from a thread named after it, and a depth refusal
    ///   must never reach a shallower request. Neither is a write's failure: only a
    ///   cacheable verb's.
    /// - [`Timeout`](Error::Timeout) and [`GaveUp`](Error::GaveUp) are never cached.
    ///   [`OverBudget`](Error::OverBudget) requires [`failure_is_own_bound`](Self::failure_is_own_bound)
    ///   and no intervening run limit (ledger #3869). Depth and the run context (the memory and retry
    ///   pools, the deadline, the time left) are admission inputs: they decide
    ///   whether an answer is produced, never what it is, and none of them is in the
    ///   cache key, so a run with a larger budget or a later deadline must not be
    ///   served this run's refusal. A `Timeout` is never cached, even an origin's 504.
    /// - Stated under a pinned FUTURE ([`now`](Self::now) is a temporal corridor's
    ///   instant ahead of the kernel's clock), `until` is served at most its window
    ///   from the kernel's now, as a success's deadline is.
    ///
    /// Stating it more than once keeps the earliest. A failure WITHOUT a stated expiry
    /// is never cached, exactly as before this existed.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use std::sync::atomic::{AtomicUsize, Ordering};
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     AsyncFnEndpoint, Capability, EndpointSpace, Error, Exact, FixedClock, Iri, Kernel,
    ///     Request, Verb,
    /// };
    ///
    /// let calls = Arc::new(AtomicUsize::new(0));
    /// let counted = Arc::clone(&calls);
    /// let feed = AsyncFnEndpoint::new("feed", move |inv| {
    ///     let counted = Arc::clone(&counted);
    ///     Box::pin(async move {
    ///         counted.fetch_add(1, Ordering::SeqCst);
    ///         // The origin answered 500 with `Retry-After: 60`.
    ///         let now = inv.operational_now().expect("the kernel has a clock");
    ///         inv.failure_expires_at(now.plus_millis(60_000));
    ///         Err(Error::Unavailable("origin answered 500".into()))
    ///     })
    /// });
    /// let kernel = Kernel::new(Arc::new(
    ///     EndpointSpace::new().bind(Exact::new("urn:feed:a"), feed),
    /// ))
    /// .with_clock(Arc::new(FixedClock::at(1_000)));
    /// let read = || {
    ///     block_on(kernel.issue(
    ///         Request::new(Verb::Source, Iri::parse("urn:feed:a").unwrap()),
    ///         &Capability::root(),
    ///     ))
    /// };
    /// assert!(read().is_err());
    /// assert!(read().is_err());
    /// assert_eq!(calls.load(Ordering::SeqCst), 1, "the second read was served the cached failure");
    /// ```
    pub fn failure_expires_at(&self, until: Time) {
        let mut stated = self
            .recorded
            .failure_until
            .lock()
            .expect("failure expiry lock");
        *stated = Some(stated.map_or(until, |earlier| earlier.min(until)));
    }

    /// State that this invocation answers [`Error::OverBudget`] because it exceeded
    /// the endpoint's own count or size limit. The decision must depend only on the
    /// request, the endpoint's configuration and what it read. Never use elapsed
    /// time, even when the request supplies a time budget. The kernel cannot detect
    /// a private timer or a decision based on the time or bytes still available.
    ///
    /// Also state a [failure expiry](Self::failure_expires_at). The error may come
    /// from a helper or be cloned. The kernel ignores this statement if a sub-request
    /// returned `OverBudget`, `Timeout`, `GaveUp` or `DepthExceeded`, even from cache,
    /// a run pool refused a draw, or a deadline passed, including through a narrower
    /// handle. A sibling using the same pool can therefore prevent caching. A fixed
    /// size passed to [`crate::Body::collect`] can be the endpoint's own bound.
    ///
    /// ```
    /// # use ikigai_core::{Error, Invocation};
    /// # fn refuse(inv: &Invocation<'_>) -> Result<(), Error> {
    /// inv.failure_expires_in(std::time::Duration::from_secs(300));
    /// inv.failure_is_own_bound();
    /// Err(Error::OverBudget { detail: "query exceeds the 100000-row limit".into() })
    /// # }
    /// ```
    pub fn failure_is_own_bound(&self) {
        self.recorded.own_bound.store(true, Ordering::Relaxed);
    }

    pub(crate) fn may_cache_own_bound(&self, now: Time) -> bool {
        self.recorded.own_bound.load(Ordering::Relaxed)
            && !self.recorded.limit_hit.load(Ordering::Relaxed)
            && self.recorded.initial_refusals.get() == Some(&self.run.pool_refusals())
            && self.not_after().is_none_or(|deadline| now < deadline)
            && self
                .recorded
                .derived_deadline
                .lock()
                .expect("deadline lock")
                .is_none_or(|deadline| now < deadline)
    }

    /// [`failure_expires_at`](Self::failure_expires_at) `ttl` from
    /// the world clock — a `Retry-After` in seconds, a bounded default. A no-op
    /// when this invocation has no time. This sets an expiry without exposing
    /// the time to the endpoint, so it does not record a live-clock dependency.
    pub fn failure_expires_in(&self, ttl: std::time::Duration) {
        if let Some(now) = self.world_time() {
            let millis = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
            self.failure_expires_at(now.plus_millis(millis));
        }
    }

    /// Combined expiry of dependencies, including a live clock reading: the
    /// [meet](Expiry::most_restrictive) of them all, so the result is no fresher
    /// than its most volatile dependency. `Always` if any is volatile, the earliest
    /// `At` deadline among any time-bounded ones, else `Never` (no deps ⇒ `Never`,
    /// imposing no limit).
    pub(crate) fn dependency_expiry(&self) -> Expiry {
        if self.read_live_clock() {
            Expiry::Always
        } else {
            self.recorded.deps.lock().expect("deps lock").expiry
        }
    }

    pub(crate) fn read_live_clock(&self) -> bool {
        self.recorded.live_clock.load(Ordering::Relaxed)
    }

    /// The deepest nesting level this invocation and everything it issued reached
    /// (ledger #3792), absolute: at least its own [`depth`](Self::depth).
    pub(crate) fn reach(&self) -> u32 {
        self.recorded.reach.load(Ordering::Relaxed).max(self.depth)
    }

    /// Whether no depth refusal occurred anywhere in this invocation's computation so
    /// far (ledger #4581; `Recorded::unclean`).
    pub(crate) fn is_clean(&self) -> bool {
        !self.recorded.unclean.load(Ordering::Relaxed)
    }

    /// The sub-requests that made this invocation's dependencies `Always`, by the
    /// name the endpoint requested — drained, like the trace notes, by the kernel
    /// once the invocation completes and only when the result was not cached.
    /// Empty if no sub-request made the result volatile.
    pub(crate) fn take_volatile_dependencies(&self) -> VolatileDeps {
        std::mem::take(&mut self.recorded.deps.lock().expect("deps lock").volatile)
    }

    /// The union of the dependency sets of every sub-request resolved during this
    /// invocation — the kernel unions these onto the result's own threads.
    pub(crate) fn dependency_threads(&self) -> ThreadSet {
        self.recorded
            .dep_threads
            .lock()
            .expect("dep threads lock")
            .clone()
    }

    /// What this invocation depended on when its endpoint FAILED: everything its
    /// sub-requests recorded and every thread it declared
    /// ([`depends_on`](Self::depends_on)), plus the thread named after `canonical` — the name the
    /// kernel's write-cut fires on, which a caller holding only the requested (maybe
    /// logical) name could not supply. Drained rather than cloned: the invocation is
    /// over, and this is the last read of its record.
    /// The same invocation over `request` — the one the kernel settled a by-reference
    /// argument of into the referent's bytes (ledger #2511) — sharing everything else, the
    /// recording side included, as [`with_bindings`](Self::with_bindings) does.
    pub(crate) fn with_request<'b>(&'b self, request: &'b Request) -> Invocation<'b> {
        Invocation {
            request,
            bindings: self.bindings,
            capability: self.capability,
            issuer: self.issuer,
            spawner: self.spawner.clone(),
            issuer_arc: self.issuer_arc.clone(),
            clock: self.clock.clone(),
            operational_clock: self.operational_clock.clone(),
            span: self.span,
            trace: self.trace.clone(),
            scope: self.scope.clone(),
            depth: self.depth,
            run: self.run.clone(),
            grant: self.grant.clone(),
            recorded: Arc::clone(&self.recorded),
        }
    }

    pub(crate) fn failure_dependencies(&self, canonical: &Iri) -> Dependencies {
        // `Dependencies::threads` is public and named (a `BTreeSet`), so a failure pays for
        // its closure by name; only failures do.
        let mut threads =
            std::mem::take(&mut *self.recorded.dep_threads.lock().expect("dep threads lock"))
                .to_btree();
        threads.insert(Thread::from(canonical.as_str()));
        Dependencies {
            expiry: self.dependency_expiry(),
            threads,
            failure_until: None,
            reach: self.reach(),
            clean: self.is_clean(),
            // A failure carries no prefix: a fallback built on it counts as EXACT.
            consulted: None,
        }
    }

    /// The time this invocation's endpoint stated its failure may be cached until, if
    /// it stated one ([`failure_expires_at`](Self::failure_expires_at)).
    pub(crate) fn stated_failure_expiry(&self) -> Option<Time> {
        *self
            .recorded
            .failure_until
            .lock()
            .expect("failure expiry lock")
    }
}

/// One bridged sub-request: the request and the channel its answer returns on.
#[cfg(not(target_family = "wasm"))]
struct SyncCall {
    request: Request,
    reply: std::sync::mpsc::SyncSender<Result<Representation>>,
}

/// A cloneable, `Send + Sync + 'static`, **blocking** handle for issuing
/// sub-requests from synchronous code — minted by
/// [`Invocation::scope_sync`], served by the invocation that minted it.
///
/// This is what a sync embedded runtime's callbacks capture: a Steel builtin,
/// a Python callable, a JS function. Authority is NOT carried here — every
/// call is resolved under the minting invocation's capability, so a handle
/// cannot widen what its endpoint could reach, and everything it resolves is
/// recorded as a dependency (cache expiry, dependency set, trace parentage)
/// of that invocation's result.
///
/// Blocking [`issue`](Self::issue) parks the CALLING thread (the closure's own
/// dedicated thread), never the kernel's executor. Once the scope that minted
/// this handle has ended, calls fail with a clean error.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone)]
pub struct SyncIssuer {
    tx: futures_channel::mpsc::UnboundedSender<SyncCall>,
}

#[cfg(not(target_family = "wasm"))]
impl SyncIssuer {
    /// Issue a sub-request and BLOCK until its representation (or error)
    /// comes back. Fails cleanly when the minting scope has ended.
    pub fn issue(&self, request: Request) -> Result<Representation> {
        let (reply, rx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .unbounded_send(SyncCall { request, reply })
            .map_err(|_| Error::Endpoint("the sync scope has ended".to_string()))?;
        rx.recv()
            .map_err(|_| Error::Endpoint("the sync scope ended mid-request".to_string()))?
    }

    /// `SOURCE` a resource by IRI — the common case, as sugar.
    pub fn source(&self, target: &Iri) -> Result<Representation> {
        self.issue(Request::new(Verb::Source, target.clone()))
    }
}

/// An endpoint produces a [`Representation`] in response to a request.
///
/// Endpoints are synchronous and free of ambient authority in M1: everything
/// they may use arrives through the [`Invocation`]. (Async execution and
/// sub-request issuing are introduced with the kernel.)
// clippy 1.99's `double_must_use` fires inside the code `#[async_trait]` GENERATES for an async trait
// method: the macro marks the boxed-future return `#[must_use]`, and a pinned boxed `Future` is
// already must-use. The attribute is the macro's, not ours, so the lint has nothing here to fix;
// scoped to this trait (its generated methods) rather than the crate, so it covers nothing we write.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait Endpoint: Send + Sync {
    /// Produce a representation for the invocation.
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation>;

    /// Produce a representation whose body may be streamed (ledger #2237): a buffer, a
    /// body that can be read again ([`Body::Replay`](crate::Body::Replay)), or a one-shot
    /// stream ([`Body::Once`](crate::Body::Once)). **This is what the kernel calls.** The
    /// default wraps [`invoke`](Self::invoke)'s buffer as [`Body::Bytes`](crate::Body::Bytes)
    /// without copying it, so every endpoint written before bodies existed answers exactly
    /// as it did.
    ///
    /// An endpoint that streams overrides this, and its `invoke` collects under the run's
    /// byte pool ([`Invocation::collect`], [`Representation::collect_within`]), so a caller
    /// holding only the bytes API is never handed an unbounded answer.
    /// **Provenance closes when this returns**: the stream holds no `Invocation` (the
    /// borrow forbids it), so every sub-request the answer depends on is made before the
    /// body is returned, and the kernel decides about caching with all of them recorded.
    ///
    /// ⚠ An overlay that wraps one endpoint (a governor, a retry) should forward this as
    /// it forwards `invoke`; one that does not still answers correctly, through the
    /// default, but collects the inner endpoint's stream on the way.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use async_trait::async_trait;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     Body, Bytes, Capability, Endpoint, EndpointSpace, Exact, Invocation, Iri, Kernel,
    ///     ReprType, Representation, Request, Result, Verb,
    /// };
    ///
    /// struct Counter;
    /// #[async_trait]
    /// impl Endpoint for Counter {
    ///     async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
    ///         let body = self.invoke_body(inv).await?;
    ///         let budget = inv.memory_budget().expect("the kernel mints one");
    ///         body.collect_within(budget).await
    ///     }
    ///     async fn invoke_body(&self, _inv: &Invocation<'_>) -> Result<Representation<Body>> {
    ///         let chunks = (1..=3).map(|n| Ok(Bytes::from(format!("{n} "))));
    ///         Ok(Representation::from_body(
    ///             ReprType::new("text/plain"),
    ///             Body::once(futures::stream::iter(chunks)),
    ///         ))
    ///     }
    /// }
    ///
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(Exact::new("urn:count"), Counter)));
    /// let read = || Request::new(Verb::Source, Iri::parse("urn:count").unwrap());
    /// // The bytes API collects the stream; the body API hands it over as it is.
    /// assert_eq!(block_on(kernel.issue(read(), &Capability::root())).unwrap().bytes, b"1 2 3 ");
    /// let body = block_on(kernel.issue_body(read(), &Capability::root())).unwrap();
    /// assert!(body.bytes.is_one_shot());
    /// ```
    async fn invoke_body(&self, inv: &Invocation<'_>) -> Result<Representation<crate::Body>> {
        self.invoke(inv).await.map(Representation::into_body)
    }

    /// A short label for diagnostics.
    fn name(&self) -> &str {
        "endpoint"
    }

    /// A structured self-description, which `ikigai-vocab` can project to RDF.
    /// The default reports just the endpoint's name.
    ///
    /// The kernel keeps what it derives from it (the `Meta` answer, the capability
    /// floor, the catalog and manifold rows) until the bindings change, so a contract
    /// that can change while the endpoint stays bound says how long it may be kept:
    /// [`Description::contract_max_age`] or [`Description::contract_volatile`].
    fn describe(&self) -> Description {
        Description::new(self.name())
    }

    /// The contract for an enumerated door. Adapters can report a failed lookup
    /// without manufacturing a contract. Wrappers should forward this method
    /// alongside [`describe`](Self::describe).
    ///
    /// The capability floor, a `Meta` of this door and
    /// [`Kernel::describe`](crate::Kernel::describe) read it too (ledger #5554). An
    /// `Unresolved` answer is never remembered: a door on a mount
    /// ([`checks_arguments_remotely`](Self::checks_arguments_remotely)) is let through to
    /// its peer's own check, and any other door is refused with
    /// [`Unresolved::error`](crate::Unresolved::error). An `Absent` door answers as a name
    /// bound nowhere, unless it is mounted and the verb is not `Meta`.
    fn describe_outcome(&self) -> crate::DescribeOutcome {
        crate::DescribeOutcome::Described(self.describe())
    }

    /// Whether this endpoint is the distinguished ⊥ a [`Limit`](crate::Limit)
    /// resolves to. `false` for every endpoint that does work — the default, and
    /// the only answer an implementor outside core should ever give.
    ///
    /// The kernel asks this of every resolved endpoint, right after resolution
    /// and before the capability floor, the cache and dispatch: a `true` makes
    /// the request [`Unresolved`](crate::Error::Unresolved), byte-identical to a
    /// name bound nowhere, and nothing further happens. Every `entries → Meta →
    /// describe` walk drops a hit on ⊥, so a limited name is offered by no
    /// manifold. Defaulted so that adding it cost no implementor a line: a
    /// limiter is a hit on a known endpoint, not a third
    /// [`Resolution`](crate::Resolution) outcome, precisely so that nobody's
    /// `match` had to change.
    fn is_limiter(&self) -> bool {
        false
    }

    /// What this endpoint forwards every request to, when it is a forwarder — a view or a
    /// named request (ledger #2513). `None`, the default, for every endpoint that answers
    /// for itself.
    ///
    /// The kernel describes a forwarder by its TARGET's contract wherever it describes
    /// anything (`Meta`, the catalog, `urn:kernel:actions`, `urn:kernel:validate`,
    /// [`Kernel::describe`](crate::Kernel::describe)): the target's inputs minus the fixed
    /// ones, which are listed and marked, its outputs and its `requires`. And it hands a
    /// forwarder a body attached to the request as it is, never collected, since the
    /// target is what reads it. An overlay that wraps one endpoint should forward this as
    /// it forwards [`describe`](Self::describe); one that does not describes the
    /// forwarder's own contract, which is what it describes about everything else too.
    fn forwards(&self) -> Option<crate::Forward> {
        None
    }

    /// The error a `Meta` of this endpoint answers instead of its description, when the
    /// endpoint knows at resolve time that it cannot state its contract (ledger #4079): a
    /// mount whose peer is unreachable, say, whose own [`describe`](Self::describe) can
    /// only be a placeholder that "declares no arguments". `None`, the default, for every
    /// endpoint that can describe itself, which is every endpoint that does not override
    /// this.
    ///
    /// The kernel asks this for a `Meta` request only, after resolution, the limiter and
    /// the capability floor, and BEFORE the representation cache and the `Meta` arm. The
    /// floor never gates a `Meta` itself (self-description stays readable wherever the
    /// catalog offers it), so the one refusal that comes first is the existence-sensitive
    /// one: a caller an endpoint hides from gets the miss, never this failure, and learns
    /// nothing about the endpoint's state. `Some(error)` is
    /// the answer, as it is: it is never cached, and while it is answered no description
    /// is served from the cache either, so the next `Meta` asks again and succeeds once
    /// this answers `None`. It is asked on every such `Meta`, so it answers from state
    /// the endpoint already holds, without blocking or I/O, as
    /// [`Space::resolve`](crate::Space::resolve) does. Every other verb is unaffected.
    ///
    /// Only the `Meta` request changes. [`Kernel::describe`](crate::Kernel::describe)
    /// and enumerating walks read [`describe_outcome`](Self::describe_outcome),
    /// independently of this hook.
    /// Defaulted, like [`is_limiter`](Self::is_limiter) and
    /// [`forwards`](Self::forwards), so no implementor changes a line. A view or named
    /// request onto such a name forwards by name rather than wrapping it, and its `Meta`
    /// still projects the target's `describe()`.
    ///
    /// ⚠ An overlay that wraps one endpoint (a governor, a retry) must forward this as it
    /// forwards [`describe`](Self::describe); one that does not hides the failure again,
    /// and its `Meta` answers the inner endpoint's placeholder. Core's own wrappers do.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use async_trait::async_trait;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     Capability, Description, Endpoint, EndpointSpace, Error, Exact, Invocation, Iri,
    ///     Kernel, Representation, Request, Result, Verb,
    /// };
    ///
    /// /// A mounted name whose peer is down: it cannot say what the peer's door takes.
    /// struct Pending;
    /// #[async_trait]
    /// impl Endpoint for Pending {
    ///     async fn invoke(&self, _inv: &Invocation<'_>) -> Result<Representation> {
    ///         Err(Error::Unavailable("the peer is down".into()))
    ///     }
    ///     fn describe(&self) -> Description {
    ///         Description::new("pending")
    ///     }
    ///     fn meta_failure(&self) -> Option<Error> {
    ///         Some(Error::Unavailable("the peer is down, so its contract is unknown".into()))
    ///     }
    /// }
    ///
    /// let space = EndpointSpace::new().bind(Exact::new("urn:peer:door"), Pending);
    /// let kernel = Kernel::new(Arc::new(space));
    /// let name = Iri::parse("urn:peer:door").unwrap();
    /// let meta = Request::new(Verb::Meta, name.clone());
    /// let error = block_on(kernel.issue(meta, &Capability::root())).unwrap_err();
    /// assert_eq!(error.to_string(), "unavailable: the peer is down, so its contract is unknown");
    /// // The typed description, which the catalog's walks read, is still the placeholder.
    /// assert_eq!(kernel.describe(&name).unwrap().id, "pending");
    /// ```
    fn meta_failure(&self) -> Option<crate::Error> {
        None
    }

    /// Whether this endpoint's arguments are checked by another kernel, not this one
    /// (ledger #5328): a mount that forwards each request to a peer, whose own kernel
    /// checks it against its live contract. `false`, the default, for every endpoint this
    /// kernel runs. When `true`, this kernel does not refuse an argument the endpoint's
    /// described action does not declare, even when that action opted in with
    /// [`ActionSpec::refuses_undeclared`](crate::ActionSpec::refuses_undeclared): the copy of
    /// the peer's contract it holds may be stale, and the peer refuses anyway, in its own
    /// words. `urn:kernel:validate` does not claim the local kernel refuses for it either.
    ///
    /// A wrapper that delegates [`invoke`](Self::invoke) to an inner endpoint passes this
    /// through, as it passes [`describe`](Self::describe).
    fn checks_arguments_remotely(&self) -> bool {
        false
    }

    /// The corridor this endpoint confines its sub-requests to, when it is a
    /// [`Confine`](crate::Confine): the confined space's structure, named by the
    /// confinement's name. `None` — the default — for every endpoint that runs in
    /// the chain it was called in.
    ///
    /// A door reports it as `ik:confinedTo` in `urn:kernel:topology`, so the
    /// corridor a door severs into is part of the arrangement's graph rather than
    /// something only the endpoint knows. An overlay that wraps one endpoint (a
    /// governor, a retry) should forward it, as it forwards
    /// [`describe`](Self::describe); one that does not reports its door as
    /// unconfined, which is the answer it gives about everything else too.
    fn confinement(&self) -> Option<crate::topology::Topology> {
        None
    }

    /// Kernel use only (ledger #4844): the route hop a core space wrapped around the
    /// endpoint it resolved, which adds one route dependency and changes nothing else.
    /// Only core can answer it: its return type cannot be named outside the crate, so an
    /// endpoint written anywhere else answers `None` and is, to the leaf key, the endpoint
    /// it is. Not an extension point.
    #[doc(hidden)]
    fn route_hop(&self) -> Option<crate::leaf::RouteHop<'_>> {
        None
    }
}

/// The boxed invocation function behind a [`FnEndpoint`].
type InvokeFn = Box<dyn Fn(&Invocation<'_>) -> Result<Representation> + Send + Sync>;

/// An endpoint backed by a Rust closure — the simplest, idempotent kind.
pub struct FnEndpoint {
    name: String,
    invoke: InvokeFn,
    description: Option<Description>,
}

impl FnEndpoint {
    /// Build an endpoint from a name and an invocation function.
    pub fn new(
        name: impl Into<String>,
        invoke: impl Fn(&Invocation<'_>) -> Result<Representation> + Send + Sync + 'static,
    ) -> Self {
        FnEndpoint {
            name: name.into(),
            invoke: Box::new(invoke),
            description: None,
        }
    }

    /// Attach a self-description declaring this endpoint's parameter contract,
    /// verbs, and outputs (builder). Without one, [`Endpoint::describe`] reports
    /// just the name.
    pub fn with_description(mut self, description: Description) -> Self {
        self.description = Some(description);
        self
    }
}

#[async_trait]
impl Endpoint for FnEndpoint {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        (self.invoke)(inv)
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn describe(&self) -> Description {
        self.description
            .clone()
            .unwrap_or_else(|| Description::new(&self.name))
    }
}

/// A pinned, boxed, `Send` future that may borrow the invocation it serves —
/// what an [`AsyncFnEndpoint`] closure returns. Unlike [`BoxFuture`] (which is
/// `'static`, for [`Spawner`] tasks) this is bounded by the invocation borrow,
/// which is what lets the future call [`Invocation::issue`] /
/// [`Invocation::source`] on its way to a result.
pub type InvokeFuture<'a> = Pin<Box<dyn Future<Output = Result<Representation>> + Send + 'a>>;

/// The boxed invocation function behind an [`AsyncFnEndpoint`].
type AsyncInvokeFn = Box<dyn for<'a, 'b> Fn(&'a Invocation<'b>) -> InvokeFuture<'a> + Send + Sync>;

/// An endpoint backed by an **async** Rust closure — [`FnEndpoint`]'s twin for
/// the composite case.
///
/// [`FnEndpoint`] takes a sync closure, so an endpoint that issues
/// sub-requests ([`Invocation::issue`] / [`Invocation::source`] are async) has
/// had to hand-implement [`Endpoint`] with `#[async_trait]` plus the
/// name/describe plumbing. This type is that boilerplate, once: the same flat
/// single-verb authoring as `FnEndpoint`, with an async body. Pure async
/// plumbing — no threads, no spawning — so it is wasm-clean.
///
/// The closure returns a boxed future over the invocation borrow (the shape
/// `#[async_trait]` expands to); author it as `|inv| Box::pin(async move
/// { … })`:
///
/// ```
/// use ikigai_core::{ArgRef, AsyncFnEndpoint, Error, Representation, ReprType};
///
/// let upcase_of = AsyncFnEndpoint::new("upcaseOf", |inv| {
///     Box::pin(async move {
///         let src = match inv.request.args.get("src") {
///             Some(ArgRef::Reference(iri)) => iri.clone(),
///             _ => return Err(Error::MissingArgument("src".to_string())),
///         };
///         let body = inv.source(&src).await?; // async sub-request through the kernel
///         Ok(Representation::new(
///             ReprType::new("text/plain"),
///             body.bytes.to_ascii_uppercase(),
///         ))
///     })
/// });
/// ```
pub struct AsyncFnEndpoint {
    name: String,
    invoke: AsyncInvokeFn,
    description: Option<Description>,
}

impl AsyncFnEndpoint {
    /// Build an endpoint from a name and an async invocation function (a
    /// closure returning a boxed [`InvokeFuture`], typically
    /// `|inv| Box::pin(async move { … })`).
    pub fn new<F>(name: impl Into<String>, invoke: F) -> Self
    where
        F: for<'a, 'b> Fn(&'a Invocation<'b>) -> InvokeFuture<'a> + Send + Sync + 'static,
    {
        AsyncFnEndpoint {
            name: name.into(),
            invoke: Box::new(invoke),
            description: None,
        }
    }

    /// Attach a self-description declaring this endpoint's parameter contract,
    /// verbs, and outputs (builder). Without one, [`Endpoint::describe`] reports
    /// just the name.
    pub fn with_description(mut self, description: Description) -> Self {
        self.description = Some(description);
        self
    }
}

#[async_trait]
impl Endpoint for AsyncFnEndpoint {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        (self.invoke)(inv).await
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn describe(&self) -> Description {
        self.description
            .clone()
            .unwrap_or_else(|| Description::new(&self.name))
    }
}

/// A content id that names no bytes: what a streamed body whose digest is not known
/// before it is read is attached under ([`Invocation::transrept`]). Unique per process run
/// (a counter, keyed apart from every digest), so no two attachments share one.
/// The content id a body is attached under (ledger #2239, #2402), and whether it is a nonce:
/// the body's digest when it knows one (a [`Replay`](crate::Replay) with a validator), so a
/// request carrying it is a value that can be cached on; otherwise a fresh nonce, so the
/// request can never repeat.
pub(crate) fn attachment_id(body: &crate::Body) -> (crate::ContentId, bool) {
    match body {
        crate::Body::Replay(replay) => match replay.validator() {
            Some(id) => (id, false),
            None => (nonce_id(), true),
        },
        _ => (nonce_id(), true),
    }
}

fn nonce_id() -> crate::ContentId {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut h = blake3::Hasher::new();
    h.update(b"ikigai.content.nonce.v0");
    h.update(&n.to_le_bytes());
    h.update(&(std::process::id() as u64).to_le_bytes());
    crate::ContentId::of(h.finalize().as_bytes())
}

/// The optional readers' one translation: absence becomes `None`, and nothing else does
/// (ledger #4370). Every other error, including any an inline reader gains later, passes
/// through unchanged; `tests::absent_as_none_translates_only_a_missing_argument` pins it.
fn absent_as_none<T>(read: Result<T>) -> Result<Option<T>> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(Error::MissingArgument(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::Capability;
    use crate::describe::ArgSpec;
    use crate::grammar::{Bindings, Exact};
    use crate::kernel::Kernel;
    use crate::repr::ReprType;
    use crate::space::EndpointSpace;
    use futures::executor::block_on;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn iri(s: &str) -> Iri {
        Iri::parse(s).unwrap()
    }

    #[test]
    fn absent_as_none_translates_only_a_missing_argument() {
        assert_eq!(absent_as_none(Ok(7)).unwrap(), Some(7));
        assert_eq!(
            absent_as_none::<u8>(Err(Error::MissingArgument("x".into()))).unwrap(),
            None
        );
        // Any other error, whatever the reader returns, is the caller's to see.
        for error in [
            Error::InvalidArgument {
                name: "x".into(),
                detail: "not valid UTF-8".into(),
            },
            Error::Unresolved(iri("urn:x")),
            Error::Endpoint("boom".into()),
            Error::NotFound("x".into()),
            Error::Gone("x".into()),
        ] {
            let (kind, expected) = (std::mem::discriminant(&error), error.to_string());
            let actual = absent_as_none::<u8>(Err(error)).unwrap_err();
            assert_eq!(std::mem::discriminant(&actual), kind);
            assert_eq!(actual.to_string(), expected);
        }
    }

    #[test]
    fn reopenability_only_counts_attachments_carried_by_the_request() {
        let id = crate::ContentId::of(b"attached");
        let run = crate::IssueContext::new().with_attached(
            id,
            crate::Body::once(futures::stream::empty()),
            true,
        );
        let bindings = Bindings::new();
        let capability = Capability::root();
        for argument in [
            None,
            Some(ArgRef::Inline(b"attached".to_vec())),
            Some(ArgRef::Content(crate::ContentId::of(b"other"))),
            Some(ArgRef::Reference(iri("urn:other"))),
        ] {
            let mut request = Request::new(Verb::Source, iri("urn:test"));
            if let Some(argument) = argument {
                request = request.with_arg("content", argument);
            }
            let mut inv = Invocation::detached(&request, &bindings, &capability);
            inv.run = run.clone();
            assert!(inv.attachments_reopenable());
        }
        let request =
            Request::new(Verb::Source, iri("urn:test")).with_arg("content", ArgRef::Content(id));
        let mut inv = Invocation::detached(&request, &bindings, &capability);
        inv.run = run.clone();
        assert!(!inv.attachments_reopenable());
        block_on(inv.content_body("content")).unwrap();
        // A separately cloned context must retain the original body's kind too.
        inv.run = run;
        assert!(!inv.attachments_reopenable());
    }

    #[test]
    fn an_async_closure_endpoint_invokes_detached() {
        // The async twin of FnEndpoint's basic contract: name + closure, invoked
        // directly against a detached invocation (no kernel).
        let greet = AsyncFnEndpoint::new("greet", |inv| {
            Box::pin(async move {
                let who = inv.inline_str("who")?;
                Ok(Representation::new(
                    ReprType::new("text/plain"),
                    format!("hi {who}").into_bytes(),
                ))
            })
        });
        assert_eq!(greet.name(), "greet");

        let request = Request::new(Verb::Source, iri("urn:demo:greet"))
            .with_arg("who", ArgRef::Inline(b"ada".to_vec()));
        let bindings = Bindings::default();
        let cap = Capability::root();
        let inv = Invocation::detached(&request, &bindings, &cap);
        let rep = block_on(greet.invoke(&inv)).unwrap();
        assert_eq!(rep.bytes, b"hi ada");
    }

    #[test]
    fn describe_defaults_to_the_name_and_honors_with_description() {
        // Catalog/manifold parity with FnEndpoint: no description reports just
        // the name; with_description reports exactly what was declared.
        let bare = AsyncFnEndpoint::new("bare", |_inv| {
            Box::pin(async { Ok(Representation::new(ReprType::new("text/plain"), Vec::new())) })
        });
        assert_eq!(bare.describe().id, "bare");

        let described = AsyncFnEndpoint::new("described", |_inv| {
            Box::pin(async { Ok(Representation::new(ReprType::new("text/plain"), Vec::new())) })
        })
        .with_description(
            Description::new("described")
                .verb(Verb::Source)
                .requires("urn:cap:demo")
                .input(ArgSpec::new("who")),
        );
        let description = described.describe();
        assert_eq!(description.id, "described");
        assert_eq!(description.verbs, vec![Verb::Source]);
        assert_eq!(description.requires, vec!["urn:cap:demo".to_string()]);
        let inputs: Vec<&str> = description.inputs.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(inputs, ["who"]);
    }

    #[test]
    fn an_async_endpoint_issues_sub_requests_through_the_kernel() {
        // The whole reason the type exists: the closure's future issues a
        // sub-request (async, borrowing the invocation) and the result flows
        // through — no hand-rolled Endpoint impl in sight.
        static LEAF: AtomicU32 = AtomicU32::new(0);
        let leaf = FnEndpoint::new("leaf", |_inv: &Invocation<'_>| {
            LEAF.fetch_add(1, Ordering::SeqCst);
            Ok(
                Representation::new(ReprType::new("text/plain"), b"hello".to_vec())
                    .cacheable()
                    .depends_on("urn:leaf"),
            )
        });
        let upcase_of = AsyncFnEndpoint::new("upcaseOf", |inv| {
            Box::pin(async move {
                let src = match inv.request.args.get("src") {
                    Some(ArgRef::Reference(iri)) => iri.clone(),
                    _ => return Err(Error::MissingArgument("src".to_string())),
                };
                let upstream = inv.source(&src).await?;
                let upper = String::from_utf8_lossy(&upstream.bytes).to_uppercase();
                Ok(
                    Representation::new(ReprType::new("text/plain"), upper.into_bytes())
                        .cacheable(),
                )
            })
        });
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:data:leaf"), leaf)
            .bind(Exact::new("urn:test:upcase-of"), upcase_of);
        let kernel = Kernel::new(Arc::new(space));
        let cap = Capability::root();
        let req = || {
            Request::new(Verb::Source, iri("urn:test:upcase-of"))
                .with_arg("src", ArgRef::Reference(iri("urn:data:leaf")))
        };

        let rep = block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(rep.bytes, b"HELLO");
        assert_eq!(LEAF.load(Ordering::SeqCst), 1);

        // Dependency plumbing flows exactly as through a hand-rolled endpoint:
        // the composite is cached, and cutting the LEAF's thread (which
        // the composite never declared itself) invalidates the composite too.
        block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(LEAF.load(Ordering::SeqCst), 1, "composite + leaf cached");
        kernel.cut("urn:leaf");
        let rep = block_on(kernel.issue(req(), &cap)).unwrap();
        assert_eq!(rep.bytes, b"HELLO");
        assert_eq!(
            LEAF.load(Ordering::SeqCst),
            2,
            "cutting the inherited thread recomputed the composite"
        );
    }

    #[test]
    fn a_detached_async_endpoint_cannot_issue() {
        // Mirror of the detached FnEndpoint behavior: no kernel context means
        // sub-requests fail cleanly, not silently.
        let needs_kernel = AsyncFnEndpoint::new("needsKernel", |inv| {
            Box::pin(async move { inv.source(&iri("urn:data:leaf")).await })
        });
        let request = Request::new(Verb::Source, iri("urn:demo:needsKernel"));
        let bindings = Bindings::default();
        let cap = Capability::root();
        let inv = Invocation::detached(&request, &bindings, &cap);
        let err = block_on(needs_kernel.invoke(&inv)).unwrap_err();
        assert!(
            format!("{err:?}").contains("kernel context"),
            "detached issue fails cleanly: {err:?}"
        );
    }

    // --- Spawner::width (achievable concurrency, read-only) -------------------

    /// The single-threaded shape: the task's own future, polled cooperatively on the
    /// calling thread. Nothing interleaves, so the honest answer is `Some(1)` — never
    /// `None`, which would make a caller guess "wide" about a serialized executor.
    struct SingleThreaded;
    impl Spawner for SingleThreaded {
        fn spawn(&self, task: BoxFuture<()>) -> BoxFuture<()> {
            task
        }
        fn width(&self) -> Option<usize> {
            Some(1)
        }
    }

    /// A pool-shaped spawner reporting the number of tasks it can carry at once.
    struct Pool(usize);
    impl Spawner for Pool {
        fn spawn(&self, task: BoxFuture<()>) -> BoxFuture<()> {
            task
        }
        fn width(&self) -> Option<usize> {
            Some(self.0)
        }
    }

    /// An implementor written before `width` existed, left exactly as it was: it
    /// compiles untouched and answers `None` (unknown).
    struct Unhinted;
    impl Spawner for Unhinted {
        fn spawn(&self, task: BoxFuture<()>) -> BoxFuture<()> {
            task
        }
    }

    #[test]
    fn a_spawner_reports_its_width_through_the_trait_object() {
        // The kernel and the host both hold `Arc<dyn Spawner>`, so the number has to
        // survive dynamic dispatch — that is the whole path a caller reads it over.
        let single: Arc<dyn Spawner> = Arc::new(SingleThreaded);
        let pool: Arc<dyn Spawner> = Arc::new(Pool(8));
        let unhinted: Arc<dyn Spawner> = Arc::new(Unhinted);

        assert_eq!(
            single.width(),
            Some(1),
            "a single-threaded executor says 1, not unknown"
        );
        assert_eq!(pool.width(), Some(8), "a pool reports its achievable width");
        assert_eq!(
            unhinted.width(),
            None,
            "no override means unknown, and the default supplies it"
        );
    }

    #[test]
    fn the_width_default_changes_no_spawn_behavior() {
        // Additive by construction: `width` is a read. Whatever it answers — 1, 8, or
        // unknown — the task still runs exactly as it did before the accessor existed.
        static RAN: AtomicU32 = AtomicU32::new(0);
        let spawners: Vec<Arc<dyn Spawner>> = vec![
            Arc::new(SingleThreaded),
            Arc::new(Pool(8)),
            Arc::new(Unhinted),
        ];
        for spawner in &spawners {
            block_on(spawner.spawn(Box::pin(async {
                RAN.fetch_add(1, Ordering::SeqCst);
            })));
        }
        assert_eq!(
            RAN.load(Ordering::SeqCst),
            3,
            "every spawner ran its task regardless of the width it reports"
        );
    }

    /// The gap this closes. A detached invocation has no issuer, `now()` is the
    /// issuer's clock, so an endpoint that stamps its output from the kernel clock
    /// produced `None` in every detached test — and `None` is a plausible-looking
    /// answer, so the test that asserted around it passed forever.
    #[test]
    fn a_detached_invocation_has_no_time_until_it_is_given_one() {
        let request = Request::new(Verb::Source, iri("urn:demo:stamp"));
        let bindings = Bindings::default();
        let cap = Capability::root();

        let bare = Invocation::detached(&request, &bindings, &cap);
        assert_eq!(bare.now(), None, "no issuer and no clock is no time");

        let stamped = Invocation::detached(&request, &bindings, &cap)
            .with_clock(Arc::new(crate::FixedClock::at(1_700_000_000_000)));
        assert_eq!(stamped.now(), Some(Time::from_millis(1_700_000_000_000)));
    }

    /// An endpoint reading the kernel clock is now testable detached — which is the
    /// whole point, since `detached` is the idiom eight repos test their endpoints
    /// with. Asserted through a real endpoint rather than on `now()` directly,
    /// because what regressed silently was an endpoint's OUTPUT.
    #[test]
    fn an_endpoint_that_stamps_from_the_clock_is_testable_detached() {
        let stamp = FnEndpoint::new("stamp", |inv: &Invocation| {
            let at = inv
                .now()
                .map(|t| t.as_millis().to_string())
                .unwrap_or_else(|| "no clock".to_string());
            Ok(Representation::new(
                ReprType::new("text/plain"),
                at.into_bytes(),
            ))
        });
        let request = Request::new(Verb::Source, iri("urn:demo:stamp"));
        let bindings = Bindings::default();
        let cap = Capability::root();

        let unclocked = Invocation::detached(&request, &bindings, &cap);
        assert_eq!(
            block_on(stamp.invoke(&unclocked)).unwrap().bytes,
            b"no clock",
            "the branch every detached test used to take"
        );

        let clocked = Invocation::detached(&request, &bindings, &cap)
            .with_clock(Arc::new(crate::FixedClock::at(42)));
        assert_eq!(block_on(stamp.invoke(&clocked)).unwrap().bytes, b"42");
    }

    /// An explicitly attached clock beats the issuer's, on the rule that what a
    /// caller stated beats what it inherited. Nothing in the kernel path attaches
    /// one, so the two never disagree in production — but the precedence is a
    /// promise, so it is pinned here rather than left to whichever branch of `now()`
    /// happens to be written first.
    #[test]
    fn an_attached_clock_outranks_the_issuers() {
        let space = EndpointSpace::new().bind(
            Exact::new("urn:demo:stamp"),
            FnEndpoint::new("stamp", |_: &Invocation| {
                Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
            }),
        );
        let kernel = Kernel::new(Arc::new(space)).with_clock(Arc::new(crate::FixedClock::at(1)));

        let request = Request::new(Verb::Source, iri("urn:demo:stamp"));
        let bindings = Bindings::default();
        let cap = Capability::root();

        let inherited = Invocation::with_issuer(&request, &bindings, &cap, &kernel);
        assert_eq!(inherited.now(), Some(Time::from_millis(1)));

        let stated = Invocation::with_issuer(&request, &bindings, &cap, &kernel)
            .with_clock(Arc::new(crate::FixedClock::at(2)));
        assert_eq!(stated.now(), Some(Time::from_millis(2)));
    }

    /// `now()` is answered by the first of three sources that has one: a clock
    /// attached to the invocation, the chain's clock, the issuer's. Crate-private
    /// because only the kernel can put a chain on an invocation, so the middle
    /// rung is reachable from here alone; the two ends are public and pinned by
    /// the integration tests (`temporal_corridor.rs`).
    /// `pinned_now` reads the chain's instant and nothing else: not the clock a
    /// caller attached, which `now` prefers, nor the issuer's. Crate-private for the
    /// same reason as the test below: only the kernel can put a chain on an invocation.
    #[test]
    fn pinned_now_reads_only_the_chain() {
        use crate::kernel::FixedClock;
        use crate::space::Scope;
        let kernel =
            Kernel::new(Arc::new(EndpointSpace::new())).with_clock(Arc::new(FixedClock::at(3)));
        let request = Request::new(Verb::Source, iri("urn:x"));
        let bindings = Bindings::new();
        let cap = Capability::root();
        let doors: Arc<dyn Space> = Arc::new(EndpointSpace::new());
        let chain =
            Scope::empty().with_named_at(iri("urn:ctx:t"), doors, Arc::new(FixedClock::at(2)));

        let issuer_only = Invocation::with_issuer(&request, &bindings, &cap, &kernel);
        assert_eq!(issuer_only.pinned_now(), None, "the issuer's clock is live");
        let attached_only = Invocation::with_issuer(&request, &bindings, &cap, &kernel)
            .with_clock(Arc::new(FixedClock::at(1)));
        assert_eq!(
            attached_only.pinned_now(),
            None,
            "a stated clock is not a pin"
        );
        let attached = Invocation::with_issuer(&request, &bindings, &cap, &kernel)
            .with_scope(chain)
            .with_clock(Arc::new(FixedClock::at(1)));
        assert_eq!(attached.now(), Some(Time::from_millis(1)));
        assert_eq!(attached.dependency_expiry(), Expiry::Always);
        assert_eq!(
            attached.pinned_now(),
            Some(Time::from_millis(2)),
            "the chain's, whatever `now` prefers"
        );
        assert_eq!(
            Invocation::detached(&request, &bindings, &cap).pinned_now(),
            None
        );
    }

    #[test]
    fn now_prefers_an_attached_clock_then_the_chain_then_the_issuer() {
        use crate::kernel::FixedClock;
        use crate::space::Scope;
        let kernel =
            Kernel::new(Arc::new(EndpointSpace::new())).with_clock(Arc::new(FixedClock::at(3)));
        let request = Request::new(Verb::Source, iri("urn:x"));
        let bindings = Bindings::new();
        let cap = Capability::root();
        let doors: Arc<dyn Space> = Arc::new(EndpointSpace::new());
        let chain =
            Scope::empty().with_named_at(iri("urn:ctx:t"), doors, Arc::new(FixedClock::at(2)));

        let issuer_only = Invocation::with_issuer(&request, &bindings, &cap, &kernel);
        assert_eq!(issuer_only.now(), Some(Time::from_millis(3)));
        let in_chain =
            Invocation::with_issuer(&request, &bindings, &cap, &kernel).with_scope(chain.clone());
        assert_eq!(
            in_chain.now(),
            Some(Time::from_millis(2)),
            "the chain's, over the issuer's"
        );
        let attached = Invocation::with_issuer(&request, &bindings, &cap, &kernel)
            .with_scope(chain)
            .with_clock(Arc::new(FixedClock::at(1)));
        assert_eq!(
            attached.now(),
            Some(Time::from_millis(1)),
            "what was stated, over both"
        );
        assert_eq!(
            Invocation::detached(&request, &bindings, &cap).now(),
            None,
            "nothing supplies one"
        );
    }

    /// ★ CLEAN IS COMPUTED BOTTOM-UP (ledger #4581): a sub-request refused for depth, or a
    /// sub-answer whose own computation met a refusal (a hit on an entry that was not
    /// clean), makes the issuing invocation not clean, whether or not its endpoint goes on
    /// to answer. A miss and a clean answer leave it clean.
    #[test]
    fn a_refusal_or_a_sub_answer_that_was_not_clean_makes_the_invocation_not_clean() {
        /// Answers every sub-request with `answer`, reporting it `clean` or not.
        struct Scripted {
            answer: fn() -> Result<Representation>,
            clean: bool,
        }
        #[async_trait]
        impl Issuer for Scripted {
            async fn issue(&self, _: Request, _: &Capability) -> Result<Representation> {
                (self.answer)()
            }
            async fn issue_in_context(
                &self,
                _: Request,
                _: &Capability,
                _: Option<u64>,
                _: Option<crate::TraceScope>,
                _: Scope,
                _: u32,
                _: crate::run::IssueContext,
            ) -> (Result<Representation>, Dependencies) {
                let mut carried = Dependencies::none();
                carried.clean = self.clean;
                ((self.answer)(), carried)
            }
        }
        let ok = || {
            Ok(Representation::new(
                ReprType::new("text/plain"),
                b"x".to_vec(),
            ))
        };
        let refused = || {
            Err(Error::DepthExceeded {
                depth: 9,
                target: Iri::parse("urn:test:deep").unwrap(),
            })
        };
        let missing = || Err(Error::NotFound("urn:test:gone".to_string()));
        let request = Request::new(Verb::Source, iri("urn:test:composite"));
        let bindings = Bindings::default();
        let cap = Capability::root();
        let after = |issuer: Scripted| {
            let invocation = Invocation::with_issuer(&request, &bindings, &cap, &issuer);
            assert!(invocation.is_clean(), "nothing issued yet");
            let _ = block_on(invocation.source(&iri("urn:test:child")));
            invocation.is_clean()
        };
        assert!(
            after(Scripted {
                answer: ok,
                clean: true
            }),
            "a clean answer"
        );
        assert!(
            after(Scripted {
                answer: missing,
                clean: true
            }),
            "a miss"
        );
        assert!(
            !after(Scripted {
                answer: refused,
                clean: true
            }),
            "a refusal, caught or not"
        );
        assert!(
            !after(Scripted {
                answer: ok,
                clean: false
            }),
            "a hit on an unclean entry"
        );
    }
}
