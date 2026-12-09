# Reusing a leaf answer across arrangement changes

Status: **built behind a switch** (ledger #4844), off by default:
`Kernel::with_leaf_key(true)`. Designed in ledger #4767; this note's original caution
stands, and the switch exists so a host can measure its own workload before anyone turns
it on by default. What was built, and where it departs from the design below, is in
[As built](#as-built) at the end. The sections before it are the design as written; the
largest departure is that leafness is observed per request, not declared per verb.

## Observation and boundary

A local reproduction used a mutable `Space` wrapped in `Threaded`: it read a
counted, cacheable leaf, replaced a neighboring binding while retaining the same
leaf `Arc`, cut the space thread, called `bindings_changed`, and read the leaf again.
The endpoint ran twice and returned the same bytes. The temporary test is not part
of this repository. The committed [`Threaded` example](../../crates/ikigai-core/src/dynamic.rs)
also demonstrates a binding swap, route cut, and re-read, although it does not
measure unchanged-leaf invocations. Neither establishes the simulation's 12–96
module workload or its 36%, 88%, and 93% figures. Equal bytes in the local example
do not establish that all representation metadata, validity, or other answers are equal.

This is not a property of every binding change. `bindings_changed()` cuts
`urn:kernel:bindings` for inventory and metadata, but ordinary reads do not depend
on that thread by default. A `Threaded` space's route thread, including threads for
missed spaces, is what makes the reproduced leaf invalid after the host's cut.
Those dependencies are necessary today: a changed route can select a different
endpoint. Scope fingerprinting also partitions entries even when two scopes happen
to reach the same leaf.

## Candidate contract and identity

Resolve on every request, perform the current canonicalization, defaulting, body
settlement and capability floor, and only then consider a leaf lookup. Use a tagged
key containing the **settled request identity** (canonical target, verb and all arguments,
including representation selection and settled body), the capability partition,
a stable endpoint identity, and the innermost temporal corridor’s name and pinned
instant (or their absence). The canonical target also determines the invocation’s
grant. The capability stays: a leaf can return different
answers for different capabilities. Request identity is more than a bare identifier
and verb. Keep current expiry, cacheability, budget, tracing, and failure rules;
initially consider only successful cacheable `Source` answers, not `Meta`, failures,
streams, or stale offers until their behavior is specified.

Identity could be a kernel-assigned, non-reused token for the underlying endpoint
instance, backed by a weak reference that reserves its identity while entries live.
Pointer values alone permit address reuse. A reload that constructs a new instance
gets a new token, even if its name or code is identical; retaining the same instance
retains its token only if its behavior and contract remain unchanged. A reload or
mutation that changes behavior within an instance must rotate a generation before
new resolutions can use it, and prevent old in-flight computations from being
stored under the new generation. If the host cannot provide that ordering, disable
reuse. Declared versions could enable reuse across instances, but would be a trusted
semantic promise, including configuration and dependencies, not a module name or
code version; do not assume one here. Tokens need bounded lifetime and cleanup.

The current `Threaded` resolution wraps endpoints; wrappers may be freshly allocated
and can add dependencies or change behavior. Core needs an explicit, trusted way to
identify the effective endpoint through transparent wrappers, and must treat any
behavior-changing wrapper as part of identity. A name, `Arc` address of a transient
wrapper, or unverified assertion of transparency is insufficient. Different grammar
bindings or resolution-derived inputs also matter if invocation can observe them;
either include their canonical values in the key or prohibit reuse when they differ.

[R7.14](../formalism/README.md) limits an endpoint's use of scope, but does
not make a leaf's answer a function of endpoint, identifier, verb, and capability
alone. Besides `now()`, an endpoint may read `clock_pinned()` and `pinned_now()`;
the latter two expose the temporal corridor and can be used in cacheable answers.
The current scope fingerprint covers the corridor's name and injected instant.
The proposed key must retain the innermost temporal corridor's name and instant,
including the distinction between a pinned and live scope. These reads record no
dependency, so checking for sub-requests cannot detect them. Live clock reads must
continue to follow the existing validity rules.

A leaf must be established by a trusted **per-verb contract**, not inferred merely
because one execution happened to issue no requests. Its result, metadata, validity,
and declared dependencies must depend only on the settled request, capability,
identity/generation, temporal context above, and properly tracked mutable resources.
The contract must also rule out untracked invocation context, hidden mutable state,
and external effects. Tracking a resource requires its own thread and correct cuts;
a cacheable answer is not automatically a proof of purity. Core must also check that
no sub-request was issued on the actual run; a breach must prevent storage and surface
a contract violation. That runtime check alone cannot prove future runs will remain
leaves. Authorization and any side effects that must occur on every read must still
happen before a hit; otherwise the endpoint is ineligible.

## Dependencies, races, and composites

The leaf entry retains its target resource thread, all explicitly declared and
invocation-added **resource** dependencies, provenance, expiry, and generation
snapshots. A write or cut of the leaf's target or any declared resource must still
invalidate it and all composites that consumed it. Distinguish route dependencies
from resource dependencies by provenance, not by thread name: a thread can serve
both roles, and removing it wholesale would lose a real dependency. If the roles
cannot be separated, retain the dependency and forgo the optimization.

The reusable leaf value may omit only route dependencies proven irrelevant under
this contract. Each delivery must nevertheless attach the **current resolution
path**, including misses and wrapper dependencies, to the delivered answer and to
any composite consuming it. Composite entries retain their existing scoped key and
full found path and child dependencies; they must be cut when a route changes even
if the underlying leaf value survives. Do not simply reuse the old leaf
representation with its old route threads, or omit the new route from the parent.
A new endpoint selection must never reach the old endpoint's value. Cut-in-flight
checks must cover resource cuts and endpoint-generation changes from the start of
resolution through store; route cuts during resolution or delivery must not publish
an answer or parent with an obsolete path. Preserve listener isolation and per-reader
accounting as well as the current invalidation and diagnostics semantics. The
swap/cut ordering problem remains a host contract, not solved by this cache.

## Cost and validation

A hit still pays resolution, settlement, floor and ordinary validity checks. It adds
endpoint-token/generation lookup, a tagged-key hash and equality check, eligibility
and contract checks, and construction or union of the current path dependencies into
the delivered answer. Those costs depend on path length and thread-set sharing; they
are not measured here. For scale, the [path-cache measurements](path-cache.md)
put a `Fallback` scan at 7–330 ns, and [formalism §10](../formalism/README.md#10-numbers-cited-with-date-and-instrument)
reports a roughly 410 ns cache-hit read in a separate benchmark; neither measures
this added lookup. Memory adds an identity registry and token/generation per
live instance, eligibility metadata, and a second key/entry or index plus retained
resource dependencies; bounded eviction and cleanup are required. Sharing one value
across scopes can save duplicate representations, but retaining both scoped and leaf
entries can instead increase memory. Benchmark hit latency, cut cost, entry count,
bytes, and actual avoided invocations in the host workload before choosing a layout.

The main falsifier uses the leaf in the [`clock_pinned` doctest](../../crates/ikigai-core/src/endpoint.rs):
with the same endpoint, request, and capability, a pinned corridor answers `1000`
and a live scope answers `2000`. Serve it through the proposed leaf key under two
corridors with different pinned instants as well as a live scope; the answers must
not be shared. Dropping temporal context makes that test fail even though the endpoint
issues no sub-requests. A separate endpoint with untracked mutable configuration can
also return a stale answer unless a resource dependency is correctly cut or reuse is
excluded. Test capability-specific answers, different grammar bindings, changed
wrappers and endpoint generations, leaf-to-composite violations, and a write to the
leaf's own resource. Race cuts and reloads against lookup and store; verify that
composites carry the new path, missed routes remain dependencies, and an old in-flight
result cannot return under a new generation. Compare complete representations and
validity, not bytes alone.

## Relationship to existing designs

[Capability-independent cache](capability-independent-cache.md) removes the
capability partition only by opt-in and admission before every shared lookup. This
proposal keeps it and narrows the scope partition only for eligible leaf values while retaining temporal context;
combining them would require both independent contracts and admission, not an
implicit public cache. Neither makes composites independent of capability or scope.

[Golden-thread cost](golden-thread-cost.md) changes the cost of storing and checking
dependency sets and permits clean entries to be reused at any depth; it does not
prove route independence or make a cut leaf valid. Its shared sets and last-cut
validity machinery must still carry the resource and per-delivery route dependencies
above. The proposed leaf key is orthogonal and must not weaken those invariants.

[Path cache](path-cache.md) memoizes resolution by target and scope and invalidates
on binding changes; it is parked. This proposal still resolves first to identify the
actual endpoint and enforce its floor. A future path-cache hit would need its own
validity predicate before it could supply that identity; neither design substitutes
for the other's invalidation.

## As built

Ledger #4844 built the contract above behind `Kernel::with_leaf_key`, off by default.
With the switch off nothing observable changes: no entry, count, trace note or readout
line differs (`tests/leaf_key.rs` runs one workload on a default kernel and on one with
the switch set off and compares answers, counts, both faces of `urn:kernel:cache` and
every trace note; the existing suite runs unchanged).

**Both halves shipped**: an answer is shared across scopes, and it survives a route cut
that does not reach it.

- **Leafness is per REQUEST, observed, never declared** (Brian, 2026-12-09, replacing the
  per-verb declaration this note asked for). A run that issued no sub-request, and did not
  read its chain through `select_transreptor*` or `select_action`, is a leaf for that
  request identity, whatever the endpoint does for other arguments: its answer cannot
  depend on its scope through anything the kernel routes, and the one part of the scope
  an endpoint can read directly, the pinned clock, is in the key. A run that did reach
  out is stored under the chain's key with its route, as without the switch. The trust is
  the one the cache already places in an answer marked cacheable: that it depends only on
  its request, its capability and the dependencies the kernel recorded. A declaration
  added no evidence beyond that. This departs from "not inferred merely because one
  execution happened to issue no requests" above: nothing is inferred about OTHER runs;
  each answer is keyed by what its own run did.
- **Eligibility.** A successful, cacheable, buffered `Source` answer, after resolution,
  the capability floor and declared defaults. Not eligible: `Meta`, `Exists`, writes, a
  forwarder, a request with a by-reference or content-id argument (it reads through the
  chain or the run), an answer that is a replayable stream (stored under the chain's key,
  with its route), a stale offer (an offer under the chain's key turns the request back
  into an ordinary one), and every failure (cached under the chain's key, with the route
  among its dependencies). Off when cone validity is on (ledger #4681), whose sets are
  built for the chain's key.
- **Lookup.** Resolve first, then the leaf key, then the chain's key. The two lookups
  count the request once, as one hit, one leaf hit or one miss by one cause, and advance
  the request tick once (`cache::Pass`).
- **Identity.** A token per endpoint INSTANCE, assigned by the kernel from a counter and
  never reused, held in a registry keyed by the instance's address with a `Weak` that
  reserves it (the floor memo's pattern), bounded at 4,096 instances with a sweep of dead
  ones first. A generation per instance, rotated by `Kernel::endpoint_reloaded`. The
  identity is captured before the endpoint runs and checked again before the store, so an
  answer computed across a reload is not stored.
- **Seeing through wrappers.** Only core's own route hop, the wrapper a `Threaded` space,
  a missed space or a frame puts around an endpoint (`ThreadedEndpoint`), is seen
  through, by a sealed `Endpoint::route_hop` that no endpoint outside core can answer.
  Every other wrapper is opaque and IS the identity, so a behavior-changing wrapper is
  part of the key by construction.
- **Key.** The settled request id, the capability fingerprint, and in place of the
  chain's fingerprint a partition of: the token and generation, the grammar bindings,
  and the innermost temporal corridor's name, pinned instant and clock kind (fixed or
  ticking), or live. Nothing else of the chain, and no depth. The entry is also TAGGED
  with its identity, and a leaf lookup serves only an entry with its tag (an ordinary
  lookup only an untagged one), so the two kinds of key are told apart by tag, not only
  by hash. Pinned-clock reads are not recorded; the corridor is in every leaf key instead.
- **Dependencies, by provenance.** The kernel invokes the endpoint under the route hops,
  so the entry holds exactly what the invocation recorded: its own target, its declared
  threads, everything it added. A thread both a hop and the endpoint add is recorded by
  the endpoint and stays. The hops' threads (the route, misses included) are attached to
  each DELIVERY, hit or computed, so a composite that reads the leaf still hangs from the
  route it reached it by and is cut when the route changes. A run that reached out gets
  its route recorded on it, and is stored under the chain's key with it.
- **Readouts.** `urn:kernel:cache` marks a leaf entry with its identity (text:
  `leaf {endpoint} #{token}.{generation}` in the chain column; Turtle: `ik:leafEndpoint`,
  `ik:leafToken`, `ik:leafGeneration` and no `ik:chain`, the IRI still skolemized from the
  whole key), and counts leaf hits and stores apart (`CacheCounts::leaf_hits`,
  `leaf_stores`; a `leaf` line in the text face, printed only with the switch on). A leaf
  hit, and a run stored or meant to be stored under the leaf key, carries the `LEAF_NOTE`
  trace note. `Kernel::cache_counts` reads the counts without parsing.

**Other departures from the design above, each on the side of caution:**

1. Streams are not leaf answers (the design left them unspecified): a replayable stream is
   stored under the chain's key, its route in the entry.
2. A request carrying a reference or a content id is not eligible, though the design's
   "settled body" would allow an inline-settled one; settlement reads under the chain.
3. The grammar bindings are in the key (the design allowed either including them or
   refusing reuse when they differ).
4. `is_cached` and `is_cached_in` resolve nothing, so they cannot name an instance: they
   answer for the chain's key only, and do not see leaf entries.
5. A route hop is recognized only for core's own `ThreadedEndpoint`. A host wrapper that
   is in fact transparent (a throttle overlay, say) stays opaque, which is sound and
   forgoes reuse across its allocations.

**Measured** (`cargo run --release -p ikigai-core --example leaf_key`, median of 21 runs,
one machine, 2026-12-09), switch on against off on the same workload:

| read | on | off |
|---|---|---|
| leaf hit, root | 621 ns | 486 ns |
| leaf hit, named corridor | 785 ns | 655 ns |
| composite hit, root | 618 ns | 501 ns |
| composite hit, named corridor | 828 ns | 672 ns |
| miss (never cacheable), root | 880 ns | 755 ns |
| miss, named corridor | 1.0 µs | 938 ns |
| route cut + re-read, leaf costs nothing | 3.8 µs | 4.2 µs |
| route cut + re-read, leaf costs 2,000 hash rounds | 3.8 µs | 105.5 µs |

So every eligible read pays about 110 to 160 ns with the switch on: the identity lookup,
the partition hash, and on anything but a leaf hit a second lookup. What it buys is the
computation a shared or surviving leaf does not repeat: the last row, per composite,
after a route cut over 1,000 of them.

PENDING rows touched: row 25 (a space-reported canonical is adopted unverified) is upstream
of the key: the settled request id is whatever resolution settled, as for the chain's
key, and the leaf key adds no trust to it. Row 26 (the grant is not in the cache key)
does not reach a leaf answer: a grant is used only by sub-requests, and a run that issued
one is not stored under the leaf key.
