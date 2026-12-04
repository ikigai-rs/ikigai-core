# What a dependency set costs, and how to stop paying for everything beneath it

**Status:** design spike, 2026-11-28, ledger #4578. Nothing in core's caching changes here.
The deliverable is this note and the benchmark `crates/ikigai-core/examples/thread_chain.rs`,
which gives the before and after of whichever option is built. The code is the spec where
this note and the code disagree; `docs/formalism/README.md` §4 (R4.1 to R4.5) is the
contract any change has to keep.

**Terms:** `docs/glossary.md`. The file keeps its old name so links to it hold; what it measures
is the dependency set an answer carries, golden threads and recorded dependencies alike, and
"thread" below means the shared mechanism.

---

## 1. The claim, reproduced

The item says a cacheable answer's dependency set grows with everything beneath it, and the
kernel's cost per request grows linearly with them, while depth alone costs nothing. Both
halves hold.

The benchmark builds a chain: `urn:chain:N` sources `urn:chain:N-1` down to a leaf at
`urn:chain:0`. In the stored chain every answer is `.cacheable()`. It is built level by level,
so each request runs one invocation whose single sub-request is a cache hit on the level
below. The "not stored" chain returns answers that are never stored, requested cold, and is
reported per invocation. Run on core 0.5.3 (`f1a607f`), Apple M5 Pro, 64 GiB, rustc 1.99.1,
release build, cache bounded at 64 entries:

```text
THREAD_CHAIN_DEPTHS=1000,2000,4000,8000,16000,32000 \
  cargo run --release -p ikigai-core --example thread_chain
```

| depth | stored, miss | stored, hit | stored, hit after a cut | not stored, per invocation |
|------:|-------------:|------------:|------------------------:|---------------------------:|
| 1,000 | 172 µs | 0.70 µs | 6.8 µs | 1.08 µs |
| 2,000 | 348 µs | 0.79 µs | 12.5 µs | 1.07 µs |
| 4,000 | 678 µs | 1.24 µs | 23.4 µs | 1.09 µs |
| 8,000 | 1.44 ms | 2.34 µs | 46.3 µs | 1.12 µs |
| 16,000 | 3.08 ms | 4.14 µs | 99.0 µs | 1.16 µs |
| 32,000 | 6.59 ms | 7.73 µs | 215 µs | 1.18 µs |

What the table shows:

- **A miss costs about 170 to 205 ns per thread it carries.** That is linear in depth, from
  172 µs at 1,000 levels to 6.6 ms at 32,000. Both measurements are linear, but the slopes
  are not the same (§1.2).
- **Depth alone costs nothing.** Unstored answers carry no threads (an `Always` answer gets no
  thread of its own name, §2), and each invocation costs about 1.1 µs at every depth.
- **A hit is linear too, once anything has been cut.** Before any cut the generations table
  is empty, and a lookup in an empty `HashMap` returns without hashing, so a hit checks 16,000
  edges in 4 µs. After one unrelated cut every edge check is a real hash lookup, about 6 ns
  each: 99 µs at 16,000 levels. A long-lived host always has cuts, so the right-hand stored
  column is the one that matters for hits.

### 1.1 Run time and memory

The whole run above took 133 s, with a peak footprint of 357 MB (`/usr/bin/time -l`).
Most of that time goes into building the 32,000-level chain, so the default run stops at
8,000 levels and deeper ones are run on request (`THREAD_CHAIN_DEPTHS`).

The memory figure in the item (235 million thread memberships across 24,582 entries, about
120 B each, 28 GB peak) came from a recursive composition and was not rerun here. Its
arithmetic follows from §2: each entry holds its own copy of its closure, so total memory
is the sum of the closure sizes, which is quadratic in a chain and worse under fan-in. The
benchmark keeps its memory bounded on purpose (64 entries × depth edges).

### 1.2 The slope is about twice the item's

The item's own figures imply about 74 to 92 ns per thread at 1,000 levels and 100 to 103 ns
at 32,000 (3.2 to 3.3 ms). The 190 ns it states does not follow from its numbers. This
benchmark measures about 170 ns at 1,000 levels and 205 ns at 32,000, which is 1.7 to 2
times the implied slope. It is close to the stated 190 ns, but that is not a reason to
treat the two as the same.

Two causes the shape of this benchmark could add were measured and ruled out. Both
variants were one-line edits to the example, run on the same machine and not committed:

| depth | as committed | fresh answer | cache bound 2^20 |
|------:|-------------:|-------------:|-----------------:|
| 1,000 | 172 µs | 168 µs | 156 µs |
| 2,000 | 348 µs | 327 µs | 316 µs |
| 4,000 | 678 µs | 690 µs | 656 µs |
| 8,000 | 1.44 ms | 1.45 ms | not run |

- **The pass-through shape is not the cause.** Each level here passes its child's
  representation through, so `kernel.rs` (around line 5636) clones the child's S threads
  as the answer's own and then unions S duplicates from `dependency_threads()`. The "fresh
  answer" variant returns a new `Representation` with no threads of its own instead
  (`let _ = child; Representation::new(.., b"level".to_vec())`). It costs the same within
  noise: inserting a duplicate into a `BTreeSet` only searches, and the remaining copies
  (the sub-request record, `dependency_threads()` and the store's edges) are the same in
  both shapes.
- **Eviction is a small part.** At a bound of 64 entries, every store evicts an entry and
  frees its S edges. With the bound raised so that nothing is evicted, a miss is about 7%
  cheaper.

What remains is what this benchmark cannot see: the item's harness (its endpoint shape,
its thread names, and whether its "per request" included the build), and the machine (an
M5 Pro here, an M5 Max there). The gap does not change anything below. Either slope is
linear in S, the profile is the same copies, and every option is judged by its asymptotic
cost, not by its constant.

## 2. How invalidation works today

**A thread is a name.** `Thread` (`repr.rs`) is a `String`, conventionally the IRI of the
state it stands for. A cut is a call with that name. The kernel makes one after a dispatched
`Sink` or `Delete` (R4.4), a watcher makes one when the file or row behind the name changes,
and `Kernel::cut` makes one on a host's word. The name is the only interface between the cache
and the world outside it. External state does not know which entries exist; it only knows
the name it changed.

**A cut is O(1) and invalidation is lazy.** `CacheState::record_cut` bumps the thread's
generation in `generations: HashMap<Thread, u64>` and appends `(thread, seq)` to a bounded cut
log (`CUT_LOG` = 4,096). Nothing is dropped at cut time. Each entry pins `(thread,
generation)` for every thread it depends on (`Slot::edges`). A lookup serves it only if every
edge still matches (`state_of`, R4.1). A cut does not search for dependents. Every dependent
finds out at its next lookup, because it carries an edge on the cut name.

**Why every cacheable answer carries the full union.** The thread set of an answer is:

1. the threads it declared (`depends_on`);
2. for a cacheable `Source` or `Exists`, the thread named after its own canonical target, the
   name the write-cut fires on (R4.4, hole A of #512). It is attached to the
   *representation*, so a composite over it inherits it;
3. every thread of every sub-request it resolved: successes (`endpoint.rs`,
   `dep_threads.extend(representation.threads().iter().cloned())`), misses with what the
   failed resolution itself carried (R4.5, #611), and cached failures;
4. the threads of a piped input's `Provenance`.

Item 3 is what makes the set transitive. Since validity is checked per entry against that
entry's own edges, an entry deep in the chain can be dropped by a cut of a leaf only if it
carries that leaf's name itself.

**Where the copies are,** per request at closure size S:

| step | where | cost |
|---|---|---|
| the sub-request's threads into the issuer's set | `endpoint.rs`, `record` | S clones and S `BTreeSet` inserts |
| `dependency_threads()` at completion | `endpoint.rs:2739` | a full clone of that set |
| the answer's own threads unioned with it | `kernel.rs`, around line 5637 | S inserts |
| the store's race check | `cache.rs`, `cut_since` | min(cuts since snapshot, S) |
| the store's edges | `cache.rs`, `store` | S clones and S generation lookups, and a `Vec` of S per entry |
| a hit | `cache.rs`, `state_of` | S generation lookups |
| a cut listener | `cache.rs`, `dependents_before` | every edge of every resident entry |
| the generation sweep | `cache.rs`, `sweep_generations` | every edge of every entry, into a `HashSet` |

The `Arc<Facts>` behind a representation (`repr.rs`) already makes a *hit's* clone of the
set free. Every *merge* still copies.

### 2.1 What correctness requires of any change

These are the invariants that must survive. The tests in §5 check each of them.

- **C1 (exact cut set).** After a cut of T, an entry is served again only if its computation
  did not transitively read anything that hangs from T. That covers declared threads,
  target names, misses and what they carried, failures, and piped provenance. Equally, an
  entry that does not depend on T is still served. No more is dropped and no less.
- **C2 (no lost cut).** R4.2: a cut of any thread in the closure between a request's
  snapshot and its store declines the store. This is per thread, not global.
- **C3 (external cuts by name).** A watcher, a Sink or a host cuts a *name* with no
  knowledge of entries. Any scheme that resolves dependents by entry must still be reachable
  from a bare name.
- **C4 (no policy makes a cut entry serve).** Eviction and admission (`CachePolicy`) may
  drop entries freely. Dropping one must never stop a cut from reaching its dependents.
- **C5 (observability).** `urn:kernel:cache`'s thread readout (`cache_graph.rs`),
  `dependents_at` and the cut listeners must still name every dependent of a cut. The
  listeners are registered in `listen.rs`; the dependents they are handed come from
  `ReprCache::cut_with` in `cache.rs` (around line 1768), through `dependents_before`.
- **C6 (public shapes).** `Representation::threads() -> &BTreeSet<Thread>`,
  `Provenance::threads`, and `CacheEntry::edges: Vec<(Thread, u64)>` are public (the 0.1.112
  shape, #2261). A change either keeps their meaning (the full closure) or is a breaking
  release.

## 3. The options

### 3.A Share thread sets structurally

Thread names are interned to `u32` ids in a kernel-wide table. A thread set becomes a
persistent (immutable, structurally shared) ordered set of ids behind an `Arc`, such as a
HAMT or a B-tree with shared nodes. `im`'s `OrdSet` is the off-the-shelf shape, though a
small in-tree one is also possible. An entry stops pinning one generation per thread.
Instead it pins the **cut sequence at store time** `s_e`, and the generations table becomes
`last_cut: HashMap<ThreadId, u64>`, the sequence of each thread's latest cut. The two forms
are equivalent, because a generation moves exactly when a cut is recorded.

- **Merging.** Adding a sub-request's set to the issuer's set is a pointer copy when the
  issuer's set is empty, which is the common case of one sub-request. Otherwise it is a
  persistent union, O(m log n) for the smaller operand m. A chain adds one id per level, so
  each request costs O(log S) instead of O(S). `dependency_threads()` becomes an `Arc`
  clone, and the store keeps the `Arc` instead of building a `Vec`.
- **Hits.** An entry is valid iff no thread in its set was cut after `s_e`. If the global
  sequence still equals `s_e`, the hit is O(1). Otherwise, when `s_e >= horizon` (every cut
  since the store is still in the bounded log), the check walks whichever is smaller: the
  cuts in the log since `s_e`, each tested for membership in O(log S), or the set, each id
  tested against `last_cut`. When `s_e < horizon`, the log has forgotten some of those
  cuts, so only the set walk is available: O(S), as today. On a host where few cuts happen
  between reads, that is a handful of lookups instead of S. An entry that outlives 4,096
  cuts (`CUT_LOG`) would pay S at every hit, unless a set walk that finds nothing cut
  advances `s_e` to the current sequence. That is sound under the cache lock, because the
  walk has just shown that no thread in the set was cut up to that sequence.
- **Memory.** Chain-shaped dependencies share almost everything: O(D log D) in total instead
  of O(D²). Fan-in of large *overlapping* sets that were built separately shares less,
  because a persistent union cannot recognize equal subtrees it did not create. The 28 GB
  recursive composition is that shape. This option improves it by a constant factor (a
  `u32` instead of a cloned `String` plus a `u64`), not asymptotically.
- **Invariants.** None change. Every entry still carries its full closure, now shared. C1
  holds by construction, since the set is the same set. C2 is the same membership test
  against the same log. C3 is unchanged, *provided* a name interns to the same id for as
  long as any set holds it (the intern table's lifetime, below). C4 is unaffected,
  because entries are still independent. For C5, listeners and the readout iterate a set
  as before.
- **What it costs.** C6 is the friction. `threads()` returns `&BTreeSet<Thread>`, so either
  the representation materializes a `BTreeSet` lazily (a `OnceLock` on `Facts`, paid only by
  callers of the public accessor) or the accessor moves to an iterator in a breaking
  release. `CacheEntry::edges` is built on demand for the public `get`, where it costs what
  it costs today. The interning table is the harder part, covered next.
- **The intern table's lifetime.** The table has to be bounded, because names derive from
  caller input (the same exhaustion vector `sweep_generations` guards against). It is
  *not* safe to sweep it by the existing liveness rule. That rule counts only resident
  entries' edges. It is safe today only because the two checks that see thread sets
  outside the cache compare thread *names*: the race check (`cut_since` walks the cut log
  by name) and piped provenance (a `Provenance`'s names, read when it is piped in). With
  ids, a set outside the cache can carry an id the sweep has forgotten. That set may be
  an in-flight request's dependency set, or a `Representation` a caller holds and later
  pipes in. A later cut of that name interns it afresh under a *new* id, and the old set
  never matches it. The dependent misses the cut (a lost cut, breaking C1 and C2), and it
  is served without any error.

  So the table must not forget an id while *any* set references it, including in-flight
  sets, `Representation`s and `Provenance` outside the cache. The mechanism this note
  proposes is **reference-counted handles with a weak intern table**. A set holds
  `Arc<Interned { id, name }>` handles. The table maps a name to a `Weak<Interned>`. Ids
  come from a 64-bit counter that is never reused. Interning a name upgrades the weak
  handle if any set still holds it, and a name gets a new id only when no set anywhere can
  hold the old one. The table drops a name when its weak handle is dead, and `last_cut` and
  the cut log stay keyed by *name*. A cut of a name with no live handle then needs no id at
  all, because no set can contain it. A log walk resolves each logged name through the
  table before testing membership, and a dead handle means "no set holds it". The
  alternative, keeping every id for the life of the process, is unbounded and is rejected
  for the same reason the generation sweep exists.

### 3.B One edge per cached dependency (a DAG)

An entry keeps only its *own* threads: declared, its target name, and misses. It adds one
edge per sub-request answer it read from, or stored into, the cache: `(child key, child
version)`. It is valid iff its own edges are current and every child is resident, at that
version, and itself valid. Today's union becomes a walk.

- **Merging.** Each sub-request appends one edge, so a request costs O(direct
  dependencies).
- **Hits.** A hit walks the closure, O(closure nodes), unless validity is memoized per entry
  against the global cut sequence. The memo only helps when nothing was cut. After any cut,
  a hit at the top of a 16,000-level chain walks 16,000 entries, each a hash lookup on a
  `CacheKey`, which is no better than today's 16,000 generation lookups.
- **A cut.** Still O(1) and lazy. To reach a dependent, a cut of T needs a path of resident
  entries from the dependent down to an entry carrying T.
- **Invariants.** C4 breaks. Evicting a child severs every parent's path to the child's
  threads. Either a parent is invalidated when any descendant is evicted (with the default
  bound of 4,096 entries, a chain deeper than 4,096 levels then never hits at the top) or
  the child leaves a tombstone holding its threads, which is today's union again. An answer
  that was cacheable but *not stored* (declined by the policy, `CutInFlight`, a one-shot
  body, a cached failure, piped provenance) has no entry to point to and must be inlined as
  a thread set anyway. C5 needs a reverse index (child to parents) for listeners and the
  readout. For C6, `threads()` no longer means the closure, which silently changes what
  every module reading it sees.
- **Verdict.** Not recommended. It trades a cost that is visible and linear for an eviction
  coupling that changes what `CachePolicy` may do, and a hit is no cheaper after a cut.

### 3.C A pure endpoint hangs only from its own name; cuts propagate

An answer that declared no external thread (a pure function of its sub-requests) hangs from
its own canonical name and nothing else. When it is stored, the kernel records a
**name-level** dependency for each sub-request it read, `child name → this name`, in a
reverse index. A cut of T then cuts, transitively, every name that recorded a dependency on
T, and each of those cuts goes into the cut log as usual. The cost of a cut moves to cut
time. Validity stays lazy and per entry, with O(own) edges.

- **Merging.** O(direct dependencies) per request, whatever the shape: chain and fan-in
  alike.
- **Hits.** O(own edges), usually one.
- **A cut.** O(transitive dependents in the index). The amortization argument: every name a
  cut reaches has an entry that would have been dropped anyway and must be recomputed at
  its next read. So a cut costs at most a constant times the recomputation it causes, and a
  hot leaf with a large fan-out pays at write time instead of at every read.
- **Invariants.** C1 and C3 now depend on the index being complete. An edge `A → B` (B read
  A) must outlive *B's own entry* for as long as anything that read B is resident. If B is
  evicted, recomputed or never stored, X (which read B) must still be cut when a leaf under
  A is cut. So index edges are reference counted by the resident entries that reach them,
  not owned by the entry that recorded them. A non-stored dependency's threads are inlined,
  as in B. C2 needs one more step: propagation runs under the cache lock and logs every
  derived cut with its own sequence, so `cut_since` on X's own name catches a leaf cut that
  arrived mid-flight. But that only works if the index edge `leaf → … → X` existed at the
  cut, and X's edges are recorded only at X's store. The race check must therefore also
  walk X's direct dependencies' names against the log, which is O(direct dependencies), so
  that is acceptable. A cut-storm is the new failure mode: a leaf read by everything cuts
  everything in one call, and does so under the cache lock. C6: `threads()` stops meaning
  the closure, as in B.
- **Name-level propagation over-cuts, which breaks C1's "no more".** A `CacheKey` is the
  request's content-addressed id (its target with its arguments), a capability
  fingerprint and a scope fingerprint (`cache.rs`, around line 118). The index, though, is
  keyed by name. A derived cut of B is a cut of thread B, so it drops *every*
  entry of B under every capability and argument set, including entries that never read
  T. Today a cut of T drops only the entries whose own closure holds T. Keeping C1 exact
  would mean keying the index by `CacheKey` rather than name, and that is 3.B's
  entry-level graph, with 3.B's eviction coupling. Accepting the over-cut is a weakening of
  the contract (R4.1) that would have to be stated, not an implementation detail.
- **Derived cuts look like writes.** Each derived cut of B goes through `record_cut` and
  so reaches `cut_with`. Every cut listener whose spec matches B then sees a cut of B, and
  `dependents_at` reports it, although nothing wrote B. A listener that treats a cut as
  "B was written" (a change feed, a replication hook) now fires for every read-dependency
  of B as well. Derived cuts would need to be marked, or delivered only to listeners that
  ask for them, and C5's readout would need to say which cuts were derived.
- **A watcher's cut of a declared external thread must enter the index.** A watcher cuts a
  name such as `file:///etc/x` that is not any endpoint's canonical name; an endpoint
  declared it with `depends_on`. Under 3.C, the declaring entry keeps that thread as one
  of its own edges, so the entry itself is dropped. Its parents, though, hang only from
  their own names. They are reached only if the declaring entry's store also records
  `file:///etc/x → declaring name` in the index. The same holds for every thread an entry
  carries that is not a child's name: declared threads, the threads a miss or a cached
  failure carried, and piped provenance. Each of them becomes an index edge to the
  storing name, or the parents miss the cut.
- **Cycles.** The name graph can be cyclic even though no single request recurses. A
  sources B under one argument set and B sources A under another, or a name reads itself
  under a different scope. Propagation must be a traversal with a visited set, cutting
  each name at most once per original cut. A naive recursive walk would loop under the
  cache lock.
- **The cut log fills.** A cut that reaches k names uses k of `CUT_LOG`'s 4,096 slots. A
  wide cut pushes `horizon` past the snapshots of requests in flight, and each of those
  stores is then declined (`cut_since` answers "yes" below the horizon). That is safe, but
  a cut-storm becomes a cache-wide store outage as well as a recomputation.
- **Verdict.** This is the only option that is asymptotically right for fan-in, and the only
  one that fixes the 28 GB case. It also moves the most correctness into new bookkeeping
  that every cut depends on. As specified, at name level, it also over-cuts (C1's "no
  more"), and it turns read dependencies into cuts that listeners see as writes. It is
  not recommended as the first step (§4). If it is ever built, the index is keyed by
  `CacheKey` or the over-cut is written into R4.1.

### 3.D Not options, but noted

- **Collapse a chain's threads into its leaf's.** This is unsound. A middle level reachable
  by a write (R4.4) needs its own name in its parents' sets.
- **Drop the target-name thread for pure endpoints alone.** This saves one thread per level,
  which is noise against S.

## 4. Recommendation

**Build 3.A: interned ids, persistent shared sets, and validity against each thread's
last-cut sequence.** Defer 3.C until a real workload shows fan-in at a scale where 3.A's
constant factor is not enough.

The review of this note (ledger #4578, on PR 383) corrected 3.A's intern-table lifetime and
added the over-cut, derived-cut, external-thread and cycle costs to 3.C. Neither change
alters the direction. The first makes 3.A's first PR somewhat larger (handles and a weak
table instead of a plain sweep). The second makes 3.C costlier than this note first said.

The reasons, in order:

1. **It cannot change the cut set.** Every entry carries exactly the set it carries today,
   only shared. Correctness is "the set is the same set", which a differential test can
   check directly (§5). 3.B and 3.C both replace "each entry knows its closure" with a
   structure that must be complete for a cut to reach anything. That is the property every
   module's caching rests on, and it is the riskiest thing to rebuild in core. 3.C at
   name level also drops more than today, so it would change the cut set even if built
   correctly.
2. **It removes the measured cost in the measured shape.** The chain is a per-request O(S)
   copy, about 175 ns × S. Under 3.A that becomes O(log S) per merge and an `Arc` clone per
   completion and store. A hit becomes O(1) when nothing was cut since the store, and
   O(cuts since) otherwise.
3. **It leaves the cache's contract alone.** `CachePolicy` keeps evicting any entry, cuts stay
   O(1), and listeners and the readout iterate a set.

**Migration risk.** This is core, and every module's caching hangs from these sets. The risk
is in three places:

- the public accessors (C6): keep `threads()` and `CacheEntry::edges` with their meaning,
  materialized on demand, so a module recompiles unchanged;
- the intern table's lifetime. Two failures are silent. An id reused while a set still holds
  it aliases two names, so a cut of one drops dependents of the other and a cut of the
  other is missed. An id forgotten while a set *outside the cache* still holds it (an
  in-flight request's set, or a held `Representation` or `Provenance` that is piped in
  later) makes a later cut of that name miss the dependent. The existing liveness rule
  counts only resident entries, so it is not enough. Ids come from a counter that never
  repeats, sets hold reference-counted handles, the table holds weak ones and forgets a
  name only when no handle is alive, and `last_cut` and the cut log stay keyed by name
  (§3.A);
- the move from generations to last-cut sequences: equivalent in principle, but `cut_since`,
  `sweep_generations`, cached failures, revalidation and the `CUT_LOG` horizon all read
  generations today, and each needs porting under its existing pins.

Land it in two PRs. First, interning and the `Arc`-shared set with the *same* per-entry
`(id, generation)` edges: the copies go and the edges stay. The intern table's lifetime
(handles, weak table, name-keyed log) belongs in this first PR, because the first set that
holds an id outside the cache already needs it. Second, the
last-cut validity, which is what makes hits O(1). Re-run this benchmark after each.

## 5. What would prove the cut set is unchanged

- **Every existing pin stays green.** Formalism §4 lists them: R4.1 to R4.5, the alias pins,
  the scope pins of #3869, the failure pins of #2657, and `listen`'s dependents.
- **A differential property test (new).** Generate random compositions: a DAG of endpoints,
  each cacheable or not, each with or without declared threads, some sub-requests failing
  `NotFound`, some answers piped, a small cache bound so that eviction happens. Run the same
  sequence of reads, writes, watcher cuts and evictions on two kernels: one with today's
  sets and one with the new representation behind a `testkit` switch. After every step,
  assert that the two `urn:kernel:cache` thread readouts are equal, that the same entries
  are served, and that `dependents_at` names the same entries. This is the test that says
  "no more, no less".
- **Race pins on the new path.** A cut of a leaf thread between snapshot and store declines
  the store (R4.2), at depth 1 and at depth 1,000.
- **Sets held across a sweep (new).** These pins guard the intern table's lifetime (§3.A).
  - *Piped provenance held across a sweep is still cut.* Resolve a cacheable answer that
    depends on T and keep its `Representation` outside the cache. Evict its entry, so that
    no resident entry pins T, then force a sweep by cutting more distinct unrelated names
    than the watermark. Cut T, then issue a request that pipes the held representation in.
    The composite must carry T, a store whose snapshot predates the cut of T must be
    declined, and a later cut of T must drop the stored composite.
  - *An in-flight set held across a sweep is still cut.* A request reads a child that
    depends on T and then waits on a gate. While it waits, evict the child, force a sweep
    and cut T. Release the gate: the store must be declined.
  - Both can be written against today's code, where they are expected to pass because the
    checks compare names. Neither was written or run in this spike. Landing them *before*
    the migration makes them regression pins, not only tests of the new code. Since
    written, with the race pins, the accessor pins and the property test, in
    `crates/ikigai-core/tests/thread_sets.rs` (ledger #4581).
- **A pin per public accessor.** `threads()`, `Provenance::threads` and `CacheEntry::edges`
  read the same sets before and after.
- **The benchmark itself, as the before and after.** The acceptance bar is a stored miss that
  stays flat with depth, within a small factor of the not-stored column, and a hit after a
  cut that is flat.

## 6. The two other observations

- **The stack cost of an awaiting chain** is about 5.5 KiB per level in a release build, so a
  2 MiB thread holds about 380 levels. At the default `DEFAULT_MAX_DEPTH` of 64 that is about
  350 KiB, which is safe. But `Kernel::with_max_depth` accepts any value, and a budget above
  about 380 on a default-sized thread overflows the stack: the process aborts, rather than
  the kernel answering `DepthExceeded`. The benchmark runs on a thread with 16 KiB per level
  for that reason. **This deserves its own item:** either `with_max_depth` documents the
  stack each level needs, or the kernel refuses to nest past what the stack can hold. It is
  independent of thread cost, since none of the options here changes frame size.
- **The default cache bound (4,096 entries)** bears on this design in one place: under 3.B,
  eviction would sever dependency paths, and a chain deeper than the bound would never hit
  at its top. That is one reason 3.B is rejected. Under 3.A and today's scheme, the bound
  only caps memory: a chain deeper than 4,096 levels evicts its own bottom and still hits at
  its top. It does not deserve its own item on this evidence.

## 7. As built (ledger #4581)

### 7.1 Shared sets (the first PR)

`crates/ikigai-core/src/thread_set.rs`. One departure from §3.A and one detail it left open:

- **The cut log and the generations table hold handles, not names.** §3.A kept both keyed by
  name, so that a cut of a name with no live handle needs no id. They hold the cut thread's
  `Handle` instead (the generations table by id, with the handle beside the count). The effect
  is the same, and it is cheaper: while a cut is retained in the log, its name interns to the
  id the log holds, so every set that contains the thread in that window holds that id, and the
  race check tests membership by id without touching the intern table. A cut of a name nothing
  holds interns it, and the log keeps it alive until the cut leaves the log (at most `CUT_LOG`
  names). The generation sweep forgets an id exactly as it forgot a name.
- **The set is a treap whose priority is a hash of the id**, so its shape is a function of its
  members. Union is the join-based algorithm and stops at any subtree both operands share; on
  equal roots the larger operand keeps the root, so a union with a subset returns the larger set
  whole.
- **The intern table is process-wide**, sharded 16 ways, because `Representation::depends_on`
  runs before any kernel sees the representation.

The §5 differential test is an oracle, not a second implementation behind a `testkit` switch:
`tests/thread_sets.rs` computes every answer and closure from the composition alone, so the same
test runs unchanged before and after each PR, and the kernel carries no dead representation.

### 7.2 Last-cut validity (the second PR)

As §3.A describes, with three details:

- **The log holds a WEAK handle and the name.** With strong handles (the first PR) the log kept
  every cut name of the last `CUT_LOG` alive, and the last-cut table could not tell a thread no
  set holds from one the log holds. A logged cut whose handle has died is tested by name: a set
  that contains the name holds a handle interned since, and no live handle means no set holds it.
- **The sweep is a pass over the last-cut table**: it keeps a thread some set still holds, which
  every member of every resident entry's set is. It no longer walks every entry's threads.
  As first merged (PR 386) the table held each thread's handle strongly and kept a thread whose
  `Arc::strong_count` exceeded 1. That was wrong, because the intern table is process-wide: two
  caches cutting the same names each held the other's handles, so neither sweep could forget
  one. The table is now keyed by name and holds the handle weakly, and the sweep keeps a thread
  whose handle as of its last cut is alive or whose name has a live handle now (PR 387,
  `a_sweep_is_not_held_up_by_another_cache_cutting_the_same_names`). A cut no longer interns
  anything: a name no set holds needs no id.
- **A hit that walks moves the entry's sequence forward** to the current one, under the cache
  lock, so an entry that outlives the log's horizon pays the walk once, not on every hit.
  `Dependent::live` (a listener's "this cut invalidated it") is the entry's sequence at or after
  the thread's previous cut, the equivalent of "its edge was pinned at the generation this cut
  moved".

### 7.3 Reuse at any depth for clean entries (the third part)

`Kernel::with_clean_reuse(bool)`, off by default. Each entry and cached failure records δ as
before, plus the depth it was computed at and a clean bit, computed bottom-up beside `reach`: a
`DepthExceeded` handed to an invocation, or a sub-answer reported not clean, marks the invocation
not clean (`Recorded::unclean`), whether or not its endpoint goes on to answer. With the switch on,
`Admit` serves a clean entry at any depth and any other only at its own; with it off, exactly the
`n + δ ≤ max_depth` rule.

Two things the brief's premise did not account for, both pinned in `tests/clean_reuse.rs`:

- **No stored entry is ever unclean today.** The case the clean bit exists for, a composite that
  catches a child's `DepthExceeded` and answers, is already forced uncacheable by R4.5 (a failure
  with no stated expiry makes its catcher `Always`), and so is everything above it. So the tests
  "a catching composite is served at its own depth" and "uncleanliness propagates through a hit"
  cannot be built end to end; the cache's admission of an unclean entry is pinned in `cache.rs`
  and the propagation in `endpoint.rs`, and the end-to-end pin is that such a composite is never
  stored. With the switch off, an unclean entry could not be served anyway: its computation
  reached past the budget, so `n + δ > max_depth` at every `n`. The bit guards the switch against
  a later change to R4.5; as R4.5 stands, "on" means "a stored entry is served at any depth
  within the budget".
- **"Depth decides whether an answer is produced, never what it is" does not hold with the switch
  on for an endpoint that catches a refusal.** Such an endpoint reading a name that a cold
  evaluation cannot finish under the budget answers its fallback cold, and the name's value once
  the name is cached clean. The catcher is never stored, so nothing stale is served, but its
  answer depends on what is cached. That is the across-requests question the brief left open,
  answered for this shape; it is a reason to keep the default off until hosts that catch
  refusals are known.

Measured with the switch on (`THREAD_CHAIN_CLEAN_REUSE=1`): the stored chain builds and is
served to 32,000 levels under a nesting budget of 8, at the same cost per request as unbounded
(miss about 3.7 µs, hit about 0.6 µs), where with the switch off it needs a budget of at least the
chain's height. The cold unstored chain is refused at 8, as it must be.

## 8. Merging two sets built apart

**Status:** built, 2026-11-29 (ledger #4591), after a design spike that followed ledger #4581.
The spike delivered this section, the benchmark `crates/ikigai-core/examples/thread_fan_in.rs`
and two pins in `tests/thread_sets.rs` (§8.2.6). Its recommendation (§8.4), containment witnesses
with a chain of bases, is now in `crates/ikigai-core/src/thread_set.rs`; §8.4 gives what was built
and its measurements.

After §7 a chain is flat, because each level adds one thread to one child's set. The open
question was the other merge: a composite that reads two sub-answers whose sets were built
separately and whose ids interleave. Measured in isolation, that union costs about 40 ns per
thread, so a recursive composition that does it at every level is still quadratic overall.

### 8.1 Which merges are linear, and which compositions are quadratic

`thread_fan_in` times one request at size N in six shapes. Each request is one invocation whose
two sub-requests are cache hits, plus the chain levels it computes itself in the accumulators.
Measured on 0.5.4 (`814abf7`), Apple M5 Max, 128 GiB, rustc 1.100.1, release build:

```text
THREAD_FAN_IN_SIZES=1000,2000,4000,8000,16000 \
  cargo run --release -p ikigai-core --example thread_fan_in
```

| size | disjoint, interleaved | disjoint, contiguous | ladder, one order | ladder, crossed | accumulator | accumulator, build | accumulator, stride 3 |
|-----:|----------------------:|---------------------:|------------------:|----------------:|------------:|-------------------:|---------------------:|
| 1,000 | 75.0 µs | 3.46 µs | 7.47 µs | 6.51 µs | 41.9 µs | 24 ms | 60.6 µs |
| 2,000 | 145 µs | 3.85 µs | 6.00 µs | 5.68 µs | 72.1 µs | 75 ms | 107 µs |
| 4,000 | 318 µs | 4.39 µs | 5.58 µs | 5.88 µs | 137 µs | 283 ms | 223 µs |
| 8,000 | 685 µs | 4.15 µs | 5.91 µs | 5.85 µs | 304 µs | 1.14 s | 480 µs |
| 16,000 | 1.42 ms | 4.34 µs | 5.78 µs | 6.22 µs | 685 µs | 5.01 s | 1.15 ms |

The shapes, and what each column shows:

- **Disjoint, interleaved: linear per merge, as measured before.** Two chains are built in
  alternation, so their ids interleave, and `urn:join:{k}` reads both: about 45 ns per thread of
  the result. The contiguous control builds one chain whole before the other and is flat.
  Interleaving is the cause, as the brief said.
- **Ladders: flat, in both orders.** `urn:same:{side}:{k}` reads both sides of the rung below,
  so each answer depends on everything below it and its two children's sets are equal but for
  one thread each. The sets are built separately (each side computes its own union of the same
  two children), and the ids interleave, yet a request costs the same at every size. The
  join-based union keeps every subtree that an operand contributes whole, and the members the
  two sides have in common were made into nodes once, by the rung that first had them. Once two
  sets share a subtree, every union of them shares it too. Crossing the order on one side
  (`urn:crossed:…`, side `b` reads `b` first) changes nothing. Being built apart is not enough to
  make a merge linear.
- **Accumulator: linear per request, quadratic to build.** `urn:acc:{k}` reads `urn:acc:{k-1}` and
  `urn:seq:{k}`, a chain built beside it. `acc:{k-1}` already holds every thread of `seq:{k-1}`,
  but not its nodes: the accumulator's nodes over those threads also span its own ids, which
  interleave with them, so no subtree of `seq:{k}` is a subtree of `acc:{k-1}`. The union has to
  visit all of `seq:{k}` to find out that it adds one thread. Building 16,000 steps takes 5.0 s,
  and the time grows with the square of the steps. The stride-3 accumulator reads `seq3:{3k}`,
  three threads past what it last read, and costs the same per thread.

So the cost is not interleaving alone, and not separate construction alone. **A merge is linear
when its smaller operand's members are mostly in the larger operand but none of its nodes are.**
A recursive composition is quadratic when it does that at every level. An answer that already
depends on everything below it reads a set that has grown by a few threads since it last saw it.
That is the accumulator, and it is the shape §8.4 has to fix. A nested two-level recursion, run as
a scratch program and not committed, has the same cost and the stride-3 shape: each answer reads
the previous answer at its level and then an answer at the level below, several steps past
anything the first has seen. It is measured in §8.3.

Two bounds frame the options:

- **A disjoint merge cannot be cheaper, and it is never quadratic.** The join-based union does
  O(m log(n/m + 1)) work for operands of sizes m ≤ n. That is the lower bound for any
  representation that produces the union as an ordered set. Two disjoint sets that interleave
  have to be read where they interleave. But in a composition whose merges are disjoint, a thread
  is on the smaller side of a merge at most log₂ N times, because the set it is in at least
  doubles each time. The total over the composition is O(N log² N), not O(N²). Only a
  representation that does not produce the union (§8.2.4, §8.2.6) avoids it.
- **An overlapping merge is cheap only if something already knows the overlap.** That knowledge
  is either shared nodes (what the ladders have) or a record of where the operands came from.

### 8.2 The options, measured

The numbers at size 8,000 in the table below come from one session on the same machine. The two
prototypes that were not kept (§8.2.2, §8.2.3) were measured with an earlier build of the
benchmark, which had all the shapes but the stride-3 accumulator. The lazy DAG (§8.2.4) and the
cone (§8.2.6) replace what membership and validity mean, so they could not be swapped in behind
the existing calls; each was measured in a standalone model, reported in its section.

| at 8,000 | disjoint, interleaved | ladder, crossed | accumulator | accumulator, stride 3 | chain, stored miss (§1) |
|---|---:|---:|---:|---:|---:|
| 0.5.4 | 685 µs | 5.85 µs | 304 µs | 480 µs | 3.87 µs |
| contiguous ids (§8.2.1, the control) | 4.15 µs | n/a | n/a | n/a | n/a |
| pair memo (§8.2.2) | 703 µs | 6.23 µs | 428 µs | not run | 3.91 µs |
| hash-consing (§8.2.3) | 1.61 ms | 7.64 µs | 778 µs | not run | 4.55 µs |
| witnesses (§8.2.5, recommended) | 698 µs | 6.70 µs | **10.2 µs** | **18.8 µs** | 4.18 µs |

#### 8.2.1 Id assignment that keeps a subtree's ids contiguous

- **Cost model.** Where the ids of two operands do not interleave, the union is O(log n). The
  contiguous column (about 5 µs, flat) is what that buys, measured where it happens by itself.
- **Why it cannot be arranged.** An id is fixed when a name is first interned, and it must stay
  fixed while any handle lives: PR 387's rule that a name keeps its id exactly as long as a set
  holds it. A name is also a member of many sets at once. In the accumulator, an `acc` thread and
  a `seq` thread are created at every step, so in any order fixed at creation they alternate.
  Making `seq`'s ids contiguous would mean knowing, when a name is interned, every set it will
  later be merged into. Giving ids out afterwards would mean re-keying every set that holds the
  name.
- **Invariants.** None are affected, but nothing is gained in the case that matters. For disjoint
  merges it saves at most the log factor of §8.1's total.
- **Verdict.** Not an option. Today's interning order (completion order) already keeps the ids of
  a sequentially computed subtree contiguous, and that is why a chain is flat.

#### 8.2.2 Memoizing unions by the pair of set identities

- **Cost model.** A table keyed by the unordered pair of root addresses, direct-mapped (4,096
  slots in the prototype). A hit returns the earlier result in O(1).
- **Invariants.** The table must hold `Weak` references to the operands, or a freed root's address
  could be reused by a new set, and the memo would hand back the union of two other sets. That is
  a C1 violation (a lost cut) with no error. It holds the result weakly too, so it never keeps a
  set alive. Members are unchanged otherwise, so C1 to C6 hold.
- **Measured.** No change in any shape. A composite unions its children's sets once per
  computation, and its parent sees a new set, so the same pair almost never comes back. The one
  repeat (the crossed ladder's two sides) was already cheap. The accumulator's 428 µs came from
  one run and is above the 293 to 333 µs that 0.5.4 gave in the same session. A memo miss adds
  one lock and one hash per union, not per thread, so that gap was not investigated further.
- **Verdict.** No.

#### 8.2.3 Hash-consing set nodes

- **Cost model.** A weak, sharded table from `(item id, left address, right address)` to the
  node. Every node built consults it, and a node's `Drop` removes its own entry, the same pattern
  as the intern table. The treap's shape is a function of its members (§7.1), so with hash-consing
  equal sets are one tree, and equal subtrees are shared whoever built them.
- **Invariants.** Members are unchanged, so C1 to C6 hold. The table must hold nodes weakly. A
  strong table would keep every set ever built alive: PR 387's lesson, applied to nodes instead of
  handles.
- **Measured.** It does not fix the accumulator, because no subtree of `seq:{k}` is equal to a
  subtree of `acc:{k-1}`: the accumulator's subtrees over the same range also hold its own ids.
  And every node built now pays a hash and a sharded lock. The linear shapes cost 2.3 times as
  much, the ladders 1.3 times, and a chain miss about 20% more.
- **Where it would help.** Where equal subtrees are built apart, that is, when the same names are
  inserted in two places. The kernel has one path that does this: piped provenance (§8.5).
- **Verdict.** No.

#### 8.2.4 A DAG of set references, flattened lazily

- **Cost model.** A union is a node over its two operands, O(1). Membership walks the DAG with a
  visited set. Flattening on demand costs the eager union, once per set.
- **Measured** (standalone, the accumulator's DAG over sorted leaves, one query for an absent
  id): 45 µs at 1,000 steps, 111 µs at 2,000, 194 µs at 4,000, and 594 µs at 8,000 per query.
  That is about what one eager union costs. But a union happens once, and membership is asked
  many times. A hit after a cut asks once per logged cut since the entry's sequence (§7.2), and
  the store's race check (C2) asks once per cut since the snapshot. So the cost moves from the
  merge to every check. If every stored set is eventually flattened, the composition is quadratic
  again.
- **Invariants.** C1 holds, since the members are the same. C2's cost grows with the DAG. C5's
  readout and the listeners must walk and deduplicate it. And the DAG holds every operand
  strongly: the accumulator's DAG keeps alive every `seq:{k}` the cache evicted, which the flat
  sets share and release.
- **Verdict.** No. It defers the cost and multiplies it.

#### 8.2.5 Containment witnesses (recommended)

The accumulator is cheap if the union knows what the receiver already holds. A witness keeps
that knowledge, which comes from how each set was made.

- **What.** The root of a set produced by a top-level `union` or insertion carries a small witness
  with two facts:
  - **parts**: up to six sets it is known to contain. These are its operands first, then what the
    operands' witnesses knew.
  - **bases**: up to six sets it is exactly a small delta over (at most sixteen threads), nearest
    first. The first basis is the set it was made from: for an insertion, the set it inserted
    into; for a union with a small operand, the larger operand, with the small operand's members
    as the delta. After it come that set's own bases, with the deltas added up while they stay
    small. A set read three steps late is still known as a delta over the one its reader saw.

  `union` asks the witnesses before it walks:
  - if one operand is known to contain the other, the answer is that operand;
  - if one operand is `basis ∪ delta` for some basis the other is known to contain, the answer is
    the other plus the delta.

  Otherwise it runs the join-based union as today and puts a witness on the result. In the
  accumulator, `seq:{k}`'s first basis is `seq:{k-1}`, which `acc:{k-1}` knows it contains, so
  the union is `acc:{k-1}` plus one thread. In the stride-3 accumulator it is the third basis.
- **Cost model.** A union compares under two hundred addresses before it does anything else
  (six parts and six bases on each side). A shortcut then costs the delta's insertions,
  O(|delta| log S), and a miss costs today's union. Each witnessed root carries one boxed witness
  and two short vectors.
- **Soundness.** Each fact is true by construction, because sets are immutable:
  - a union contains its operands and everything they contain;
  - an insertion is its basis plus what it inserted;
  - a set over a basis is also over that basis's own bases, with the deltas added up.

  A witness compares `Weak` references by address and never upgrades them. Holding the `Weak`
  keeps its allocation, so no other node can have that address, and the fact stays true after
  the set it names is dropped. Every result has exactly the members the walk would give it. The
  witness is never read for membership, iteration, the readout, the race check or the cut log, so
  C1 to C6 hold without any change to them. Because the shape is canonical (§7.1), a shortcut's
  result also has the same shape the walk would have built.
- **Handles stay weak outside the sets** (PR 387). The witness holds no `Weak` to a handle. The
  deltas hold strong handles only of the set's own members, which its nodes already hold, so no
  name is kept interned beyond the set that contains it.
- **Memory.** Each `Weak` pins its node's allocation (64 bytes) after the node dies, but not the
  node's contents, so dead parts do not chain. That is at most twelve allocations per witnessed
  root, plus up to 96 handle clones in the deltas. Peak memory for the benchmark at 16,000 was the
  same within noise (191 MB before, 196 MB with the first prototype); most of it is the joins'
  cache, which holds both chains whole.
- **Measured** (the prototype; the table above and §8.3):
  - The accumulators are flat: about 10 µs a request at every size, 68 times cheaper at 16,000,
    and the stride-3 one about 18 µs, 62 times cheaper. Building 16,000 steps takes 161 ms instead
    of 5.0 s, and the time is now linear.
  - The nested recursion of §8.3 is linear: 110 ms instead of 2.26 s at its largest size.
  - The cost of carrying witnesses: the ladders are 10 to 20% slower (about 0.7 µs), and a chain
    miss 5 to 10% (about 0.3 µs), for the box and the two vectors.
  - The disjoint merges are unchanged. There is nothing to know about them, and §8.1 bounds them.
- **Tests.** The prototype adds three unit tests:
  - a randomized test of 4,000 unions and insertions over a pool, checked against a `BTreeSet`
    oracle after every step, which also counts that the shortcuts fired;
  - a pin that every accumulator union after the first two is answered by a witness;
  - the same pin with the chain read three steps late.

  The whole `ikigai-core` suite passes on it: 1,292 tests, among them the oracle differential test
  and the race, sweep, accessor and eviction pins of `tests/thread_sets.rs`.
- **Where it misses.**
  - A set that grew by more than sixteen threads, or more than six steps, since the receiver
    last saw it.
  - A receiver that learned its members by a route its witnesses do not record.
  - A set rebuilt from names, which shares no address with anything (§8.5).

  In each of these the union walks, as it does today.

#### 8.2.6 Sets that point at their children's sets, and a cut that walks its cone

This option removes the union instead of shortening it.

- **What.** An answer's dependency set becomes a node with three parts:
  - the threads the answer adds itself: declared, its target name, misses, failures and piped
    provenance;
  - strong references to its children's dependency SETS, never to their cache entries;
  - a weak registration of itself with each child, as a parent.

  An index maps each thread to the nodes that hold it as their own. A cut of T walks up from
  those nodes and stamps every node in its cone with the cut's sequence, visiting each node once.
  An entry is valid iff its node's stamp is at most the entry's store sequence.
- **The edge points at the set, never at the entry.** That is what keeps the option clear of
  §3.B's eviction hole (C4). Evicting a child's entry drops only the entry: the child's set stays
  alive as long as any parent's set holds it, so a later cut of the child's threads still reaches
  the parent. An edge to the entry would lose that cut silently, and the parent would be served
  stale.
- **Cost model.**
  - Building a node is O(children). No shape has a linear merge, the disjoint one included.
  - A hit is O(1) after any number of cuts, including past the cut log's horizon.
  - A cut is O(cone): every node above the cut thread, each once.
  - Memory is O(edges), not the sum of closures.
- **Measured** in a standalone model of the accumulator, 1,000 to 16,000 steps:
  - building a node costs about 140 ns at every size;
  - a hit's check is one load, under 1 ns;
  - a cut of the newest answer visits one node;
  - a cut of the chain's first thread visits all 2N nodes, about 11 ns each: 25 µs at 1,000 steps
    and 368 µs at 16,000.

  The cut is paid for by the recomputation it causes: every node it stamps under a live entry is
  an answer that must be recomputed, and each recomputation costs at least an invocation (about
  1 µs, §1). Nodes in the cone with no live entry, such as an evicted child held by a stored
  parent, are bounded by what the live entries hold.
- **It holds, on four conditions.** With them C1 stays exact: stamps are per set, and so per
  entry, never per name, so there is none of §3.C's over-cut.
  1. **Registration is complete and ordered.** A node registers with each child before it reads
     the children's stamps, and a cut's stamping and a node's registration are ordered (one lock,
     or sequentially consistent atomics). Then either the cut's walk sees the new parent, or the
     parent's read sees the stamp. Without the order, a cut can walk a child's parents just before
     a new parent registers and stamp the child just after that parent read it, and the cut is
     lost.
  2. **Every thread an answer adds itself is in the index**: declared threads, the target name,
     the threads a miss or a cached failure carried, and piped provenance. That is §2's list, and
     a thread left out of the index is a lost cut. Provenance can point at the upstream's node
     when the upstream is a representation, which also fixes §8.5.
  3. **Stamps are per cache.** Sets are process-wide (§7.1) and shared by every kernel in the
     process, and one kernel's cuts must not invalidate another kernel's entries, which a single
     stamp would. So a node carries a stamp per cache that has walked it, or each cache keeps its
     own map from node to stamp: a lookup per hit instead of a load.
  4. **The race check (C2) reads stamps.** A node is built only after its children's stamps have
     been compared with the request's snapshot, and the store re-reads the node's own stamp, which
     any cut since the node was built has moved.
- **What it changes.**
  - It replaces "each entry knows its closure" (§4, reason 1) with "the registration is complete",
    the property §4 declined to rebuild. Here, though, registration happens once, when a node is
    built, and is never edited, which makes it easier to keep true than §3.C's index.
  - A cut is no longer O(1). A thread at the bottom of a deep composition costs its whole cone,
    under the cache lock: the cut-storm cost §3.C named.
  - The cut log, the last-cut table and the horizon of §7.2 stop deciding validity. §7.2 would be
    rewritten, not extended.
  - C5 gets cheaper, because the walk is the dependents and no scan of every entry is needed.
  - C6's accessors walk the DAG down, with deduplication, to name the closure. That is on demand,
    as today, but O(DAG) where today it is O(S).
- **The acceptance test is the oracle composition** of `tests/thread_sets.rs`: random
  compositions, eviction at a bound of six, and exact drops on every cut. This change makes it
  count the case this design must not lose, a cut that reaches a stored parent of an evicted
  child. It saw 11 such cuts over its 40 seeds, and it now fails if it sees none. Because 11 is
  thin, `a_stored_ancestor_of_evicted_descendants_is_still_cut` pins the case directly, two levels
  deep, for a child's own name and for a thread it declared. Both pass on 0.5.4 and on the
  prototype, so they are regression pins for any change to how a composite holds its children's
  threads.
- **Verdict.** It holds, and it is the strongest structure of the six:
  - it is the only option that removes every merge cost, the disjoint one included;
  - hits are O(1) after any number of cuts;
  - memory is proportional to edges.

  But it rewrites the cache's validity machinery, and it trades an O(1) cut for an O(cone) one.
  It is the option to take if any of these is measured:
  - witnesses miss in a real workload;
  - a workload's merges are disjoint at scale;
  - hit-after-cut cost or memory becomes the cost that matters.

### 8.3 Measured with the prototype

The same run as §8.1, on `spike/thread-set-witness-prototype`:

| size | disjoint, interleaved | disjoint, contiguous | ladder, one order | ladder, crossed | accumulator | accumulator, build | accumulator, stride 3 |
|-----:|----------------------:|---------------------:|------------------:|----------------:|------------:|-------------------:|---------------------:|
| 1,000 | 73.9 µs | 3.80 µs | 8.40 µs | 7.78 µs | 11.1 µs | 11 ms | 20.0 µs |
| 2,000 | 144 µs | 4.16 µs | 6.28 µs | 6.52 µs | 10.6 µs | 19 ms | 18.4 µs |
| 4,000 | 328 µs | 4.70 µs | 6.56 µs | 6.91 µs | 9.53 µs | 38 ms | 18.7 µs |
| 8,000 | 698 µs | 4.79 µs | 6.83 µs | 6.70 µs | 10.2 µs | 79 ms | 18.8 µs |
| 16,000 | 1.48 ms | 4.66 µs | 6.50 µs | 6.95 µs | 10.1 µs | 161 ms | 18.5 µs |

The nested two-level recursion (§8.1), computed cold with every answer stored. The first
prototype commit had only one basis per set, and it is the middle column:

| threads at the top | 0.5.4 | one basis | bases chain |
|---:|---:|---:|---:|
| 5,119 | 48.8 ms | 52.5 ms | 23.0 ms |
| 10,240 | 129 ms | 134 ms | 31.1 ms |
| 20,481 | 531 ms | 551 ms | 54.5 ms |
| 40,962 | 2.26 s | 2.33 s | 110 ms |

One basis is not enough there, because the second operand is two or three steps past the set the
first one knows. That is why the prototype keeps a short chain of bases.

`thread_chain` on the prototype, against 0.5.4 in the same session (stored miss, hit after a
cut): 4.18 µs and 0.58 µs against 3.87 µs and 0.58 µs at 8,000 levels. At 1,000 levels the
prototype's first rows ran warm (5.42 µs; an earlier run of the first commit gave 3.81 µs against
3.67 µs).

### 8.4 Recommendation

**Build containment witnesses with a chain of bases (§8.2.5)**, as one PR confined to
`thread_set.rs` and its tests. There is no public shape change and no migration. It carries the
benchmark's acceptance bar: the accumulators' per-request columns are flat, and the build column
grows linearly.

**Built** (ledger #4591, release 0.5.6). The prototype's two commits, made production code in
`thread_set.rs`: the limits are the named constants `PARTS`, `BASES` and `DELTA` (six, six and
sixteen), each with its reason, and the soundness and weak-handle invariants of §8.2.5 are stated
at the code that upholds them. The unit tests check every step of three seeded random runs of
4,000 unions and insertions against a `BTreeSet` oracle, and also check each result's canonical
shape and, by upgrading in the test only, every fact its witness states. They count both kinds of
shortcut. They also pin that every accumulator union after the first two is answered by a
witness at strides 1, 3 and six, and that a witness keeps no dead set's names interned. The oracle
composition and the race, sweep, accessor and eviction pins of `tests/thread_sets.rs` pass
unchanged.

Measured on the built code (`thread_fan_in`, one run, release, Apple silicon):

| size | disjoint, interleaved | disjoint, contiguous | ladder, one order | ladder, crossed | accumulator | accumulator, build | accumulator, stride 3 |
|-----:|----------------------:|---------------------:|------------------:|----------------:|------------:|-------------------:|---------------------:|
| 1,000 | 58.3 µs | 3.19 µs | 8.45 µs | 7.28 µs | 9.80 µs | 10 ms | 16.1 µs |
| 2,000 | 120 µs | 3.49 µs | 5.69 µs | 5.51 µs | 8.37 µs | 15 ms | 16.4 µs |
| 4,000 | 276 µs | 4.17 µs | 5.42 µs | 5.42 µs | 7.82 µs | 32 ms | 15.9 µs |
| 8,000 | 606 µs | 3.81 µs | 5.54 µs | 5.32 µs | 8.36 µs | 64 ms | 16.4 µs |
| 16,000 | 1.26 ms | 4.30 µs | 5.20 µs | 5.53 µs | 8.16 µs | 130 ms | 15.2 µs |

Against 0.5.5 in the same session (2,000 to 8,000; 0.5.5 has no witnesses): the accumulator was
58.7 to 269 µs a request and its build 63 to 967 ms, the stride-3 one 94.4 to 517 µs. The ladders
were 4.78 to 5.29 µs, so carrying witnesses costs them 5 to 19%, within the 10 to 20% §8.3
expected. `thread_chain` (stored miss, hit after a cut): 4.10 µs and 0.58 µs at 8,000 levels
against 3.94 µs and 0.61 µs, a 4% miss cost, under the 5 to 10% expected; 7.34 µs and 1.12 µs
at 1,000 levels against 8.13 µs and 1.32 µs, where the first rows run warm and the difference
is noise.

Keep the cone (§8.2.6) as the structural next step. It holds, removes every merge, and its
acceptance pins are in place with this change. It costs a rewrite of §7.2 and an O(cone) cut, so
take it when one of its three triggers (§8.2.6, verdict) is measured.

Leave the disjoint interleaved merge as it is: it already meets the lower bound for a flat set,
and §8.1 shows it cannot make a composition quadratic. Reject the other three options:

- contiguous ids cannot be arranged;
- a pair memo finds nothing to reuse;
- hash-consing costs every node and does not reach the accumulator.

One follow-up, not needed for the recommendation: piped provenance (§8.5).

**The trigger, measured** (ledger #4681, on main after 0.5.8). The bases reach six set
operations back, so a union whose basis is seven back walks. `examples/thread_basis_reach.rs`
measures it: an accumulator over a chain that has grown by `s` steps since it last read it,
for a chain whose steps add one thread (one operation a step) and one whose steps also declare
one (two operations a step), by the number N of the chain's threads it holds. One run, release,
Linux x86_64, each request also computing the chain's new steps:

| N | 6 operations back | 7 back | declaring, 6 back (3 steps) | declaring, 8 back (4 steps) |
|---:|---:|---:|---:|---:|
| 1,000 | 51.3 µs | 78.3 µs | 36.7 µs | 86.1 µs |
| 4,000 | 51.8 µs | 162 µs | 41.1 µs | 266 µs |
| 16,000 | 49.5 µs | 585 µs | 41.9 µs | 1.00 ms |

The six-back columns are flat; seven back grows linearly. The unit test
`a_set_read_one_operation_past_the_bases_walks` pins that no such union is witnessed. The rest of
the cone's baseline (a hit, a cut with and without a listener, heap per entry, a cut storm and
three host shapes) is `examples/thread_cone_baseline.rs`.

### 8.5 A related cost: piped provenance

A pipe stage receives its upstream's threads as names. `Provenance::threads` is a
`BTreeSet<Thread>`, a public shape (C6). The kernel re-interns them with `with_names` when it
folds them into the stage's answer (`issue_answer` and `answer_kernel_op` in `kernel.rs`), and a
cached failure's threads are rebuilt from names for its race check (`cache_failure` in
`kernel.rs`, `store_failure` in `cache.rs`). Each fold costs O(S log S) and builds a tree that shares
no node with the upstream's set. A pipeline whose stages each carry everything upstream is
therefore quadratic in its length, and no option above can see the overlap.

Hash-consing would make the rebuilt tree shared, but the insertions would still cost S log S. The
direct fix is for a `Provenance` built from a `Representation` to carry the representation's
`ThreadSet` privately, beside the public names, with the names materialized on demand, as
`threads()` already is. Not measured here; it deserves its own item and its own benchmark case.

### 8.6 Upgrade from older versions

Nothing is persisted: thread sets, witnesses and the intern table live in memory only, and the
cache starts empty in every process. The recommendation changes no public type, no wire form and
no stored state.
