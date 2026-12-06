# Bounding how long a cone cut holds the cache lock — design (ledger #4718)

Status: design, with a prototype behind `Kernel::with_cone_validity` (default still OFF).
Reads with `docs/design/golden-thread-cost.md` §8.2.6 (the cone, ledger #4681, PRs 405 to 407)
and `docs/design/validate-and-retry.md` §6 (the open marker, ledger #4696).

## 0. The claim, and what this note recommends

PR 407 measured that with the cone on, a cut walks its whole cone while holding the cache lock,
and every hit takes that lock. Readers whose entries do not hang from the cut thread saw p99
1.37 ms and max 8.27 ms during a 1,000-cut storm of a 1,000-level chain's leaf (switch off: p99
10.91 µs).

**Recommendation: walk outside the cache lock, over atomic stamps, behind a completed-walk
frontier.** The cache lock is held to number and log the cut: O(1), independent of cone size.
The walk stamps each set with an atomic max. A request snapshots, and an entry is stored valid
at, the **frontier**: the highest cut number below every walk still open. A hit is one atomic
load of its set's stamp. The prototype in this PR measures it (§6): the storm's readers' p99 is
10.83 µs, within noise of the switch off.

Two refinements of the brief's rule came out of the proof (§3), and both are needed:

1. The frontier is the highest number **below every open walk**, not "the highest finished". With
   out-of-order finishes, a finished 6 behind an open 5 must not be a snapshot: a request
   snapshotting 6 would not see cut 5 in the log (`seq > taken`) and would not see its stamp
   either.
2. With `fetch_max` stamps, a walk that finds a set already stamped by a **later** cut must still
   descend from it. The later walk may not have reached the parents yet, and the frontier can
   pass the earlier cut first. Skipping is right only when the stamp equals this cut's own number.

## 1. What the lock bought

Condition 1 (a set born while a cut is in progress can never miss that cut) holds today because
the cut walk, the set's registration with its children, and the born-stamp read all happen under
one lock. Reduced to its two actions:

- **Builder**: register with each child's parent list, then read the children's stamps.
- **Walker**: stamp a set, then read its parent list.

Whichever takes a child's parent-list mutex first decides it. If the builder is first, the walker
finds the new parent. If the walker is first, the stamp it wrote is released by that mutex and
the builder reads it. **Condition 1 needs only that mutex pair and the order stamp-then-parents;
it does not need the cache lock.** What the cache lock gave beyond that was a second, accidental
property: no hit and no store could observe a half-walked cone. That is the property to replace.

## 2. What must be atomic, and what need not be

A cut is a change and a walk. The brief's reading, which this note confirms: the pair must be
atomic with respect to **validation** (the store's race check), not with respect to hits. A hit
during the walk is a hit before the change, the same as a hit between a `DynamicSpace` swap and
its cut, or between a write and its cut. `validate-and-retry.md` §6 closes that window with an
open marker, and nothing here widens it. (Today the window already exists, from the change to the
cut. This design extends it from the cut's numbering to the walk's end, which is O(cone) and
measured below.)

So the walk may take as long as it needs, provided validation behaves as if it had finished. Three
rules do that:

- **R1, snapshot from the frontier.** `snapshot()` is `frontier`, an atomic: the highest N such
  that every cut numbered up to N has finished its walk.
- **R2, log when numbered.** `record_cut` (log, last-cut table, number) stays under the cache
  lock and unchanged. A cut is in the log from the moment it is numbered, so a request whose
  snapshot is below it is declined by name, whatever the walk has reached.
- **R3, stamp with an atomic max,** and an entry is stored valid at the frontier (not the highest
  number issued), at the store and when a hit refreshes `valid_at`. An entry stored while walk N
  is open is valid at ≤ N−1, so a stamp N that lands later reads as cut.

## 3. The invariants, with proof sketches (for the recommended design)

Notation: walk(n) is cut n's walk. `F` is the frontier. A set's stamp only rises.

**I0, the frontier is sound.** `F = min(open) − 1`, or the highest number issued when none is
open, raised with `fetch_max` under the lock that guards `open`. So `F ≥ n` implies walk(m) has
finished for every `m ≤ n`. (Why not "highest finished": §0.)

**Condition 1, no set born during a cut misses it.** Take a set P built over child C while cut n
walks. The builder registers with C, then reads C's stamp (§1). Case (a): the walker reached C
before the registration. Then P read C's stamp ≥ n, and `admit_stamped` gives P that stamp at
birth. Case (b): the walker reaches C after the registration. Then it reads C's parent list
after, finds P, and stamps P with n. Either way P's stamp is ≥ n by the time walk(n) finishes.
The prototype's `concurrent_walks_and_builders_never_lose_a_cut` and the existing
`a_cut_racing_registration_is_never_lost` check this under real threads.

**Conditions 2 and 3.** Unchanged. Declared threads are indexed at admission (condition 2). Stamps
now live in the set, and a set has exactly one owner cache (`owner`; a foreign set is flattened
into an owned one by `ReprCache::cone_set`), so a set's single stamp is its cache's stamp. The
test `stamps_are_per_cache` changed to build the second cache's copy that way, as the kernel
does.

**The store's race check.** A request computes against `taken = F` at its start. At the store,
under the cache lock:
- a cut `m > taken` is in the log (R2), so a request that depends on its thread is declined by
  name, finished or not: the check the cache runs today, unchanged;
- a set born during an open walk is stamped stale, and the log catches the request that built it.
  This is the "created during a walk, above a child the walk has not reached" case. Its stamp at
  birth is stale (0), the store is declined by R1 and R2, and when walk(m) finishes the set is
  stamped m. Tests: `a_set_built_during_an_open_walk_is_declined_and_then_stamped` (cache) and
  `a_set_born_during_a_walk_is_stamped_when_the_walk_finishes` (cone).

**A hit never serves an answer a completed cut invalidated.** Let cut m be complete: walk(m) has
finished. An entry stored at `valid_at` and hanging from m's thread is in m's cone. Then either it
was stored before numbering (`valid_at < m`, and the walk stamps its set ≥ m: invalid), or after.
If after, its computation's `taken` was < m or ≥ m. `taken ≥ m` means walk(m) had finished before
the computation began, so nothing it read predates the cut. `taken < m` is declined (R2). The
frontier rule matters in one place: the entry's `valid_at` must not exceed any open walk's number,
or a stamp landing later (m ≤ valid_at) would read as clean. R3 forbids that.

**Descent through a later stamp.** Suppose walk(5) finds X stamped 6 (walk(6) is open, past X
already or not). If walk(5) stopped there, the parents of X would carry no 5 until walk(6) got
to them, but `F` could reach 5 first: an entry stored at 5 on such a parent would be wrongly
clean. So walk(5) descends from X (once per walk, remembered in a local set). Cost: a walk that
overlaps a later cut over the same cone pays for it twice, and no more.

## 4. The candidates

| | Cache lock hold per cut | Hit path | Memory | Sound? |
|---|---|---|---|---|
| **A. Walk outside the cache lock, atomic stamps, frontier** (recommended) | O(1): number, log | one atomic load, no cone lock | **−** the stamp hash table (a stamp is 8 B in the set) | yes, with R1 to R3 |
| **B. Stamp lazily on read** | O(1): record (thread, seq) | O(depth of own set's cone) when a cut is recorded, memoized | + a memo per set | only if every read checks to the leaves |
| **C. Chunked walk** | O(k) sets per chunk | unchanged (hash lookup under the lock) | unchanged, + the walk's saved stack | yes, same rules |

### A. Walk outside the cache lock

The recommendation (§0, §3). Lock structure: the cache lock for numbering and logging; the cone's
**index** mutex for one `HashMap` row (copying one thread's holders: O(holders), not O(cone));
one parent-list mutex per node, one node at a time. No lock is held across the walk. Stamps are
`AtomicU64`s in the set, so no hit takes a cone lock. The **worst hold is O(holders of the cut
thread)** on the index mutex only, and it blocks `admit` and other cuts' root collection, never a
hit. If one thread has very many holders, the copy could go in chunks (§C, applied to the index
only). Not needed at the measured shapes.

A cut's caller still pays O(cone) in wall time (1,000 levels: 16 µs; the storm took 58 ms for
1,000 such cuts). That latency belongs to the writer, no longer to every reader.

### B. Stamp lazily on read

A cut records only `(thread, seq)`; a hit proves no recorded cut reaches its set by walking down
its own children until it can show every cut since `valid_at` misses. The proof needs the flat
closure of the set (is the thread in it?), which is what the cone replaced. Memoizing
("checked clean through cut c") is invalidated by any later cut, so in a storm every hit redoes
the walk: **the 1,000-level chain's top hit costs a 1,000-set descent per cut**, which is the
same O(cone) the lock hold had, moved onto the hit path and (with the cache lock held for the
read) still under the lock. It is sound only when each read checks to the leaves, which puts
the flat walk back on hits. **Rejected.** Deep chains are its worst case, exactly the case the
cone exists for.

### C. Chunked walk

Release and retake the cache lock every k sets, keeping the stack in a walk object. Condition 1
survives the gaps under the same rules as A (the frontier, not the lock, is what validation
reads), and the argument of §3 is unchanged. It bounds the hold at O(k) and no better, adds a
lock handoff per chunk, keeps the stamp table in the locked state, and leaves hits paying a hash
lookup. It is strictly more machinery than A for a weaker bound. **Kept as the fallback** if A's
index copy proves too long for some host's thread with enormous fan-in.

## 5. Relation to the open marker (`validate-and-retry.md` §6)

**One mechanism, in two phases, designed to share one.** The marker's open runs from the start of
a change to its cut: [change, numbering). The frontier's open runs from numbering to the walk's
end: [numbering, walk end). A change is open from the first moment until the second ends, so the
natural shape is one per-change bracket that **closes when the walk finishes, not when the cut is
numbered**:

- `Kernel::changing(thread)` / the write and `DynamicSpace::bind` brackets open the thread (the
  marker, a per-thread count with one global atomic as the fast path);
- `cut` numbers the cut (R2), and the marker stays open;
- the walk finishes, `close_cut` moves the frontier, and the marker closes with it.

That makes the retry's "decline while a change is open on a thread the answer carries" cover the
walk's window with the same check, and a request needs no second look at the frontier: an answer
that carries a thread whose bracket is open is declined or retried, and one that does not is
unaffected by any open walk (it hangs from no cut thread that is still being walked, by the
check's own definition).

**What this note does not settle.** The marker's check is "a thread the answer carries": it reads
the answer's flat thread set. When the flat `ThreadSet` union is removed (the step after this),
that read goes away, and the marker's check has to be redone against the cone: the options are a
wait for `F ≥` the highest open number at the store (outside the cache lock; a miss-path cost,
bounded by one walk), or a decline while any walk numbered above `taken` is open. The first is
precise, and sits in the store, not the hit. The implementation item must choose. Until then the
prototype keeps today's log check, which does the declining.

## 6. Measurements (the prototype, `thread_cone_baseline`, release, one run each)

Machine and run differ from PR 407's (its numbers are quoted, not re-run: PR 407's checkout was
not rebuilt here). The switch-OFF column of this run is given as the calibration: it is the
unchanged path.

### Cut storm (1,000 cuts of a 1,000-level chain's leaf, four readers on an entry that does not hang from it)

| | p50 | p99 | max | storm took |
|---|---:|---:|---:|---:|
| PR 407, off, storm | 2.15 µs | 10.91 µs | 149.65 µs | 0.75 ms |
| PR 407, **on, storm** | 1.70 µs | **1.37 ms** | **8.27 ms** | 51.46 ms |
| this run, off, quiet / during storm | 1.71 / 1.92 µs | 9.71 / 11.92 µs | 22.79 / 27.83 µs | – / 1.99 ms |
| **this PR, on, quiet** | 1.79 µs | 9.58 µs | 21.12 µs | – |
| **this PR, on, storm** | 2.04 µs | **10.83 µs** | **25.17 µs** | 58.48 ms |

The readers' p99 during the storm falls from 1.37 ms to 10.83 µs, from 8.27 ms max to 25.17 µs.
The storm itself takes about as long (58 ms against 51 ms): the cuts still walk the cone, on the
cutters' own thread, and now concurrently with the readers.

### Cut latency by cone size (chain depth), switch on, no listener

| Cone size (sets stamped) | PR 407 off | PR 407 on | **this PR on** |
|---:|---:|---:|---:|
| 11 | 0.23 µs | 0.81 µs | 0.47 µs |
| 101 | 0.22 µs | 4.96 µs | 1.76 µs |
| 1,001 | 0.24 µs | 46.25 µs | 16.46 µs |
| 4,001 | 0.23 µs | 197.71 µs | 64.23 µs |

The walk is still linear, and about 3 times cheaper: the stamps are an atomic in the set, where
they were a `HashMap` insert per set. The cost that matters for the lock is gone, since it no
longer holds it.

For fixed and per-entry cut costs at shallow depths, see the
[refill-before-cut measurements](cut-cost.md).

### Spreadsheet edit (40 × 26 grid, cut of one cell)

| | cut | read after the cut |
|---|---:|---:|
| off (this run) | 0.31 µs | 1.39 ms |
| PR 407, on | 24.37 µs | – |
| **this PR, on** | **6.33 µs** | 1.53 ms |

### Hit, memory

Hit at the top of a chain, switch on: 0.56 to 0.61 µs at every depth (this run's off column:
0.81 to 1.38 µs; the cone's hit is one comparison, the flat check walks the log). The stamp table
is gone, so the per-set stamp is 8 B in the set; heap per resident entry for the chain at depth
1,000 is 2,708 B (off: 2,228 B), host shapes 2,357 / 4,587 / 2,626 B (off: 1,769 / 4,094 / 1,978 B).
Those rows were read before any cut, as in PR 407, so they do not include stamps either way.

## 7. What the prototype is, and is not

**In the PR** (`cone.rs`, `cache.rs`; the switch's default stays off, the flat union and the old
path stay):

- the stamp in the set (atomic), no stamp table and no per-stamp prune;
- `open_cut` / `walk` / `close_cut` and the frontier; `Cone::cut` and `cut_to` are the three in
  sequence;
- `ReprCache::cut` and `cut_with` number and log under the cache lock and walk after releasing
  it (`cut_with`'s listeners still observe under the lock, in sequence order);
- `valid_at` is the frontier at the store and at a hit's refresh (`valid_point`);
- tests: the frontier, descent through a later stamp, born-during-a-walk (cone and cache level),
  and a concurrent builder/walker race.

**Not in the PR, for the implementation item:**

- **Under the shadow the walk stays inside the lock.** The shadow compares stamps with the flat
  path right after each cut, which needs a finished walk. So `IKIGAI_CONE_SHADOW=1` exercises the
  atomic stamps and the frontier arithmetic with 0 disagreements, but not the out-of-lock path
  racing real traffic: the dedicated tests above do, and the unit test for the born-during-a-walk
  case holds the walk open by hand. A shadow that compares after the frontier passes (and
  tolerates later cuts) is the first thing to build.
- The store's decline of a set born in an open walk is done by the log check, which stays. The
  cone-only form (§5) is not built.
- **A walker that panics or is dropped must close its cut** (an RAII guard); a stuck frontier
  does not make the cache unsound (entries just read as cut: `valid_at` stays low) but it makes
  it useless.
- A cut that returns can still see a frontier below its own number if an earlier cut's walk is
  open. A request starting then may be declined once, conservatively. Safe, not free.

## 8. Test results

- `cargo test -p ikigai-core`: 1,333 passed, 0 failed.
- `IKIGAI_CONE_SHADOW=1 cargo test -p ikigai-core --features cone-shadow-env`: 1,333 passed,
  0 failed, 0 disagreements.
