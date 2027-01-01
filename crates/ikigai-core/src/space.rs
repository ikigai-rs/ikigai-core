use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::endpoint::{Endpoint, Invocation};
use crate::error::{Error, Result};
use crate::grammar::{Bindings, Grammar};
use crate::iri::Iri;
use crate::kernel::Clock;
use crate::repr::{Representation, Time};
use crate::request::Request;
use crate::seal::{SealBreach, Seals};
use crate::topology::{Door, MatchKind, SpaceKind, Topology};

/// The resolution chain a request is resolved in: the corridors a host injected
/// ahead of the kernel's root space, and whether the root is in the chain at all.
///
/// A kernel resolves a request against
/// `⟨injected corridors (innermost first), root⟩`. Every sub-request an endpoint
/// issues inherits the chain, so what is true of the request is true of
/// everything it gives rise to. Two faces of that one mechanism:
///
/// - **Injection** — [`with_named`](Self::with_named) puts a space ahead of the
///   root, where it can **shadow** a root door for this request and all of its
///   sub-requests. This is how a host composes per-request context (a temporal
///   corridor pinning `urn:time:now`, say) without rebuilding its space tree.
///   Reachable only through [`Kernel::issue_in`](crate::Kernel::issue_in), i.e.
///   only by whoever holds the kernel: an injected corridor placed innermost can
///   stand in for anything, so injecting is authority.
/// - **Severing** — [`confined`](Self::confined) cuts the root off. Inside a
///   severed chain a resource outside it is
///   [`Unresolved`](crate::Error::Unresolved), never
///   [`Denied`](crate::Error::Denied): a denial is a decision that can be
///   misconfigured, an unresolvable identifier has nowhere to go. This is the
///   only face an endpoint can reach ([`Invocation::confine`](crate::Invocation::confine),
///   [`Confine`](crate::Confine)), and it is strictly narrowing.
///
/// [`empty`](Self::empty) — nothing injected, root present — is what every
/// [`Kernel::issue`](crate::Kernel::issue) resolves in, and it is the status quo:
/// its [`fingerprint`](Self::fingerprint) is `0`, so today's cache entries and
/// today's cache keys are untouched.
///
/// The chain is the resolution context **everywhere** the kernel answers a
/// question about resolution, not only on the issue path: selection
/// ([`Kernel::select_action_in`](crate::Kernel::select_action_in) and the
/// invocation forms) offers what the chain can resolve, the cache probe
/// ([`Kernel::is_cached_in`](crate::Kernel::is_cached_in)) answers for the
/// chain's entry, and a pipe stage can run in it
/// ([`Kernel::issue_with_incoming_in`](crate::Kernel::issue_with_incoming_in)).
/// A chain may also carry a **clock**, derived from a temporal corridor at
/// injection ([`with_named_at`](Self::with_named_at)), which
/// [`Invocation::now`](crate::Invocation::now) prefers — so pinning time pins
/// both the resolved `urn:time:now` and the clock an endpoint reads.
///
/// The kernel reserves `urn:kernel:*` ahead of the chain: no corridor can shadow
/// a kernel operation, and a severed chain still reaches them (capability-gated,
/// as always).
///
/// # A corridor's name is a claim
///
/// The representation cache keys on this chain's fingerprint, and the fingerprint
/// is computed over the corridors' **names**, not their contents or their
/// addresses. So `with_named(n, s)` asserts: *any corridor named `n` holds the
/// same doors as `s`.* Same name ⇒ same doors ⇒ same resource — exactly the
/// contract [`Resolved::canonical`] makes for a rewritten name. Name two
/// different corridors alike and one request is served the other's cached answer;
/// the flip side is what makes naming worth it: a corridor rebuilt per request
/// under the same name shares one cache entry across every request that names it.
/// (An [anonymous](Self::with) corridor shares with nothing but its own clones.)
///
/// ```
/// use std::sync::Arc;
/// use futures::executor::block_on;
/// use ikigai_core::{
///     Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType, Representation,
///     Request, Scope, Verb,
/// };
///
/// let pinned = || {
///     Arc::new(EndpointSpace::new().bind(
///         Exact::new("urn:time:now"),
///         FnEndpoint::new("pinned", |_| {
///             Ok(Representation::new(ReprType::new("text/plain"), b"18:00Z".to_vec()).cacheable())
///         }),
///     ))
/// };
/// let kernel = Kernel::new(Arc::new(EndpointSpace::new()));
/// let cap = Capability::root();
/// let now = || Request::new(Verb::Source, Iri::parse("urn:time:now").unwrap());
/// let name = || Iri::parse("urn:ctx:time:2026-09-25T18:00Z").unwrap();
///
/// // Two requests, two freshly built corridors, ONE name: one cache entry.
/// block_on(kernel.issue_in(now(), &cap, Scope::empty().with_named(name(), pinned()))).unwrap();
/// block_on(kernel.issue_in(now(), &cap, Scope::empty().with_named(name(), pinned()))).unwrap();
/// assert_eq!(kernel.cache_len(), 1);
///
/// // A different name is a different chain, so a different entry — and the
/// // empty chain never sees either: `urn:time:now` is not bound in the root.
/// let other = Iri::parse("urn:ctx:time:2026-09-26T09:00Z").unwrap();
/// block_on(kernel.issue_in(now(), &cap, Scope::empty().with_named(other, pinned()))).unwrap();
/// assert_eq!(kernel.cache_len(), 2);
/// assert!(block_on(kernel.issue(now(), &cap)).is_err());
/// ```
#[derive(Clone, Default)]
pub struct Scope {
    /// `None` IS the empty chain. The chain lives behind an `Arc` so that the
    /// scope every `issue` carries, clones into its invocation and hands to each
    /// sub-request is one word: the empty chain costs a null check, a non-empty
    /// one a refcount bump. Building a chain is cold; carrying it is the hot path.
    chain: Option<Arc<Chain>>,
}

/// A non-empty chain: what was injected, under what identity, and whether the
/// root is still on the end of it.
#[derive(Clone)]
struct Chain {
    /// The injected corridors, **outermost first** (the most recently injected is
    /// last, and is consulted first). Parallel to `identities`.
    injected: Vec<Arc<dyn Space>>,
    /// Each injected corridor's identity, in `injected`'s order.
    identities: Vec<CorridorIdentity>,
    /// `true` when the root has been cut off the chain.
    severed: bool,
    /// How many of `injected`'s leading (outermost) entries were placed by
    /// **confinement** ([`Scope::confined`]) rather than injected by a host. They sit
    /// where the root was, so they are consulted AFTER the level stack; a host's
    /// corridors are consulted before it. With no levels the two runs are adjacent
    /// and the order is exactly the one this chain had before levels existed. At most
    /// one: a confinement drops every earlier one.
    confined: usize,
    /// The **level stack** — the levels the endpoint that issued this request was
    /// found in, innermost first ([`Level`]). Empty for every chain a host builds;
    /// non-empty only in a resolved scope the kernel derived for an endpoint found
    /// inside a `Level` ([`Scope::descend`]). Consulted after the host's corridors
    /// and before the confined ones and the root.
    levels: LevelPath,
    /// The chain's fingerprint, computed once when the chain is built so reading
    /// it costs nothing on the issue path.
    fingerprint: u64,
    /// The chain's clock: the one a temporal corridor DERIVED at injection
    /// ([`Scope::with_named_at`]), read by [`Invocation::now`](crate::Invocation::now)
    /// ahead of the issuer's. Innermost wins; a corridor injected without one leaves
    /// it as it was; confinement keeps it. The clock itself is not fingerprinted (an
    /// `Arc<dyn Clock>` has no stable identity); the instant it read at injection is
    /// (`instant`, see `with_named_at`), and the kernel never reads it for validity.
    clock: Option<Arc<dyn Clock>>,
    /// The instant `clock` read when its corridor was injected, and **fingerprinted**
    /// (ledger #3869): a temporal corridor's identity is its name AND its instant, so
    /// two injections under one name at two instants are two contexts, never one cache
    /// entry. `None` exactly when `clock` is, so a chain without a clock hashes the
    /// bytes it hashed before.
    instant: Option<Time>,
    /// The name of the corridor that set `clock` and `instant` (ledger #4844): the
    /// innermost temporal corridor's, `None` exactly when `clock` is. Not fingerprinted
    /// itself (the corridor's identity already is); read by the leaf key, which keeps
    /// the temporal corridor and nothing else of the chain.
    temporal: Option<Iri>,
    /// Whether each injected corridor was marked as one that **crosses** a mount
    /// ([`Scope::with_crossing`], ledger #5659), parallel to `identities`. A confined
    /// corridor is never marked. Fingerprinted only when one is, so a chain with none
    /// hashes the bytes it hashed before.
    crosses: Vec<bool>,
}

/// What a corridor is fingerprinted by: the name its injector claimed for it, or
/// — with no name — a process-unique number, so it shares a cache entry with its
/// own clones and nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CorridorIdentity {
    Named(Iri),
    Anonymous(u64),
}

/// Source of anonymous corridor identities. A counter rather than the `Arc`'s
/// address because an address is reused once the corridor is dropped, while a
/// cache entry keyed on it lives on — a later, unrelated corridor at the same
/// address would be served the first one's answers.
static ANONYMOUS_CORRIDORS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The identity a corridor is injected under when an injector names it: the
/// injector's `name`, which must agree with the identity the space claims for
/// itself if it claims one. A disagreement is refused — see
/// [`Scope::with_named`] for why neither name may quietly win.
fn claim(name: Iri, space: &Arc<dyn Space>) -> CorridorIdentity {
    check_claim(&name, space);
    CorridorIdentity::Named(name)
}

/// Refuse a `name` for `space` that disagrees with the identity the space claims
/// for itself. Shared by every site that names a corridor — injection,
/// confinement, [`Confine::new`](crate::Confine::new).
pub(crate) fn check_claim(name: &Iri, space: &Arc<dyn Space>) {
    if let Some(own) = space.id() {
        assert!(
            own == *name,
            "a self-named space is injected under its own identity: the space claims \
             `{own}` and the injector named it `{name}` — inject it with `Scope::with` \
             or name it as it names itself",
        );
    }
}

impl Scope {
    /// The empty chain: nothing injected, root present. Its fingerprint is `0`.
    pub fn empty() -> Self {
        Scope::default()
    }

    /// Inject a corridor ahead of everything already injected (innermost), under
    /// the identity the space itself claims ([`Space::id`]) — or **anonymously**
    /// when it claims none. An anonymous corridor is fingerprinted by a fresh
    /// process-unique identity, so a request resolved through it shares a cache
    /// entry only with requests carrying a *clone* of this very scope — a corridor
    /// rebuilt per request never shares with the last one. Sound, and useless for
    /// the case injection exists for; name the space (`.named(iri)`) or use
    /// [`with_named`](Self::with_named).
    pub fn with(self, space: Arc<dyn Space>) -> Self {
        let identity = match space.id() {
            Some(id) => CorridorIdentity::Named(id),
            None => CorridorIdentity::Anonymous(
                ANONYMOUS_CORRIDORS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            ),
        };
        self.edit(|chain| {
            chain.injected.push(space);
            chain.identities.push(identity);
            chain.crosses.push(false);
        })
    }

    /// Inject a **named** corridor ahead of everything already injected
    /// (innermost). The name is the corridor's identity for the cache — see the
    /// type-level note on what naming claims.
    ///
    /// # A self-named space is not renamed here
    ///
    /// A space that claims its own identity ([`Space::id`], set by `.named(iri)`)
    /// is injected under that identity; `name` must agree with it, and a
    /// different `name` is **refused** — this method panics. The alternative
    /// readings are both the bug identity exists to close: taking the injector's
    /// name over the space's puts one set of doors under two names (two cache
    /// partitions for one corridor), and taking the space's over the injector's
    /// silently drops whatever the injector's name carried (a temporal corridor
    /// named for its instant, injected as one space named for its kind, would
    /// serve every instant one cached answer). An injector holding a self-named
    /// space uses [`with`](Self::with) and lets the space say who it is. Every
    /// space this crate shipped before 0.1.78 claims no id, so nothing existing
    /// reaches the refusal.
    ///
    /// ```should_panic
    /// use std::sync::Arc;
    /// use ikigai_core::{EndpointSpace, Iri, Scope};
    ///
    /// let space = Arc::new(EndpointSpace::new().named(Iri::parse("urn:example:space:a").unwrap()));
    /// // Refused: the space says `urn:example:space:a`, the injector says otherwise.
    /// let _ = Scope::empty().with_named(Iri::parse("urn:example:space:b").unwrap(), space);
    /// ```
    pub fn with_named(self, name: Iri, space: Arc<dyn Space>) -> Self {
        let identity = claim(name, &space);
        self.edit(|chain| {
            chain.injected.push(space);
            chain.identities.push(identity);
            chain.crosses.push(false);
        })
    }

    /// Inject a **named temporal corridor**: a corridor that binds the time name
    /// (`urn:time:now`, say) to one instant, AND the [`Clock`] derived from that
    /// instant, in one call — so an endpoint under it sees the same pinned time
    /// whether it *resolves* time or calls [`Invocation::now`](crate::Invocation::now).
    /// The two cannot be set independently: there is no way to put a clock on a
    /// chain except beside the corridor it is derived from (ledger #517).
    ///
    /// The corridor pins [knowledge time](https://github.com/ikigai-rs/ikigai-core/blob/main/docs/design/time.md#knowledge-time-and-subject-time),
    /// while the query selects subject time from the data.
    ///
    /// # The pairing is a claim the injector makes
    ///
    /// Core cannot verify that the corridor's time door answers the instant the
    /// clock reads — it would have to resolve the door to find out, and a corridor
    /// is any [`Space`]. So `with_named_at(n, s, c)` asserts, beside what
    /// [`with_named`](Self::with_named) already asserts about `n` and `s`: *the time
    /// `s` binds under `n` is the time `c` reads.* That is the same shape as a
    /// corridor's name being a claim.
    ///
    /// # The instant is part of the corridor's identity
    ///
    /// The clock reaches an answer's content only through a name that carries its
    /// instant (ledger #3869), and core checks that half rather than trusting it:
    /// `with_named_at` reads `c` once, at injection, and the
    /// [fingerprint](Self::fingerprint) hashes that instant beside `n`. So two
    /// injections under one name at two instants are two contexts with two cache
    /// entries, and the same name injected with and without a clock are two as well;
    /// an injector that names its corridors by their instant (`urn:ctx:time:<RFC
    /// 3339>`) shares entries exactly as before. The clock itself is not hashed (an
    /// `Arc<dyn Clock>` has no stable identity), so a clock that MOVES is identified
    /// by the instant it read at injection: two injections a millisecond apart do not
    /// share. A ticking clock also has a different fingerprint than a fixed clock
    /// pinned at the same instant. Pin time with a clock that does not move
    /// ([`FixedClock`](crate::FixedClock)) to let endpoints cache readings from it.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use ikigai_core::{EndpointSpace, FixedClock, Iri, Scope, Space};
    ///
    /// let doors: Arc<dyn Space> = Arc::new(EndpointSpace::new());
    /// let at = |millis| {
    ///     Scope::empty().with_named_at(
    ///         Iri::parse("urn:ctx:time:pinned").unwrap(),
    ///         Arc::clone(&doors),
    ///         Arc::new(FixedClock::at(millis)),
    ///     )
    /// };
    /// assert_eq!(at(1_000).fingerprint(), at(1_000).fingerprint());
    /// assert_ne!(at(1_000).fingerprint(), at(2_000).fingerprint());
    /// ```
    ///
    /// At most one clock per chain, and the **innermost** wins: a temporal corridor
    /// injected inside another replaces its clock, as its `urn:time:now` shadows the
    /// outer one's. A corridor injected without a clock leaves the chain's as it
    /// was, and [`confined`](Self::confined) keeps it — an endpoint cannot change
    /// the host's time any more than it can drop the host's corridors.
    ///
    /// The kernel keeps its **own** clock for validity: an [`Expiry::At`](crate::Expiry)
    /// deadline is judged against [`Kernel::with_clock`](crate::Kernel::with_clock),
    /// never against this one, so a pinned past cannot un-expire a live entry and a
    /// pinned future cannot expire a fresh one. What this clock changes is what an
    /// endpoint *computes*; what it never changes is what the cache *serves*.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     AsyncFnEndpoint, Capability, EndpointSpace, Exact, Expiry, FixedClock, FnEndpoint, Iri,
    ///     Kernel, ReprType, Representation, Request, Scope, Verb,
    /// };
    ///
    /// fn text(s: String) -> Representation {
    ///     Representation::new(ReprType::new("text/plain"), s.into_bytes())
    /// }
    /// // An endpoint that reads time BOTH ways, and is cacheable on its own account.
    /// let stamp = AsyncFnEndpoint::new("stamp", move |inv| {
    ///     Box::pin(async move {
    ///         let resolved = inv.source(&Iri::parse("urn:time:now").unwrap()).await?;
    ///         let clock = inv.now().map(|t| t.as_millis()).unwrap_or(0);
    ///         Ok(text(format!("{} {clock}", String::from_utf8_lossy(&resolved.bytes))).cacheable())
    ///     })
    /// });
    /// // The root's `urn:time:now` is live: the kernel's clock, uncacheable.
    /// let kernel = Kernel::new(Arc::new(
    ///     EndpointSpace::new()
    ///         .bind(
    ///             Exact::new("urn:time:now"),
    ///             FnEndpoint::new("now", |inv| Ok(text(inv.now().unwrap().as_millis().to_string()))),
    ///         )
    ///         .bind_arc(Exact::new("urn:stamp"), Arc::new(stamp)),
    /// ))
    /// .with_clock(Arc::new(FixedClock::at(2_000)));
    /// let cap = Capability::root();
    /// let stamp = || Request::new(Verb::Source, Iri::parse("urn:stamp").unwrap());
    ///
    /// // The corridor pins BOTH: the door it binds, and the clock derived from it.
    /// let at_six = || {
    ///     Scope::empty().with_named_at(
    ///         Iri::parse("urn:ctx:time:2026-09-25T18:00Z").unwrap(),
    ///         Arc::new(EndpointSpace::new().bind(
    ///             Exact::new("urn:time:now"),
    ///             FnEndpoint::new("six", |_| Ok(text("1000".into()).cacheable())),
    ///         )),
    ///         Arc::new(FixedClock::at(1_000)),
    ///     )
    /// };
    /// let live = block_on(kernel.issue(stamp(), &cap)).unwrap();
    /// let pinned = block_on(kernel.issue_in(stamp(), &cap, at_six())).unwrap();
    /// assert_eq!(live.bytes, b"2000 2000");
    /// assert_eq!(pinned.bytes, b"1000 1000");
    ///
    /// // Pinning the context turns an uncacheable "now" into an immutable "then".
    /// assert_eq!(live.expiry, Expiry::Always);
    /// assert_eq!(pinned.expiry, Expiry::Never);
    /// assert!(kernel.is_cached_in(&stamp(), &cap, &at_six()));
    /// ```
    ///
    /// A self-named space is injected under its own identity and `name` must agree
    /// with it, as for [`with_named`](Self::with_named).
    pub fn with_named_at(self, name: Iri, space: Arc<dyn Space>, clock: Arc<dyn Clock>) -> Self {
        let identity = claim(name.clone(), &space);
        self.edit(|chain| {
            chain.injected.push(space);
            chain.identities.push(identity);
            chain.crosses.push(false);
            chain.instant = Some(clock.now());
            chain.clock = Some(clock);
            chain.temporal = Some(name);
        })
    }

    /// Inject a **named corridor that crosses** (ledger #5659): exactly
    /// [`with_named`](Self::with_named), and marked, so an endpoint reads its name
    /// through [`Invocation::crossing_contexts`](crate::Invocation::crossing_contexts)
    /// (a mount sends those names to its peer, which resolves under its own definitions
    /// of them). The name is all that is readable: never the space, and never the name of
    /// a corridor injected unmarked.
    ///
    /// An answer computed in a chain with a marked corridor **depends on that corridor's
    /// definition**, whether or not the corridor bound the name: it hangs from the
    /// thread named for the corridor, so [`Kernel::cut`](crate::Kernel::cut) of that name
    /// drops it, the answer the root gave through the corridor included. Marking is part
    /// of the chain's identity (the same corridors with and without the mark are two
    /// chains); a chain with no marked corridor keys exactly as it did before marking
    /// existed.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use ikigai_core::{EndpointSpace, Iri, Scope};
    ///
    /// let ctx = |name: &str| Iri::parse(name).unwrap();
    /// let space = || Arc::new(EndpointSpace::new());
    /// let scope = Scope::empty()
    ///     .with_crossing(ctx("urn:ctx:tenant:7"), space())
    ///     .with_named(ctx("urn:ctx:local"), space())
    ///     .with_crossing(ctx("urn:ctx:locale:en"), space());
    /// // Stacking order, outermost first; the unmarked corridor is not among them.
    /// let names: Vec<_> = scope.crossing().map(Iri::as_str).collect();
    /// assert_eq!(names, ["urn:ctx:tenant:7", "urn:ctx:locale:en"]);
    /// ```
    pub fn with_crossing(self, name: Iri, space: Arc<dyn Space>) -> Self {
        let identity = claim(name, &space);
        self.edit(|chain| {
            chain.injected.push(space);
            chain.identities.push(identity);
            chain.crosses.push(true);
        })
    }

    /// The names of the corridors marked as crossing ([`with_crossing`](Self::with_crossing)),
    /// in stacking order: **outermost first**, the order they were injected and stacked
    /// (the reverse of the order they are consulted). Empty for a chain with none. Names
    /// only: no space and no unmarked corridor is reachable through it.
    pub fn crossing(&self) -> impl Iterator<Item = &Iri> + '_ {
        let chain = self.chain.as_deref();
        chain
            .into_iter()
            .flat_map(|chain| chain.identities.iter().zip(&chain.crosses))
            .filter_map(|(identity, &crosses)| match identity {
                CorridorIdentity::Named(name) if crosses => Some(name),
                _ => None,
            })
    }

    /// The chain's clock — the one its innermost temporal corridor derived
    /// ([`with_named_at`](Self::with_named_at)) — or `None` when no corridor in it
    /// pinned time. Read by [`Invocation::now`](crate::Invocation::now) ahead of
    /// the issuer's clock; never by the kernel for validity.
    pub fn clock(&self) -> Option<&Arc<dyn Clock>> {
        self.chain.as_ref().and_then(|chain| chain.clock.as_ref())
    }

    /// The chain's "now", per its [clock](Self::clock); `None` when it has none. It reads
    /// the clock again on every call, so under a clock that ticks it moves on from the
    /// instant the corridor read at injection, the one the [fingerprint](Self::fingerprint)
    /// hashes. An answer cached under this chain computes from that instant,
    /// [`Invocation::pinned_now`](crate::Invocation::pinned_now), not from this (ledger #4551).
    pub fn now(&self) -> Option<Time> {
        self.clock().map(|clock| clock.now())
    }

    /// The instant the chain's innermost temporal corridor read when it was injected
    /// ([`with_named_at`](Self::with_named_at)), the one the
    /// [fingerprint](Self::fingerprint) hashes; `None` exactly when [`clock`](Self::clock)
    /// is. Read by [`Invocation::pinned_now`](crate::Invocation::pinned_now).
    pub(crate) fn instant(&self) -> Option<Time> {
        self.chain.as_ref().and_then(|chain| chain.instant)
    }

    /// The innermost temporal corridor as the leaf key keeps it (ledger #4844): its name,
    /// the instant its clock read at injection, and whether that clock is fixed; `None`
    /// for a live chain. Exactly the part of the chain an endpoint can read without a
    /// sub-request ([`Invocation::clock_pinned`](crate::Invocation::clock_pinned),
    /// [`Invocation::pinned_now`](crate::Invocation::pinned_now)).
    pub(crate) fn temporal(&self) -> Option<(&Iri, Time, bool)> {
        let chain = self.chain.as_ref()?;
        let fixed = chain.clock.as_ref().is_some_and(|clock| clock.is_fixed());
        Some((chain.temporal.as_ref()?, chain.instant?, fixed))
    }

    /// **Stack** `inner` onto this chain: every corridor `inner` injected is pushed
    /// innermost, in `inner`'s order and under `inner`'s identities, so the result is
    /// the chain you would have built by applying to `self` the steps that built
    /// `inner`. Two injectors compose — a host holding one chain (a game, a person's
    /// overrides) and a line or a caller holding another (a temporal corridor) — and
    /// neither has to know how the other's was built (ledger #582).
    ///
    /// One corridor at a time needs nothing new: [`with`](Self::with),
    /// [`with_named`](Self::with_named) and [`with_named_at`](Self::with_named_at)
    /// already push innermost onto a chain that is not empty. What they cannot do is
    /// take a corridor out of a [`Scope`] someone else built — a chain does not hand out
    /// its spaces or the names they were injected under, and an anonymous corridor
    /// re-injected with [`with`](Self::with) would be a NEW identity, so a chain
    /// rebuilt from its parts would fingerprint differently from the original. `stack`
    /// carries the identities across, so it is faithful where a rebuild cannot be.
    ///
    /// What carries across, exactly as the replay would leave it:
    /// - **corridors and names** — `inner`'s injected corridors go innermost, ahead of
    ///   everything `self` injected, so an `inner` corridor shadows a `self` corridor
    ///   binding the same name (innermost wins, as for any push);
    /// - **the clock** — `inner`'s, when it has one (it is the innermost temporal
    ///   corridor), else `self`'s;
    /// - **severed-ness** — severed if either is: cutting the root is not undone by
    ///   stacking onto a chain that still has one;
    /// - **confinement** — `inner`'s confined corridor replaces `self`'s, where the
    ///   root was, and, as [`confined`](Self::confined) does, drops `self`'s earlier
    ///   confinements, severs the chain and leaves `self`'s level stack behind;
    /// - **the level stack** — `self`'s, unchanged, unless `inner` carries one (only
    ///   a resolved scope the kernel derived for an endpoint inside a [`Level`] does,
    ///   never a chain a host builds), which replaces it as the kernel's descent
    ///   would.
    ///
    /// The [fingerprint](Self::fingerprint) is recomputed over the whole result: two
    /// orders of the same two chains are two different chains, and a chain built by
    /// stacking is equal — fingerprint, rendering, walk and clock — to the one built
    /// with the same pushes at once. Stacking the empty chain (either side) changes
    /// nothing.
    ///
    /// # Authority is unchanged
    ///
    /// A `Scope` is inert: it does nothing until a request is issued in it, and the
    /// only ways to do that are [`Kernel::issue_in`](crate::Kernel::issue_in) and its
    /// siblings, which need the `Kernel` — whoever holds that is the host. `stack`
    /// builds a chain exactly as `with_named` does, so it grants nothing `with_named`
    /// did not. An endpoint can call it (it can already call `with_named`), but it
    /// cannot issue in the result: its invocation carries the chain it was given, and
    /// the only chain-changing operation it reaches is
    /// [`Invocation::confine`](crate::Invocation::confine), which only narrows.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     Capability, EndpointSpace, Exact, FixedClock, FnEndpoint, Iri, Kernel, ReprType,
    ///     Representation, Request, Scope, Verb,
    /// };
    ///
    /// let door = |name: &'static str, body: &'static str| {
    ///     Arc::new(EndpointSpace::new().bind(
    ///         Exact::new(name),
    ///         FnEndpoint::new(body, move |_| {
    ///             Ok(Representation::new(ReprType::new("text/plain"), body.as_bytes().to_vec())
    ///                 .cacheable())
    ///         }),
    ///     ))
    /// };
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new()));
    /// let get = |target: &str, scope: Scope| {
    ///     let request = Request::new(Verb::Source, Iri::parse(target).unwrap());
    ///     block_on(kernel.issue_in(request, &Capability::root(), scope)).unwrap().bytes
    /// };
    ///
    /// // The host's chain: one game.
    /// let game = Scope::empty().with_named(
    ///     Iri::parse("urn:ctx:game:7").unwrap(),
    ///     door("urn:game:board", "x-o-x"),
    /// );
    /// // A line's chain, built by someone who never saw the game: one instant.
    /// let as_of = Scope::empty().with_named_at(
    ///     Iri::parse("urn:ctx:time:2026-09-25T18:00Z").unwrap(),
    ///     door("urn:time:now", "18:00"),
    ///     Arc::new(FixedClock::at(1_000)),
    /// );
    ///
    /// // Stacked, both hold: the game's board AND the pinned instant, and the clock.
    /// let both = game.clone().stack(&as_of);
    /// assert_eq!(get("urn:game:board", both.clone()), b"x-o-x");
    /// assert_eq!(get("urn:time:now", both.clone()), b"18:00");
    /// assert_eq!(both.now().map(|t| t.as_millis()), Some(1_000));
    /// assert_eq!(
    ///     both.to_string(),
    ///     "urn:ctx:time:2026-09-25T18:00Z urn:ctx:game:7 root",
    /// );
    /// ```
    pub fn stack(self, inner: &Scope) -> Self {
        let Some(other) = inner.chain.as_ref() else {
            return self;
        };
        let (behind, host) = other.injected.split_at(other.confined);
        let (behind_ids, host_ids) = other.identities.split_at(other.confined);
        let (behind_crosses, host_crosses) = other.crosses.split_at(other.confined);
        self.edit(|chain| {
            // The host's pushes append after `self`'s injected corridors (the
            // confined prefix is untouched by a push).
            chain.injected.extend(host.iter().cloned());
            chain.identities.extend(host_ids.iter().cloned());
            chain.crosses.extend(host_crosses.iter().copied());
            // `inner`'s confinement replaces `self`'s, as `confined` replayed would:
            // it drops every earlier confined corridor and goes behind the host's.
            if !behind.is_empty() {
                chain
                    .injected
                    .splice(0..chain.confined, behind.iter().cloned());
                chain
                    .identities
                    .splice(0..chain.confined, behind_ids.iter().cloned());
                chain
                    .crosses
                    .splice(0..chain.confined, behind_crosses.iter().copied());
                chain.confined = behind.len();
                chain.levels = LevelPath::default();
            }
            if !other.levels.is_empty() {
                chain.levels = other.levels.clone();
            }
            if other.severed {
                chain.severed = true;
            }
            if let Some(clock) = &other.clock {
                chain.clock = Some(Arc::clone(clock));
                chain.instant = other.instant;
                chain.temporal = other.temporal.clone();
            }
        })
    }

    /// Cut the root off the chain: a request resolved in the result reaches only
    /// the injected corridors, and anything else is
    /// [`Unresolved`](crate::Error::Unresolved). Idempotent.
    pub fn sever(self) -> Self {
        self.edit(|chain| chain.severed = true)
    }

    /// The chain an endpoint runs in once confined to `space`: the corridors the host
    /// injected, then `space` **behind** them — where the root used to be — and no
    /// root. Earlier confinements are dropped, host corridors kept: a confinement
    /// inside a confinement is a fresh one, and cannot reach the outer confined
    /// corridor or be shadowed by it. The one chain-changing operation an endpoint can reach
    /// ([`Invocation::confine`](crate::Invocation::confine)), and its placement
    /// is the whole authority argument: a confining endpoint can only ever put a
    /// space where the root was and cut the root off. It cannot get ahead of a
    /// corridor the host injected, so it can never shadow one; and the root's
    /// doors are exactly what confinement exists to remove. Relative to the chain
    /// it started in, nothing resolves differently except what the root would
    /// have answered — or an earlier confinement's corridor, which dropping only
    /// removes.
    ///
    /// A self-named `space` is the corridor under its own identity and `name` must
    /// agree with it, as for [`with_named`](Self::with_named).
    ///
    /// # Confinement leaves the level stack behind
    ///
    /// An endpoint found inside a [`Level`] runs in a chain that consults its level,
    /// then each enclosing level, then the root ([`Level`] says why). The
    /// levels are part of the ARRANGEMENT — the side of the chain the root stands
    /// on — so confining cuts them off with the root: the confined chain is the
    /// host's corridors, then `space`, and nothing else, exactly the chain a
    /// confinement built before levels existed. "Confine to my own level" (a
    /// module sandbox in one call) is a different operation and is not built.
    pub fn confined(self, name: Iri, space: Arc<dyn Space>) -> Self {
        let identity = claim(name, &space);
        self.edit(|chain| {
            // Earlier confinements are dropped: a trapdoor inside a trapdoor is a
            // fresh one, behind the host's corridors only (ledger #3825).
            chain
                .injected
                .splice(0..chain.confined, std::iter::once(space));
            chain
                .identities
                .splice(0..chain.confined, std::iter::once(identity));
            chain
                .crosses
                .splice(0..chain.confined, std::iter::once(false));
            chain.confined = 1;
            chain.levels = LevelPath::default();
            chain.severed = true;
        })
    }

    /// The **resolved scope** an endpoint runs in once found along `path` — the
    /// levels it was found in, innermost first ([`Resolved::levels`]): this chain's
    /// host corridors, unchanged and whole; then `path`; then the confined
    /// corridors and the root, as they were. Only the level stack changes on the
    /// way down; everything a host or a confinement put on the chain is kept.
    /// Consecutive copies of the same level form one scope frame.
    ///
    /// An endpoint found outside every level gets this chain with its level stack
    /// emptied — for a chain a host built, which has none, that is this very chain,
    /// returned without an allocation. That is the backward-compatibility property:
    /// a kernel with no `Level` in it hands every endpoint exactly the chain it
    /// handed it before levels existed.
    pub(crate) fn descend(&self, mut path: LevelPath) -> Scope {
        // A self-delegating rewrite can report the same level twice. An
        // endpoint can only issue into its scope, and repeating a level does
        // not change the bindings those requests find. Normalize the scope
        // before fingerprinting so chain introspection agrees with the key.
        // The original found path on Resolved remains available for tracing.
        path.0
            .dedup_by(|a, b| Arc::ptr_eq(&a.core, &b.core) && a.outside.same_as(&b.outside));
        let current = self.chain.as_ref().map(|chain| &chain.levels);
        if current.map_or(path.is_empty(), |levels| levels.same_as(&path)) {
            return self.clone();
        }
        self.clone().edit(|chain| chain.levels = path)
    }

    /// This chain descended into `levels` (innermost first), for a test that needs a
    /// chain with a level stack without a resolution to derive it (ledger #4984).
    #[cfg(test)]
    pub(crate) fn descend_into(&self, levels: &[&Level]) -> Scope {
        self.descend(LevelPath(
            levels
                .iter()
                .map(|level| LevelFrame::new(Arc::clone(&level.core)))
                .collect(),
        ))
    }

    /// The level stack this chain consults after the host's corridors — the levels
    /// the endpoint issuing a request in this chain was found in, innermost first.
    /// Empty for every chain a host builds ([`Scope::empty`], injection,
    /// confinement); non-empty only in the resolved scope the kernel derives for an
    /// endpoint inside a [`Level`].
    ///
    /// Crate-private (ledger #3866): the level stack is part of the scope an endpoint
    /// runs in, and an endpoint uses its scope only by issuing requests into it (see
    /// `Invocation::scope`). A test reads it through `ikigai_core::testkit::levels`.
    #[cfg_attr(not(feature = "testkit"), allow(dead_code))] // read by the testkit door only
    pub(crate) fn levels(&self) -> &LevelPath {
        static NONE: LevelPath = LevelPath(Vec::new());
        self.chain.as_ref().map_or(&NONE, |chain| &chain.levels)
    }

    /// Apply a builder step: unshare (or start) the chain, edit it, refingerprint.
    fn edit(self, step: impl FnOnce(&mut Chain)) -> Self {
        let mut chain = match self.chain {
            None => Chain {
                injected: Vec::new(),
                identities: Vec::new(),
                severed: false,
                confined: 0,
                levels: LevelPath::default(),
                fingerprint: 0,
                clock: None,
                instant: None,
                temporal: None,
                crosses: Vec::new(),
            },
            Some(shared) => Arc::try_unwrap(shared).unwrap_or_else(|shared| (*shared).clone()),
        };
        step(&mut chain);
        // A step that leaves nothing on the chain (a descent to the root from a
        // level, in a chain no host touched) yields the null handle, so the empty
        // chain keeps its one-null-check fast path however it was reached.
        if chain.is_empty() {
            return Scope::empty();
        }
        chain.refingerprint();
        Scope {
            chain: Some(Arc::new(chain)),
        }
    }

    /// The injected corridors, outermost first (the most recently injected is
    /// last, and is consulted first).
    ///
    /// Crate-private (ledger #3866). These are LIVE spaces: whoever holds one can
    /// resolve in it and invoke what it finds outside the kernel, past the capability
    /// floor the kernel checks on the corridor door that answers (the scope-hypothesis
    /// audit's B3). The kernel consults them; nothing else may. A test reads them
    /// through `ikigai_core::testkit::spaces`. From outside the crate:
    ///
    /// ```compile_fail,E0624
    /// use std::sync::Arc;
    /// use ikigai_core::{EndpointSpace, Iri, Scope};
    ///
    /// let scope = Scope::empty()
    ///     .with_named(Iri::parse("urn:ctx:c").unwrap(), Arc::new(EndpointSpace::new()));
    /// let _ = scope.spaces(); // E0624: the corridors are the kernel's to consult
    /// ```
    #[cfg_attr(not(feature = "testkit"), allow(dead_code))] // read by the testkit door only
    pub(crate) fn spaces(&self) -> &[Arc<dyn Space>] {
        self.chain.as_ref().map_or(&[], |chain| &chain.injected)
    }

    /// Whether the root has been cut off the chain.
    pub fn is_severed(&self) -> bool {
        self.chain.as_ref().is_some_and(|chain| chain.severed)
    }

    /// Whether this is the empty chain — nothing injected, root present — the
    /// one every plain [`Kernel::issue`](crate::Kernel::issue) resolves in.
    pub fn is_empty(&self) -> bool {
        match self.chain.as_ref() {
            None => true,
            Some(chain) => chain.is_empty(),
        }
    }

    /// The chain's fingerprint: the dimension the representation cache keys on
    /// beside the request id and the capability. `0` for the empty chain, so a
    /// [`CacheKey`](crate::CacheKey) built without a scope is the empty chain's
    /// key. Otherwise BLAKE3 over whether the root is present and each corridor's
    /// identity in chain order — the **whole** chain, not the corridors actually
    /// consulted, which is sound and over-partitioned (two chains differing only
    /// in a corridor neither request touched do not share). Consecutive copies
    /// of the same level contribute just once.
    pub fn fingerprint(&self) -> u64 {
        self.chain.as_ref().map_or(0, |chain| chain.fingerprint)
    }

    /// Every space the chain consults, in the order it consults them: each
    /// injected corridor innermost first, then `root` unless the chain is severed.
    /// **The one walk** — resolution ([`resolve_in`](Self::resolve_in)) and
    /// selection ([`view`](Self::view)) both take their order from here, so what
    /// the manifold offers inside a chain is what resolution in that chain reaches.
    ///
    /// With a level stack the walk is: the host's corridors innermost first, then
    /// each level innermost first (its enclosed space — the level's own doors,
    /// without the guard it was entered through), then the confined corridors,
    /// then the root. With none it is exactly the walk it was before levels.
    pub(crate) fn consulted<'a>(
        &'a self,
        root: &'a Arc<dyn Space>,
    ) -> impl Iterator<Item = &'a Arc<dyn Space>> + 'a {
        let (behind, host, levels, severed) = match self.chain.as_ref() {
            None => (&[][..], &[][..], &[][..], false),
            Some(chain) => {
                let (behind, host) = chain.injected.split_at(chain.confined);
                (behind, host, chain.levels.0.as_slice(), chain.severed)
            }
        };
        host.iter()
            .rev()
            .chain(levels.iter().map(|level| &level.inner))
            .chain(behind.iter().rev())
            .chain((!severed).then_some(root))
    }

    /// Resolve `request` against the chain: the first hit along
    /// [`consulted`](Self::consulted), else a miss. A hit from a **named**
    /// corridor whose space did not name an answerer itself is reported as
    /// answered by the corridor ([`Resolved::answered_by`]): the corridor's name
    /// is its identity in this chain, and it is what a cache keyed on the
    /// corridors actually consulted would key on.
    ///
    /// A hit from the level stack is a hit INSIDE that level: its found path
    /// ([`Resolved::levels`]) is whatever the level's own space reported (levels
    /// nested inside it), then the level that answered and every level outward of
    /// it — so the endpoint it found runs from its own level outward, as one found
    /// from the root through the same levels would.
    ///
    /// **Sealed names** ([`Level::sealing`], [`Kernel::with_sealed`](crate::Kernel::with_sealed))
    /// take the same walk with the levels that do not own them left out: the host's
    /// corridors (host authority), then only the owning level's frame, then the
    /// root — never a confined corridor, which is an endpoint's choice, not the
    /// host's. A hit from a frame or the root is then checked against `seals` for
    /// what the topology could not show; a breach is the error, never a skip.
    pub(crate) fn resolve_in(
        &self,
        request: &Request,
        root: &Arc<dyn Space>,
        seals: &Seals,
    ) -> std::result::Result<Resolution, SealBreach> {
        self.resolve_observed(request, root, seals, |_, _| {})
    }

    /// [`resolve_in`](Self::resolve_in), and whether the hit came from somewhere an
    /// ENDPOINT chose rather than the host (ledger #3769): such an endpoint gets no host
    /// grant, whatever its name, so a module cannot bind a name under another module's
    /// granted prefix in a corridor of its own and borrow that grant.
    ///
    /// In a chain with a confinement on it, that is **every member but the host's
    /// injected corridors**: the confined corridor itself, and also the level stack. A
    /// confinement empties the level stack ([`confined`](Self::confined)), so every level
    /// on such a chain was entered after it, and a level entered through the endpoint's
    /// own corridor is that endpoint's choice too (hub review of PR 333, round 2: a level
    /// inside a module's corridor was counted as the host's). The stack does not record
    /// which member each level was entered from, so the rule fails closed: a level
    /// entered from a host corridor of a confined chain gets no grant either. With no
    /// confinement on the chain, the levels are the host's tree and the root is the root.
    ///
    /// The third value is the position, in [`consulted`](Self::consulted) order, of the
    /// member that answered (`None` on a miss): what the consulted-prefix shadow
    /// (ledger #4984, `crate::prefix`) records as the request's own `R`. The fourth is
    /// the positions the walk passed by without asking (a sealed name the member's frame
    /// does not own), in walk order: empty, and so unallocated, unless a seal skipped one.
    /// The members the walk ENTERED are the positions before the hit less these (ledger
    /// #4991, the trace's `entered` note).
    #[allow(clippy::type_complexity)] // four facts of one walk, read at one call site
    pub(crate) fn resolve_noting_confined(
        &self,
        request: &Request,
        root: &Arc<dyn Space>,
        seals: &Seals,
    ) -> (
        std::result::Result<Resolution, SealBreach>,
        bool,
        Option<usize>,
        Vec<usize>,
    ) {
        // The first position in `consulted` order that is not the host's, on a chain
        // with a confinement; `None` when every member is the host's.
        let endpoint_chosen_from = self
            .chain
            .as_ref()
            .and_then(|chain| (chain.confined > 0).then(|| chain.injected.len() - chain.confined));
        let mut hit_at = None;
        let mut skipped = Vec::new();
        let resolution =
            self.resolve_observed(request, root, seals, |at, consulted| match consulted {
                Consulted::Hit => hit_at = Some(at),
                Consulted::Skipped => skipped.push(at),
                Consulted::Miss => {}
            });
        let chosen = match (endpoint_chosen_from, hit_at) {
            (Some(from), Some(at)) => at >= from,
            _ => false,
        };
        (resolution, chosen, hit_at, skipped)
    }

    /// Every member of the chain by the identity it has in the chain, in
    /// [`consulted`](Self::consulted) order (ledger #4984): what a sub-request's
    /// consulted prefix is re-based by. Two members are the same member exactly when
    /// their ids are equal; a corridor's id is its claimed identity and whether the
    /// host put it there or a confinement did, a level's is its name, the root is the
    /// root.
    pub(crate) fn member_ids(&self) -> Vec<MemberId> {
        let mut ids = Vec::new();
        if let Some(chain) = self.chain.as_ref() {
            let (behind, host) = chain.identities.split_at(chain.confined);
            ids.extend(host.iter().rev().cloned().map(MemberId::Host));
            ids.extend(
                chain
                    .levels
                    .0
                    .iter()
                    .map(|level| MemberId::Level(level.name.clone())),
            );
            ids.extend(behind.iter().rev().cloned().map(MemberId::Confined));
        }
        if !self.is_severed() {
            ids.push(MemberId::Root);
        }
        ids
    }

    /// How many members the chain consults when nothing answers: its length in
    /// [`consulted`](Self::consulted) order, the root counted when it is present.
    pub(crate) fn member_count(&self) -> usize {
        match self.chain.as_ref() {
            None => 1,
            Some(chain) => {
                chain.injected.len() + chain.levels.0.len() + usize::from(!chain.severed)
            }
        }
    }

    /// The fingerprint of the chain's first `r` members in
    /// [`consulted`](Self::consulted) order (ledger #4984): what a key on the consulted
    /// prefix would hold where today's key holds the whole chain's
    /// [`fingerprint`](Self::fingerprint). Each member is hashed by its [`MemberId`],
    /// kind included, so a host's corridor and a confined one under one name differ.
    /// The chain's pinned instant is hashed whenever the chain has one, wherever its
    /// corridor sits: a run reads the clock without resolving anything, so the prefix
    /// keeps what the whole key keeps of time. Never equal to a whole chain's
    /// fingerprint by construction (its own derive-key context), and only ever compared
    /// with other prefix fingerprints.
    ///
    /// With `grants` (the kernel declared host grants), whether the chain carries a
    /// confinement is hashed too, wherever the confined corridor sits: it decides
    /// whether an endpoint answering from a level or the root runs with the host's
    /// grant ([`resolve_noting_confined`](Self::resolve_noting_confined)), for this
    /// request and for every sub-request its resolved scope inherits the confinement
    /// in, so it is a fact the answer reads even when the confined corridor lies beyond
    /// `r` (ledger #4984, review of PR 451).
    pub(crate) fn prefix_fingerprint(&self, r: usize, grants: bool) -> u64 {
        let mut hasher = blake3::Hasher::new_derive_key("ikigai.consulted-prefix.v0");
        // A level's narrowing (ledger #5674, third round), as the whole key holds it: after
        // each level's name, its lists, only when a level in the prefix has one, announced
        // by a tag no member begins with, so a prefix with no `Narrow` hashes as before.
        let levels = self
            .chain
            .as_ref()
            .map(|chain| &chain.levels.0[..])
            .unwrap_or(&[]);
        let host = self
            .chain
            .as_ref()
            .map_or(0, |chain| chain.identities.len() - chain.confined);
        let in_prefix = levels.iter().take(r.saturating_sub(host));
        let narrowed = in_prefix.clone().any(|level| !level.outside.is_empty());
        if narrowed {
            crate::hashing::feed_u8(&mut hasher, 9);
        }
        let mut frames = in_prefix;
        for id in self.member_ids().iter().take(r) {
            id.feed(&mut hasher);
            if narrowed && matches!(id, MemberId::Level(_)) {
                if let Some(frame) = frames.next() {
                    frame.outside.feed(&mut hasher);
                }
            }
        }
        if grants {
            let confined = self.chain.as_ref().is_some_and(|chain| chain.confined > 0);
            crate::hashing::feed_u8(&mut hasher, 6);
            crate::hashing::feed_u8(&mut hasher, u8::from(confined));
        }
        if let Some(chain) = self.chain.as_ref() {
            if let Some(instant) = chain.instant {
                let tag = if chain.clock.as_ref().is_some_and(|clock| clock.is_fixed()) {
                    4
                } else {
                    5
                };
                crate::hashing::feed_u8(&mut hasher, tag);
                hasher.update(&instant.as_millis().to_le_bytes());
            }
        }
        // The names of the corridors marked as crossing (ledger #5659), in stacking order,
        // whenever there is one, wherever it sits: an endpoint reads them without resolving
        // anything, as it reads the clock, so the prefix keeps them as the whole key does.
        // Only when there is one, so a chain with none hashes the bytes it hashed before.
        let mut crossing = self.crossing().peekable();
        if crossing.peek().is_some() {
            crate::hashing::feed_u8(&mut hasher, 7);
            for name in crossing {
                crate::hashing::feed_str(&mut hasher, name.as_str());
            }
        }
        let digest = hasher.finalize();
        u64::from_le_bytes(digest.as_bytes()[..8].try_into().expect("8 bytes"))
    }

    /// [`resolve_in`](Self::resolve_in), telling `observe` what the walk did with
    /// each member it reached: its position in [`consulted`](Self::consulted) order
    /// and whether it hit, missed, or was skipped (a sealed name the member's frame
    /// does not own). **One walk, two readers**: resolution passes an observer that
    /// does nothing — monomorphized away, so the hot path is the walk it always was —
    /// and `urn:kernel:explain` passes one that records, so a dry run reports the
    /// walk resolution actually takes rather than a second copy of it that could
    /// drift. A member the walk never reached (anything after the first hit, or a
    /// confined corridor a sealed name passes by) is never reported.
    #[inline]
    pub(crate) fn resolve_observed(
        &self,
        request: &Request,
        root: &Arc<dyn Space>,
        seals: &Seals,
        mut observe: impl FnMut(usize, Consulted),
    ) -> std::result::Result<Resolution, SealBreach> {
        // The empty chain is the hot path — every plain `issue` — and is one null
        // check straight to the root; the walk below is the general case.
        let Some(chain) = self.chain.as_ref() else {
            let resolution = root.resolve(request, self);
            observe(0, Consulted::of(&resolution));
            return admit(resolution, request, seals);
        };
        let sealed = if seals.is_trivial() {
            None
        } else {
            seals.owner_of(request.target.as_str())
        };
        let (behind, host) = chain.injected.split_at(chain.confined);
        let (behind_ids, host_ids) = chain.identities.split_at(chain.confined);
        if let Some(hit) = self.corridor_hit(request, host, host_ids, 0, &mut observe) {
            return Ok(hit);
        }
        let after_host = host.len();
        for (at, level) in chain.levels.0.iter().enumerate() {
            if sealed.is_some_and(|owner| !seals.frame_admits(owner, level)) {
                observe(after_host + at, Consulted::Skipped);
                continue;
            }
            let resolution = level.inner.resolve(request, self);
            observe(after_host + at, Consulted::of(&resolution));
            if let Resolution::Hit(mut resolved) = resolution {
                if resolved.answered_by.is_none() {
                    resolved.answered_by = Some(level.name.clone());
                }
                // Found in the level's own space, so under every `Narrow` the level
                // itself was found under (ledger #5674), as the asking endpoint was.
                resolved.narrowed_by(&level.outside);
                resolved
                    .levels
                    .0
                    .extend(chain.levels.0[at..].iter().cloned());
                return admit(Resolution::Hit(resolved), request, seals);
            }
        }
        let after_levels = after_host + chain.levels.0.len();
        if sealed.is_none() {
            if let Some(hit) =
                self.corridor_hit(request, behind, behind_ids, after_levels, &mut observe)
            {
                return Ok(hit);
            }
        } else {
            for at in 0..behind.len() {
                observe(after_levels + at, Consulted::Skipped);
            }
        }
        if chain.severed {
            return Ok(Resolution::Miss);
        }
        let resolution = root.resolve(request, self);
        observe(after_levels + behind.len(), Consulted::of(&resolution));
        admit(resolution, request, seals)
    }

    /// The first hit among `spaces` (outermost first, so walked in reverse), a
    /// named corridor filling [`Resolved::answered_by`] when its space named none.
    /// Corridors answer sealed names too — this is only ever called for the host's
    /// injected ones, or for confined ones when the name is not sealed. `offset` is
    /// the position in [`consulted`](Self::consulted) order of the innermost of them.
    fn corridor_hit(
        &self,
        request: &Request,
        spaces: &[Arc<dyn Space>],
        identities: &[CorridorIdentity],
        offset: usize,
        observe: &mut impl FnMut(usize, Consulted),
    ) -> Option<Resolution> {
        for (at, (space, identity)) in spaces.iter().zip(identities).rev().enumerate() {
            let resolution = space.resolve(request, self);
            observe(offset + at, Consulted::of(&resolution));
            if let Resolution::Hit(resolved) = resolution {
                return Some(Resolution::Hit(match identity {
                    CorridorIdentity::Named(name) => resolved.with_answered_by(name.clone()),
                    CorridorIdentity::Anonymous(_) => resolved,
                }));
            }
        }
        None
    }

    /// Every member of the chain, in [`consulted`](Self::consulted) order, with the
    /// name a reader knows it by — a named corridor's name, `_:{n}` for an anonymous
    /// one (as the chain's [`Display`](std::fmt::Display) writes it), `@{name}` for a
    /// level, `root` for the root — and the identity it claims in the chain's
    /// topology (its own [`Space::id`], else the name it was injected under). The
    /// positions are the ones [`resolve_observed`](Self::resolve_observed) reports
    /// and the `{chain}:layer:{n}` cells of [`topology`](Self::topology) (one-based
    /// there), so the three line up; `chain_members_follow_the_consulted_order` pins it.
    pub(crate) fn members(&self, root: &Arc<dyn Space>) -> Vec<ChainMember> {
        let mut members = Vec::new();
        let corridor = |space: &Arc<dyn Space>, identity: &CorridorIdentity| {
            let (label, named) = match identity {
                CorridorIdentity::Named(name) => (name.as_str().to_string(), Some(name.clone())),
                CorridorIdentity::Anonymous(id) => (format!("_:{id}"), None),
            };
            ChainMember {
                space: Arc::clone(space),
                label,
                id: space.id().or(named),
            }
        };
        if let Some(chain) = self.chain.as_ref() {
            let (behind, host) = chain.injected.split_at(chain.confined);
            let (behind_ids, host_ids) = chain.identities.split_at(chain.confined);
            for (space, identity) in host.iter().zip(host_ids).rev() {
                members.push(corridor(space, identity));
            }
            for level in &chain.levels.0 {
                members.push(ChainMember {
                    space: Arc::clone(&level.inner),
                    label: format!("@{}", level.name.as_str()),
                    id: Some(level.name.clone()),
                });
            }
            for (space, identity) in behind.iter().zip(behind_ids).rev() {
                members.push(corridor(space, identity));
            }
        }
        if !self.is_severed() {
            members.push(ChainMember {
                space: Arc::clone(root),
                label: "root".to_string(),
                id: root.id(),
            });
        }
        members
    }

    /// The arrangement this chain sees, as a tree: a [`Chain`](SpaceKind::Chain)
    /// node whose layers are the injected corridors innermost first, then `root`
    /// unless the chain is severed — the order [`consulted`](Self::consulted)
    /// walks and the fingerprint hashes. A corridor injected under a name it did
    /// not claim itself is reported under that name; an anonymous one is left for
    /// the renderer to skolemize. The chain node is `urn:ikigai:chain:root` for
    /// the empty chain and `urn:ikigai:chain:{fingerprint}` (sixteen hex digits, as
    /// `urn:kernel:cache` prints it) otherwise, so two chains' graphs can share a
    /// store without their entry points colliding.
    pub(crate) fn topology(&self, root: &Arc<dyn Space>) -> Topology {
        let id = match self.fingerprint() {
            0 => "urn:ikigai:chain:root".to_string(),
            fingerprint => format!("urn:ikigai:chain:{fingerprint:016x}"),
        };
        let mut node = Topology::new(SpaceKind::Chain {
            severed: self.is_severed(),
        })
        .with_id(Iri::parse(id).ok());
        if let Some(chain) = self.chain.as_ref() {
            let corridor = |space: &Arc<dyn Space>, identity: &CorridorIdentity| {
                let mut layer = space.topology();
                if let (None, CorridorIdentity::Named(name)) = (&layer.id, identity) {
                    layer.id = Some(name.clone());
                }
                layer
            };
            let (behind, host) = chain.injected.split_at(chain.confined);
            let (behind_ids, host_ids) = chain.identities.split_at(chain.confined);
            for (space, identity) in host.iter().zip(host_ids).rev() {
                node = node.child(corridor(space, identity));
            }
            for level in &chain.levels.0 {
                node = node.child(level.topology());
            }
            for (space, identity) in behind.iter().zip(behind_ids).rev() {
                node = node.child(corridor(space, identity));
            }
        }
        if !self.is_severed() {
            node = node.child(root.topology());
        }
        node
    }

    /// The chain as ONE enumerable space, for selection: `ahead` first (the
    /// kernel's own operations, which no corridor can shadow), then everything
    /// [`consulted`](Self::consulted). A pattern bound in more than one member is
    /// listed once, as the member consulted first binds it — the manifold names
    /// what resolution would reach, and a shadowed door is not reachable.
    pub(crate) fn view(&self, ahead: Option<Arc<dyn Space>>, root: &Arc<dyn Space>) -> ChainView {
        let mut spaces: Vec<Arc<dyn Space>> = ahead.into_iter().collect();
        spaces.extend(self.consulted(root).cloned());
        ChainView { spaces }
    }
}

/// One member of a chain by the identity it has there ([`Scope::member_ids`]), for
/// re-basing a sub-request's consulted prefix onto the chain that issued it (ledger
/// #4984, `crate::prefix`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MemberId {
    /// A corridor the host injected.
    Host(CorridorIdentity),
    /// A level on the level stack, by name.
    Level(Iri),
    /// A corridor a confinement placed.
    Confined(CorridorIdentity),
    /// The kernel's root space.
    Root,
}

impl MemberId {
    fn feed(&self, hasher: &mut blake3::Hasher) {
        let corridor = |hasher: &mut blake3::Hasher, identity: &CorridorIdentity| match identity {
            CorridorIdentity::Named(name) => {
                crate::hashing::feed_u8(hasher, 1);
                crate::hashing::feed_str(hasher, name.as_str());
            }
            CorridorIdentity::Anonymous(id) => {
                crate::hashing::feed_u8(hasher, 2);
                hasher.update(&id.to_le_bytes());
            }
        };
        match self {
            MemberId::Host(identity) => {
                crate::hashing::feed_u8(hasher, 1);
                corridor(hasher, identity);
            }
            MemberId::Level(name) => {
                crate::hashing::feed_u8(hasher, 2);
                crate::hashing::feed_str(hasher, name.as_str());
            }
            MemberId::Confined(identity) => {
                crate::hashing::feed_u8(hasher, 3);
                corridor(hasher, identity);
            }
            MemberId::Root => crate::hashing::feed_u8(hasher, 4),
        }
    }
}

/// What [`Scope::resolve_observed`] did with one member of the chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Consulted {
    /// The member resolved the name (possibly to ⊥ — a limiter is a hit).
    Hit,
    /// The member declined it.
    Miss,
    /// The name is sealed and this member's frame does not own it, so the walk
    /// passed it by without asking.
    Skipped,
}

impl Consulted {
    fn of(resolution: &Resolution) -> Self {
        match resolution {
            Resolution::Hit(_) => Consulted::Hit,
            Resolution::Miss => Consulted::Miss,
        }
    }
}

/// One member of a chain as [`Scope::members`] lists it.
pub(crate) struct ChainMember {
    /// The member space.
    pub(crate) space: Arc<dyn Space>,
    /// The name a reader knows it by in this chain (`root`, a corridor's name,
    /// `_:{n}`, `@{level}`).
    pub(crate) label: String,
    /// The identity its topology node carries, if any.
    pub(crate) id: Option<Iri>,
}

/// Check a hit against the seal table: the target and any canonical the hit
/// reported, against the path it was found at. A miss passes.
#[inline]
fn admit(
    resolution: Resolution,
    request: &Request,
    seals: &Seals,
) -> std::result::Result<Resolution, SealBreach> {
    match &resolution {
        // A hit on ⊥ is a hole, not an answer: it can fake nothing, so a limiter
        // over a sealed name (a host's gatekeeper, say) is never a breach.
        // A reported canonical is checked whatever the table holds: core's seal
        // (`urn:kernel:`) is never trivial for a name a space rewrote INTO it.
        Resolution::Hit(hit)
            if !hit.endpoint.is_limiter()
                && (hit.canonical.is_some() || !(seals.is_trivial() && hit.levels.is_empty())) =>
        {
            seals.admit(
                std::iter::once(&request.target).chain(hit.canonical.as_ref()),
                &hit.levels,
            )?;
            Ok(resolution)
        }
        _ => Ok(resolution),
    }
}

/// A resolution chain seen as one space — first hit wins, entries deduplicated
/// by pattern, first binding wins — so the selection walks (`entries → Meta →
/// describe`) can run over a chain exactly as they run over a root. Built by
/// [`Scope::view`]; never bound in a tree.
pub(crate) struct ChainView {
    spaces: Vec<Arc<dyn Space>>,
}

impl Space for ChainView {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        for space in &self.spaces {
            if let Resolution::Hit(resolved) = space.resolve(request, scope) {
                return Resolution::Hit(resolved);
            }
        }
        Resolution::Miss
    }

    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        let mut entries = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut enumerable = false;
        for space in &self.spaces {
            if let Some(inner) = space.entries() {
                enumerable = true;
                entries.extend(
                    inner
                        .into_iter()
                        .filter(|entry| seen.insert(entry.pattern.clone())),
                );
            }
        }
        enumerable.then_some(entries)
    }

    fn enumerate(&self) -> crate::Enumeration {
        let mut listing = crate::Enumeration::default();
        for space in &self.spaces {
            listing.extend(space.enumerate());
        }
        let mut seen = std::collections::BTreeSet::new();
        listing
            .entries
            .retain(|entry| seen.insert(entry.pattern.clone()));
        listing
    }
}

impl Chain {
    fn is_empty(&self) -> bool {
        self.injected.is_empty() && !self.severed && self.levels.is_empty()
    }

    fn refingerprint(&mut self) {
        if self.is_empty() {
            self.fingerprint = 0;
            return;
        }
        let mut hasher = blake3::Hasher::new();
        crate::hashing::feed_u8(&mut hasher, if self.severed { 2 } else { 1 });
        for identity in &self.identities {
            match identity {
                CorridorIdentity::Named(name) => {
                    crate::hashing::feed_u8(&mut hasher, 1);
                    crate::hashing::feed_str(&mut hasher, name.as_str());
                }
                CorridorIdentity::Anonymous(id) => {
                    crate::hashing::feed_u8(&mut hasher, 2);
                    hasher.update(&id.to_le_bytes());
                }
            }
        }
        // The chain's instant, only when a temporal corridor set one (ledger #3869), so
        // a chain without a clock hashes exactly the bytes it hashed before.
        if let Some(instant) = self.instant {
            // A fixed corridor's cached answer must not serve a ticking corridor
            // that happened to start at the same instant.
            let tag = if self.clock.as_ref().is_some_and(|clock| clock.is_fixed()) {
                4
            } else {
                5
            };
            crate::hashing::feed_u8(&mut hasher, tag);
            hasher.update(&instant.as_millis().to_le_bytes());
        }
        // The level stack, only when there is one — so a chain without levels hashes
        // exactly the bytes it hashed before levels existed, and every key built
        // then is still the key. With one, the split between the host's corridors
        // and the confined ones is part of the identity too: it decides whether a
        // corridor is consulted before the levels or after them.
        //
        // The narrowing each level was found under is part of the identity too (ledger
        // #5674, third round): the same level at two doors narrowed differently hands a
        // sibling two different grants. Only when a level has one, under its own tag, so a
        // chain with no `Narrow` hashes exactly the bytes it hashed before; with one, every
        // level's lists follow its name, a bare level's as a count of zero.
        if !self.levels.is_empty() {
            let narrowed = self.levels.is_narrowed();
            crate::hashing::feed_u8(&mut hasher, if narrowed { 7 } else { 3 });
            hasher.update(&(self.confined as u64).to_le_bytes());
            for level in &self.levels.0 {
                crate::hashing::feed_str(&mut hasher, level.name.as_str());
                if narrowed {
                    level.outside.feed(&mut hasher);
                }
            }
        }
        // The corridors marked as crossing (ledger #5659), only when one is, so a chain
        // with none hashes exactly the bytes it hashed before. An endpoint can read
        // their names, so a chain that marks one is not the chain that does not.
        if self.crosses.iter().any(|&crosses| crosses) {
            crate::hashing::feed_u8(&mut hasher, 6);
            for (index, _) in self.crosses.iter().enumerate().filter(|(_, c)| **c) {
                hasher.update(&(index as u64).to_le_bytes());
            }
        }
        let digest = hasher.finalize();
        self.fingerprint = u64::from_le_bytes(digest.as_bytes()[..8].try_into().expect("8 bytes"));
    }
}

/// The chain as text, in the order it is consulted, ending in `root` or
/// `severed`: e.g. `urn:ctx:doc:7 root`, or `urn:ctx:doc:7 severed`. An anonymous
/// corridor renders as `_:<n>` — a blank node, which is what a space without a
/// name is — and a level on the stack as `@` and its name
/// (`urn:ctx:doc:7 @urn:example:level:m root`): `@` cannot begin an IRI, so a
/// level can never be read as a corridor. A corridor marked as crossing a mount
/// ([`Scope::with_crossing`], ledger #5659) is prefixed with `+`
/// (`+urn:ctx:tenant:7 root`), which cannot begin an IRI either, so the marked chain and
/// the unmarked one, two cache keys, print apart. This is what the kernel puts on a trace
/// event under [`SCOPE_NOTE`](crate::SCOPE_NOTE); the two terminal tokens carry no
/// colon, so they can never be confused with a corridor's IRI.
///
/// One difference in the key does not print: the [`Narrow`](crate::Narrow)s a level was
/// found under (ledger #5674). The same level found under two different narrowings is two
/// keys and one line. The text names the chain's members, the things a request is
/// resolved in; a narrowing is not one of them but a list of scopes, the host's
/// authority, which the kernel does not copy into every trace line. The topology names
/// each `Narrow` and its scopes (`ik:Narrow`) for whoever reads the arrangement.
impl std::fmt::Display for Scope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Some(chain) = self.chain.as_ref() else {
            return f.write_str("root");
        };
        let corridor = |f: &mut std::fmt::Formatter<'_>, identity: &CorridorIdentity| match identity
        {
            CorridorIdentity::Named(name) => write!(f, "{} ", name.as_str()),
            CorridorIdentity::Anonymous(id) => write!(f, "_:{id} "),
        };
        let (behind, host) = chain.identities.split_at(chain.confined);
        let host_crosses = &chain.crosses[chain.confined..];
        for (identity, &crosses) in host.iter().zip(host_crosses).rev() {
            // A corridor marked as crossing (ledger #5659) says so, so the marked chain and
            // the unmarked one, two cache keys, do not print alike. Unmarked prints as before.
            if crosses {
                f.write_str("+")?;
            }
            corridor(f, identity)?;
        }
        for level in &chain.levels.0 {
            write!(f, "@{} ", level.name.as_str())?;
        }
        for identity in behind.iter().rev() {
            corridor(f, identity)?;
        }
        f.write_str(if chain.severed { "severed" } else { "root" })
    }
}

/// The outcome of resolving a request against a space.
pub enum Resolution {
    /// An endpoint matched, with any grammar-captured bindings.
    Hit(Resolved),
    /// Nothing in this space matched.
    Miss,
}

impl Resolution {
    /// Wrap a hit's endpoint, leaving everything else the inner resolution
    /// reported intact; a miss passes through.
    ///
    /// This is the idiom for the whole interception-overlay family
    /// (`ikigai-throttle`'s `Retry`, `Timeout`, `CircuitBreaker`, …): they resolve
    /// through, then decorate the endpoint. Rebuilding a [`Resolved`] by hand
    /// instead drops [`Resolved::canonical`], and a rewrite composed underneath
    /// the overlay silently stops being one resource.
    ///
    /// ```
    /// # use ikigai_core::{Request, Resolution, Scope, Space};
    /// # fn demo(inner: &dyn Space, request: &Request, scope: &Scope) -> Resolution {
    /// inner.resolve(request, scope).map_endpoint(|endpoint| endpoint)
    /// # }
    /// ```
    pub fn map_endpoint(
        self,
        wrap: impl FnOnce(Arc<dyn Endpoint>) -> Arc<dyn Endpoint>,
    ) -> Resolution {
        match self {
            // A hit on ⊥ is forwarded untouched, and `wrap` never runs: a governor
            // decorates what will be INVOKED, and a limiter is never invoked. Were
            // the wrapper built, its own `is_limiter()` — defaulted `false` on a
            // type that has never heard of limiters — would turn the hole back
            // into a door, and every governor in the ecosystem would un-limit
            // whatever it fronted. See [`Limit`].
            Resolution::Hit(hit) if hit.endpoint.is_limiter() => Resolution::Hit(hit),
            Resolution::Hit(hit) => {
                let endpoint = wrap(Arc::clone(&hit.endpoint));
                Resolution::Hit(hit.with_endpoint(endpoint))
            }
            Resolution::Miss => Resolution::Miss,
        }
    }
}

/// A successful resolution: the endpoint to invoke, its bindings, and — when the
/// resolution **rewrote** the target — the name it actually resolved under.
///
/// ## ★ Built with [`Resolved::new`] and the builders — a literal no longer compiles
///
/// Since the found level path landed ([`levels`](Resolved::levels), ledger #563)
/// `Resolved` has a **private** field, so a struct literal outside this crate is
/// refused (E0451) — for this field and for every field after it. That was
/// deliberate: the ecosystem was grepped first and no literal was left (the last
/// ones moved to `Resolved::new` at 0.1.78), so closing the door cost no consumer a
/// compile, and every field added from here on is additive. Matching one with
/// `Resolved { endpoint, .. }` still works.
///
/// Take [`Resolved::new`] and say what the resolution claims with the builders
/// ([`with_canonical`](Resolved::with_canonical),
/// [`with_answered_by`](Resolved::with_answered_by),
/// [`within`](Resolved::within)). A site where a default IS a considered semantic
/// claim says so in a comment beside `Resolved::new` — `MountedRemote` in
/// `ikigai-cli` rewrites (`urn:edge:foo` → `urn:foo`) and still reports no
/// canonical, because that rewrite crosses out of this kernel's namespace (see
/// [`canonical`](Resolved::canonical)), and it carries that argument in a comment.
/// Better still, an overlay decorating a resolution it did not make should not
/// build a `Resolved` at all: [`Resolution::map_endpoint`] and
/// [`Resolved::with_endpoint`] keep everything the inner resolution reported —
/// its canonical, its answerer and its level path.
///
/// ## ★ The cost of the literal, which is why the door is closed
///
/// [`SpaceEntry`] taught this repo the mechanical half of the lesson at 0.1.7 —
/// the `ikigai-web-demo` manifest still carries the epitaph. The half nobody had
/// counted is that **the break crosses the published-crate boundary.** A struct
/// literal in a *published* consumer means a core bump cannot be adopted anywhere
/// downstream until that consumer has cut a release carrying the conversion. When
/// `canonical` landed in 0.1.64, `ikigai-cli` was simultaneously 100% correct and
/// 100% uncompilable, waiting on an unrelated crate's publish.
///
/// So the literal was a standing tax on the whole ecosystem's release ORDER, not
/// just on the file it appeared in, and `canonical` (0.1.64) and `answered_by`
/// (0.1.78) each paid it. The private field ends the series.
pub struct Resolved {
    /// The resolved endpoint.
    pub endpoint: Arc<dyn Endpoint>,
    /// Variables captured by the matching grammar.
    pub bindings: Bindings,
    /// The name this resolution actually resolved under, when it differs from the
    /// request's target — `None` (the overwhelmingly common case) when nothing
    /// was rewritten.
    ///
    /// **Whoever rewrote the name reports it.** A kernel canonicalizes the
    /// request onto this name before it computes the cache key, fires the
    /// automatic cut of its thread, and evaluates the declared-capability floor, so a
    /// logical name and its backing name are ONE resource — one cache entry, one
    /// thread — however the rewriting overlay was composed. Before this field the
    /// only rewrite a kernel could see was one it performed itself from a table it
    /// held ([`Kernel::with_aliases`](crate::Kernel::with_aliases)); an
    /// [`Alias`](crate::Alias) composed by hand under another overlay resolved
    /// correctly and then silently split identity in two.
    ///
    /// An overlay that wraps the endpoint must carry this through — see
    /// [`Resolution::map_endpoint`] and [`Resolved::with_endpoint`], which exist
    /// so that the ergonomic thing is also the correct thing.
    ///
    /// # ★ Precondition: a reported canonical is a name in THIS kernel's namespace
    ///
    /// `canonical` does not mean "a name I rewrote to". It means **the same
    /// resource under another name that this kernel resolves** — the kernel adopts
    /// it as the request's identity, so reporting it asserts that anything
    /// resolving that name *here* reaches this very resource.
    ///
    /// A rewrite that crosses out of this kernel therefore reports nothing even
    /// though it rewrote. A mount stripping its local prefix (`urn:edge:foo` →
    /// `urn:foo`) has produced a **wire address**, meaningful in the remote; this
    /// kernel may serve an entirely unrelated local `urn:foo`, and reporting the
    /// stripped name would fuse two different resources into one cache entry and
    /// one dependency. That is precisely the mistake a mechanical sweep makes —
    /// it sees a rewrite and forwards it — so the rule is stated here, on the
    /// field, and not only where a mount happens to be written. Sharing identity
    /// across an origin would need a concept that carries the origin *alongside*
    /// the name; a bare [`Iri`] cannot express it.
    ///
    /// What "adopted as identity" buys, and therefore what a wrong report costs —
    /// two names, one cache entry:
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     builtins, ArgRef, Capability, EndpointSpace, Exact, Iri, Kernel, Request, Rewrite,
    ///     Verb,
    /// };
    ///
    /// let backing =
    ///     EndpointSpace::new().bind(Exact::new("urn:iki:fn:toUpper"), builtins::to_upper());
    /// // The rewrite reports what it rewrote; this kernel holds no alias table.
    /// let kernel = Kernel::new(Arc::new(Rewrite::new(Arc::new(backing), |iri: &Iri| {
    ///     iri.as_str()
    ///         .strip_prefix("urn:fn:")
    ///         .and_then(|rest| Iri::parse(format!("urn:iki:fn:{rest}")).ok())
    /// })));
    /// let cap = Capability::root();
    /// let up = |name: &str| {
    ///     Request::new(Verb::Source, Iri::parse(name).unwrap())
    ///         .with_arg("in", ArgRef::Inline(b"hi".to_vec()))
    /// };
    ///
    /// let logical = block_on(kernel.issue(up("urn:fn:toUpper"), &cap)).unwrap();
    /// let backing = block_on(kernel.issue(up("urn:iki:fn:toUpper"), &cap)).unwrap();
    /// assert_eq!(logical.bytes, b"HI");
    /// assert_eq!(backing.bytes, b"HI");
    ///
    /// // ONE entry: the logical name was cached under the canonical the rewrite
    /// // reported. Report a name this kernel does not actually resolve to this
    /// // resource and that single shared entry becomes a collision instead.
    /// assert_eq!(kernel.cache_len(), 1);
    /// ```
    pub canonical: Option<Iri>,
    /// The identity of the space whose door matched — the **innermost** space on
    /// the resolution path that claims one ([`Space::id`]) — or, when no space on
    /// the path claims an identity, the name of the injected corridor the hit came
    /// from ([`Scope::with_named`]); `None` when nothing on the path is named.
    ///
    /// Whoever has a name reports it, and an inner report is kept: a leaf sets it
    /// when it has an id, and every combinator with an id fills it only if the
    /// space it delegated to did not (the rule [`with_canonical`](Self::with_canonical)
    /// uses, so a `Rewrite` under a named `Mount` reports the innermost named
    /// answerer). Combinators without a name forward it unchanged, as
    /// [`with_endpoint`](Self::with_endpoint) and [`Resolution::map_endpoint`] keep
    /// it through decoration. The kernel discloses it on every traced event under
    /// [`ANSWERED_NOTE`](crate::ANSWERED_NOTE).
    ///
    /// It is the datum a cache keyed on the corridors actually consulted (the
    /// paper's §5.1 remedy for the whole-chain fingerprint) would key on. That
    /// caching is **not built** — the fingerprint still covers the whole chain —
    /// and this field is where it starts.
    pub answered_by: Option<Iri>,
    /// The levels this resolution was found in, innermost first — empty unless a
    /// [`Level`] is on the path. Private so that adding it (and anything after it)
    /// is not a flag day; read with [`levels`](Self::levels), extended with
    /// [`within`](Self::within).
    pub(crate) levels: LevelPath,
    /// The scope lists of every [`Narrow`](crate::Narrow) on the path (ledger #5674):
    /// the kernel runs the endpoint under the caller's capability narrowed by each.
    /// Empty unless one is on the path, and kept through decoration as the levels are.
    pub(crate) narrowing: crate::narrow::Narrowing,
}

impl Resolved {
    /// A resolution that did not rewrite the target, names no answerer, and was
    /// found in no level.
    ///
    /// It carries no narrowing either: a space that finds its answer in another
    /// passes that hit on ([`Resolution::map_endpoint`], [`with_endpoint`](Self::with_endpoint))
    /// and never builds a new one from its parts, or the
    /// [`Narrow`](crate::Narrow)s it was found under are lost (ledger #5674).
    pub fn new(endpoint: Arc<dyn Endpoint>, bindings: Bindings) -> Self {
        Resolved {
            endpoint,
            bindings,
            canonical: None,
            answered_by: None,
            levels: LevelPath::default(),
            narrowing: crate::narrow::Narrowing::default(),
        }
    }

    /// The **found path**: the levels this resolution was found in, innermost
    /// first — the level whose space held the door, then each level enclosing it.
    /// Empty (the overwhelmingly common case) when no [`Level`] is on the path.
    ///
    /// It is what the kernel hands the endpoint as its resolved scope: the host's
    /// corridors, then these levels, then the root — so the endpoint's
    /// sub-requests resolve from its own level outward. Levels report themselves
    /// the way named spaces fill [`answered_by`](Self::answered_by): a `Level`
    /// appends itself as the next-outer frame, anonymous combinators forward the
    /// path untouched, and [`with_endpoint`](Self::with_endpoint) /
    /// [`Resolution::map_endpoint`] keep it through decoration.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use ikigai_core::{
    ///     builtins, EndpointSpace, Exact, Iri, Level, Mount, Request, Resolution, Scope, Space,
    ///     Verb,
    /// };
    ///
    /// let inner = Level::new(
    ///     Iri::parse("urn:example:level:inner").unwrap(),
    ///     Arc::new(EndpointSpace::new().bind(Exact::new("urn:m:x"), builtins::echo())),
    /// );
    /// let outer = Level::new(
    ///     Iri::parse("urn:example:level:outer").unwrap(),
    ///     Arc::new(Mount::new("urn:m:", Arc::new(inner))),
    /// );
    /// let request = Request::new(Verb::Source, Iri::parse("urn:m:x").unwrap());
    /// let Resolution::Hit(hit) = outer.resolve(&request, &Scope::empty()) else { panic!() };
    /// let path: Vec<&str> = hit.levels().names().map(|n| n.as_str()).collect();
    /// assert_eq!(path, ["urn:example:level:inner", "urn:example:level:outer"]);
    /// ```
    pub fn levels(&self) -> &LevelPath {
        &self.levels
    }

    /// Report that this resolution was found inside `level` (builder): the level
    /// becomes the next-OUTER frame of the [found path](Self::levels), after every
    /// level already reported. What [`Level`] itself calls on a hit; a space that
    /// holds a `Level` and resolves through it by some route of its own calls it to
    /// say the same thing.
    pub fn within(mut self, level: &Level) -> Self {
        self.levels.0.push(LevelFrame::new(Arc::clone(&level.core)));
        self
    }

    /// Report the space that answered (builder). An already-reported answerer is
    /// *kept*: the innermost named space on the path is the one that answered.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use ikigai_core::{builtins, Bindings, Endpoint, Iri, Resolved};
    ///
    /// let endpoint: Arc<dyn Endpoint> = Arc::new(builtins::to_upper());
    /// let inner = Resolved::new(endpoint, Bindings::default())
    ///     .with_answered_by(Iri::parse("urn:example:space:leaf").unwrap());
    /// // A named combinator enclosing it does not overwrite the leaf's report.
    /// let outer = inner.with_answered_by(Iri::parse("urn:example:space:mount").unwrap());
    /// assert_eq!(outer.answered_by.unwrap().as_str(), "urn:example:space:leaf");
    /// ```
    pub fn with_answered_by(mut self, space: Iri) -> Self {
        self.answered_by.get_or_insert(space);
        self
    }

    /// Report that this resolution rewrote the request's target to `canonical`
    /// (builder). An already-reported canonical is *kept*: the innermost rewrite
    /// is the one that names the resource actually reached.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use ikigai_core::{builtins, Bindings, Endpoint, Iri, Resolved};
    ///
    /// let endpoint: Arc<dyn Endpoint> = Arc::new(builtins::to_upper());
    /// let inner = Resolved::new(endpoint, Bindings::default())
    ///     .with_canonical(Iri::parse("urn:iki:fn:toUpper").unwrap());
    /// // An outer overlay reporting its own, shallower rewrite does not overwrite it.
    /// let outer = inner.with_canonical(Iri::parse("urn:mid:fn:toUpper").unwrap());
    /// assert_eq!(outer.canonical.unwrap().as_str(), "urn:iki:fn:toUpper");
    /// ```
    pub fn with_canonical(mut self, canonical: Iri) -> Self {
        self.canonical.get_or_insert(canonical);
        self
    }

    /// Substitute the endpoint, keeping the bindings and the reported canonical
    /// (builder). The shape a decorating overlay wants: wrapping the endpoint is
    /// not a new resolution, so it must not lose what the inner one reported.
    ///
    /// **⊥ is never substituted.** A resolution onto a limiter
    /// ([`Endpoint::is_limiter`]) keeps its endpoint whatever is offered: a
    /// decorated limiter is still a limiter, because the alternative — a wrapper
    /// whose defaulted `is_limiter()` says `false` — would let any overlay
    /// un-limit a family by wrapping it, which is the one thing a structural bound
    /// must not yield to. The way to make a limited family resolvable again is to
    /// bind it AHEAD of the limiter, not to decorate the hole. See [`Limit`].
    pub fn with_endpoint(mut self, endpoint: Arc<dyn Endpoint>) -> Self {
        if !self.endpoint.is_limiter() {
            self.endpoint = endpoint;
        }
        self
    }
}

/// One binding in a space, for enumeration: the grammar's pattern and the name
/// of the endpoint it resolves to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceEntry {
    /// The grammar's pattern (an exact IRI, or a template like `…/{var}`).
    pub pattern: String,
    /// The bound endpoint's name.
    pub endpoint: String,
    /// Where this binding came from, for a **federated** catalog: `None` for this
    /// kernel's own spaces; `Some(label)` for a binding surfaced from a mounted
    /// remote (its mount alias or connection name). So an overlap reads
    /// "`urn:example:compose` — local / via `beefybox`" instead of an anonymous
    /// concatenation, and a listing can show *where* each resource resolves.
    pub origin: Option<String>,
}

impl SpaceEntry {
    /// A binding from this kernel's own space (`origin` = `None`).
    pub fn new(pattern: impl Into<String>, endpoint: impl Into<String>) -> Self {
        SpaceEntry {
            pattern: pattern.into(),
            endpoint: endpoint.into(),
            origin: None,
        }
    }

    /// Stamp this entry's origin — a mounted remote's alias or connection name — so
    /// a federated catalog records where the binding resolves.
    pub fn with_origin(mut self, origin: impl Into<String>) -> Self {
        self.origin = Some(origin.into());
        self
    }
}

/// A space maps requests to endpoints by resolution. Spaces compose via the
/// [`Mount`], [`Fallback`], [`Rewrite`] and [`Limit`] combinators; a [`Level`]
/// marks where an endpoint found inside it runs.
pub trait Space: Send + Sync {
    /// Resolve a request to an endpoint, or report a miss.
    ///
    /// A space that answers from another space it holds passes that space's hit on,
    /// changed only through the [`Resolved`] builders and
    /// [`Resolution::map_endpoint`], never rebuilt with [`Resolved::new`]: the hit
    /// carries the levels and the [`Narrow`](crate::Narrow)s it was found under, which
    /// the kernel runs the endpoint by (ledger #5674). An overlay that chooses between
    /// several hits belongs inside a `Narrow`, not around one.
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution;

    /// Enumerate this space's bindings, if it can. `None` means the space does
    /// not support enumeration (e.g. a rewrite or a remote space); `Some(vec![])`
    /// means it is enumerable but empty. The default is `None`.
    ///
    /// What is listed is what is **bound**, not what is reachable: a pattern list
    /// cannot decide whether a template falls inside a limiter's family, so a
    /// later member's pattern inside a limited family is still listed here. Every
    /// face that computes reach (`urn:kernel:catalog`, `urn:kernel:actions`,
    /// selection) probes each pattern through resolution and subtracts a hit on ⊥.
    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        None
    }

    /// List doors and gaps separately. Override this to report a failed listing
    /// or to forward an inner space's gaps. The default treats an unavailable
    /// [`entries`](Self::entries) listing as opaque until the bindings change.
    fn enumerate(&self) -> crate::Enumeration {
        match self.entries() {
            Some(entries) => crate::Enumeration::complete(entries),
            None => crate::Enumeration::default().with_gap(crate::Gap::new(
                crate::GapReason::Opaque,
                self.id().map(|id| id.to_string()),
            )),
        }
    }

    /// The identity this space claims for itself, if any. The default is `None`:
    /// a space is anonymous unless it says otherwise (`.named(iri)` on every core
    /// combinator).
    ///
    /// **A name is a claim**: the same one [`Scope::with_named`] makes for a
    /// corridor and [`Resolved::canonical`] makes for a rewritten name — *any
    /// space named `n` holds the same doors as this one.* The cache partitions on
    /// it, [`Resolved::answered_by`] reports it, and `urn:kernel:topology` names
    /// the node by it. Name two different arrangements alike and one request is
    /// served the other's answers; name one arrangement consistently and every
    /// corridor built from it shares one cache entry and one node.
    ///
    /// # Who names what: `urn:iki:space:<module>`
    ///
    /// A name goes on only where the claim is known to be true:
    ///
    /// - **A configuration-free module space** (no parameters, and nothing read
    ///   while building it: no config home, environment, files or ambient platform
    ///   backend) names itself [`space_iri`]`("<crate>")`, the crate name without
    ///   `ikigai-`: `urn:iki:space:sparql`, `urn:iki:space:text`. Every call builds
    ///   the same doors, so every call may claim the same name.
    /// - **An instance-built or parameterized constructor** (`space(store)`,
    ///   `space_with_budget(..)`, a config) stays anonymous. The host names it,
    ///   because only the host knows which instance it passed in.
    /// - **A different set of doors gets a different name or none.** A subset or
    ///   an extension of a module's space never carries the module's name; it is
    ///   `urn:iki:space:<module>:<part>` or anonymous.
    ///   [`EndpointSpace::bind`] enforces the extension half by dropping the name.
    /// - **A stateful zero-argument constructor** (one that allocates fresh state
    ///   on every call) stays anonymous: two calls hold different state behind the
    ///   same patterns, so a constant name would be false.
    /// - **A space whose doors change over time** keeps ONE fixed name only if every
    ///   answer it served under its old doors is invalidated when they change: then no
    ///   cache entry from before a change survives it, and "same name, same doors" holds
    ///   at every moment a request can observe. [`DynamicSpace`](crate::DynamicSpace)
    ///   is named `urn:iki:space:dynamic:{name}` across every version on exactly that
    ///   footing: each answer hangs from its thread, and each swap cuts it (ledger
    ///   #2006). A changing space that does not cut what it served must not claim a
    ///   name at all.
    fn id(&self) -> Option<Iri> {
        None
    }

    /// This space's structure as a tree, for `urn:kernel:topology`. The default
    /// answers an [opaque](SpaceKind::Opaque) node carrying the space's
    /// [`id`](Self::id): a space that does not say what it encloses is reported
    /// as saying nothing, which is the honest answer — the graph states where
    /// structural knowledge stops rather than implying the space is empty. Every
    /// core combinator overrides it; an overlay that encloses one space should
    /// forward it, as it forwards [`entries`](Self::entries).
    fn topology(&self) -> Topology {
        Topology::opaque(self.id())
    }
}

/// The prefix every self-named module space is named under: `urn:iki:space:`. See
/// [`space_iri`] and the convention on [`Space::id`].
pub const SPACE_PREFIX: &str = "urn:iki:space:";

/// The conventional name of a module's configuration-free space:
/// [`SPACE_PREFIX`] followed by `module`, the crate name without `ikigai-`.
///
/// `module` is one or more `:`-separated segments, each non-empty lowercase ASCII
/// letters, digits and `-`, neither starting nor ending with `-`. More than one
/// segment names a part of a module's space that holds a different set of doors
/// (`sexpr:arrangement`). The convention itself is on [`Space::id`].
///
/// ```
/// use ikigai_core::{space_iri, SPACE_PREFIX};
///
/// assert_eq!(space_iri("sparql").as_str(), "urn:iki:space:sparql");
/// assert_eq!(space_iri("sexpr:arrangement").as_str(), "urn:iki:space:sexpr:arrangement");
/// assert!(space_iri("text").as_str().starts_with(SPACE_PREFIX));
/// ```
///
/// # Panics
///
/// On a `module` that breaks the rule above, including one that still carries the
/// `ikigai-` prefix: the argument is a literal in the module's own source, so a bad
/// one is a programming error, refused where it is written rather than published as
/// a name nobody can match.
///
/// ```should_panic
/// // The crate name, not the module name: refused.
/// let _ = ikigai_core::space_iri("ikigai-sparql");
/// ```
pub fn space_iri(module: &str) -> Iri {
    if let Err(reason) = check_space_module(module) {
        panic!("`{module}` is not a module space name: {reason}");
    }
    Iri::parse(format!("{SPACE_PREFIX}{module}"))
        .expect("a checked module segment always makes an IRI")
}

/// Why `module` is not a [`space_iri`] segment list, if it is not.
fn check_space_module(module: &str) -> std::result::Result<(), &'static str> {
    if module.starts_with("ikigai-") {
        return Err("drop the crate's `ikigai-` prefix");
    }
    for segment in module.split(':') {
        if segment.is_empty() {
            return Err("a segment is empty");
        }
        if !segment
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err("a segment holds something other than `a-z`, `0-9` and `-`");
        }
        if segment.starts_with('-') || segment.ends_with('-') {
            return Err("a segment starts or ends with `-`");
        }
    }
    Ok(())
}

/// A shared space **is** a space, so anything generic over `S: Space` accepts an
/// already-erased one.
///
/// The composition algebra hands back `Arc<dyn Space>` — [`Mount`], [`Fallback`],
/// [`Rewrite`], [`Alias`](crate::Alias) and `ikigai-throttle`'s `Failover` all
/// compose from and into it. But the interception-overlay family is written
/// `impl<S: Space>` (a governor owns its inner space by value), so without this
/// impl the moment a stack erases you cannot put a governor on top without
/// hand-writing a delegating newtype. For a family whose whole pitch is "stack
/// them in front of anything", that was a wall; it stopped the throttle arc's
/// tests the first time they tried it.
///
/// `?Sized` is what makes it cover `Arc<dyn Space>` and not merely
/// `Arc<Concrete>`. [`Space`] has only `&self` methods, so the delegation is
/// total — there is nothing an `Arc` cannot forward.
///
/// One consequence worth naming so nobody puzzles over it: afterwards both `X`
/// and `Arc<X>` implement `Space`, so `Arc<Arc<dyn Space>>` compiles and quietly
/// adds one pointer hop per resolution. Harmless, and no more than that — it is
/// not a cycle, a double-wrap, or a change in semantics.
impl<S: Space + ?Sized> Space for Arc<S> {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        (**self).resolve(request, scope)
    }

    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        (**self).entries()
    }

    fn enumerate(&self) -> crate::Enumeration {
        (**self).enumerate()
    }

    fn id(&self) -> Option<Iri> {
        (**self).id()
    }

    fn topology(&self) -> Topology {
        (**self).topology()
    }
}

/// A leaf space: an ordered set of `(grammar, endpoint)` bindings. The first
/// grammar that matches the request's target wins.
#[derive(Default)]
pub struct EndpointSpace {
    bindings: Vec<(Box<dyn Grammar>, Arc<dyn Endpoint>)>,
    id: Option<Iri>,
}

impl EndpointSpace {
    /// An empty leaf space.
    pub fn new() -> Self {
        EndpointSpace {
            bindings: Vec::new(),
            id: None,
        }
    }

    /// Claim an identity for this space (builder): what [`Space::id`] answers,
    /// what a hit through it reports as [`Resolved::answered_by`], what
    /// [`Scope::with`] injects it under, and the IRI `urn:kernel:topology` names
    /// its node by.
    ///
    /// **The name is a claim — same name ⇒ same doors.** It is the same claim
    /// [`Scope::with_named`] makes for a corridor and [`Resolved::canonical`] for a
    /// rewritten name: the cache partitions on it, so two spaces named alike must
    /// hold the same doors, and one space named consistently shares one entry
    /// however often it is rebuilt.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use futures::executor::block_on;
    /// use ikigai_core::{
    ///     Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType, Representation,
    ///     Request, Scope, Space, Verb,
    /// };
    ///
    /// let pinned = || {
    ///     Arc::new(
    ///         EndpointSpace::new()
    ///             .bind(
    ///                 Exact::new("urn:time:now"),
    ///                 FnEndpoint::new("pinned", |_| {
    ///                     Ok(Representation::new(ReprType::new("text/plain"), b"18:00Z".to_vec())
    ///                         .cacheable())
    ///                 }),
    ///             )
    ///             .named(Iri::parse("urn:example:ctx:time:2026-09-25T18:00Z").unwrap()),
    ///     )
    /// };
    /// assert_eq!(pinned().id().unwrap().as_str(), "urn:example:ctx:time:2026-09-25T18:00Z");
    ///
    /// // The space says who it is, so `with` injects it under that name: two
    /// // requests, two freshly built spaces, ONE cache entry.
    /// let kernel = Kernel::new(Arc::new(EndpointSpace::new()));
    /// let cap = Capability::root();
    /// let now = || Request::new(Verb::Source, Iri::parse("urn:time:now").unwrap());
    /// block_on(kernel.issue_in(now(), &cap, Scope::empty().with(pinned()))).unwrap();
    /// block_on(kernel.issue_in(now(), &cap, Scope::empty().with(pinned()))).unwrap();
    /// assert_eq!(kernel.cache_len(), 1);
    /// ```
    ///
    /// # Name it last
    ///
    /// The claim covers the doors the space holds **when it is named**, so adding a
    /// door afterwards ([`bind`](Self::bind), [`bind_arc`](Self::bind_arc)) drops it
    /// and the space is anonymous again. That is what makes extending a module's
    /// self-named space safe: `ikigai_fn::space().bind(extra, ..)` holds different
    /// doors from `ikigai_fn::space()`, so it must not answer to the same name. To
    /// name the extended space, call `.named(..)` again after the last `bind`, with a
    /// name of its own.
    ///
    /// ```
    /// use ikigai_core::{builtins, space_iri, EndpointSpace, Exact, Space};
    ///
    /// let module = || {
    ///     EndpointSpace::new()
    ///         .bind(Exact::new("urn:example:upper"), builtins::to_upper())
    ///         .named(space_iri("example"))
    /// };
    /// assert_eq!(module().id(), Some(space_iri("example")));
    ///
    /// // One more door: the old claim is no longer true, so it is gone.
    /// let extended = module().bind(Exact::new("urn:example:echo"), builtins::echo());
    /// assert_eq!(extended.id(), None);
    ///
    /// // Naming after extending names the extended space.
    /// let renamed = module()
    ///     .bind(Exact::new("urn:example:echo"), builtins::echo())
    ///     .named(space_iri("example:echo"));
    /// assert_eq!(renamed.id(), Some(space_iri("example:echo")));
    /// ```
    pub fn named(mut self, id: Iri) -> Self {
        self.id = Some(id);
        self
    }

    /// Bind a grammar to an endpoint (builder style).
    ///
    /// **Drops the space's name** if it had one: a name claims a set of doors, and
    /// this changes the set. Name the space after its last binding; see
    /// [`named`](Self::named).
    pub fn bind(
        mut self,
        grammar: impl Grammar + 'static,
        endpoint: impl Endpoint + 'static,
    ) -> Self {
        self.bindings.push((Box::new(grammar), Arc::new(endpoint)));
        self.id = None;
        self
    }

    /// Bind a grammar to an already-shared endpoint.
    ///
    /// **Drops the space's name** if it had one, as [`bind`](Self::bind) does.
    pub fn bind_arc(
        mut self,
        grammar: impl Grammar + 'static,
        endpoint: Arc<dyn Endpoint>,
    ) -> Self {
        self.bindings.push((Box::new(grammar), endpoint));
        self.id = None;
        self
    }
}

impl Space for EndpointSpace {
    fn resolve(&self, request: &Request, _scope: &Scope) -> Resolution {
        for (grammar, endpoint) in &self.bindings {
            if let Some(bindings) = grammar.match_iri(&request.target) {
                let resolved = Resolved::new(Arc::clone(endpoint), bindings);
                return Resolution::Hit(match &self.id {
                    Some(id) => resolved.with_answered_by(id.clone()),
                    None => resolved,
                });
            }
        }
        Resolution::Miss
    }

    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        Some(
            self.bindings
                .iter()
                .map(|(grammar, endpoint)| SpaceEntry::new(grammar.pattern(), endpoint.name()))
                .collect(),
        )
    }

    fn id(&self) -> Option<Iri> {
        self.id.clone()
    }

    fn topology(&self) -> Topology {
        Topology::new(SpaceKind::EndpointSpace {
            doors: self
                .bindings
                .iter()
                .map(|(grammar, endpoint)| {
                    let door = Door::new(grammar.pattern(), grammar.match_kind(), endpoint.name());
                    let door = if endpoint.describe().hides_existence() {
                        door.existence_sensitive()
                    } else {
                        door
                    };
                    match endpoint.confinement() {
                        Some(corridor) => door.confined_to(corridor),
                        None => door,
                    }
                })
                .collect(),
        })
        .with_id(self.id.clone())
    }
}

/// Whether `name` is under `prefix` **on a segment boundary** (ledger #5175): the
/// prefix is empty, or `name` equals it, or continues it after a `:`, `/`, `#` or `?`
/// (the prefix's own last character, or the next one of `name`). So `urn:a` and
/// `urn:a:` both cover `urn:a:b`, `urn:a` covers its fragment and query forms
/// `urn:a#x` and `urn:a?x`, the hash namespace `http://ex.org/ns#` covers
/// `http://ex.org/ns#Thing`, and none of them covers the sibling `urn:ab:c`. The rule
/// [`Mount`], [`Limit`] and an alias prefix rule match by.
///
/// A delegation grant (`grant::covers`) deliberately stays on `:` and `/` only: it
/// decides authority, and widening what a grant reaches is not part of this rule.
pub(crate) fn under_prefix(prefix: &str, name: &str) -> bool {
    const BOUNDARY: [char; 4] = [':', '/', '#', '?'];
    if prefix.is_empty() {
        return true;
    }
    let Some(rest) = name.strip_prefix(prefix) else {
        return false;
    };
    rest.is_empty() || prefix.ends_with(BOUNDARY) || rest.starts_with(BOUNDARY)
}

/// Mount a space behind an IRI prefix; only requests whose target is under the
/// prefix are delegated to the inner space.
///
/// "Under" is on a segment boundary: the target equals the prefix, or continues it
/// after a `:`, `/`, `#` or `?` (the prefix's last character, or the next one of the
/// target). A prefix written without a trailing separator covers its
/// own segment and nothing that merely shares its spelling:
///
/// ```
/// use std::sync::Arc;
/// use ikigai_core::{
///     EndpointSpace, Exact, FnEndpoint, Iri, Mount, ReprType, Representation, Request,
///     Resolution, Scope, Space, Verb,
/// };
///
/// let door = || FnEndpoint::new("door", |_| Ok(Representation::new(ReprType::new("text/plain"), vec![])));
/// let inner: Arc<dyn Space> = Arc::new(
///     EndpointSpace::new()
///         .bind(Exact::new("urn:person:alice:notes"), door())
///         .bind(Exact::new("urn:person:alicex:notes"), door()),
/// );
/// let mount = Mount::new("urn:person:alice", inner);
/// let hits = |name: &str| {
///     let request = Request::new(Verb::Source, Iri::parse(name).unwrap());
///     matches!(mount.resolve(&request, &Scope::empty()), Resolution::Hit(_))
/// };
/// assert!(hits("urn:person:alice:notes"));
/// assert!(!hits("urn:person:alicex:notes")); // a sibling, not under the mount
/// ```
pub struct Mount {
    prefix: String,
    inner: Arc<dyn Space>,
    id: Option<Iri>,
}

impl Mount {
    /// Mount `inner` at `prefix`.
    pub fn new(prefix: impl Into<String>, inner: Arc<dyn Space>) -> Self {
        Mount {
            prefix: prefix.into(),
            inner,
            id: None,
        }
    }

    /// Claim an identity for this mount (builder) — a claim, same name ⇒ same
    /// doors; see [`EndpointSpace::named`].
    pub fn named(mut self, id: Iri) -> Self {
        self.id = Some(id);
        self
    }
}

impl Space for Mount {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        if under_prefix(&self.prefix, request.target.as_str()) {
            answered(self.inner.resolve(request, scope), &self.id)
        } else {
            Resolution::Miss
        }
    }

    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        // The inner space's patterns are already full identifiers.
        self.inner.entries()
    }

    fn enumerate(&self) -> crate::Enumeration {
        self.inner.enumerate()
    }

    fn id(&self) -> Option<Iri> {
        self.id.clone()
    }

    fn topology(&self) -> Topology {
        Topology::new(SpaceKind::Mount {
            prefix: self.prefix.clone(),
        })
        .with_id(self.id.clone())
        .child(self.inner.topology())
    }
}

/// Fill a hit's [`answered_by`](Resolved::answered_by) with a combinator's own
/// identity when the space it delegated to reported none; a miss passes through.
pub(crate) fn answered(resolution: Resolution, id: &Option<Iri>) -> Resolution {
    match (resolution, id) {
        (Resolution::Hit(hit), Some(id)) => Resolution::Hit(hit.with_answered_by(id.clone())),
        (other, _) => other,
    }
}

/// Try each space in order; the first hit wins.
pub struct Fallback {
    spaces: Vec<Arc<dyn Space>>,
    id: Option<Iri>,
}

impl Fallback {
    /// A fallback over the given spaces, tried in order.
    pub fn new(spaces: Vec<Arc<dyn Space>>) -> Self {
        Fallback { spaces, id: None }
    }

    /// Claim an identity for this fallback (builder) — a claim, same name ⇒ same
    /// doors; see [`EndpointSpace::named`].
    pub fn named(mut self, id: Iri) -> Self {
        self.id = Some(id);
        self
    }
}

impl Space for Fallback {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        for space in &self.spaces {
            if let Resolution::Hit(resolved) = space.resolve(request, scope) {
                return answered(Resolution::Hit(resolved), &self.id);
            }
        }
        Resolution::Miss
    }

    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        // Concatenate the entries of every member that can enumerate, in order;
        // `None` only if no member supports enumeration at all.
        let mut entries = Vec::new();
        let mut enumerable = false;
        for space in &self.spaces {
            if let Some(inner) = space.entries() {
                enumerable = true;
                entries.extend(inner);
            }
        }
        enumerable.then_some(entries)
    }

    fn enumerate(&self) -> crate::Enumeration {
        let mut listing = crate::Enumeration::default();
        for space in &self.spaces {
            listing.extend(space.enumerate());
        }
        listing
    }

    fn id(&self) -> Option<Iri> {
        self.id.clone()
    }

    fn topology(&self) -> Topology {
        let mut node = Topology::new(SpaceKind::Fallback).with_id(self.id.clone());
        for space in &self.spaces {
            node = node.child(space.topology());
        }
        node
    }
}

/// The family a [`Limit`] admits: a literal prefix (the shape [`Mount`] takes) or
/// any [`Grammar`] (the shape a binding takes).
enum Family {
    Prefix(String),
    Grammar(Box<dyn Grammar>),
}

/// **A limiter: carve a family of identifiers OUT of a chain, by structure.**
/// The paper's Definition 7 — a door whose endpoint is the distinguished ⊥ — and
/// §9.6's *difference* in the algebra of reachability (import is union, mapper is
/// preimage, limiter is difference).
///
/// For a target in its family a `Limit` answers a **hit** on a kernel-known
/// endpoint ([`Endpoint::is_limiter`]); for anything else it misses. So placed
/// ahead of a member in a [`Fallback`] it stops resolution for the family before
/// that member is consulted — `Fallback([Limit("urn:personal:"), S])` is *S minus
/// `urn:personal:*`* — and the kernel answers exactly what it answers for a name
/// bound nowhere: [`Error::Unresolved`](crate::Error::Unresolved), the same
/// variant, the same text. Not a denial: a denial is a decision that reveals a
/// binding exists (§9.6's remark on what a boundary reveals); a limited name has
/// nowhere to go. Nothing is stored, no capability floor is evaluated, `Meta` on
/// the name is unresolved too (describing a hole would reveal it), and the cache
/// probe answers `false`. The trace alone may know ([`LIMITED_NOTE`](crate::LIMITED_NOTE)).
///
/// # Enumeration subtracts
///
/// A limiter [`entries`](Space::entries) as `Some(vec![])` — enumerable, and
/// binding nothing a caller may reach. A later member's pattern inside the family
/// still appears in the raw concatenation of [`Fallback::entries`] (a list of
/// PATTERNS, which cannot decide membership of a template in a grammar's family),
/// but every `entries → Meta → describe` walk — `urn:kernel:catalog`,
/// `urn:kernel:actions`, [`Kernel::describe`](crate::Kernel::describe),
/// selection, validation — probes each pattern through resolution and **drops** a
/// hit on ⊥, so the manifold never offers a limited name. That is the reachability
/// algebra's subtraction landing where reach is computed.
///
/// # A limiter is not decorated away
///
/// [`Resolution::map_endpoint`] forwards a hit on ⊥ without running the wrapper,
/// and [`Resolved::with_endpoint`] keeps ⊥ whatever it is offered: a governor
/// stacked over a limited family still limits it. The way to make the family
/// reachable again is structural — bind it *ahead* of the limiter.
///
/// # At a position
///
/// A `Limit` is a [`Space`], so it is also a **corridor**: injected with
/// [`Scope::with_named`] it limits the family for that request and its
/// sub-requests and for nothing else — the paper's "limiter at a position", with
/// no new mechanism. Inside a confinement whose space is `Fallback([Limit(..), S])`
/// a limited name is unresolved, and the trace says *limited*, not
/// *scope-unresolved*: the chain **has** a door for it, and the door is ⊥.
///
/// # Structure instead of a construction site
///
/// Before this the only way to keep `urn:personal:*` off a served surface was to
/// build a different root per process (`ikigai-embedded`'s `base_space` /
/// `served_space` / `local_space`, chosen by grant). With a limiter the host
/// serves its ONE space with the family carved out, and the same space object is
/// used everywhere:
///
/// ```
/// use std::sync::Arc;
/// use futures::executor::block_on;
/// use ikigai_core::{
///     Capability, EndpointSpace, Error, Exact, Fallback, FnEndpoint, Iri, Kernel, Limit,
///     ReprType, Representation, Request, Space, Verb,
/// };
///
/// fn text(s: &str) -> Representation {
///     Representation::new(ReprType::new("text/plain"), s.as_bytes().to_vec())
/// }
/// // ONE space: a public door and a personal one.
/// let root: Arc<dyn Space> = Arc::new(
///     EndpointSpace::new()
///         .bind(Exact::new("urn:public:hello"), FnEndpoint::new("hello", |_| Ok(text("hi"))))
///         .bind(Exact::new("urn:personal:calendar"), FnEndpoint::new("cal", |_| Ok(text("…")))),
/// );
/// let cap = Capability::root();
/// let get = |name: &str| Request::new(Verb::Source, Iri::parse(name).unwrap());
///
/// // The construction-site form: a smaller root per process — TWO spaces to keep
/// // in step. (What `ikigai-embedded` does today.)
/// let local = Kernel::new(Arc::clone(&root));
/// assert!(block_on(local.issue(get("urn:personal:calendar"), &cap)).is_ok());
///
/// // The structural form: the SAME root, served behind a limiter.
/// let served = Kernel::new(Arc::new(Fallback::new(vec![
///     Arc::new(Limit::new("urn:personal:")),
///     Arc::clone(&root),
/// ])));
/// assert!(block_on(served.issue(get("urn:public:hello"), &cap)).is_ok());
/// let limited = block_on(served.issue(get("urn:personal:calendar"), &cap)).unwrap_err();
/// // …and the answer is the one an unbound name gets, byte for byte.
/// let unbound = block_on(served.issue(get("urn:nowhere:x"), &cap)).unwrap_err();
/// assert!(matches!(limited, Error::Unresolved(_)));
/// assert_eq!(
///     limited.to_string().replace("urn:personal:calendar", "urn:nowhere:x"),
///     unbound.to_string()
/// );
/// ```
///
/// For the day ikigai has a boot: the paper's §11 notes that limiters, refusals
/// and catch-alls are the ONLY constructs that make an annealing boot
/// non-monotone — adding a limiter can make a name that resolved stop resolving,
/// so a boot that composes spaces incrementally cannot treat a `Limit` as a plain
/// addition.
pub struct Limit {
    family: Family,
    /// The distinguished endpoint, shared by every hit this limiter answers.
    bottom: Arc<dyn Endpoint>,
    id: Option<Iri>,
}

impl Limit {
    /// A limiter over every identifier under `prefix` — the family shape
    /// [`Mount`] takes, matched on the same segment boundary: `urn:a` carves out
    /// `urn:a`, `urn:a:b`, `urn:a#x` and `urn:a?x`, never the sibling `urn:ab`.
    pub fn new(prefix: impl Into<String>) -> Self {
        Limit {
            family: Family::Prefix(prefix.into()),
            bottom: Arc::new(Bottom),
            id: None,
        }
    }

    /// A limiter over the family a grammar accepts — an [`Exact`](crate::Exact)
    /// name, a [`UriTemplate`](crate::UriTemplate), or any decidable
    /// [`Grammar`]; the captures are discarded.
    pub fn matching(grammar: impl Grammar + 'static) -> Self {
        Limit {
            family: Family::Grammar(Box::new(grammar)),
            bottom: Arc::new(Bottom),
            id: None,
        }
    }

    /// Claim an identity for this limiter (builder) — a claim, same name ⇒ same
    /// family; see [`EndpointSpace::named`]. A hit on ⊥ then reports the limiter
    /// as its [`answered_by`](Resolved::answered_by), so a trace can say WHICH
    /// limiter carved the name out.
    pub fn named(mut self, id: Iri) -> Self {
        self.id = Some(id);
        self
    }

    /// The family as text: the prefix, or the grammar's pattern.
    fn family(&self) -> String {
        match &self.family {
            Family::Prefix(prefix) => prefix.clone(),
            Family::Grammar(grammar) => grammar.pattern(),
        }
    }

    fn admits(&self, iri: &Iri) -> bool {
        match &self.family {
            Family::Prefix(prefix) => under_prefix(prefix, iri.as_str()),
            Family::Grammar(grammar) => grammar.match_iri(iri).is_some(),
        }
    }
}

impl Space for Limit {
    fn resolve(&self, request: &Request, _scope: &Scope) -> Resolution {
        if self.admits(&request.target) {
            answered(
                Resolution::Hit(Resolved::new(Arc::clone(&self.bottom), Bindings::new())),
                &self.id,
            )
        } else {
            Resolution::Miss
        }
    }

    /// Enumerable, and empty: a limiter binds nothing a caller may reach.
    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        Some(Vec::new())
    }

    fn id(&self) -> Option<Iri> {
        self.id.clone()
    }

    fn topology(&self) -> Topology {
        Topology::new(SpaceKind::Limit {
            family: self.family(),
            kind: match &self.family {
                Family::Prefix(_) => MatchKind::Prefix,
                Family::Grammar(grammar) => grammar.match_kind(),
            },
        })
        .with_id(self.id.clone())
    }
}

/// ⊥ — the distinguished endpoint a [`Limit`] resolves to. The kernel recognizes
/// it by [`Endpoint::is_limiter`] and never invokes it. Should something else
/// invoke it — a harness that matches [`Resolution`] and calls `invoke` on a hit
/// without asking — it answers as the kernel would: the target is unresolved.
struct Bottom;

#[async_trait::async_trait]
impl Endpoint for Bottom {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        Err(Error::Unresolved(inv.request.target.clone()))
    }

    fn name(&self) -> &str {
        "bottom"
    }

    fn is_limiter(&self) -> bool {
        true
    }
}

/// What a [`Level`] shares with every found path and resolved scope that names it:
/// one allocation per level, so reporting a level on a hit is a refcount bump.
pub(crate) struct LevelCore {
    name: Iri,
    /// Process-unique, assigned at [`Level::new`]: the level's identity, as opposed to
    /// its name, which is a claim anyone can make. The seal table registers levels by
    /// this ([`Seals`]), so a `Level` built elsewhere under a registered level's name
    /// is not that level.
    serial: u64,
    inner: Arc<dyn Space>,
    /// The prefixes this level seals ([`Level::sealing`]).
    seals: Vec<String>,
    /// The namespace the host accepted for it ([`Level::in_namespace`]); `None`
    /// means the prefix it is mounted under.
    namespace: Option<String>,
}

impl LevelCore {
    /// The node a level renders as: `ik:Level`, named, enclosing its space, with
    /// its seals and any accepted namespace.
    fn topology(&self) -> Topology {
        Topology::new(SpaceKind::Level {
            seals: self.seals.clone(),
            namespace: self.namespace.clone(),
        })
        .with_id(Some(self.name.clone()))
        .marked(self.serial)
        .child(self.inner.topology())
    }

    /// The level's name.
    pub(crate) fn name(&self) -> &Iri {
        &self.name
    }

    /// The level's identity — see [`serial`](Self#structfield.serial).
    pub(crate) fn serial(&self) -> u64 {
        self.serial
    }
}

/// The next [`LevelCore::serial`]. Never reused within a process.
static LEVEL_SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A path of [`Level`]s, innermost first — the found path a resolution reports
/// ([`Resolved::levels`]) and the level stack a chain consults
/// (the kernel's own, never an endpoint's).
#[derive(Clone, Default)]
pub struct LevelPath(Vec<LevelFrame>);

/// One frame of a [`LevelPath`]: the level, and the narrowing every
/// [`Narrow`](crate::Narrow) OUTSIDE it on the found path applied (ledger #5674). A
/// sibling a request from inside the level finds in the level's own space was found
/// under those too, so it runs under them as the endpoint that asked does. Empty, and
/// unallocated, on every path without a `Narrow`.
#[derive(Clone)]
pub(crate) struct LevelFrame {
    core: Arc<LevelCore>,
    outside: crate::narrow::Narrowing,
}

impl LevelFrame {
    fn new(core: Arc<LevelCore>) -> Self {
        LevelFrame {
            core,
            outside: crate::narrow::Narrowing::default(),
        }
    }
}

impl std::ops::Deref for LevelFrame {
    type Target = LevelCore;

    fn deref(&self) -> &LevelCore {
        &self.core
    }
}

impl LevelPath {
    /// Whether no level is on the path.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// How many levels are on the path.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Each level's name, innermost first.
    pub fn names(&self) -> impl Iterator<Item = &Iri> + '_ {
        self.0.iter().map(|level| &level.name)
    }

    /// The first level on the path that declares seals the kernel did not register
    /// (`registered` answers for a level's identity) — a level the kernel's topology
    /// walk could not see. Free for a path with no sealing level on it.
    pub(crate) fn unregistered_sealing(&self, registered: impl Fn(u64) -> bool) -> Option<&Iri> {
        self.0
            .iter()
            .find(|level| !level.seals.is_empty() && !registered(level.serial))
            .map(|level| &level.name)
    }

    /// Report that every level on the path lies inside a [`Narrow`](crate::Narrow)
    /// allowing `scopes` (ledger #5674).
    pub(crate) fn narrowed_outside(&mut self, scopes: &Arc<std::collections::BTreeSet<String>>) {
        for frame in &mut self.0 {
            frame.outside.push(Arc::clone(scopes));
        }
    }

    /// Whether any level on the path was found under a [`Narrow`](crate::Narrow).
    fn is_narrowed(&self) -> bool {
        self.0.iter().any(|frame| !frame.outside.is_empty())
    }

    /// The innermost level on the path, if any.
    pub(crate) fn innermost(&self) -> Option<&LevelCore> {
        self.0.first().map(|level| &*level.core)
    }

    /// The same levels, in the same order — by identity, not by name: two levels
    /// named alike are the same claim, but only the same allocation is the same
    /// level for certain, and the question asked here is "may the chain be reused".
    fn same_as(&self, other: &LevelPath) -> bool {
        self.0.len() == other.0.len()
            && self
                .0
                .iter()
                .zip(&other.0)
                .all(|(a, b)| Arc::ptr_eq(&a.core, &b.core) && a.outside.same_as(&b.outside))
    }
}

impl std::fmt::Debug for LevelPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.names().map(Iri::as_str))
            .finish()
    }
}

/// The path as text: each level's name, innermost first, separated by spaces —
/// what the kernel puts on a trace event under [`LEVEL_NOTE`](crate::LEVEL_NOTE).
impl std::fmt::Display for LevelPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, name) in self.names().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            f.write_str(name.as_str())?;
        }
        Ok(())
    }
}

/// **A level: where an endpoint found inside it runs** (ledger #563). The paper's
/// §3 and NetKernel keep a second scope beside the one a request resolves in — the
/// scope the endpoint was FOUND in — and the endpoint's sub-requests resolve from
/// its own level outward. A `Level` is that construct, explicit and opt-in:
/// nothing changes in a kernel until a host wraps a space in one.
///
/// An endpoint found inside a level runs in its **resolved scope**: the corridors
/// the host injected for the request, unchanged and whole (host-chosen context —
/// a temporal corridor, a game, a principal — still stands in for any name); then
/// the level it was found in and each enclosing level outward, each consulted as
/// its own space, **without** the guard it was entered through; then the root,
/// unless the chain is severed. An endpoint found outside every level gets exactly
/// the chain it got before levels existed.
///
/// # Module-relative names and private internals
///
/// The shape is `Mount(prefix, Level(name, inner))`. A request from outside must
/// pass the prefix guard; a sub-request from an endpoint inside the level resolves
/// at the level itself, so a short internal name reaches its siblings without
/// matching the prefix. The internals are invisible outside because the guard
/// still stands between the outside and the level. Capabilities are unchanged:
/// every sub-request still carries the attenuated capability, and the declared
/// floor still applies.
///
/// ```
/// use std::sync::Arc;
/// use futures::executor::block_on;
/// use ikigai_core::{
///     AsyncFnEndpoint, Capability, EndpointSpace, Error, Exact, FnEndpoint, Iri, Kernel, Level,
///     Mount, ReprType, Representation, Request, Verb,
/// };
///
/// fn text(s: &str) -> Representation {
///     Representation::new(ReprType::new("text/plain"), s.as_bytes().to_vec())
/// }
/// // The module's public door sources a PRIVATE name — one not under its prefix.
/// let public = AsyncFnEndpoint::new("public", |inv| {
///     Box::pin(async move { inv.source(&Iri::parse("urn:internal:helper").unwrap()).await })
/// });
/// let module = EndpointSpace::new()
///     .bind(Exact::new("urn:mod:public"), public)
///     .bind(Exact::new("urn:internal:helper"), FnEndpoint::new("helper", |_| Ok(text("private"))));
/// let kernel = Kernel::new(Arc::new(Mount::new(
///     "urn:mod:",
///     Arc::new(Level::new(Iri::parse("urn:example:level:mod").unwrap(), Arc::new(module))),
/// )));
/// let cap = Capability::root();
/// let get = |name: &str| Request::new(Verb::Source, Iri::parse(name).unwrap());
///
/// // Reachable from inside: the public door's sub-request resolves at its level.
/// assert_eq!(block_on(kernel.issue(get("urn:mod:public"), &cap)).unwrap().bytes, b"private");
/// // Unreachable from outside: the guard still stands between the caller and the level.
/// let err = block_on(kernel.issue(get("urn:internal:helper"), &cap)).unwrap_err();
/// assert!(matches!(err, Error::Unresolved(_)));
/// ```
///
/// # A level is always named, and the name is a claim
///
/// The name enters the cache key: a sub-request issued from inside level L may
/// resolve a short name differently from the same name issued from level M, so
/// the chain's [fingerprint](Scope::fingerprint) covers the level stack by name.
/// It is the claim every name makes here — *same name ⇒ same doors* — and it is
/// the level's [`id`](Space::id), what a hit through it reports as
/// [`answered_by`](Resolved::answered_by) when nothing inside named itself, and
/// the IRI `urn:kernel:topology` names its `ik:Level` node by.
///
/// `Mount`, `Fallback`, `Rewrite`, `Alias` and `Limit` are not levels and keep
/// their meaning; neither does naming a space make it one.
pub struct Level {
    core: Arc<LevelCore>,
}

impl Level {
    /// A level named `name` over `inner`.
    pub fn new(name: Iri, inner: Arc<dyn Space>) -> Self {
        Level {
            core: Arc::new(LevelCore {
                name,
                serial: LEVEL_SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                inner,
                seals: Vec::new(),
                namespace: None,
            }),
        }
    }

    /// **Seal** names in this level's own namespace (builder): a name under any of
    /// `prefixes` is answered by this level or not at all. Every OTHER level skips
    /// it — a sub-request from inside module N for this level's sealed name reaches
    /// this level's real binding, never a copy in N — and from the root it is
    /// answered only through this level. The host's injected corridors can still
    /// stand in for it, as for every sealed name (host authority).
    ///
    /// Two rules make a module's seals safe, both checked when the kernel is built
    /// and refused there ([`SealError`](crate::SealError)), naming what collided:
    ///
    /// - **Only inside its own namespace** — the prefix it is mounted under (the
    ///   `Mount` around it), or one the host accepted with
    ///   [`in_namespace`](Self::in_namespace). A module that tries to seal
    ///   `urn:sign:` is refused: sealing someone else's names would be squatting,
    ///   the exact attack sealing exists to stop.
    /// - **No overlaps.** Every sealed prefix has exactly one owner — core, the
    ///   host, or one level. A claim equal to, inside, or enclosing another owner's
    ///   is refused, naming both; core's and the host's are checked first, so a
    ///   module can never take one of theirs.
    ///
    /// ```should_panic
    /// use std::sync::Arc;
    /// use ikigai_core::{EndpointSpace, Iri, Kernel, Level, Mount};
    ///
    /// // Mounted under `urn:mod:`, the module tries to seal the signing namespace.
    /// let module = Level::new(Iri::parse("urn:example:level:mod").unwrap(), Arc::new(EndpointSpace::new()))
    ///     .sealing(["urn:sign:"]);
    /// let _ = Kernel::new(Arc::new(Mount::new("urn:mod:", Arc::new(module)))); // refused
    /// ```
    pub fn sealing<I, S>(mut self, prefixes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let core = Arc::get_mut(&mut self.core).expect("a level is configured before it is shared");
        core.seals.extend(prefixes.into_iter().map(Into::into));
        if !core.seals.is_empty() {
            crate::seal::SEALING_LEVELS.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self
    }

    /// Accept `prefix` as this level's namespace (builder) — **the host's call**:
    /// what the level may [seal](Self::sealing) when it is not mounted under the
    /// prefix, or should seal under a narrower one. A module declares the
    /// namespace it wants; the host that builds the tree grants it by calling this.
    /// It changes nothing about resolution: the `Mount` still guards the way in.
    pub fn in_namespace(mut self, prefix: impl Into<String>) -> Self {
        Arc::get_mut(&mut self.core)
            .expect("a level is configured before it is shared")
            .namespace = Some(prefix.into());
        self
    }

    /// The level's name.
    pub fn name(&self) -> &Iri {
        &self.core.name
    }
}

impl Space for Level {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        match self.core.inner.resolve(request, scope) {
            Resolution::Hit(mut hit) => {
                if hit.answered_by.is_none() {
                    hit.answered_by = Some(self.core.name.clone());
                }
                Resolution::Hit(hit.within(self))
            }
            Resolution::Miss => Resolution::Miss,
        }
    }

    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        self.core.inner.entries()
    }

    fn enumerate(&self) -> crate::Enumeration {
        self.core.inner.enumerate()
    }

    fn id(&self) -> Option<Iri> {
        Some(self.core.name.clone())
    }

    fn topology(&self) -> Topology {
        self.core.topology()
    }
}

/// The boxed rewrite rule behind a [`Rewrite`] space.
type RewriteRule = Box<dyn Fn(&Iri) -> Option<Iri> + Send + Sync>;

/// Rewrite a request's target IRI before delegating to an inner space. The rule
/// returns `Some(new_target)` to rewrite, or `None` to pass the request through
/// unchanged.
///
/// A rewrite it performs is **reported** on the [`Resolved`] as its
/// [`canonical`](Resolved::canonical) name, so a kernel keys the cache and the
/// dependency on the backing resource rather than giving the two names an
/// entry and a thread each. See [`Alias`](crate::Alias) for the table-driven form
/// with observability, refusals, and a catalog story.
pub struct Rewrite {
    rule: RewriteRule,
    inner: Arc<dyn Space>,
    id: Option<Iri>,
}

impl Rewrite {
    /// Rewrite targets for `inner` using `rule`.
    pub fn new(
        inner: Arc<dyn Space>,
        rule: impl Fn(&Iri) -> Option<Iri> + Send + Sync + 'static,
    ) -> Self {
        Rewrite {
            rule: Box::new(rule),
            inner,
            id: None,
        }
    }

    /// Claim an identity for this rewrite (builder) — a claim, same name ⇒ same
    /// doors; see [`EndpointSpace::named`].
    pub fn named(mut self, id: Iri) -> Self {
        self.id = Some(id);
        self
    }
}

impl Space for Rewrite {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        let resolution = match (self.rule)(&request.target) {
            Some(new_target) => {
                let mut rewritten = request.clone();
                rewritten.target = new_target.clone();
                match self.inner.resolve(&rewritten, scope) {
                    // Whoever rewrote the name reports it. An inner space that
                    // rewrote further has already named the resource actually
                    // reached, and `with_canonical` keeps that one.
                    Resolution::Hit(hit) => Resolution::Hit(hit.with_canonical(new_target)),
                    Resolution::Miss => Resolution::Miss,
                }
            }
            None => self.inner.resolve(request, scope),
        };
        // The innermost named space answered; this one only fills an absence.
        answered(resolution, &self.id)
    }

    fn id(&self) -> Option<Iri> {
        self.id.clone()
    }

    /// The rule is a closure, so the table is opaque: the node says a rewrite
    /// happens here and what it encloses, and nothing about τ.
    fn topology(&self) -> Topology {
        Topology::new(SpaceKind::Rewrite)
            .with_id(self.id.clone())
            .child(self.inner.topology())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins;
    use crate::grammar::{Exact, UriTemplate};

    #[test]
    fn scope_fingerprint_skips_only_adjacent_copies_of_the_same_level() {
        let level = |name| Level::new(Iri::parse(name).unwrap(), Arc::new(EndpointSpace::new()));
        let m = level("urn:level:m").core;
        let n = level("urn:level:n").core;
        let other_m = level("urn:level:m").core;
        let fingerprint = |levels: Vec<Arc<LevelCore>>| {
            Scope::empty()
                .descend(LevelPath(levels.into_iter().map(LevelFrame::new).collect()))
                .fingerprint()
        };

        assert_eq!(
            fingerprint(vec![m.clone(), m.clone(), n.clone(), n.clone(), m.clone()]),
            fingerprint(vec![m.clone(), n.clone(), m.clone()]),
        );
        assert_ne!(
            fingerprint(vec![m.clone(), n.clone(), m.clone()]),
            fingerprint(vec![m.clone(), n]),
        );
        assert_ne!(fingerprint(vec![m.clone(), other_m]), fingerprint(vec![m]),);
    }

    /// A frame of `core` found under `lists` (ledger #5674, third round).
    fn narrowed_frame(core: &Arc<LevelCore>, lists: &[&[&str]]) -> LevelFrame {
        let mut frame = LevelFrame::new(Arc::clone(core));
        for list in lists {
            frame
                .outside
                .push(Arc::new(list.iter().map(|s| s.to_string()).collect()));
        }
        frame
    }

    #[test]
    fn a_chain_with_no_narrow_keeps_its_fingerprint() {
        let m = Level::new(
            Iri::parse("urn:level:m").unwrap(),
            Arc::new(EndpointSpace::new()),
        )
        .core;
        let scope = Scope::empty().descend(LevelPath(vec![LevelFrame::new(m)]));
        // The bytes the whole key hashed before the narrowing was part of it.
        let mut before = blake3::Hasher::new();
        crate::hashing::feed_u8(&mut before, 1);
        crate::hashing::feed_u8(&mut before, 3);
        before.update(&0u64.to_le_bytes());
        crate::hashing::feed_str(&mut before, "urn:level:m");
        let before = u64::from_le_bytes(before.finalize().as_bytes()[..8].try_into().unwrap());
        assert_eq!(scope.fingerprint(), before);
        // And the prefix's: the level, then the root.
        let mut before = blake3::Hasher::new_derive_key("ikigai.consulted-prefix.v0");
        crate::hashing::feed_u8(&mut before, 2);
        crate::hashing::feed_str(&mut before, "urn:level:m");
        crate::hashing::feed_u8(&mut before, 4);
        let before = u64::from_le_bytes(before.finalize().as_bytes()[..8].try_into().unwrap());
        assert_eq!(scope.prefix_fingerprint(2, false), before);
    }

    #[test]
    fn different_narrowings_of_one_level_hash_apart() {
        let m = Level::new(
            Iri::parse("urn:level:m").unwrap(),
            Arc::new(EndpointSpace::new()),
        )
        .core;
        let shapes: [&[&[&str]]; 5] = [
            &[],
            &[&["urn:cap:a"]],
            &[&["urn:cap:a", "urn:cap:b"]],
            &[&["urn:cap:a"], &["urn:cap:b"]],
            &[&["urn:cap:a"], &[]],
        ];
        let scopes: Vec<Scope> = shapes
            .iter()
            .map(|lists| Scope::empty().descend(LevelPath(vec![narrowed_frame(&m, lists)])))
            .collect();
        for (i, a) in scopes.iter().enumerate() {
            for (j, b) in scopes.iter().enumerate().skip(i + 1) {
                assert_ne!(a.fingerprint(), b.fingerprint(), "{i} and {j}");
                for r in [1, 2] {
                    assert_ne!(
                        a.prefix_fingerprint(r, false),
                        b.prefix_fingerprint(r, false),
                        "{i} and {j}, prefix {r}"
                    );
                }
            }
        }
    }

    /// Why `descend`'s `dedup_by` compares the frames' narrowing: two adjacent copies of
    /// one level found under different `Narrow`s stay two frames, so the chain keeps the
    /// narrowing of each. Without the comparison the path below collapses to its bare
    /// copy and the chain is the one a level found under no `Narrow` gets, with its key.
    #[test]
    fn adjacent_copies_of_a_level_narrowed_differently_stay_apart() {
        let m = Level::new(
            Iri::parse("urn:level:m").unwrap(),
            Arc::new(EndpointSpace::new()),
        )
        .core;
        let both = Scope::empty().descend(LevelPath(vec![
            narrowed_frame(&m, &[]),
            narrowed_frame(&m, &[&["urn:cap:a"]]),
        ]));
        let bare = Scope::empty().descend(LevelPath(vec![narrowed_frame(&m, &[])]));
        assert_eq!(both.levels().len(), 2);
        assert_ne!(both.fingerprint(), bare.fingerprint());
    }

    /// Why `LevelPath::same_as` compares the frames' narrowing: a chain already in a
    /// level, descending into the same level found under a `Narrow`, is not reused.
    /// Without the comparison `descend` hands back the bare chain, and its key.
    #[test]
    fn descending_into_a_level_under_a_narrow_does_not_reuse_the_bare_chain() {
        let m = Level::new(
            Iri::parse("urn:level:m").unwrap(),
            Arc::new(EndpointSpace::new()),
        )
        .core;
        let bare = Scope::empty().descend(LevelPath(vec![narrowed_frame(&m, &[])]));
        let narrowed = bare.descend(LevelPath(vec![narrowed_frame(&m, &[&["urn:cap:a"]])]));
        assert_ne!(narrowed.fingerprint(), bare.fingerprint());
        assert!(narrowed.levels().is_narrowed());
    }

    #[test]
    fn endpoint_space_enumerates_its_bindings() {
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:test:to-upper"), builtins::to_upper())
            .bind(
                UriTemplate::parse("urn:demo:echo/{message}").unwrap(),
                builtins::echo(),
            );
        let entries = space.entries().expect("enumerable");
        assert_eq!(
            entries,
            vec![
                SpaceEntry::new("urn:test:to-upper", "to-upper"),
                SpaceEntry::new("urn:demo:echo/{message}", "echo"),
            ]
        );
    }

    #[test]
    fn fallback_concatenates_enumerable_members_in_order() {
        let a = Arc::new(EndpointSpace::new().bind(Exact::new("urn:a"), builtins::to_upper()));
        let b = Arc::new(EndpointSpace::new().bind(Exact::new("urn:b"), builtins::reverse_list()));
        let entries = Fallback::new(vec![a, b]).entries().expect("enumerable");
        let patterns: Vec<&str> = entries.iter().map(|e| e.pattern.as_str()).collect();
        assert_eq!(patterns, ["urn:a", "urn:b"]);
    }

    #[test]
    fn chain_listing_keeps_consulted_gaps_and_the_first_binding_only() {
        let opaque = |name: &str| -> Arc<dyn Space> {
            Arc::new(
                Rewrite::new(Arc::new(EndpointSpace::new()), |_| None)
                    .named(Iri::parse(name).unwrap()),
            )
        };
        let root = opaque("urn:test:root");
        let scope = Scope::empty()
            .with(Arc::new(
                EndpointSpace::new().bind(Exact::new("urn:test:x"), builtins::to_upper()),
            ))
            .with(opaque("urn:test:corridor"))
            .with(Arc::new(
                EndpointSpace::new().bind(Exact::new("urn:test:x"), builtins::reverse_list()),
            ));
        let view = scope.view(None, &root);
        let listing = view.enumerate();
        assert_eq!(listing.entries, view.entries().unwrap());
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].endpoint, builtins::reverse_list().name());
        assert_eq!(listing.gaps.len(), 2);
        assert_eq!(listing.gaps[0].at.as_deref(), Some("urn:test:corridor"));
        assert_eq!(listing.gaps[1].at.as_deref(), Some("urn:test:root"));
        let severed = scope.sever().view(None, &root).enumerate();
        assert_eq!(severed.gaps, listing.gaps[..1]);
        assert_eq!(severed.entries, listing.entries);
    }

    #[test]
    fn space_module_segments_are_checked() {
        for good in [
            "fn",
            "sparql",
            "sexpr:arrangement",
            "a11y",
            "cms-web",
            "x:y:z",
        ] {
            assert_eq!(check_space_module(good), Ok(()), "{good}");
        }
        for bad in [
            "",
            "ikigai-fn",
            "Fn",
            "fn:",
            ":fn",
            "a::b",
            "-fn",
            "fn-",
            "f n",
            "fn/x",
            "f_n",
        ] {
            assert!(
                check_space_module(bad).is_err(),
                "{bad:?} should be refused"
            );
        }
    }

    #[test]
    fn rewrite_is_not_enumerable() {
        let inner = Arc::new(EndpointSpace::new().bind(Exact::new("urn:x"), builtins::to_upper()));
        assert!(Rewrite::new(inner, |_iri| None).entries().is_none());
    }

    /// The interception-overlay shape: a governor OWNS its inner space and is
    /// generic over it, the way every one in `ikigai-throttle` is written.
    struct Governor<S: Space>(S);

    impl<S: Space> Space for Governor<S> {
        fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
            self.0.resolve(request, scope)
        }

        fn entries(&self) -> Option<Vec<SpaceEntry>> {
            self.0.entries()
        }
    }

    #[test]
    fn a_governor_stacks_on_an_already_erased_space() {
        // ★ The wall this closes: the composition algebra hands back
        // `Arc<dyn Space>`, so without `impl Space for Arc<S>` an overlay written
        // `impl<S: Space>` could not be put on top of anything composed — it would
        // need a hand-written delegating newtype per stack.
        let erased: Arc<dyn Space> =
            Arc::new(EndpointSpace::new().bind(Exact::new("urn:x"), builtins::to_upper()));
        let stacked = Governor(Arc::clone(&erased));

        let hit = stacked.resolve(
            &Request::new(crate::Verb::Source, Iri::parse("urn:x").unwrap()),
            &Scope::empty(),
        );
        assert!(matches!(hit, Resolution::Hit(_)));
        assert_eq!(
            stacked.entries().expect("enumerable")[0].pattern,
            "urn:x",
            "the blanket impl must forward `entries`, not fall back to the default `None`"
        );

        // And re-erasing composes: a governor over an erased space is itself a
        // space, so the next layer up sees no difference.
        let restacked = Governor(Arc::new(stacked) as Arc<dyn Space>);
        assert!(matches!(
            restacked.resolve(
                &Request::new(crate::Verb::Source, Iri::parse("urn:x").unwrap()),
                &Scope::empty()
            ),
            Resolution::Hit(_)
        ));
    }

    // ---- the limiter ----------------------------------------------------------

    fn source(target: &str) -> Request {
        Request::new(crate::Verb::Source, Iri::parse(target).unwrap())
    }

    /// `Scope::members`, `Scope::consulted` and the positions `resolve_observed`
    /// reports are three statements of one order — the one `urn:kernel:explain`
    /// relies on to say which member did what, and the order of the topology's
    /// `{chain}:layer:{n}` cells. Pinned on a chain with host corridors and the
    /// root, and on a confined chain, where the root is gone.
    #[test]
    fn chain_members_follow_the_consulted_order() {
        let leaf = |name: &str| -> Arc<dyn Space> {
            Arc::new(EndpointSpace::new().bind(Exact::new(name), builtins::to_upper()))
        };
        let root = leaf("urn:t:root");
        let named = Iri::parse("urn:ctx:a").unwrap();
        let scope = Scope::empty()
            .with_named(named.clone(), leaf("urn:t:a"))
            .with(leaf("urn:t:b"));
        let same_order = |scope: &Scope| {
            let members = scope.members(&root);
            let consulted: Vec<_> = scope.consulted(&root).collect();
            assert_eq!(members.len(), consulted.len());
            for (member, space) in members.iter().zip(consulted) {
                assert!(Arc::ptr_eq(&member.space, space), "{}", member.label);
            }
            members
        };
        let members = same_order(&scope);
        let labels: Vec<&str> = members.iter().map(|m| m.label.as_str()).collect();
        assert!(labels[0].starts_with("_:"), "{labels:?}");
        assert_eq!(&labels[1..], ["urn:ctx:a", "root"]);
        assert_eq!(members[1].id.as_ref(), Some(&named));

        // A name only the root binds: every member ahead of it reported as a miss,
        // at the position `members` lists it.
        let mut seen = Vec::new();
        let hit =
            scope.resolve_observed(&source("urn:t:root"), &root, &Seals::default(), |at, c| {
                seen.push((at, c))
            });
        assert!(matches!(hit, Ok(Resolution::Hit(_))));
        assert_eq!(
            seen,
            [
                (0, Consulted::Miss),
                (1, Consulted::Miss),
                (2, Consulted::Hit)
            ]
        );
        // A hit stops the walk: nothing after it is reported.
        let mut seen = Vec::new();
        let _ = scope.resolve_observed(&source("urn:t:b"), &root, &Seals::default(), |at, c| {
            seen.push((at, c))
        });
        assert_eq!(seen, [(0, Consulted::Hit)]);

        // Confined: the root is cut off, and members says so by not listing it.
        let confined = scope.confined(Iri::parse("urn:ctx:c").unwrap(), leaf("urn:t:c"));
        let members = same_order(&confined);
        assert!(members.iter().all(|m| m.label != "root"));
    }

    /// `member_ids` is a third copy of the walk's order (beside `consulted` and
    /// `members`), so it is pinned against the walk itself (ledger #4984, review of
    /// PR 451): on a chain of host corridors (named and anonymous), levels and a
    /// confined corridor, and on the same chain open to the root, the member a name
    /// is bound in is the `member_ids` entry at the position `resolve_observed`
    /// reports its hit at.
    #[test]
    fn member_ids_follow_the_positions_the_walk_reports() {
        let iri = |name: &str| Iri::parse(name).unwrap();
        let leaf = |name: &str| -> Arc<dyn Space> {
            Arc::new(EndpointSpace::new().bind(Exact::new(name), builtins::to_upper()))
        };
        let l1 = Level::new(iri("urn:level:l1"), leaf("urn:t:l1"));
        let l2 = Level::new(iri("urn:level:l2"), leaf("urn:t:l2"));
        let root = leaf("urn:t:root");
        let host = || {
            Scope::empty()
                .with_named(iri("urn:ctx:a"), leaf("urn:t:a"))
                .with(leaf("urn:t:anon"))
                .with_named(iri("urn:ctx:b"), leaf("urn:t:b"))
        };
        let named = |name: &str| CorridorIdentity::Named(iri(name));
        let hit_at = |scope: &Scope, name: &str| {
            let mut hit = None;
            let resolution =
                scope.resolve_observed(&source(name), &root, &Seals::default(), |at, c| {
                    if c == Consulted::Hit {
                        hit = Some(at);
                    }
                });
            assert!(matches!(resolution, Ok(Resolution::Hit(_))), "{name}");
            hit.expect(name)
        };
        let check = |scope: &Scope, last: (&str, MemberId)| {
            let ids = scope.member_ids();
            assert_eq!(ids.len(), scope.member_count());
            let expected = [
                ("urn:t:b", Some(MemberId::Host(named("urn:ctx:b")))),
                ("urn:t:anon", None),
                ("urn:t:a", Some(MemberId::Host(named("urn:ctx:a")))),
                ("urn:t:l1", Some(MemberId::Level(iri("urn:level:l1")))),
                ("urn:t:l2", Some(MemberId::Level(iri("urn:level:l2")))),
                (last.0, Some(last.1)),
            ];
            assert_eq!(ids.len(), expected.len(), "{ids:?}");
            for (position, (name, id)) in expected.into_iter().enumerate() {
                assert_eq!(hit_at(scope, name), position, "{name}");
                match id {
                    Some(id) => assert_eq!(ids[position], id, "{name}"),
                    None => assert!(
                        matches!(
                            ids[position],
                            MemberId::Host(CorridorIdentity::Anonymous(_))
                        ),
                        "{name}: {:?}",
                        ids[position]
                    ),
                }
            }
        };
        check(
            &host()
                .confined(iri("urn:ctx:c"), leaf("urn:t:c"))
                .descend_into(&[&l1, &l2]),
            ("urn:t:c", MemberId::Confined(named("urn:ctx:c"))),
        );
        check(
            &host().descend_into(&[&l1, &l2]),
            ("urn:t:root", MemberId::Root),
        );
    }

    #[test]
    fn a_limiter_hits_bottom_inside_its_family_and_misses_outside_it() {
        let by_prefix = Limit::new("urn:personal:");
        match by_prefix.resolve(&source("urn:personal:x"), &Scope::empty()) {
            Resolution::Hit(hit) => {
                assert!(hit.endpoint.is_limiter());
                assert!(hit.canonical.is_none(), "a limiter rewrites nothing");
            }
            Resolution::Miss => panic!("a name in the family must hit ⊥, not fall through"),
        }
        assert!(matches!(
            by_prefix.resolve(&source("urn:public:x"), &Scope::empty()),
            Resolution::Miss
        ));

        // The grammar form takes what a binding takes.
        let by_grammar = Limit::matching(UriTemplate::parse("urn:doc:{id}:secret").unwrap());
        assert!(matches!(
            by_grammar.resolve(&source("urn:doc:7:secret"), &Scope::empty()),
            Resolution::Hit(hit) if hit.endpoint.is_limiter()
        ));
        assert!(matches!(
            by_grammar.resolve(&source("urn:doc:7"), &Scope::empty()),
            Resolution::Miss
        ));
    }

    /// Ledger #5175: a prefix written without a trailing separator covers its own
    /// segment, not a sibling name that merely shares its spelling.
    #[test]
    fn a_mount_at_a_prefix_without_a_separator_does_not_answer_a_sibling_name() {
        let inner: Arc<dyn Space> = Arc::new(
            EndpointSpace::new()
                .bind(
                    Exact::new("urn:notebook:person:alice"),
                    builtins::to_upper(),
                )
                .bind(
                    Exact::new("urn:notebook:person:alice:x"),
                    builtins::to_upper(),
                )
                .bind(
                    Exact::new("urn:notebook:person:alicex:x"),
                    builtins::to_upper(),
                ),
        );
        let mount = Mount::new("urn:notebook:person:alice", inner);
        for inside in ["urn:notebook:person:alice", "urn:notebook:person:alice:x"] {
            assert!(
                matches!(
                    mount.resolve(&source(inside), &Scope::empty()),
                    Resolution::Hit(_)
                ),
                "{inside} is under the mount"
            );
        }
        assert!(
            matches!(
                mount.resolve(&source("urn:notebook:person:alicex:x"), &Scope::empty()),
                Resolution::Miss
            ),
            "a sibling name is not under the mount"
        );
    }

    #[test]
    fn a_limiter_on_a_prefix_without_a_separator_does_not_carve_out_a_sibling_name() {
        let limit = Limit::new("urn:notebook:person:alice");
        for inside in ["urn:notebook:person:alice", "urn:notebook:person:alice:x"] {
            assert!(
                matches!(
                    limit.resolve(&source(inside), &Scope::empty()),
                    Resolution::Hit(_)
                ),
                "{inside} is in the family"
            );
        }
        assert!(
            matches!(
                limit.resolve(&source("urn:notebook:person:alicex:x"), &Scope::empty()),
                Resolution::Miss
            ),
            "a sibling name is not in the family"
        );
        // A prefix that ends in a separator is unchanged.
        assert!(matches!(
            Limit::new("urn:notebook:person:")
                .resolve(&source("urn:notebook:person:bob"), &Scope::empty()),
            Resolution::Hit(_)
        ));
    }

    /// Ledger #5175, round 2: `#` and `?` are segment boundaries too, as the
    /// prefix's last character (a hash namespace) and as the next character of the
    /// name (an exact name's fragment and query forms).
    #[test]
    fn a_mount_treats_hash_and_query_as_segment_boundaries() {
        let names = [
            "http://ex.org/ns#Thing",
            "http://ex.org/ns?q",
            "http://ex.org/nsx#Thing",
            "urn:a",
            "urn:a#x",
            "urn:a?x",
            "urn:ab#x",
        ];
        let inner = || -> Arc<dyn Space> {
            Arc::new(names.iter().fold(EndpointSpace::new(), |space, name| {
                space.bind(Exact::new(*name), builtins::to_upper())
            }))
        };
        let hits = |prefix: &str, name: &str| {
            matches!(
                Mount::new(prefix, inner()).resolve(&source(name), &Scope::empty()),
                Resolution::Hit(_)
            )
        };
        assert!(hits("http://ex.org/ns#", "http://ex.org/ns#Thing"));
        assert!(!hits("http://ex.org/ns#", "http://ex.org/nsx#Thing"));
        assert!(hits("http://ex.org/ns?", "http://ex.org/ns?q"));
        assert!(hits("urn:a", "urn:a#x"));
        assert!(hits("urn:a", "urn:a?x"));
        assert!(!hits("urn:a", "urn:ab#x"));
    }

    #[test]
    fn a_limiter_treats_hash_and_query_as_segment_boundaries() {
        let carved = |prefix: &str, name: &str| {
            matches!(
                Limit::new(prefix).resolve(&source(name), &Scope::empty()),
                Resolution::Hit(_)
            )
        };
        assert!(carved("http://ex.org/ns#", "http://ex.org/ns#Thing"));
        assert!(!carved("http://ex.org/ns#", "http://ex.org/nsx#Thing"));
        assert!(carved("http://ex.org/ns?", "http://ex.org/ns?q"));
        assert!(carved("urn:a", "urn:a#x"));
        assert!(carved("urn:a", "urn:a?x"));
        assert!(!carved("urn:a", "urn:ab#x"));
    }

    /// The routing rule takes `#` and `?` as boundaries; a delegation grant
    /// deliberately does not, so its authority is unchanged.
    #[test]
    fn routing_and_grants_differ_only_on_hash_and_query() {
        for (prefix, name) in [
            ("http://ex.org/ns#", "http://ex.org/ns#Thing"),
            ("urn:a", "urn:a#x"),
            ("urn:a", "urn:a?x"),
        ] {
            assert!(under_prefix(prefix, name), "{name} is under {prefix}");
            assert!(
                !crate::grant::covers(prefix, name),
                "a grant on {prefix} does not cover {name}"
            );
        }
        for (prefix, name, under) in [
            ("urn:a", "urn:a", true),
            ("urn:a", "urn:a:b", true),
            ("urn:a", "urn:a/b", true),
            ("urn:a:", "urn:a:b", true),
            ("urn:a", "urn:ab", false),
        ] {
            assert_eq!(under_prefix(prefix, name), under);
            assert_eq!(crate::grant::covers(prefix, name), under);
        }
    }

    #[test]
    fn a_limiter_is_enumerable_and_binds_nothing() {
        // `Some(vec![])`, not `None`: the limiter's family is fully known — nothing
        // in it is reachable — so it must not make a `Fallback` of limiters and
        // rewrites read as "cannot say".
        assert_eq!(Limit::new("urn:personal:").entries(), Some(Vec::new()));
        let s = Arc::new(EndpointSpace::new().bind(Exact::new("urn:personal:x"), builtins::echo()));
        let fallback = Fallback::new(vec![Arc::new(Limit::new("urn:personal:")), s]);
        // The raw concatenation still lists the pattern — it is a list of what is
        // BOUND; the walks that compute reach subtract it (see `select::probe`).
        assert_eq!(
            fallback.entries().expect("enumerable"),
            vec![SpaceEntry::new("urn:personal:x", "echo")]
        );
        // …and resolution stops on ⊥ before the later member is consulted.
        assert!(matches!(
            fallback.resolve(&source("urn:personal:x"), &Scope::empty()),
            Resolution::Hit(hit) if hit.endpoint.is_limiter()
        ));
    }

    #[test]
    fn a_decorated_limiter_is_still_a_limiter() {
        // A governor wraps every endpoint it fronts with a type of its own; that
        // type's `is_limiter()` is the trait default, `false`. If decoration
        // reached ⊥, stacking a governor over a limited family would silently
        // un-limit it. So `map_endpoint` forwards a hit on ⊥ without running the
        // wrapper, and `with_endpoint` keeps ⊥ whatever it is offered.
        struct Wrapped(Arc<dyn Endpoint>);
        #[async_trait::async_trait]
        impl Endpoint for Wrapped {
            async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
                self.0.invoke(inv).await
            }
        }
        let wrapped = std::sync::atomic::AtomicU32::new(0);
        let limited = Fallback::new(vec![
            Arc::new(Limit::new("urn:personal:")),
            Arc::new(EndpointSpace::new().bind(Exact::new("urn:personal:x"), builtins::echo())),
        ]);
        let wrap = |endpoint: Arc<dyn Endpoint>| -> Arc<dyn Endpoint> {
            wrapped.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Arc::new(Wrapped(endpoint))
        };

        let hit = limited
            .resolve(&source("urn:personal:x"), &Scope::empty())
            .map_endpoint(wrap);
        assert!(matches!(&hit, Resolution::Hit(hit) if hit.endpoint.is_limiter()));
        assert_eq!(
            wrapped.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the wrapper must not run for a hit on ⊥"
        );

        let Resolution::Hit(hit) = hit else {
            unreachable!()
        };
        let kept = hit.with_endpoint(Arc::new(Wrapped(Arc::new(builtins::echo()))));
        assert!(
            kept.endpoint.is_limiter(),
            "`with_endpoint` substituted ⊥ away"
        );

        // The ordinary case is untouched: a real door IS decorated.
        let public = EndpointSpace::new().bind(Exact::new("urn:public:x"), builtins::echo());
        let hit = public
            .resolve(&source("urn:public:x"), &Scope::empty())
            .map_endpoint(wrap);
        assert!(matches!(&hit, Resolution::Hit(hit) if !hit.endpoint.is_limiter()));
        assert_eq!(wrapped.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn bottom_invoked_directly_answers_unresolved() {
        // A harness that matches `Resolution` itself and invokes a hit without
        // asking `is_limiter` — every consumer written before limiters existed —
        // still gets the kernel's answer, not a panic and not a representation.
        let Resolution::Hit(hit) =
            Limit::new("urn:personal:").resolve(&source("urn:personal:x"), &Scope::empty())
        else {
            panic!("in the family")
        };
        let request = source("urn:personal:x");
        let bindings = Bindings::new();
        let cap = crate::Capability::root();
        let inv = Invocation::detached(&request, &bindings, &cap);
        let err = futures::executor::block_on(hit.endpoint.invoke(&inv)).unwrap_err();
        assert!(matches!(err, Error::Unresolved(ref t) if t.as_str() == "urn:personal:x"));
    }
}
