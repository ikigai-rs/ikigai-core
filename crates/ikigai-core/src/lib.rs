//! `ikigai-core` — the resolution kernel spine.
//!
//! M0 establishes the identity model that everything else resolves through:
//!
//! - [`Iri`] — validated absolute resource identifiers
//! - [`Verb`] — the request verbs and their cacheability
//! - [`ArgRef`] — by-reference / inline / content-addressed arguments
//! - [`Request`] / [`RequestId`] — a request and its content-addressed identity
//! - [`Representation`] / [`ReprType`] / [`ContentId`] — a typed value and its content address
//! - [`Capability`] — the unforgeable authority handle (shape only in M0)
//!
//! The identity model is content-addressed: equal inputs collapse to equal
//! identities, so caching and de-duplication fall out by construction.
//!
//! M1 adds resolution: a [`Request`] is matched by a [`Grammar`] within a
//! [`Space`] to an [`Endpoint`] that produces a [`Representation`]. Spaces
//! compose via [`Mount`] (union), [`Fallback`] (first hit), [`Rewrite`]
//! (preimage) and [`Limit`] (difference: a family carved out of a chain, by
//! structure).
//!
//! [`Scope`] is the resolution **chain** a request is resolved in — corridors a
//! host injects ahead of the root ([`Kernel::issue_in`]), or a chain with the
//! root cut off ([`Confine`], [`Invocation::confine`]) inside which anything
//! unbound is unresolvable rather than denied.
//!
//! A space may claim an identity (`.named(iri)`, [`Space::id`]) and reports its
//! structure ([`Space::topology`], a [`Topology`] tree), so the arrangement itself
//! is a resource: `urn:kernel:topology` renders the chain a request sees as a
//! graph, and a hit reports which space answered ([`Resolved::answered_by`]).
//! The same graph comes back IN as a **declaration**: [`build`] turns a
//! [`Topology`] into a live space from a [`Registry`] of endpoints the host
//! provides, and `Topology::from_turtle` (the `declare` feature) reads one — so
//! the arrangement around the endpoints can be data rather than code.
//!
//! A name is a cache claim — *any space named `n` holds the same doors* — so a
//! name goes on only where it is known to be true. A configuration-free module
//! space names itself under [`SPACE_PREFIX`] (`urn:iki:space:<crate without
//! ikigai->`, built by [`space_iri`]); an instance-built, parameterized or stateful
//! constructor stays anonymous and the host names what it builds; a different set
//! of doors gets a different name or none, and [`EndpointSpace::bind`] drops a name
//! for that reason. The whole rule is on [`Space::id`].
//!
//! [`alias`] adds **logical rewrite** on that same composition primitive: a stable
//! logical URI ([`Alias`] over an [`AliasTable`]) resolves to a different backing
//! resource without the caller knowing — the mechanism that lets a namespace
//! migration be a transition window instead of a flag day.
//!
//! [`cache`] holds what the kernel keeps: the representation cache with its
//! golden-thread validity, its bound, and the [`CachePolicy`] a host installs to
//! decide what is worth keeping.
//!
//! [`listen`] tells a host when a golden thread is cut and what the cut
//! invalidated — a bounded queue the host drains or awaits ([`Kernel::listen`]),
//! so it can recompute before the first reader or push a change to a page.
//!
//! Beside the resolution spine, [`config`] holds the config-home path algebra —
//! pure path computation, no I/O — so hosts, modules and tools that do not depend
//! on one another still agree on where configuration lives.
//!
//! # Naming conventions
//!
//! Three namespaces, three conventions — and the first two are easy to conflate,
//! which is how this section came to contradict [`Description::id`] for a while:
//!
//! - **Resource names** — a bound IRI's own segment and the matching
//!   [`Description::id`] (`tag-suggest`, `kernel-catalog`) — are a short **noun in
//!   `kebab-case`**. A noun because a resource is a thing you resolve, not a
//!   procedure you call; `kebab-case` because these are published names — the MCP
//!   projection derives an agent's tool names from the id — and they read across
//!   IRIs, shells and tool lists without casing surprises. [`Description::id`]
//!   records what is *enforced* about one (nothing but IRI-safety) as against what
//!   is convention.
//! - **RDF vocabulary terms** — the classes and properties an emitted graph uses,
//!   e.g. `ik:Endpoint`, `ik:requires` — keep RDF-idiomatic casing: `PascalCase`
//!   for classes, `lowerCamelCase` for properties. That convention belongs to the
//!   vocabulary, not to resource naming, and applying it to endpoint names is the
//!   mistake this crate made.
//! - **Rust identifiers** use `snake_case` and `PascalCase` per Rust convention.
//!
//! A constructor's `snake_case` name and its resource name therefore agree up to
//! the separator: the kernel's own operations describe themselves as `kernel-cut`,
//! `kernel-catalog`, `kernel-actions`, and [`builtins::to_upper`] builds
//! `to-upper`. The [`builtins`] once carried the `lowerCamelCase` ids `toUpper`
//! and `reverseList` from before the convention settled; they were renamed in one
//! coordinated ecosystem-wide wave because the ids are live MCP tool names, and
//! renaming one moves an agent's tool list.
//!
//! # Lock poisoning
//!
//! The kernel's interior state (the cache, the tracer slot, the uncached log, the
//! floor memo, the listeners) sits behind `std::sync` locks, and every acquisition
//! is `.expect("… lock")`: **a poisoned lock is propagated as a panic, never
//! recovered** with `PoisonError::into_inner`. A lock is poisoned only when a
//! thread panicked while holding it: a bug in the kernel's own bookkeeping, or in
//! host code the kernel calls with a lock held, which is a [`CachePolicy`]
//! (`admit` and `victim` run with the cache locked). Either way the state it
//! guarded may be half-written: a cache entry stored without its threads, a
//! generation bumped without its cut recorded. Serving on from that would trade a
//! loud failure for a wrong answer, and caching makes a wrong answer durable. No
//! ENDPOINT runs under a kernel lock, so an endpoint's panic never poisons one
//! ([`Invocation::scope_sync`] turns a sync endpoint's panic into an error). A
//! host that must survive a kernel or policy bug isolates the kernel (a process,
//! a restartable task) rather than expecting it to recover in place.
#![forbid(unsafe_code)]

pub mod alias;
mod arg;
mod body;
pub mod builtins;
pub mod cache;
mod cache_config;
mod cache_graph;
mod capability;
mod check;
mod coalesce;
pub use coalesce::{COALESCED_NOTE, COALESCED_NOTE_TEXT};
mod cone;
#[doc(hidden)]
pub use cone::ConeCensus;
pub mod config;
mod confine;
mod constraint;
mod content;
mod content_store;
mod contract;
mod declare;
mod describe;
mod dynamic;
mod endpoint;
mod error;
mod explain;
mod exposure;
mod forward;
mod grammar;
mod grant;
pub(crate) mod hashing;
pub mod idempotency;
mod inspect_graph;
mod iri;
mod kernel;
mod kernel_ops;
mod leaf;
pub mod listen;
pub mod listener;
mod media;
mod meta;
mod monotonic;
mod narrow;
mod outcome;
mod prefix;
mod redirect;
mod repr;
mod request;
mod run;
mod seal;
mod select;
mod space;
mod spill;
pub mod stream;
#[cfg(feature = "testkit")]
pub mod testkit;
mod thread_set;
mod topology;
mod uncached;
mod verb;

pub use alias::{
    Alias, AliasHop, AliasParseError, AliasRefusal, AliasRule, AliasTable, Canonical,
    FixedArgument, FixedValue, ResolveAt, RuleKind, DEFAULT_MAX_HOPS,
};
pub use arg::ArgRef;
pub use body::{Body, ByteStream, Replay};
/// The chunk type of a streamed [`Body`], re-exported so a producer needs no `bytes`
/// dependency of its own (and cannot pick a second copy of it).
pub use bytes::Bytes;
pub use cache::{
    CacheBound, CacheCounts, CacheEntry, CacheKey, CachePolicy, CacheRow, CostAware, CutSnapshot,
    DecayingCostAware, EntryFacts, EntryState, Fifo, Lru, Partitioned, ReprCache, ScanResistant,
};
pub use cache_config::{CacheConfig, CacheConfigError, PartitionConfig, CACHE_POLICIES};
pub use capability::{
    is_deny_scope, principal_scope, Capability, PrincipalError, MAX_PRINCIPAL_LEN,
    PRINCIPAL_SCOPE_PREFIX,
};
pub use check::{
    AcceptedBy, ProposedArgs, TransportArguments, Undeclared, Violation, ViolationKind,
    ViolationPath, GIVEN_TWICE, UNDECLARED_LISTED,
};
pub use confine::Confine;
pub use content::{ContentHasher, ContentId, ContentIdError};
pub use content_store::{ContentHandle, ContentStore, MemoryContentStore};
pub use contract::{
    canonical_contract_iri, canonical_match_iri, encode_name, match_iri, parse_contract_iri,
    parse_match_iri, CONTRACT_PREFIX, MATCH_PREFIX,
};
pub use declare::{
    build, DeclarationBound, DeclarationError, Registry, MAX_DECLARATION_DEPTH,
    MAX_DECLARATION_NODES, MAX_DECLARATION_TEXT,
};
pub use describe::{
    ActionSpec, ArgSpec, Arguments, ContractCaching, DefaultValue, Delegation, Description,
    EndpointKind, Failures, GroupKind, InputGroup, InputSource, ListSeparator, OutputFrom, Resend,
    Sharing, Transreption, ValueNote,
};
pub use dynamic::{
    DynamicRefusal, DynamicSpace, DynamicStatus, SpaceCheck, SwapEvent, SwapObserver, SwapStatus,
    Swappable, Threaded, DYNAMIC_PREFIX, SESSION_PREFIX, SWAPPABLE_PREFIX,
};
#[cfg(not(target_family = "wasm"))]
pub use endpoint::SyncIssuer;
pub use endpoint::{
    AsyncFnEndpoint, BoxFuture, Dependencies, Endpoint, FnEndpoint, Invocation, InvokeFuture,
    Issuer, Spawner,
};
pub use error::{Denial, Error, FailureClass, Result};
pub use exposure::{check_exposure, ExposedDoor, Exposes, ExposureReport};
pub use forward::Forward;
pub use grammar::{Bindings, Exact, Grammar, TemplateError, UriTemplate};
pub use grant::GrantError;
pub use idempotency::{IdempotencyKey, IdempotencyKeyError};
pub use iri::{escape_iri_fragment, is_iri_safe, Iri, IriError};
pub use kernel::{
    Clock, FixedClock, Kernel, OpenChange, SchedulerReporter, SystemClock, TraceEvent, TraceScope,
    TraceState, Tracer, ALIAS_MISS_NOTE, ALIAS_NOTE, ANSWERED_NOTE, BINDINGS_THREAD,
    COLLECTED_NOTE, DEFAULTED_NOTE, DEFAULT_FAILURE_CEILING, DEFAULT_MAX_DEPTH,
    DEFAULT_MAX_REQUESTS, DENIED_NOTE, DEPENDS_ON_MORE_NOTE, DEPENDS_ON_NOTE, DEPTH_NOTE,
    ENTERED_NOTE, FAILED_NOTE, FAILURE_CACHED_NOTE, GRANTED_FOR_NOTE, GRANTED_NOTE, KEPT_NOTE,
    LEAF_NOTE, LEAF_VARIES_NOTE, LEVEL_NOTE, LIMITED_NOTE, META_LOSSY_ARG, PREFIX_NOTE,
    REVALIDATED_NOTE, SCOPE_CLOCK_NOTE, SCOPE_MISS_NOTE, SCOPE_NOTE, SEALED_NOTE, UNCACHED_NOTE,
    UNDECLARED_FAILURE_NOTE, UNDECLARED_NOTE, VERB_NOTE,
};
pub use leaf::{ContextReads, LeafIdentity};
pub use listen::{
    CutBatch, CutEvent, CutListener, ListenSpec, CAP_LISTEN, INVALIDATED_NAMED, LISTEN_CAPACITY,
};
pub use listener::{
    is_listener_id, Timer, LISTENERS_PER_CAPABILITY, LISTENER_IDLE_SECS, LISTENER_ID_PREFIX,
    LISTENER_NS, MAX_LISTENERS, MAX_LISTENER_ID_LEN, MAX_LISTENER_NAMES, MAX_LISTENER_NAME_LEN,
    MAX_LISTENER_WAIT_SECS,
};
pub use media::{media_type_essence, media_types_agree};
pub use meta::MetaRenderer;
pub use monotonic::{MonotonicClock, MonotonicError, MonotonicInstant};
pub use narrow::Narrow;
pub use outcome::{
    assert_enumerate_forwarded, Absence, DescribeOutcome, EntryOutcome, Enumeration, Gap,
    GapReason, Persistence, Unresolved, UnresolvedReason,
};
pub use prefix::{PrefixShadowCounts, SHADOW_KEYS};
pub use redirect::{Redirect, RedirectStatus, REDIRECT_MEDIA_TYPE};
pub use repr::{
    Expiry, OriginValidator, Provenance, ReprType, Representation, Stale, Thread, Time,
    UncachedReason,
};
pub use request::{Request, RequestId};
pub use run::{
    cap_retry, cap_stream_memory, cap_stream_spill, BodyIssue, IssueContext, MemoryBudget,
    MemoryLimits, Reservation, RetryBudget, RetryLimits, SpillLimits, CAP_RETRY, CAP_STREAM_MEMORY,
    CAP_STREAM_SPILL, DEFAULT_STREAM_MEMORY, DEFAULT_STREAM_SPILL,
};
pub use seal::{SealError, SealOwner};
pub use select::{
    describe_entry, describe_entry_outcome, is_auto_invocable, is_lossless_plan, select_action,
    select_action_in, select_actions_walk, select_transreptor, select_transreptor_in,
    select_transreptor_in_with, select_transreptor_with, ActionMatch, ActionQuery, ActionWalk,
    EntryDescription, TransreptionPolicy, TransreptionStep, CANONICAL,
};
pub use space::{
    space_iri, EndpointSpace, Fallback, Level, LevelPath, Limit, Mount, Resolution, Resolved,
    Rewrite, Scope, Space, SpaceEntry, SPACE_PREFIX,
};
pub use spill::Spill;
pub use topology::{
    escape_literal, turtle_literal, Door, MatchKind, SpaceKind, Topology, TopologyRule,
    SKOLEM_PREFIX,
};
pub use verb::Verb;

/// The visibility pins of `docs/formal/scope-hypothesis-audit.md`, here because they hold a
/// fact about the absence of an API and so have no item of their own to live on. Compiled only
/// for doctests. Each block fails for the one reason its comment gives; stable rustdoc checks
/// only that it fails, so that is held by a standalone compile of each snippet, which reports
/// exactly that one error (rustc 1.99.0, 2026-11-05). Recheck that way after editing one.
///
/// An invocation hands out neither its issuer nor a way to set its chain (E0616):
///
/// ```compile_fail,E0616
/// use ikigai_core::{Bindings, Capability, Invocation, Iri, Request, Verb};
///
/// let request = Request::new(Verb::Source, Iri::parse("urn:x").unwrap());
/// let (bindings, cap) = (Bindings::new(), Capability::root());
/// let inv = Invocation::detached(&request, &bindings, &cap);
/// let _ = inv.issuer;
/// ```
///
/// ```compile_fail,E0616
/// use ikigai_core::{Bindings, Capability, Invocation, Iri, Request, Verb};
///
/// let request = Request::new(Verb::Source, Iri::parse("urn:x").unwrap());
/// let (bindings, cap) = (Bindings::new(), Capability::root());
/// let inv = Invocation::detached(&request, &bindings, &cap);
/// let _ = &inv.scope;
/// ```
///
/// No sub-request form takes a chain, on the invocation (E0599):
///
/// ```compile_fail,E0599
/// use ikigai_core::{Bindings, Capability, Invocation, Iri, Request, Scope, Verb};
///
/// let request = Request::new(Verb::Source, Iri::parse("urn:x").unwrap());
/// let (bindings, cap) = (Bindings::new(), Capability::root());
/// let inv = Invocation::detached(&request, &bindings, &cap);
/// let _ = inv.issue_in(Request::new(Verb::Source, Iri::parse("urn:y").unwrap()), Scope::empty());
/// ```
///
/// Or on the blocking handle it mints (E0599):
///
/// ```compile_fail,E0599
/// use ikigai_core::{Iri, Request, Scope, SyncIssuer, Verb};
///
/// fn escape(issuer: SyncIssuer) {
///     let _ = issuer.issue_in(Request::new(Verb::Source, Iri::parse("urn:y").unwrap()), Scope::empty());
/// }
/// ```
///
/// An endpoint cannot push a level onto its own chain (E0624):
///
/// ```compile_fail,E0624
/// use ikigai_core::Scope;
///
/// let _ = Scope::empty().descend(Scope::empty().levels().clone());
/// ```
///
/// And a level path gives names, never the spaces behind them (E0616):
///
/// ```compile_fail,E0616
/// use ikigai_core::Scope;
///
/// let _ = &Scope::empty().levels().0;
/// ```
///
/// ```compile_fail,E0616
/// use std::sync::Arc;
/// use ikigai_core::{EndpointSpace, Iri, Level};
///
/// let level = Level::new(Iri::parse("urn:l").unwrap(), Arc::new(EndpointSpace::new()));
/// let _ = &level.core;
/// ```
#[cfg(doctest)]
pub struct ScopeHypothesisPins;
