# Thread coverage: may a composite declare a thread that covers a sub-request's threads?

Status: design spike (ledger #5077). Nothing here is merged as API. The probe is
`crates/ikigai-core/tests/thread_coverage_probe.rs`. The proposal comes back to the hub for a decision.

## The question

A composite's cached answer hangs from its own declared threads and from the threads of every
sub-request it made. A busy ledger's `urn:iki:ledger:next` reads the whole ledger graph, so almost
every write to the graph cuts it, though few writes can change which item is ready or how it
ranks (ledger #5038). Can an endpoint say "this named sub-request is covered by a thread I declare",
so a cut to the broad thread no longer cuts the composite? A wrong claim serves stale answers
silently, so the question is whether, and how, core can allow it safely.

## 1. The current rule

- `Recorded::record` (`crates/ikigai-core/src/endpoint.rs:760`) runs after every sub-request. On
  success it meets the sub-answer's expiry (`:787`) and then unions the sub-answer's whole thread
  set into the invocation's `dep_threads` (`:791`-`:794`). Failures add edges by error class (R4.5,
  `:812` onward). The expiry meet and the thread union are one function and cannot be had apart.
- Every public way to issue a sub-request reaches `record`: `Invocation::issue` (`endpoint.rs:2082`,
  recording at `:2268`/`:2310`), `fan_out`, and `scope_sync` (`:2781`). None skips it.
- When the composite finishes, `kernel.rs` (about `:7420`) stores the answer under
  `representation.thread_set().union(&invocation.dependency_threads())`: declared threads plus
  inherited ones. Each cacheable `Source`/`Exists` answer also carries the thread of its own
  canonical target (R4.4), so reading `urn:iki:ledger:g` hangs the composite from that graph's thread.
- The store declines if any of those threads was cut after the request's snapshot (R4.2).

So a composite's validity is ν = every inherited edge current AND every declared edge current AND
the expiry. Declaring a narrow thread only adds an edge. It never removes one. The probe shows this:
`a_cut_to_an_uncovered_subrequest_still_cuts_the_composite` has `next` declare `READINESS`, then a
cut of only the broad `GRAPH` thread still recomputes it.

## 2. Formal account

`docs/formalism/README.md` §4. Definition R4.1 says an entry's edges are the declared threads, the
target thread (R4.4), and "those inherited from every sub-request it resolved". Dependency
soundness is the corollary the paper calls §5.1: an answer is never served after a cut to anything
it read. It holds today by construction, since "read" = "inherited".

What changes under any coverage proposal is the clause "inherited from every sub-request it
resolved". It becomes "inherited from every sub-request it resolved, except those the endpoint
names as covered by a declared thread". Soundness stops being a property of the kernel alone and
becomes conditional on one obligation on the endpoint:

> **Coverage obligation.** If an endpoint covers sub-request S by declared thread C, then every
> state change that could change S's answer, as far as this endpoint's answer observes it, cuts C
> no later than it cuts anything S would have hung from (in the same write, before the write is
> visible to readers). The answer must also depend on S only through that projection.

The kernel cannot check it: it cannot see what the endpoint did with S's bytes, nor what a writer
cuts. R4.2 (no lost cut) still holds for C. The obligation is about which cuts exist. The pin for
R4.4 ("a write through the name cuts a read of it") is the model: coverage is a hand-written
version of that guarantee, so it needs a test that fails when a writer forgets to cut C.

## 3. Proposal and alternatives

For each: what can go stale, who is trusted, how it is gated, how a test catches a wrong claim.

### A. Covered read (the worker's proposal): `issue_covered(request, covering_thread)`

A variant that records S's expiry (and clean/reach/failure bookkeeping) but not its threads, and
adds the declared C as an edge. Only a read whose covering thread the endpoint has declared is
accepted.

- Stale: any write that changes S's answer in a way the endpoint observes but that does not cut C.
  A new writer path that forgets C, a store write that bypasses the announcing helper, an external
  watcher that cuts only the graph thread. Silent, indefinitely (until expiry).
- Trusted: the endpoint author AND every writer of the state S reads. The trust is spread across
  crates (ledger readers vs. ledger writers), which is the weak point.
- Gate: a capability alone is weak, because capabilities describe who may ask, not who owns state.
  Endpoint ownership is the right gate: C must lie in a prefix the declaring endpoint owns
  (`urn:iki:ledger:{ledger}:readiness` is under the ledger's own namespace), checked by the kernel
  against the endpoint's binding, and S must be issued with that binding's authority. A thread not
  under the endpoint's own prefix is refused (`Error::Endpoint`, never cached).
- Test: a pair test per covered read: (1) mutate S's state through every writer and assert a
  covered composite recomputes iff the answer changed, including a differential test running the
  composite with coverage off and on over a random write sequence and requiring equal answers
  (an oracle, since coverage off is sound). (2) Kernel test, like the probe: an UNcovered
  sub-request still cuts.

### B. Store-side derived thread classified by the writer

Keep recording everything, but give the read S a narrower thread: the store's read of the graph
hangs only from `urn:iki:ledger:{l}:readiness` when the query is the readiness query, and the
store's writers classify each write (`announce_graph_write` cuts the broad thread, plus
readiness only for writes that can touch it). No core change: S's own answer declares its threads.

- Stale: a classification that is too narrow. Same trust as A, but placed where it is checkable: one
  classifier next to the one writer.
- Trusted: the store crate, for the reads it labels as readiness reads. The composite trusts
  nothing.
- Gate: ownership by construction. The store decides what threads its own answers hang from, as
  today. Nothing for core to gate.
- Test: the store's classifier is a pure function from (write) to cut set; property-test it against
  recomputation of the readiness query before and after each write.
- Limit: `next` also reads items' bodies etc. through the broad `graph` S. If `next` needs
  data a comment can change (rank by body), it must not use the narrow read; that is correct and
  safe. But if `next` reads the graph at all through the broad read it inherits that thread again,
  so B only helps when the whole of `next` goes through narrow reads. The blocker in ledger #5038
  was exactly that `next` composes broad reads.

### C. Split: cached readiness core plus an uncached presentation layer

`ledger:next` becomes two resources. `…:readiness` computes only the ready item's identity and
rank from narrow state and is cached on narrow threads; `next` is a thin uncached (or cheaply
cached) composite that fetches the body and presents it.

- Stale: nothing new. Each layer is sound by the existing rule. The cost: the presentation layer reads
  the body on every call (a hot read, cheap when cached by its own thread).
- Trusted: nobody beyond the current rule.
- Gate: none needed.
- Test: existing dependency tests; the core's declared threads are assertable with
  `Representation::threads()`.
- Limit: the core still inherits the threads of whatever it sources. To be narrow it must read
  through narrow resources (B). C is the shape that makes B usable, not a separate escape.

### D. Leave core as it is

Soundness stays a kernel property. The ledger accepts cold `next` on most writes and relies on
#5040 (below) to bound the cost of the cold path.

- Stale: nothing. Trusted: no one.
- Cost: the measured problem remains.

## 4. Recommendation

Do C + B first, on the ledger side, with no core change. They need no new trusted claim: the
readiness core reads only resources whose own threads are narrow, and the store classifier is the
single place where a narrowing claim is made, next to the writer that has to honor it. Add a
differential test in the ledger (readiness recomputed cold vs. served cached over a random write
sequence).

Only if the ledger measures that B/C cannot reach the shape (a read that is inherently broad and
only a projection of it matters), adopt A with the ownership gate: `C` must lie under a prefix the
declaring endpoint's binding owns, the kernel records S's expiry and failure bookkeeping but not
its threads, `explain` lists the covered pairs (so a claim is visible in the uncached/trace notes),
and the differential oracle test is required by the endpoint's own test suite. The kernel
change is small (`record` with a "skip thread union" flag), and the work is in the gate and the
documentation of the obligation in §2. Core should not add A speculatively.

### What it unblocks in ledger #5038

`next` stops sourcing the graph directly. A new `urn:iki:ledger:{ledger}:readiness` resource (the
ready set and rank keys, from the store's narrow readiness read) hangs from the thread
`urn:iki:ledger:{ledger}:readiness`, which the store's `announce_graph_write` cuts only for writes
that touch status, dependencies, priority, lease or claim, and not for comments or body edits.
`next` calls `readiness`, then reads the chosen item's presentation by its own thread, so a comment
on an item cuts that item's presentation but not the ready answer. With A instead, `next` would
keep its one body but cover the graph read by `:readiness`.

## 5. Relation to ledger #5040 (serving an answer cut in flight; coalescing concurrent misses; PR 459)

Complementary, not conflicting. #5040 bounds the cost of a miss: concurrent identical misses share
one computation, and an answer cut while computing is still served to the callers that were
waiting, without being stored (R4.2's "not caching is never wrong"). Coverage (A) or narrow
threads (B/C) reduce how often a miss happens. They overlap only in the symptom (a hot `next` being
recomputed under write load), and they compose: fewer cuts reach `next`, and the cuts that do arrive
cost one computation. The one interaction to watch: serving a pre-cut answer in flight depends on
the cut set including every thread of the answer. A covered read has a smaller set, so it is exactly
as sound as its coverage claim, no worse. #5040 does not need A, and A does not need #5040.
