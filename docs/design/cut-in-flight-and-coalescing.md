# Serving an answer cut in flight, and coalescing concurrent misses: design

**Status:** design spike, 2026-12-16, ledger #5040 (decided by Brian on 2026-12-16 in ledger
#5009). Nothing here changes behavior, and the published crate is unchanged. A build would be a
separate item, after Brian has read this. Revised 2026-12-17 after review: a composite always
inherits its sub-requests' dependency sets (§1.5), so a ledger-only narrowing cannot remove the
cliff on core 0.5.17.

**Anchor:** core 0.5.17 at `dbcf909`. All line numbers below are as of that commit.

**Words.** This note uses [docs/glossary.md](../glossary.md). A *golden thread* is declared,
a *dependency* is recorded by the kernel, and the *dependency set* holds both. A *cut* moves a
name to a new generation, and `seq` is the cut counter. An answer is *crossed* when a name in
its dependency set was cut, or had a change open, between its snapshot and its check
([validate-and-retry.md](validate-and-retry.md) §6).

**Why.** A large ledger's `next` takes about 5 s cold (ikigai-rs/ikigai-ledger PR 186,
`docs/next-profile.md` on that branch). Under writes that land more often than every 5 s, no
answer is ever stored, and N concurrent callers each pay 5 s.

---

## Summary

- **Both behaviors reproduce** (§1.4). They are as the item states, with one correction: the
  caller who asked is still *served* the answer that was cut in flight. It is only *not
  stored*.
- **Storing an answer cut in flight helps nobody new.** Every lookup that starts after the cut
  has a snapshot at or past the cut, so it must not be served that answer. The only callers who
  can be served it are ones already in flight when it is computed. So serving an answer cut in
  flight is only useful as part of coalescing, plus one improvement to validation at the top
  (§2.4). The 2026-12-02 decision stands: such an answer is returned and never stored.
- **Coalescing is worth building, as an opt-in.** It caps the computations for one key at one
  per *epoch of cuts that had arrivals*, instead of one per caller. A waiter is served the
  shared answer only if it arrived before the first cut on that answer's dependency set
  (§2.2). This one rule keeps read-your-writes for the writer and keeps the §6 guarantee.
- **Neither change removes the cliff.** Under steady writes on a name that `next` depends on,
  any answer is stale for a reader who arrives after the write. On core 0.5.17, every write to
  the ledger graph is such a write, a comment included: a composite's dependency set always
  contains every sub-request's set (§1.5), so `next` hangs from the graph's own thread whatever
  it declares. A ledger-only narrowing (for example, a golden thread for "the claimable set")
  therefore cannot remove the cut. It needs a core change, which ledger #5077 designs
  separately; this note does not. What remains in core is a freshness decision (serving bounded
  staleness on purpose), deferred in §6 with a trigger that does not depend on #5077.

---

## 1. Inventory

### 1.1 Where answers are looked up, computed, stored and declined

| What | Where | Behavior |
|---|---|---|
| The cut snapshot | `crates/ikigai-core/src/kernel.rs:6566` (`issue_answer`) | `taken = self.cache.snapshot()`: one atomic load of the cut counter, before anything is resolved. |
| The snapshot itself | `crates/ikigai-core/src/cache.rs:1820` (`ReprCache::snapshot`), `cache.rs:1536` (`CutSnapshot`) | `seq` as of now. |
| Lookup, including offers and leaf keys | `kernel.rs:4538`, `kernel.rs:4548` (`get_or_offer_after_leaf`, `get_or_offer`); `cache.rs:1881`, `cache.rs:1982` (`lookup`) | A hit is served, an expired entry with an origin validator is offered for revalidation, and anything else is a miss. |
| The cache key | `cache.rs:126` (`CacheKey`) | `(request id, capability fingerprint, scope fingerprint)`. The request id covers target, verb and arguments. Entries are also matched on the piped upstream (`incoming`) and on the leaf identity (`cache.rs:1999`–`2002`). |
| The store decision | `kernel.rs:7635`–`7757` | The expiry is checked first (`Always` is never stored, an `At` deadline already past is `Expired`), then a one-shot body (`kernel.rs:7658`), then the leaf store (`kernel.rs:7686`) or the chain store (`kernel.rs:7721`). A decline is recorded in `urn:kernel:uncached` (`kernel.rs:7745`–`7756`). |
| **The race check: `CutInFlight`** | `cache.rs:2426`–`2456` (`store_marked`, from `cache.rs:2388`) | A cut since `taken` on the answer's dependency set (`cut_since`, `cache.rs:3400`), a change open on it (`open_on`, `cache.rs:1762`), or, with the cone on, a stamp past `taken` (`cache.rs:2441`–`2452`) all decline with `Declined::CutInFlight`. |
| The leaf reload decline | `kernel.rs:7665`–`7712` | An answer computed across a reload of its instance is declined as `CutInFlight`. |
| Failures | `kernel.rs:4695` (`cache_failure`), `cache.rs:2545`–`2570` (`store_failure`) | A failure is stored only with a **stated** expiry, never for `Denied`, `NotFound`, `Unresolved`, `DepthExceeded`, `OverBudget`, `Timeout` or `GaveUp` (`kernel.rs:4720`–`4732`), and it is declined as `CutInFlight` by the same race check. |
| The cut log | `cache.rs:81` (`CUT_LOG = 4096`), `cache.rs:1577`–`1584`, `cache.rs:3155` (`record_cut`) | The most recent 4,096 cuts by sequence. A snapshot older than the horizon counts as cut. |
| Validation at the top (opt-in) | `kernel.rs:8029`–`8097` (`issue_validated`), `cache.rs:1749` (`crossed`) | With `with_cut_retries(n)`, the outermost cacheable request is rerun up to `n` times when crossed, and past that is returned marked (`Representation::crossed_cut`). |
| The cause text | `crates/ikigai-core/src/uncached.rs:122`, `uncached.rs:259` | `cut-in-flight`, or `cut-in-flight after N attempts`. |
| **Where a composite's dependency set is formed** | `kernel.rs:7352`–`7354`; `crates/ikigai-core/src/endpoint.rs:787`–`790`; `kernel.rs:7385` | The answer's set is its declared threads unioned with `invocation.dependency_threads()`, and each sub-request's answer is folded into that set as it returns. A cacheable read also hangs from its own canonical target. See §1.5. |
| In-flight misses (counting only) | `cache.rs:1597`, `cache.rs:1620`–`1670` (`Miss`, `InFlight`), `cache.rs:2043`–`2046`; `kernel.rs:4147` (`with_overlap_counting`) | Opt-in. The count of active miss computations per `CacheKey`, registered under the lookup's lock and removed by a drop guard, even on cancellation or a panic. It only **counts** (`CacheCounts::miss_overlapping`), and nobody waits. |

### 1.2 Behavior 1, confirmed and corrected

> *An answer whose dependency is cut while it is being computed is dropped.*

Confirmed for the **cache**: `store_marked` declines it (`cache.rs:2451`, `cache.rs:2455`), and
nothing else keeps it. Corrected for the **caller**: the caller that asked is served it
unchanged. On a kernel without `with_cut_retries`, the answer is returned unmarked, even when
it straddles the cut and mixes the two states (pinned by `tests/validate_and_retry.rs`). With
retries on, it is computed again, and past the bound it is returned marked. Under writes faster
than the computation, every read recomputes and the cache stays empty for that key.

### 1.3 Behavior 2, confirmed

> *Concurrent misses for the same key are not coalesced.*

Confirmed. The only thing in core that knows two misses overlap is the opt-in counter in §1.1.
It increments `miss_overlapping`, and both computations run. The in-crate test
`same_key_overlaps_and_hit_does_not` (`kernel.rs:17316`) holds two misses for one key pending
at the same time.

### 1.4 Reproduction

A scratch test, run at `dbcf909` with rustc 1.100.1 and not committed (the item asks for no
change to the crate):

```rust
// steady_cuts_mean_no_answer_is_ever_stored: urn:slow declares urn:data:ledger and, while
// it computes, the kernel cuts urn:data:ledger (a write landing in flight). Five reads.
//   runs=5 cache_len=0   (every caller served "next"; five computations; nothing stored)
//
// concurrent_misses_for_one_key_compute_once_each: four threads issue urn:slow at once; the
// endpoint holds until four invocations are in flight (or 2 s pass).
//   runs=4 cache_len=1   (four callers, four computations)
```

`cargo test -p ikigai-core --test zz_spike_5040_scratch -- --nocapture --test-threads=1`
reported `2 passed`. The existing pins `cargo test -p ikigai-core --test validate_and_retry`
(5 passed) and `cargo test -p ikigai-core --lib same_key_overlaps` (1 passed) agree.

### 1.5 The composition site decides the cliff

Three lines decide which writes cut a composite such as the ledger's `next`:

- `endpoint.rs:787`–`790`: when a sub-request returns, its answer's whole dependency set is
  unioned into the invoking composite's recorded set (`dep_threads`).
- `kernel.rs:7352`–`7354`: the composite's answer carries its own declared threads **unioned
  with** that recorded set. A composite can add names to its set, but it cannot leave out a
  sub-request's names.
- `kernel.rs:7385`: a cacheable `Source` or `Exists` answer also hangs from the thread named
  after its canonical target, the name a `Sink` or `Delete` through that target cuts
  automatically (a dependency, in the glossary's words).

So `next`, which reads the ledger graph through sub-requests, always has the graph's thread in
its dependency set, and every write to the graph cuts it. That includes a comment, which cannot
change what `next` returns. This is why the cliff happens. The ledger cannot narrow it by
changing what `next` declares: ledger #5038's worker replaced `next`'s declared threads with
one probe thread, and a comment still cut the cached answer. Narrowing needs a core change (a
composite stating that a thread it owns covers a named sub-request's threads). Ledger #5077
designs that change separately, and this note does not.

---

## 2. Serving an answer cut in flight

### 2.1 What "valid as of the state before the cut" can mean

Give each answer a **validity interval** `[lo, hi)` in cut sequences. The answer equals a
sequential evaluation of its request at every `seq` in the interval.

- `lo` is the computation's snapshot `S`.
- `hi` is the sequence of the first cut after `S` on a name in its dependency set (or
  infinity when there is none).

The interval is only honest when the answer is **consistent**: it was computed from one state,
not from a straddle. The kernel cannot see when an endpoint read its declared state. That is
why validation at the top retries every crossed answer (validate-and-retry.md §6). It can
still prove consistency in two cases:

1. **A leaf with no cut during its own run.** This is the same check as today, with the
   interval cut at the first later cut.
2. **A composite whose parts were all consistent at some common point.** Each sub-request has
   its own snapshot `S_i` and returns an interval `[lo_i, hi_i)`. The composite's own declared
   golden threads count as read anywhere in `[S, return]`. The composite is consistent when
   `max(lo_i, S) < min(hi_i, first cut on its own declared names after S)`, and its interval
   is that intersection. This covers the case that matters for a slow `next`: it reads its
   inputs, then spends seconds computing, and the write lands during that computation.

A leaf that declares a golden thread and reads its state at one known point could widen case 1
with an **endpoint-declared read point**. That is deferred (D4).

The upper bound `hi` is the first cut on **any** name in the dependency set, declared or
recorded, not only on names the endpoint declared. For `next` on core 0.5.17, that set includes
the ledger graph's thread (§1.5). So under write load made only of comments, the interval ends
at every comment, even though no comment changes `next`'s answer. Waiters that arrive after
the comment are released (§2.2), and each recomputes. What B1 still buys in that case is
sharing among callers that arrive **between** two writes: all callers that arrive within one
write gap share one computation, instead of one computation each. When writes are farther apart
than the computation, that is nearly every caller. When they are closer, it is about one
computation per write gap that had arrivals (§4.2).

Intervals are computed only on the crossed path. When nothing was cut, the answer is valid
from `S` with no upper bound, which is today's fast path at the same cost. When something was
cut, it costs one walk of the cut log from `S`, which is at most `CUT_LOG` entries, the same
walk `cut_since` already makes.

### 2.2 Who may be served it

A caller whose request **arrived** at sequence `a` may be served an answer with interval
`[lo, hi)` exactly when `lo <= a < hi`, and no change was open on a name in its dependency
set at `a`. Its linearization point is then `a`: the answer is true at a moment inside the
caller's own request. A caller that arrived at or after `hi` is **never** served it. Because
`hi` is a cut, that caller asked after a write that the answer does not reflect.

The callers with `a < hi` are the computation's own caller (`a = lo`) and waiters that joined
it (§3). A lookup that starts later has `a >= seq_now >= hi`. So:

> **An answer cut in flight is never worth storing.** No future lookup can be served it. The
> 2026-12-02 rule (returned, never stored) stays, and the reason is now this one: a cache
> entry valid only before a cut that already happened can only serve callers that are still
> in flight, and those callers are served through coalescing, not through the cache.

### 2.3 Read-your-writes for the writer

- **A write through the kernel.** A `Sink` or `Delete` cuts its target before it returns to
  the writer. The writer's next read arrives at `a >= c`, where `c` is that cut, so it can
  never be served an answer whose `hi <= c`. Read-your-writes holds, including for a writer
  whose read would join an in-flight computation that started before its write.
- **A change made outside the kernel and cut afterward** (a watcher's `Kernel::cut`). The
  writer can read between its change and the cut. This window exists today (validate-and-retry
  pin 6: a plain hit between a change and its cut). Coalescing keeps it no wider than a hit:
  a join behaves like a hit on an entry that is not stored yet. A host that brackets with
  `Kernel::changing` closes it, because the open change makes the waiter ineligible (§2.2).

### 2.4 Which resources must opt out, and the default

The interval in §2.1 is honest only under validate-and-retry's premises P1 (declared reads) and
P2 (bracketed changes). Without P2, a composite can read part A before a change and part B
after the change but before its cut. Both parts then show `[S, c)`, so the intersection
"proves" a mixed answer consistent. That is today's unbracketed window, made into a positive
claim. So:

- **Default off.** Intervals are trusted only on a kernel built with `with_cut_retries`, the
  setting that brackets the kernel's own writes and binds. Without it, a crossed answer is
  served only to its own caller, exactly as today, and never to a waiter.
- **Opted out always:** one-shot bodies (they cannot be read twice); answers with
  `Expiry::Always`, including live-clock reads; mutating verbs; kernel faces under
  `urn:kernel:*` (several read live kernel state that is not cut, such as the uncached log or
  open changes); and anything carrying a piped upstream until D1.
- **Opt-out by declaration:** an endpoint whose reads are not all declared or bracketed (a
  host that only cuts after a change for that name) declares that its answers are not shared.
  This is the same flag coalescing uses (§3.6).

With retries on, a crossed but **consistent** answer can also pass validation at the top
unmarked and without a rerun, because it equals a sequential evaluation at `lo`. That is
validate-and-retry's §6 guarantee with the final attempt's snapshot at `lo`. Under steady
writes, this turns a retry storm on a slow composite into one computation per caller. It is
the only benefit of §2 that does not need coalescing.

---

## 3. Coalescing concurrent misses

### 3.1 The shape

There is one computation at a time per **coalescing key**, which is the `CacheKey`: request id
(target, verb, arguments), capability fingerprint and scope fingerprint. Coalescing applies only
to the chain-key path, and only to cacheable verbs (`Source`, `Exists`, `Meta`), with no piped
upstream, no revalidation offer and no leaf plan. Those three paths match on more than the key
(§1.1) and are deferred (D1).

The existing `in_flight: HashMap<CacheKey, usize>` (`cache.rs:1597`) becomes a map to a shared
slot `{ leader deadline, waiters: [(arrival seq, waker)], outcome }`. A miss under the lookup's
lock either becomes the **leader** (no slot yet) or **joins** as a waiter, recording `a =
seq_now`. When the leader finishes, it publishes the outcome and wakes the waiters. Each waiter
then applies §2.2, plus the depth admission a hit applies (`admit.admits(facts)`,
`cache.rs:2001`), and is either **served** or **released**. A released waiter computes on its
own, as today.

Core spawns nothing (`Cargo.toml`: the executor is chosen at the edge), so the computation runs
inside the leader's future. Everything below follows from that.

### 3.2 The capability fingerprint

The key holds the capability fingerprint, so two callers under different capabilities never
share a computation, even when their requests are byte-identical. This holds even after the
opt-in in [capability-independent-cache.md](capability-independent-cache.md). That opt-in
decides after admission that an answer does not vary by capability. Coalescing decides before
the computation, when that is not yet known, so it keys on the fingerprint without exception.
A wrong key here is a disclosure (§4.3), so the build's first test pins it (T2).

### 3.3 Time budgets

Each waiter's own deadline (`not_after`, `run.rs`) still binds. A waiter waits on "the
leader's outcome or my deadline, whichever comes first". When its deadline passes first, it
returns `Timeout` exactly as its own computation would have, and leaves the slot. Two rules
keep a waiter from losing time to a leader that cannot finish for it:

- **Join only a leader that can outlast you.** A waiter joins only when the leader's deadline
  is none, or is at or after its own. Otherwise it computes alone (counted as `released:
  budget`). A short-budget leader's `Timeout` is never shared anyway: it is not a cached
  failure (§1.1).
- **The request pool.** The leader's sub-requests draw on the leader's pool, which caps the
  sub-requests one run may make and is shared by its retries (ledger #4724). A leader that
  runs out returns `OverBudget`, which is not shared. Waiters are released, and each draws on
  its own pool.

An endpoint that varies its answer by its remaining budget (degrading under a tight
`not_after`) is already a cache hazard today. Coalescing makes it no worse given the join
rule, and the note on `Invocation::not_after` should say so in the build.

### 3.4 Cancellation

A leader whose future is dropped (its caller went away, or its deadline fired) abandons the
computation. The slot's drop guard, the same RAII shape as `InFlight` (`cache.rs:1647`), marks
the outcome `abandoned` and wakes the waiters. The first waiter to run becomes the new
leader, and the others stay joined to it. Work is lost, never shared half-done. A waiter
dropped while it waits only removes its own entry. A host-supplied spawner, so that an
abandoned computation can finish for its waiters, is deferred (D3).

### 3.5 Failures

- **A failure with a stated expiry** that `cache_failure` would store is shared with eligible
  waiters, by the same rule as an answer. It is exactly what a cached failure would serve them
  an instant later.
- **A failure with no stated expiry is never shared.** Every waiter is released, all at once,
  to compute in parallel, as it would today. Re-coalescing them behind a new leader would turn
  one failure into a serial chain of N failures, which is worse than today's latency. The rule
  costs a failing key its coalescing, and nothing else.
- `Denied`, `NotFound`, `Unresolved`, `DepthExceeded`, `OverBudget`, `Timeout` and `GaveUp`
  are never shared, because they are never cached (`kernel.rs:4720`–`4732`). Most also depend
  on the caller's own run.

### 3.6 Streams and other answers that cannot be shared

A one-shot body is read once, by the leader's caller, so waiters are released. A `Replay` body
and a buffer are shared through `Representation::share`, an `Arc` with no copy. A waiter on
the buffer face copies, as a hit does (`cache.rs:2012`). `Expiry::Always` answers are not
shared either: a waiter computing its own could see a different value. Whether an answer is
shareable is known only when it arrives, so the slot remembers a per-key **hint** (the last
outcome was one-shot, `Always`, or a failure with no expiry). The next miss on that key
computes alone instead of waiting for nothing. The hint is bounded like `evicted_keys`
(`cache.rs:1601`). An endpoint with per-invocation effects (metering, an audit of who read)
declares that it is not coalesced. Coalescing only lowers the number of invocations, so the
declaration exists for the endpoint's bookkeeping, not for the kernel's correctness.

### 3.7 Validation at the top, and nesting

A waiter served an inner answer during an outer computation keeps the outer validation sound.
Eligibility guarantees no cut on the inner answer's dependency set in `(lo, a]`, and `a` is at
or after the outer snapshot, so any later cut lands after the outer snapshot and the outer
check sees it. The inner answer's dependency set is inherited as usual.

---

## 4. Costs

### 4.1 Memory

| | Coalescing | Intervals (§2) |
|---|---|---|
| Per key in flight | One slot: the leader's deadline, a `Vec` of `(u64, Waker)` per waiter, and the outcome (an `Arc`'d body, so no copy). This replaces today's `usize` count. | Nothing. |
| Per answer | Nothing. | Two `u64`s (`lo`, `hi`) on the in-flight answer, which are not stored. |
| Standing | The hint map, bounded. | Nothing. The cut log is already kept. |

### 4.2 Latency

- **The first caller (the leader).** It pays one map insert under the lock the lookup already
  takes (the overlap counter pays this today when it is on), plus one lock and N wakes at
  completion. When something was cut, it also pays one cut-log walk shared by all waiters.
  That is microseconds against a computation of seconds. Its own answer is unchanged, except
  that with retries on, a consistent crossed answer is no longer rerun (§2.4), which makes it
  faster.
- **A waiter.** It waits at most the leader's remaining time instead of a full computation.
  **Worst case:** the leader's outcome cannot be shared (an unshared failure, a one-shot body,
  `Always`, or abandoned), or the waiter is ineligible. Then the waiter pays the wait plus its
  own computation, up to about twice today's latency. The hint and the deadline rule bound how
  often that happens, and the readout counts every release by its reason.
- **Under steady writes**, computations per key fall from N (callers) to at most the number of
  cut epochs that had arrivals during one computation, about `compute time / write interval`.
  For a 5 s `next` with a write every second, that is about 5 instead of N.

### 4.3 What a wrong answer would look like

| Fault | What a caller sees |
|---|---|
| Sharing across capability fingerprints | An answer computed under someone else's authority: a disclosure. It is the most severe fault, so T2 pins it first. |
| Sharing across arguments or scope | Another request's answer, silently. |
| Serving a waiter that arrived after the cut | A reader after a write sees the state before it. For the ledger: `next` hands out an item that was just claimed, so two workers claim it. |
| Trusting an interval without P2 | A mixed answer (part before a change, part after) served as consistent, to every waiter instead of to one caller. |
| Sharing a failure with no expiry | A transient error multiplied to every waiter, then remembered by the hint. |
| A lost wake or a guard that does not fire | Waiters hang until their deadlines. Without a deadline, they hang forever. This is why T8 runs in a child process. |
| Sharing a one-shot body | A waiter receives an empty or truncated stream. |

---

## 5. Tests a build would need

Each test is named for what it pins. T1 to T7 are in-process (`tests/coalescing.rs`, gated
schedules in the style of `tests/concurrency_cases.rs`). T8 is the child-process stress test.

| # | Test | Pins |
|---|---|---|
| T1 | `concurrent_misses_compute_once_and_all_are_served` | N callers, one invocation, N identical answers, `coalesced served = N-1`. The §1.4 scratch test with its assertion flipped. |
| T2 | `different_capability_fingerprints_never_share` | The same request under two capabilities gives two invocations. Also the same request under two scopes, and under two argument sets. |
| T3 | `a_waiter_that_arrived_after_a_cut_is_released` | Leader at `lo`; a cut on its dependency set; a waiter joins after; the waiter recomputes and sees the new state. Also the opposite case: a waiter that joined before the cut is served. Also the writer's own read after its `Sink` (read-your-writes). |
| T4 | `a_waiters_deadline_binds_and_a_short_leader_is_not_joined` | A waiter returns `Timeout` at its own deadline while the leader runs on. A long-budget caller does not join a short-budget leader. |
| T5 | `a_canceled_leader_hands_over` | Dropping the leader's future promotes a waiter, which completes. The guard fires during unwinding too. |
| T6 | `an_unshared_failure_releases_every_waiter_at_once` | No expiry, so N parallel computations, not a serial chain. Also: a failure with a stated expiry is shared, and `Timeout` and `OverBudget` are never shared. |
| T7 | `a_one_shot_answer_is_not_shared_and_the_hint_skips_the_wait` | Plus `Always` and live-clock answers, plus `urn:kernel:*`. |
| T8 | `coalescing_stress_in_a_child_process` | Below. |
| T9 | `a_consistent_crossed_composite_passes_the_top_unmarked` | With retries on: parts read, then a cut, then a long computation, gives no rerun. With retries off, a waiter is never served a crossed answer. |
| T10 | `a_composite_straddle_is_still_retried` | The `tests/validate_and_retry.rs` worlds keep their pins with coalescing on. |

**T8, the stress test.** It follows the pattern of `tests/nesting_stack.rs:126`: the parent
re-runs the current test binary with an environment variable set, and the child runs the load.
The parent owns a wall-clock limit, kills the child and fails when the child exceeds it, and
reads the child's summary line from stdout. A child process turns a hang (a lost wake, a guard
that never fires, a deadlock between the cache lock and a waker) into a failed test, never a
CI job that stalls. It also catches an abort from a panic inside a drop guard. The child runs:

- 64 reader threads on 4 keys, under 2 capabilities, with random deadlines, of which 10% are
  shorter than the computation;
- 1 writer thread that does `Sink`, then reads its own key, in a loop with random gaps;
- a random 5% of leader futures dropped mid-computation;
- an endpoint that embeds `(capability fingerprint, state version)` in its answer and fails
  with no expiry on 2% of calls.

It asserts:

1. every answer's capability matches its caller's (no cross-fingerprint sharing);
2. the writer's read after each write reflects at least that write;
3. no reader is served a version older than the latest write completed before it arrived;
4. invocations are no more than callers, and are fewer than callers by a stated margin when
   there are no writes;
5. every reader returns, either answered or with `Timeout` at its own deadline, within the
   limit;
6. after quiescence the slot map is empty, so no slot leaks.

It runs under `--release` in CI with a fixed seed printed on failure, and nightly with random
seeds.

---

## 6. Recommendation

**Build coalescing, opt-in, with the eligibility rule from the first commit. Add intervals
second, and only behind `with_cut_retries`. Never store an answer cut in flight. Do not count
on the ledger to remove the cliff by itself: on core 0.5.17 it cannot (§1.5).**

What B1 and B2 do for the cliff depends on ledger #5077:

- **Without #5077 (core as it is today).** Every write to the ledger graph cuts `next`,
  comments included. B1 cuts computations from one per caller to about one per write gap that
  had arrivals (§2.1, §4.2). B2 stops a slow composite's retry storm under validation at the
  top. Neither makes a stored answer outlive a write, so under writes more frequent than the
  computation, `next` p50 stays near the computation time. After B4 measures that, the
  remaining choice in core is D2 (bounded staleness on purpose).
- **With #5077 (a composite can state that a thread it owns covers a sub-request's threads).**
  The ledger could hang `next` from "the claimable set" and stop cutting it on comments. Then
  only writes that can change `next` end its intervals. B1 and B2 remain useful for the writes
  that do, and for concurrent cold misses. D2 may then never be needed. This note does not
  design #5077 and does not depend on it: B1 to B4 are correct and useful either way.

### Build items

| # | Item | Depends on |
|---|---|---|
| B1 | `Kernel::with_coalescing(true)`: replace the `in_flight` count with shared slots on the chain-key path (§3.1 to §3.6). Eligibility per §2.2 using only the cheap case (served when no cut at all on the dependency set since `lo`). Add counters to `CacheCounts` and lines to the `urn:kernel:cache` readout (`coalesced served`, and `released` by reason: cut, budget, failure, one-shot, abandoned). Add a trace note on a served waiter. Tests T1 to T8. | none |
| B2 | Validity intervals on the crossed path (§2.1). Serve eligible waiters from them, and let validation at the top accept a consistent crossed answer (§2.4), only on kernels with `with_cut_retries`. Tests T9 and T10. | B1 for waiters; the top check stands alone |
| B3 | An endpoint declaration "not coalesced" (§2.4, §3.6), and the note on `Invocation::not_after` (§3.3). | B1 |
| B4 | Measure with ledger's `next` profile: `next` with N = 1, 8, 32 concurrent callers and a write every 1 s and 10 s, before and after B1 and B2. Run the writes twice: as writes that can change `next` (claims) and as comments only, because on core 0.5.17 both cut `next` (§1.5). Record p50 and computations per caller in this note. This is the baseline D2's trigger reads. | B1, B2 |

### Deferrals

Each deferral has a trigger someone can observe and a date to check it by, even if the
trigger has not fired.

| # | Deferred | Trigger | Check by |
|---|---|---|---|
| D1 | Coalescing on leaf keys, revalidation offers and piped upstreams | `urn:kernel:cache` on a host running B1 shows overlapping misses (`miss_overlapping`) that B1 did not coalesce above 10% of all misses | 2027-02-15 |
| D2 | Serving bounded staleness on purpose (a resource that declares "an answer up to X old is fine", served while a fresh one computes) | B4's measurement with B1 and B2 on shows ledger's `next` p50 above 1 s under a write every 1 s (comments only or claims). If ledger #5077 has landed and the ledger uses it by then, measure again with it, and the trigger holds only if p50 is still above 1 s. | 2027-03-01 |
| D3 | A host-supplied spawner, so that an abandoned leader's computation finishes for its waiters | The `released: abandoned` count is above 1% of coalesced waits on any host | 2027-03-01 |
| D4 | An endpoint-declared read point, for a leaf that reads one consistent snapshot of its state (§2.1) | After B2, `urn:kernel:uncached` shows `cut-in-flight` mostly on leaves, not composites | 2027-02-15 |
| D5 | Coalescing on by default | Two releases with B1 shipped, T8 green in nightly with no failure, and one host running it in production | 2027-04-01 |

**For the ledger** (outside core, noted only): the cliff happens because every write to the
ledger graph cuts `next`, including writes that cannot change its answer, such as a comment. A
narrower golden thread such as "the claimable set" would help only if `next`'s answer stopped
hanging from the graph's own thread. On core 0.5.17 the ledger cannot do that alone, because a
composite always inherits its sub-requests' dependency sets (§1.5). That takes a core change,
which ledger #5077 designs. Until it lands, B4's comments-only run shows how much of the cliff
is due to writes that cannot change `next`, which tells #5077 what it is worth.
