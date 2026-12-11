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
  per-verb declaration this note asked for). A run is a leaf for its request identity,
  whatever the endpoint does for other arguments, when it issued no sub-request, did not
  read its chain through `select_transreptor*` or `select_action`, and (until ledger #4855) did not
  read its grant. Everything else a run can read of its context is either in the key or not chain
  context: the table below classifies every public method of `Invocation`. A run that did
  reach out is stored under the chain's key with its route, as without the switch. The
  trust is the one the cache already places in an answer marked cacheable: that it depends
  only on its request, its capability and the dependencies the kernel recorded. A
  declaration added no evidence beyond that. This departs from "not inferred merely
  because one execution happened to issue no requests" above: nothing is inferred about
  OTHER runs; each answer is keyed by what its own run did.
- **Eligibility.** A successful, cacheable, buffered `Source` answer, after resolution,
  the capability floor and declared defaults. Not eligible: `Meta`, `Exists`, writes, a
  forwarder, a request with a by-reference or content-id argument (it reads through the
  chain or the run), an answer that is a replayable stream (stored under the chain's key,
  with its route), a stale offer (an offer under the chain's key turns the request back
  into an ordinary one), and every failure (cached under the chain's key, with the route
  among its dependencies). Off when cone validity is on (ledger #4681), whose sets are
  built for the chain's key.
- **Instances that keep the chain's key.** The switch is never worse than off for them:
  - one ONLY ITS RESOLUTION HOLDS (its strong count, once core's route hops are peeled
    off, is the resolution's own reference and the kernel's: two, plus the copy the kernel
    keeps to check a grant against when grants are declared and that copy is this
    instance, which is discounted). A space that wraps
    every endpoint it resolves in a fresh opaque wrapper, as an access log's timer does,
    yields such an instance; no later request can reach an entry keyed by it, so it never
    enters the leaf key or its registry. Such a space gains nothing from the switch.
  - one SEEN FOR THE FIRST TIME (`LeafIdentities::identify_once`): its first request is served and
    stored under the chain's key, and only a returning instance takes the leaf key. One a
    corridor builds afresh for each request, under a stable name, never returns, and the
    chain's key, keyed by names, still hits for it where an instance key never would. The
    cost is one computation per instance: sharing starts at its second sighting.
- **Lookup.** Resolve first, then the leaf key, then the chain's key. Since ledger #4911 both
  are answered from one bucket of an index keyed by the leaf key's base key, reached by one
  probe ("One probe per lookup" below). The request is counted once (one leaf hit, one hit,
  or one miss by one cause), registers its miss once and advances the request tick once. The
  leaf key's part counts only its hit; the chain key's part counts the rest, by the leaf
  entry's cause when there was one. A stale leaf entry is removed on that miss: a leaf entry is
  never offered for revalidation, so nothing would read it again.
- **Identity.** A token per endpoint INSTANCE, assigned by the kernel from a counter and
  never reused, held in a registry keyed by the instance's address with a `Weak` that
  reserves it (the floor memo's pattern), bounded at 4,096 instances with a sweep of dead
  ones first, then live ones down to 3,072. An identity is never forgotten while answers
  that hang from it are still cached: the sweep collects the tokens of the LIVE instances
  it drops, and the kernel cuts each one's thread once the registry's lock is released
  (right after the identification that swept, and at the start of every
  `endpoint_reloaded`), so no cache lock is taken inside it. Everything such an instance
  computed recomputes under its next identity: a cost paid only past about 3,000 live
  instances. Without the cut a reload after re-identification would reach only the new
  token's thread. A dead instance needs no cut, since it can never be reloaded, and nothing
  else drops a registry entry (a rebinding, `bindings_changed` and the cache's own eviction
  leave the registry alone). A generation per instance, rotated by `Kernel::endpoint_reloaded`. The
  identity is captured before the endpoint runs and checked again before the store, so an
  answer computed across a reload is not stored. Every answer an identified instance
  computes (a leaf answer, a first sighting's, a run that reached out) also records the
  instance's own thread, `urn:ikigai:leaf:instance:{token}`, and `endpoint_reloaded` cuts
  it, so a reload reaches what is stored under a chain's key too, and every composite over
  it through ordinary dependency propagation. The thread is per instance, not per chain,
  so it never keeps a leaf entry from being shared. With the switch off nothing records
  it and `endpoint_reloaded` does nothing: a host cuts a thread as it always has. ⚠ Behind a stable opaque wrapper the
  wrapper is the identity, so `endpoint_reloaded` for the instance inside it does nothing.
- **Seeing through wrappers.** Only core's own route hop, the wrapper a `Threaded` space,
  a missed space or a frame puts around an endpoint (`ThreadedEndpoint`), is seen
  through, by a sealed `Endpoint::route_hop` that no endpoint outside core can answer.
  Every other wrapper is opaque and IS the identity, so a behavior-changing wrapper is
  part of the key by construction.
- **Sessions.** A session's thread (`Threaded::session`, `urn:iki:space:session:*`) on the
  route, where the session answered or the request fell through it, is BOTH route and
  resource: it is in the key, so a leaf computed in a session is not served outside it,
  and recorded on the invocation, so the session's end-cut drops the entry. That keeps
  the session's promise that nothing is shared across sessions. An outer session the
  request never consulted (an inner one answered first) is not on the route, so it is not
  in the partition: the entry is shared with the inner session alone, as with the switch
  off.
- **Key.** The settled request id, the capability fingerprint, and in place of the
  chain's fingerprint a partition of: the token and generation, the session threads on
  the route, the grammar bindings, and the innermost temporal corridor's name, pinned
  instant and clock kind (fixed or ticking), or live. Nothing else of the chain, and no
  depth. The entry is also TAGGED with its identity, and a leaf lookup serves only an
  entry with its tag (an ordinary lookup only an untagged one), so the two kinds of key
  are told apart by tag, not only by hash. Pinned-clock reads are not recorded; the
  corridor is in every leaf key instead.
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

**What a run can read, and what the leaf key does with it.** Every public field and method
of `Invocation`, the only handle an endpoint gets from the kernel during a run:

| Read | Class | Why |
|---|---|---|
| `request` (target, verb, arguments); `inline_arg`, `inline_str`, `optional_arg`, `optional_str` | in the key | the settled request id |
| `bindings` | in the key | the partition's grammar bindings |
| `capability` | in the key | the capability fingerprint |
| `pinned_now`, `clock_pinned` | recorded (`Temporal`) | the answer varies on the innermost temporal corridor (name, instant, kind), in the secondary key; a run that reads neither is shared across corridors |
| `now` | recorded (`Temporal`), or never stored | a fixed corridor's pinned instant sets `Temporal`; any other reading makes the answer uncacheable |
| `content_body` | in the key, or ineligible | an inline argument is in the request id; a reference or content id makes the request ineligible (and a reference is read by a sub-request) |
| `grant` | recorded (`Grant`) | the answer varies on the grant's capability fingerprint and prefix, or none (after a confinement, or a space-reported name after a rewrite), in the secondary key |
| `issue`, `issue_attenuated`, `issue_granted`, `source_granted`, `issue_body`, `source_body`, `source`, `source_attenuated`, `fan_out`, `scope_sync`, `transrept` | marks reaching out | each issues a recorded sub-request; `issue_granted` marks before its refusal when there is no grant |
| `select_transreptor`, `select_transreptor_with`, `select_action` | marks reaching out | they read the chain's spaces |
| `depth`, `retry_budget`, `memory_budget`, `not_after`, `time_left`, `time_left_checked`, `issue_context`, `attachments_reopenable`, `collect` | not chain context | the run's nesting, budgets, deadline and attachments, in neither key: the trust the cache already places in a cacheable answer |
| `operational_now` | not chain context | the kernel's clock, documented not to affect cacheability (a time-bucketed answer states `cacheable_until`) |
| `stale` | never set on a leaf run | an offer turns the request back into an ordinary one |
| `depends_on`, `failure_expires_at`, `failure_expires_in`, `nothing_written` | not reads | recorded on the entry; failures and writes are never leaf answers |
| `trace_span`, `trace_note`, `record_subtree` | not chain context | observability only |
| `with_bindings`, `confine`, `with_retries`, `with_memory_limit`, `with_not_after` | derive a handle | they matter only through the sub-requests the derived handle issues, which mark |
| `detached`, `with_issuer`, `with_clock`, `with_operational_clock`, `with_stale` | not on a kernel run | constructors and test seams: an endpoint holds a borrowed invocation and cannot rebuild it |

Beyond the invocation, an endpoint can read its own state (its instance is the identity)
and process state, as any cacheable answer can.

The `pinned_now`/`clock_pinned` and `grant` rows were handled by hand (the corridor in every
leaf key, a grant read giving up the leaf key); ledger #4855 records both reads instead, so that an
answer varies only on what its run read ([context-reads.md](context-reads.md); "Context reads" below).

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
   is in fact transparent (a throttle overlay, an access log's timer) stays opaque, which
   is sound and forgoes reuse across its allocations; one built per resolution keeps the
   chain's key. A public way for a host wrapper to declare itself a transparent hop is a
   follow-up.
6. A first sighting takes the chain's key, so sharing starts at an instance's second
   sighting.
7. A stale leaf entry is removed and recomputed, never revalidated.

**Measured** (`cargo run --release -p ikigai-core --example leaf_key`, median of 21 runs,
an Apple M5 Max, 2026-12-09, rerun after the reload thread), switch on against off on the same workload, each target
first sighted in a corridor of its own:

| read | on | off |
|---|---|---|
| leaf hit, root | 663 ns | 512 ns |
| leaf hit, named corridor | 842 ns | 693 ns |
| composite hit, root | 683 ns | 527 ns |
| composite hit, named corridor | 853 ns | 708 ns |
| miss (never cacheable), root | 1.0 µs | 758 ns |
| miss, named corridor | 1.0 µs | 954 ns |
| hit on an endpoint wrapped afresh per resolution, root | 767 ns | 757 ns |
| route cut + re-read, leaf costs nothing | 4.4 µs | 4.5 µs |
| route cut + re-read, leaf costs 2,000 hash rounds | 4.5 µs | 112.0 µs |

So every eligible hit on a returning instance pays about 145 to 155 ns with the switch on:
the identity lookup, the partition hash, and on anything but a leaf hit a second lookup.
A run the instance computes pays about 100 ns more (a miss, about 240 ns over off): it
records the instance's thread, so that `endpoint_reloaded` reaches it under either key.
An instance wrapped afresh per resolution pays nothing measurable (within noise; it never
reaches the identity). What it buys is the computation a shared or surviving leaf does not
repeat: the last row, per composite, after a route cut over 1,000 of them.

PENDING rows touched: row 25 (a space-reported canonical is adopted unverified) is upstream
of the key: the settled request id is whatever resolution settled, as for the chain's
key, and the leaf key adds no trust to it. Row 26 (the grant is not in the cache key)
does not reach a leaf answer, for a different reason than first written here: a grant is
readable without a sub-request (`Invocation::grant`), so reading it, or issuing under it
(`issue_granted`, including its refusal when there is none), marks the run as reaching
out, and such a run is stored under the chain's key. A chain-keyed answer has exactly the
exposure row 26 describes, unchanged by the switch.

### Context reads (ledger #4855)

Built as [context-reads.md](context-reads.md) designs it, behind the same switch (off, nothing differs).

- `Invocation` records `ContextReads` (`Temporal`, `Grant`) in its shared `Recorded`: `pinned_now`,
  `clock_pinned` and a `now` that returns a fixed corridor's pinned instant set `Temporal`; `grant`
  sets `Grant` and no longer marks reaching out (`issue_granted` and `source_granted` still do).
  A derived handle (`confine`, `with_bindings`, ...) shares the record.
- `leaf::partition` no longer holds the corridor: it is the BASE key (instance token and
  generation, session threads, bindings). A run that read nothing stores under it, shared across
  corridors and live.
- A run that read a set R stores its answer under a SECONDARY key (base key, set, the set's values
  for the request: the corridor's name, instant and kind or live; the grant's capability
  fingerprint and prefix or none) and a MARKER under the base key naming the set. A lookup probes
  the base key; a marker there names M, and the kernel probes the secondary key with M's values
  for this request (the grant by the rule dispatch uses, confinement included). A hit is a leaf
  hit; anything else falls to the chain's key. A marker probe is counted nowhere: one request is
  still counted once.
- The marker only grows. The set an answer is stored under is the run's R joined with the
  marker's: never less than the run read, so an entry is served only to a request whose values agree
  with the run's on everything it read. A run that read nothing while a marker exists stores under
  the marker's set (for its own values), and never replaces the marker (the cache declines it).
  Entries stored under a set the marker no longer names are never found again and age out.
- Readouts: `urn:kernel:cache` text shows `leaf <id> varies clock,grant` and a marker as its own
  row (`leaf <id> marker clock`); the Turtle face adds `ik:variesOnClock`, `ik:variesOnGrant` and
  `ik:leafMarker` (a vocabulary change: `context.jsonld` regenerated, vocab publish and `/ns`
  deploy needed). A traced leaf step carries `LEAF_VARIES_NOTE` (`leaf-varies`) beside `leaf`.
- `tests/leaf_key.rs` holds the design's tests, including one that fails when a public method of
  `Invocation` is missing from the table above.

### One probe per lookup (ledger #4911)

Behind the same switch; off, no index is built and no entry is filed in one.

- The cache keeps an index beside its map (`cache_index.rs`): one BUCKET per served identity,
  keyed by the leaf key's base key. The bucket's HEAD is the entry under the base key: the leaf
  answer of a run that read nothing, or the marker. Beside it are the secondary entries and the
  composite (chain-key) entries of requests with this identity. All of these keys share the base
  key's request and capability, so the bucket matches them by their scope, which is already a
  hash: a probe inside a bucket costs a few nanoseconds, not a SipHash of the whole key.
- A request with a served identity makes ONE probe of the index. Inside the bucket it reads the
  head. If the head is a marker, it reads the secondary key for this request's values. Then it
  reads its chain key. Each entry is judged exactly as the map's lookup judges it (`decide`): the
  same tag, provenance and depth checks, the same counts, the same eviction of a stale entry, and
  the same offer of one expired by time only.
- Every store from a request with a served identity is filed in its bucket: the leaf answer, the
  marker, a secondary answer, and the composite answer of a run that reached out. A request with
  no served identity (a first sighting, a forwarder, an instance only its resolution holds, any
  ineligible request) stores in the map as before. A chain key the bucket does not hold (stored
  by a first sighting, or filed for another identity) costs a second probe, of the map, as
  before. A hit there files the entry in this request's bucket, so the next lookup finds it in
  one probe. Moving it changes nothing a lookup by key sees.
- Every entry keeps its full key. `placed` maps each filed key to its bucket, so the public faces
  (`get`, `probe`), a request with no served identity, the readouts, cuts, eviction, the race
  check and the policy all see the same entries as before. An entry is in the map or in one
  bucket, never both. Removing a bucket's last entry removes the bucket.
- A leaf entry (head or secondary) is filed only in its own identity's bucket and served only
  under its tag. A composite entry is keyed by its chain, as it always was. It is filed in the
  bucket of the identity that last stored or hit it, and it is served to any request with its
  chain key, as before.
- The marker still only grows, under the cache lock: a marker stored over the bucket's head
  names the union of both sets.
- The two-probe lookup this replaced stays behind a test-only switch
  (`Kernel::with_two_probe_leaf_lookup`). A differential test runs request streams through both
  and compares every answer, the counts and the entry count after each step. The streams include
  cuts, reloads, expiry, offers, eviction, markers and grants.
- One change from the two-probe path: a lookup through a marker advanced the request tick twice
  there, against the rule that a request advances it once. The index advances it once. The
  request tick is not a count. Only a decaying policy reads it, as the age of an entry's uses.
