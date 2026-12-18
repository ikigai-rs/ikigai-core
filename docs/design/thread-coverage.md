# Thread coverage: a composite's thread that covers a sub-request's threads

**Status:** design spike (ledger #5077, from ledger #5038). Nothing here is built, and no API
changes with this note. What the kernel does today is pinned by
`crates/ikigai-core/tests/thread_coverage_probe.rs`. The API in §3.1 comes back to the hub for a
decision.

**Anchor:** core 0.5.18 (`64450ed`). Line numbers are from that commit. The item quoted the
0.5.17 lines (`kernel.rs` 7352-7354); the same union is now at 7420-7423.

**Companions:** `docs/formalism/README.md` §4 (R4.1 validity, R4.2 the cut order, R4.3
propagation), `docs/glossary.md` (golden thread, dependency, dependency set, cut),
`docs/design/composite-revalidation.md` (revalidating a composite through its reads),
`docs/design/consulted-prefix-key.md` (the shadow-first staging this note borrows), and the
open spike on ledger #5040 (ikigai-core PR 459, `docs/design/cut-in-flight-and-coalescing.md`).

**Words.** As in the glossary. A **golden thread** is declared; a **dependency** is recorded by
the kernel; an answer's **dependency set** holds both; a **cut** moves a name to a new
generation. This note adds one word: a composite **covers** a sub-request when the sub-request's
dependency set is left out of the composite's dependency set and one golden thread the
composite declares stands in for it.

---

## Summary

- **The claim holds.** On every public path an endpoint has (`issue`, `issue_body`, `fan_out`,
  `scope_sync`), a sub-request's dependency set joins the composite's. A `next` that declares
  its own readiness thread is still dropped by a comment on the graph it read. The probe pins
  this on all three main paths (§1.3).
- **Coverage is a promise the kernel cannot check.** The promise is that every change to the
  covered state that could change the composite's answer is followed by a cut of the covering
  thread. A wrong promise serves stale answers silently. A test can only sample for it, with an
  oracle that recomputes the answer and compares (§5).
- **There is a hazard in cut order, and the kernel cannot close it for the writer.** Cut the
  covering thread before a covered one, and a recomputation in between reads the covered
  sub-request's old cached answer and stores it under the new covering generation. R4.2's check
  (`cut_since`) sees only cuts between a request's snapshot and its store. A cut of the covered
  thread that lands after the store is not seen, even if it were kept as a race-only edge
  (§2.2). So the order is part of O-Cov, on the writer: every covered cut first, the covering cut
  last. A kernel-side remedy (an atomic ordered cut) is optional and still needs the writers to
  use it.
- **Recommendation (§6).** Do not add coverage to core as a general API now. For ledger #5038,
  use a store-side derived thread over a predicate-restricted projection (option B). It needs
  no core change, and it is sound by construction, not by promise. For core, the general answer,
  for inherited edges, is early cutoff on a cut (option C, ledger #613), which needs no promise
  at all. It reverses `docs/design/composite-revalidation.md`'s 'a cut always invalidates at
  once' (ledger #2274) and changes R4.1's edge half, so adopting it is a design decision for the
  hub. It applies only to cut edges inherited from re-issuable reads; a cut of a declared golden
  thread or of the entry's own target recomputes (section 3.3). Keep
  coverage (option A) in reserve, specified in §3.1 with its gate, and build it only behind a
  shadow stage that measures first.
- **Ledger #5040 is complementary (§7).** Coalescing shares one cold computation among
  concurrent callers. Coverage, a derived thread or early cutoff makes cold computations rarer.
  Neither replaces the other, and they do not conflict.

## 1. The recording rule today

### 1.1 Where a sub-request's dependency set enters the composite's

| Step | Where | What it does |
|---|---|---|
| Record a success | `crates/ikigai-core/src/endpoint.rs:760` (`Recorded::record`), the union at `endpoint.rs:787-791` | Meets the sub-answer's expiry into the invocation's, then unions `representation.thread_set()` into `dep_threads`. No branch skips the union. |
| Record the cone | `endpoint.rs:792-802` | With `Kernel::with_cone_validity` on, pushes the child's cone set, or its threads as the invocation's own. |
| Record a failure with a stated expiry | `endpoint.rs:826-833` | Unions the failure's carried threads (R4.5). |
| Record a miss | `endpoint.rs:858` (`record_miss`) | Adds the missing name and the carried threads (R4.5). |
| A golden thread the endpoint declares | `endpoint.rs:2573` (`Invocation::depends_on`) and `Representation::depends_on` (`repr.rs:662`) | Adds a name. Nothing removes one. |
| Issue | `endpoint.rs:2082` (`Invocation::issue`), record at `endpoint.rs:2268` (inside `issue_under_traced`) | Every `source` call comes through here. `issue_attenuated` and `issue_granted` do not: they enter `issue_under` (`endpoint.rs:2228`) and `issue_under_traced` (`endpoint.rs:2239`), and `Invocation::issue` itself is a call to `issue_under`. The record is in `issue_under_traced`, so all three share it. |
| Issue a body | `endpoint.rs:2283` (`issue_body`), record at `endpoint.rs:2310` | The same rule for a streamed answer. |
| Fan out | `endpoint.rs:2718` (`fan_out`), sequential fallback at `endpoint.rs:2723`, spawned branches recorded at `endpoint.rs:2781` | The same rule for each branch. |
| A sync scope | `endpoint.rs:2811` (`scope_sync`), each call served by `self.issue` at `endpoint.rs:2831` | The same rule, through `SyncIssuer::issue` (`endpoint.rs:3187`). |
| Fold into the answer | `crates/ikigai-core/src/kernel.rs:7382` (`Kernel::invoked`): expiry meet at `kernel.rs:7414`, thread union at `kernel.rs:7420-7423`, the canonical-target thread (R4.4) at `kernel.rs:7454`, a piped input's threads at `kernel.rs:7463` | The stored set is the declared threads, plus `invocation.dependency_threads()` (`endpoint.rs:3088`), plus the target, plus the pipe. |
| Decline a raced store | `crates/ikigai-core/src/cache.rs:3400` (`cut_since`) | Declines the store when any thread in that set was cut after the request's snapshot (R4.2). |
| Cut | `kernel.rs:7989` (`Kernel::cut`) | Cuts one name, plus its canonical name. No call cuts two unrelated names in one step. |

No public API issues a sub-request without recording its dependency set. The only way to read
something without recording it today is to read it outside the kernel: a leaf endpoint reads
its own state and declares what it likes. Every leaf's declaration is already a promise of the
kind §2 describes, made where the state lives.

### 1.2 Why the rule is what makes the cache sound

R4.1 serves an entry only while every edge in its dependency set is current. R4.3 makes the set
of a composite the union of its parts' sets. Together they give dependency soundness: **a
cached answer is never served after a cut to anything it read.** The union is what lets the
kernel promise this without knowing what any endpoint computes. An endpoint can make its answer
depend on more (declare a golden thread), never on less.

### 1.3 The probe

`crates/ikigai-core/tests/thread_coverage_probe.rs` binds a graph (it declares `GRAPH`) and a
`next` that declares `READINESS` and reads the graph.

- `a_cut_on_the_declared_readiness_thread_drops_next`: the baseline. The declared thread is in
  the answer's set, and cutting it drops `next`.
- `a_comment_still_drops_next_on_every_issue_path`: **the probe.** By `issue`, `fan_out` and
  `scope_sync`, `next`'s answer carries `GRAPH` beside `READINESS`. A comment, which cuts
  `GRAPH` and cannot change `next`'s answer, drops the cached `next`. `next` runs again and
  computes the same bytes.
- `every_comment_costs_a_cold_next`: ten comments, eleven runs. This is the cliff ledger #5038
  measured, in small.
- `a_covered_read_survives_comments_and_a_missed_readiness_cut_serves_stale`: what coverage
  would do, simulated with no new API by a `next` that reads the graph outside the kernel. Its
  set holds `READINESS` and not `GRAPH`, which is what a covered read would record. Five comments
  cost no run. A readiness write that cuts `READINESS` recomputes. A readiness write that
  forgets the cut leaves the old answer served, and only the oracle (a fresh computation
  compared with what the kernel serves) notices.

All four pass on `64450ed`: `cargo test -p ikigai-core --test thread_coverage_probe`, 4 passed.

## 2. What a coverage claim is

### 2.1 The obligation

A composite C, answering under canonical target c, **covers** its sub-request R with golden
thread K when it records R's expiry and success or failure as today, and leaves R's dependency
set D(R) out of its own. The claim is sound only under this obligation.

**Obligation O-Cov.** For every change to the state behind D(R) that can change C's answer,
some cut of K follows the change, and comes no earlier than the cut of the member of D(R) that
the change makes.

The first half is the promise: the writer classifies the change correctly. The second half is
the order (§2.2), and it is also the writer's. The kernel can check neither half.

O-Cov has to hold for every writer of the state, not only the ones the composite's owner wrote:

- a `Sink` through the graph's door that some other module issues;
- a host's import, migration, replay or restore;
- a watcher that cuts `GRAPH` for an edit made outside the kernel.

Each of these cuts `GRAPH` today and the union carries the cut to `next`. Under coverage, each
must also cut K, after its covered cuts, or prove the change is not a readiness change. When the
covered cut is made by ikigai-store's `announce_graph_write` sub-request, or by the kernel's own
write-cut, the writer's K cut must come after that call returns, not before and not inside a
step the store runs ahead of it. The store calls `announce_graph_write` twice per write, before
and after the commit; the K cut comes after the POST-commit call returns.

### 2.2 The cut-order hazard

Take a readiness writer that changes the state, cuts K, and then cuts `GRAPH`. Between the two
cuts, a read of `next` misses (K moved), recomputes, and sources the graph. The graph's cached
answer is still current, because `GRAPH` has not been cut yet, so `next` reads the old state. Its
result holds {K at the new generation} and nothing else, and R4.2's check, which looks at cuts
between the request's snapshot and its store (`cache.rs:3400`), sees none: the request
snapshotted after the K cut, and the `GRAPH` cut has not happened. It stores. Then the `GRAPH`
cut lands. The entry holds only K, so nothing drops it, and it is stale until the next K cut.

**Race-only edges do not close this.** One might keep D(R) in the set `cut_since` checks, without
storing it as edges. In the scenario above, the `GRAPH` cut comes after the store, so the check
never sees it. Race-only edges narrow the window, by declining a store when the covered cut lands
before the store but after the snapshot. They cannot shut it, because the late cut can always
land after the store. They are not part of the proposal.

What closes it is the order, and the order is the writer's:

1. **O-Cov's ordering half, on the writer:** change the state, cut every covered thread, then cut
   K. Then any recomputation that reads the old graph was triggered before K moved, and its entry
   holds K at the old generation. The K cut drops it. A recomputation after K moved sees the new
   state, because the covered cuts already evicted the old graph answer. When a covered cut is
   ikigai-store's `announce_graph_write` or the kernel's own write-cut, that is a step the store
   or kernel runs inside the write. The covering cut has to come after it returns; for the
   store, which calls `announce_graph_write` before and after the commit, that is after the
   POST-commit call returns. A store that
   cuts a covering thread of its own (option B) cuts it after `announce_graph_write`, for the same
   reason.
2. **Optionally, a kernel remedy.** An ordered multi-name cut, `cut_ordered([covered…, covering])`,
   that moves all the generations in one step under the cache's lock, so no snapshot falls
   between them. Or a deferral: the kernel holds a covering cut until the write's covered cuts
   are done. Either helps only the writers that use it. A writer that cuts through `Kernel::cut`
   (`kernel.rs:7989`) one name at a time is still on the order. Neither is specified here.

The kernel does not discharge the order. It is an obligation on every writer, tested by §5's
order test, and conditional soundness (§4) names it.

### 2.3 What else coverage must handle

- **The cone.** With `with_cone_validity` on, `record` pushes the child's cone set
  (`endpoint.rs:792-802`). A covered read must not push it, or the cone puts the edge back.
- **Failures and misses.** A covered sub-request that fails or misses is recorded as today,
  with its threads. A miss on a covered name is a change in shape, not a readiness classification
  the owner can make. Not covering failures costs nothing on the hot path.
- **Expiry.** Recorded as today. A lease that runs out changes readiness with no write at all,
  so the sub-answer's `At` deadline must still bound `next`.
- **Nesting.** A composite over C inherits C's set, which already lacks D(R). Coverage is
  transitive without extra rules, and so is a wrong claim: everything above C is as stale as C.
- **The composite's own target thread** (R4.4, `kernel.rs:7454`) stays. It is never what makes
  `next` cold.

## 3. The options

Each option is judged on four questions the item asks: what can go stale, who is trusted, how it
is gated, and how a test would catch a wrong claim.

### 3.1 Option A: a covered read that records expiry but not threads (the proposal)

**Sketch (not built):**

```rust
// In an endpoint: issue R, covered by the golden thread `covering`, which this
// invocation must also declare. Recorded as `issue` records, minus R's dependency set.
inv.issue_covered(request, &covering).await
```

```rust
// On the kernel, by the host, at build time: who may cover what. Like `with_grants`, it
// takes the host's capability, so no request can widen it.
Kernel::new(space).with_coverage(&host, [Coverage {
    composite: UriTemplate::parse("urn:iki:ledger:{ledger}:next")?,
    covering: "urn:iki:ledger:{ledger}:readiness".into(),
    covered: UriTemplate::parse("urn:iki:store:graph:{ledger}")?,
}])
```

The kernel honors `issue_covered` only when all of these hold:

- the invocation's canonical target matches a registered `composite`;
- the sub-request's canonical target matches that entry's `covered`;
- `covering` equals that entry's `covering`, expanded with the composite's bindings;
- the invocation declares `covering` before it answers.

Otherwise it records the read as `issue` does and adds a trace note, `coverage refused`. **A
refusal is today's behavior, never a stale answer.**

- **What can go stale:** C's answer, and everything above it, after any write to the covered
  state that changes the answer and does not cut K. That includes a writer that does not know
  about K (§2.1), and a wrong classification by one that does. For example, ranking reads a
  priority parsed from the body, and a body edit is classified "not readiness".
- **Who is trusted:** the composite's owner, for every writer of the covered state, including
  writers it does not control.
- **Gate:** a host-built, kernel-held table matched on canonical names. This is
  capability-shaped, and the kernel already has one shape of it: host-delegated binding grants
  (`Kernel::with_grants`, `kernel.rs:2980`; `Invocation::issue_granted`, `endpoint.rs:2182`).
  They are built by the host with its root capability, keyed on the binding's canonical target,
  and not carried by the request, so they do not partition the composite's cache by caller. A
  coverage entry can be built the same way, and may live beside the grants. What it must not be
  is a capability the caller presents: that is part of the cache key (`capability_key`), so
  coverage would split the composite's entries per caller, and coverage is a property of the
  endpoint's code, the same for every caller. A bare grant does not carry what coverage needs
  (the covering thread and the covered template), which is why §3.1 sketches a registry of
  `Coverage` entries, delegated by the host as grants are. Endpoint ownership alone is not
  enough: a module bound at `next` could claim to cover anything it reads, including state
  another module owns. The host-held table is what lets the host say that this module may stand
  in for that state.
- **How a test catches a wrong claim:** the oracle of §5, run over writes from every writer the
  host knows. It catches what it samples and nothing more.

### 3.2 Option B: a store-side derived thread that a writer classifies

The store, not the composite, owns the classification. ikigai-store gains a derived resource per
graph: a projection that runs over a **view of the graph restricted to a declared predicate
set** P (for the ledger: status, dependency, priority, lease and claim predicates). The
projection is a leaf inside the store: it reads the store's own state and declares one golden
thread, `…:graph:{g}:derived:{name}`. The store's write path, which already calls
`announce_graph_write` for every write, also cuts that derived thread when the write's delta
touches a predicate in P, or when it replaces or loads the graph wholesale.

`next` sources the projection, not the graph. Its set holds the derived thread, the projection's
own target thread and `next`'s own target thread. A comment touches no predicate in P, so it
cuts none of them.

- **What can go stale:** nothing, provided the store applies the restriction and the delta test
  correctly. The projection cannot read a triple outside P, so no change outside P can change
  its answer. That holds by construction, not by promise. What remains is a bug in the store's
  delta classification, which is one function and testable in isolation.
- **Who is trusted:** the store, which is already trusted to cut its graph thread on every write.
  Every writer goes through the store, including the ones the ledger does not know about.
- **Gate:** ownership. The store declares the derived thread on its own leaf, as any leaf does.
  No core change and no new kernel trust.
- **How a test catches a wrong claim:** a property test in ikigai-store. For random deltas, it
  checks that the derived thread is cut whenever the projection's answer over the restricted
  view changes. The restriction makes the converse test-free.
- **Limit:** ranking must be computable from P-triples plus time. If `next` reads something
  outside the graph, that read keeps its own threads (correctly).

This note has not read ikigai-store's code: `announce_graph_write` is known from the item. The
restricted view and the delta test are a proposal to that repository, and its owners will need
to check that they fit.

### 3.3 Option C: split into a cheap projection and a cached ranking, with early cutoff

Split `next` into a cheap projection that reads the graph and an expensive ranking over the
projection's bytes. Then give the kernel **early cutoff on a cut** (ledger #613), the cut-driven
sibling of `docs/design/composite-revalidation.md`. When a cut makes the ranking's entry stale,
the kernel keeps it, re-issues its recorded reads (the projection, which recomputes because
`GRAPH` was cut), and compares each answer's `content_id()`. If every read is unchanged, the
ranking is served under the new generations without running.

- **What this changes.** It reverses `docs/design/composite-revalidation.md`'s "A cut always
  invalidates at once" (lines 158-163, ledger #2274). It also changes R4.1's edge half: an entry
  with a cut edge may be re-pinned, which R4.1 forbids today. The revalidation design argues only
  the deadline half, for an entry whose `At` deadline has passed.
- **Restriction.** Early cutoff applies only to cut edges inherited from re-issuable recorded
  reads (sub-requests the kernel can issue again and compare). A cut of a golden thread the entry
  declares, or of its own target thread (R4.4), must recompute: re-issuing reads cannot see that
  state, so equal read bytes prove nothing about it. A `next` that declares `READINESS` and also
  reads the graph by `issue` is covered by the rule: a `GRAPH` cut is a re-issuable edge, a
  `READINESS` cut recomputes.
- **What can go stale:** nothing, for a composite whose answer is a function of its recorded
  re-issuable reads and its declared threads. The kernel compares what was read. It does not
  trust a claim. For a cut of a declared or target thread, it does not re-pin.
- **Who is trusted:** nobody new.
- **Gate:** none needed. It would be a kernel switch, off by default, as the revalidation design
  proposes.
- **How a test catches a wrong claim:** there is no claim to be wrong. The tests are the
  revalidation design's: a changed read recomputes, an unchanged one does not, and a cut during
  the round declines the store. Added: a cut of a declared thread recomputes even when every read
  is unchanged.
- **Cost:** the projection runs on every write, comments included. That is cheap only if the
  projection is cheap. Without early cutoff, the split alone buys nothing: the ranking still
  reads the projection, which reads the graph, and the union carries `GRAPH` up.

### 3.4 Option D: leave core as it is

The ledger keeps `next` cold on most writes, and makes the cold path cheaper. One way is a
ledger-owned readiness index, kept by the ledger's writers and read by a leaf that declares the
readiness thread. That is option A's trust (every writer of readiness must maintain the index)
moved into ledger state, plus a second source of truth that can drift from the graph. Ledger #5040's
coalescing (§7) shares one cold computation among concurrent callers.

- **What can go stale:** nothing in core. With the index, whatever drifts between the index and
  the graph.
- **Who is trusted:** with no index, nobody new. With an index, the ledger, for its writers only.
- **Gate:** none.
- **How a test catches a wrong claim:** with an index, a checker that rebuilds the index from the
  graph and compares.

### 3.5 The options side by side

| Option | Core change | What can go stale | Trusted | Gate | A wrong claim is caught by |
|---|---|---|---|---|---|
| A: covered read | New API, host-built table | C and everything above it, on any unclassified write, or a covering cut made before a covered one | The composite's owner, for every writer, for the order too | Host-built table matched on canonical names (grant-shaped) | Sampling oracle and order test (§5) |
| B: store-derived thread | None | Nothing, unless the store's delta test is wrong | The store, as today | Ownership of a leaf | Property test on deltas, in the store |
| C: split plus early cutoff | Early cutoff on a cut (ledger #613); reverses "a cut always invalidates at once" | Nothing for re-issuable reads; declared and target-thread cuts always recompute | Nobody new | A kernel switch | No claim to catch |
| D: leave core | None | Nothing (an index can drift) | Nobody new (an index: the ledger) | None | Rebuild-and-compare, for an index |

## 4. How coverage fits the formal account

The statements that change are in `docs/formalism/README.md` §4. B and D change none of them.
C changes R4.1's edge half and reverses "a cut always invalidates at once" for cut edges inherited
from re-issuable reads (§3.3). The revalidation design argues only R4.1's deadline half. A changes
these:

**R4.1 (validity), the sentence on threads.** Today: "Threads are the representation's declared
threads, plus … those inherited from every sub-request it resolved, failed ones included
(R4.5), and from a piped input's provenance." Under A: "… inherited from every sub-request it
resolved, **except a successful sub-request it covered under a thread it declared, as registered
by the host (§3.1)** …".

**R4.3 (propagation).** Today the composite's thread set "is the union". Under A it is the union
over the uncovered sub-requests, plus the covering threads. "Cutting any member invalidates the
team" then holds for the members of the set, not for every name the team read.

**R4.2 (the cut order).** Unchanged. Its check covers cuts between a request's snapshot and its
store, over the stored set, and that is all it can say. It does not discharge the order of a
writer's cuts (§2.2): a covered cut after the store is outside it, whether or not the covered
thread is kept as a race-only edge. O-Cov's ordering half is on the writer.

**Dependency soundness becomes conditional.** Today it is unconditional: "a cached answer is
never served after a cut to anything it read." Under A it reads: "a cached answer is never served
after a cut to anything it read, **except a covered read, for which it is never served after a
cut of the covering thread; it is sound if the covering endpoint and every writer of the covered state discharge O-Cov, order included**." This is the
same shape as R3.2's conditional key completeness. §9's register would gain one entry:
"conditional on O-Cov, per registered coverage".

**The new obligation on an endpoint that declares coverage** is O-Cov (§2.1). Its owner states it
for every registered `Coverage` entry: the covered state, the classification of each writer's
changes, and the cut each classified change makes. It is pinned by the oracle test of §5, run in
that owner's repository.

## 5. Tests that would catch a wrong claim

A wrong coverage claim does not fail. It serves the old answer, which looks right. Only a
comparison catches it.

1. **The oracle (all options, mandatory for A).** Drive a random sequence of writes, drawn from
   every writer the host has (comments, body edits, claims, releases, lease expiries, imports).
   After each write, compare what the kernel serves for `next` with a fresh computation, by an
   uncached kernel or by calling the ranking function directly. Any difference is a wrong
   claim. The last test in the probe is this oracle in small. It samples: a writer the
   generator never draws is never checked.
2. **The cut-order tests (A).** Hold `next` inside its invocation, with a writer that cuts in the
   wrong order, and assert what the oracle then sees. Three cases:
   - K cut, then `next` recomputes and stores from the old cached graph, then `GRAPH` cut: the
     oracle must find `next` stale. This is the counterexample of §2.2, kept as a test that
     fails for a writer that orders wrong.
   - `GRAPH` cut, then K cut: the oracle finds `next` fresh after the K cut, whatever recomputed
     between them.
   - The writer goes through ikigai-store, whose `announce_graph_write` cuts the covered thread,
     and cuts K before it: stale. K after it: fresh. The writer's order is what the test
     pins.
3. **The refusal tests (A).** An unregistered composite, a covered target that does not match,
   or a covering thread not declared: each is recorded in full, with a `coverage refused` note.
4. **The shadow stage (A, before it serves).** As `Kernel::with_prefix_shadow` did for prefix
   keys (`docs/design/consulted-prefix-key.md`), a `with_coverage_shadow(true)` kernel records as
   today and counts the cuts that coverage would have saved per registered entry. It serves
   nothing differently. It also counts, per covering thread, the cuts of covered threads that
   arrived with no covering cut. That is the number the oracle must check.

## 6. Recommendation

**Do not add coverage to core as a general API now.** It turns the one unconditional guarantee
of the cache into a conditional one. Its failure is silent. And the party it trusts, the
composite's owner, does not control every writer of the state it covers. Two routes reach the
same win without that trust:

1. **For ledger #5038, option B.** It needs no change to core and puts the classification where
   every writer already passes. It is sound by construction for any ranking computable from a
   declared predicate set.
2. **For core, option C (early cutoff on a cut, ledger #613).** This is the general answer for
   composites whose inputs change often and whose answers rarely do. It needs no claim. Its
   design starts from `docs/design/composite-revalidation.md`, extended from an expired entry to
   a cut one. It reverses `docs/design/composite-revalidation.md`'s 'a cut always invalidates at
   once' (ledger #2274) and changes R4.1's edge half, so adopting it is a design decision for the
   hub. It applies only to cut edges inherited from re-issuable reads; a cut of a declared golden
   thread or of the entry's own target recomputes (section 3.3).

**If the hub wants A anyway** (for example, because B does not fit the store, or ranking reads
outside any predicate set), build it as §3.1 specifies. Use the host-built table (grant-shaped, never a
capability the caller presents). Put the cut order in O-Cov, on every writer, and consider an
ordered multi-name cut for writers that can use it (§2.2). Do not cover failures,
and exclude cones. Ship it first as a shadow stage that changes nothing served, and serve from
it only when the shadow numbers show the saving and the owner's oracle test passes.

**What it unblocks, ledger #5038, sketched.** ikigai-store adds a projection resource per graph,
`…:graph:{ledger}:derived:readiness`. It is a leaf over a view restricted to the readiness
predicates (status, depends-on, priority, claim, lease), and it declares a derived thread that
the store's write path cuts in the same write as `announce_graph_write`, whenever a delta touches
one of those predicates, and on every load or wholesale replace. The ledger's `next` sources that
projection instead of the graph. It declares nothing more, except what B would not cover (the
store's broad load thread, if the projection does not already hang from it). It keeps the
projection's lease deadlines as its expiry, so a lease that runs out recomputes `next` without a
write. A comment or a body edit cuts the graph thread, which `next` no longer holds, so `next`
stays cached. A claim, a release, a status change or a new dependency cuts the derived thread and
recomputes it. The test for ledger #5038 is the oracle of §5, with comments, body edits, claims and
lease expiries in the mix. Under A instead, the sketch is the one the item gives: a thread per
ledger, `urn:iki:ledger:{ledger}:readiness`, cut by every readiness writer, and `next` covering
its graph read with it under a host-registered `Coverage`.

## 7. Relation to ledger #5040 (ikigai-core PR 459)

Complementary. Ledger #5040 makes a cold computation cheaper to share. It coalesces concurrent
misses on one key, and it serves an answer that was cut in flight only to callers already
waiting, within a validity interval. This note makes cold computations rarer, by taking cuts that
cannot change the answer out of `next`'s set (A, B) or by surviving them (C). Neither removes the
need for the other. Coalescing still matters after a readiness write, when every worker misses at
once. Coverage, B or C still matters when no two callers overlap. They do not conflict.

The one point of contact is the validity interval, `[snapshot, first cut on the dependency set)`.
Under A as now specified (no race-only edges), coverage leaves the dependency set as the stored
set, and the interval needs no change. Under C, a cut that early cutoff re-pins ends the interval
for a coalesced waiter exactly as a cut that drops the entry does, unless the re-pin finishes
first, so the interval must end at the cut and the re-pinned entry starts a new one. If race-only
edges were adopted after all, the interval would also have to end at a cut of one.

PR 459's note itself says a ledger-only narrowing is not possible today and points
here (its rework item 1), and this note agrees.
