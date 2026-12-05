# Validate at the top, and retry when a cut landed mid-computation — design

**Status:** design spike, 2026-12-02, ledger #4696. Nothing here changes behavior. Implementation
is a second item, after Brian has read this. What the kernel does today is pinned by
`crates/ikigai-core/tests/validate_and_retry.rs`. The measurements are
`crates/ikigai-core/examples/thread_cone_baseline.rs` (its new last table) and
`crates/ikigai-core/examples/retry_storm.rs`.

**Decided (Brian, 2026-12-02):** an answer computed across a change it depends on is returned,
never stored. That stays. The direction is to validate and retry at the top. A per-request
snapshot of the arrangement was rejected: writes mix answers the same way and a snapshot would
not cover them, removed doors would keep serving in-flight work, and it adds per-request state
to every resolve through a live space.

**Anchor:** core 0.5.8 at `668c5e9`. `crates/ikigai-core/src/kernel.rs`: `issue_answer`, the
snapshot (line 5094), the store (line 5935) and the write's cut (line 6002). `cache.rs`:
`ReprCache::snapshot` (1385), `store_outcome` and its race check (1669, 1693), `store_failure`
(1768), `cut_since` (2275). `dynamic.rs`: `DynamicSpace::bind` (865). Line numbers are as of
that commit.

---

## 0. The claim, reproduced

A request does not see a fixed arrangement or a fixed world. The kernel detects a straddle
exactly where the item says it does, and returns the mixed answer anyway. Five tests in
`tests/validate_and_retry.rs` pin this:

| Test | What it shows |
|---|---|
| `a_composite_straddling_a_bind_returns_a_mixed_answer_that_is_not_stored` | `urn:page` reads `x`, then a `DynamicSpace` swap rebinds `x` and `y` from door `old` to door `new`, then it reads `y`. The answer is `old + new`, which neither arrangement produces. The store says `cut-in-flight` and does not keep it. The next request answers `new + new` and is stored. |
| `a_composite_straddling_a_write_returns_a_mixed_answer_that_is_not_stored` | It reads a cell, then a `Sink` to the cell lands, then it reads a mirror of the cell. The answer is `1 + 2`, where any sequential run gives `1 + 1` or `2 + 2`. The store says `cut-in-flight`. |
| `a_nested_straddle_is_declined_at_every_level_up_to_the_top` | The straddling composite is nested under `urn:outer`. Both stores decline, because the outer answer inherits the inner answer's threads. |
| `an_uncacheable_composite_straddling_a_bind_is_not_validated_at_all` | The same straddle, with an answer declared volatile. It never reaches the store, so no check runs. The only reason given is `declared`. |
| `a_reader_entirely_inside_a_write_sees_half_of_it_and_passes_the_check` | A `Sink` sets `a`, then a reader runs, then the `Sink` sets `b`. The reader answers `2 + 1`, half of the write, and the store **keeps** it, because the write's cut lands only after its endpoint returns. The cut then evicts it, so the cache stays right. But validation alone would hand this answer back unmarked. See §6. |

So the detection is exact for a cut that lands inside the request's window, and blind to a
change whose cut lands after the request's check. §6 shows how to close that gap.

## 1. Where the retry sits

**Only the outermost request retries.** A nested composite never retries, because the outer
request would retry anyway, and its answer inherits every thread the nested answer carries.
The nested test above shows that the top sees every cut that anything below it saw.

**Outermost** means a call through one of the kernel's own public entry points: `issue`,
`issue_in`, `issue_traced`, `issue_with_context`, `issue_with`, `issue_with_incoming` and their
body faces (the `self.issue_answer(` calls at lines 4258 through 4802). Each passes
`IssueCtx::top()` (`kernel.rs` line 2030), or its own parent-free context. Requests an endpoint
issues reach `issue_answer` through the `Issuer` impl (lines 7998 to 8196), with a parent span
and a depth. They are never retried. That includes the impl's own `issue` and
`issue_with_parent`, which have no parent and no depth: they are the seam for an external
`Issuer` wrapper, which may itself sit inside an endpoint. The rule is the entry point, not
the context's fields.

A host that issues through a `Kernel` handle from inside an endpoint makes a top-level request.
That is a separate request and gets its own retry, which is correct.

**The seam.**

1. `issue_answer` gains one out-parameter on `IssueCtx`, beside `failed`: `crossed: Option<&mut
   Crossed>`. Only the top passes `Some`. `Crossed` records whether the answer was computed
   across a cut, and whether a retry is permitted (§2).
2. **Setting it.** `crossed` is set where the kernel already learns the answer crossed a cut:
   - the `Err(Declined::CutInFlight)` arm of `store_outcome`, line 5956, which sets
     `why.declined` today;
   - the same decline from `store_failure`, which `failed_dependencies` currently swallows with
     `.ok()?` (line 3734);
   - the new check for answers that never reach the store (§5).

   None of these needs a second lock or a second walk of the cut log, except §5's check.
3. **The loop.** A private `issue_validated` wraps `issue_answer` and replaces the call in
   each public entry point. When retry is off it is the single call it replaces. When retry is
   on, it clones the `Request` first (a retry needs it, and `issue_answer` consumes it), then
   loops: issue, read `crossed`, and either return or issue again. Each attempt takes a fresh
   snapshot, because `issue_answer` takes one first thing (line 5094).
4. **What the retries share.** Every attempt shares the run (`IssueCtx::run`): its deadline,
   its retry pool and its byte pool. A retry does not get a new deadline, so the run's budget
   still bounds the whole request. Every attempt shares the trace, so each attempt shows as its
   own top-level event, with the attempt count in its note (§3).
5. **The kernel's own operations are excluded.** `issue_kernel` (the `urn:kernel:*` path, line
   5029) reads the kernel's own state, not resources. It is never retried.

## 2. Which verbs

The verbs are **Source, Exists and Meta**, which are `Verb::is_cacheable`. A request with any
other verb is never retried. **Sink and Delete are never retried.** A request whose answer
crossed a cut is returned marked (§3).

**A Source whose endpoint has side effects** says so through the declaration that already
exists for this purpose: `ActionSpec::resend_unsafe` on its `Source` action, read through
`Description::may_resend(Verb::Source, given)` (`describe.rs` line 2048). That is the single
definition of "safe to re-issue" (ledger #1546, decision 9; #4063), and `ikigai-throttle`'s
`Retry` already applies it. A second flag would compete with it.

**The default is retryable**, because `Verb::Source.is_idempotent()` is true. A Source that
writes and does not declare it is already wrong under every retrying overlay.

**The decision applies to the whole tree, not only the top endpoint.** A retry reruns the
whole computation, so a write anywhere in it repeats. `Crossed` carries a `resendable` bit,
propagated upward the way `unclean` is (`Recorded`, `endpoint.rs`). The bit is cleared when
any of these happens:

- a sub-request with a mutating verb (`Sink`, `Delete`) ran, whether it succeeded or failed;
- an invoked endpoint's Source action is not `may_resend`;
- the request carries an incoming provenance. A pipeline stage's upstream was computed by an
  earlier request. Retrying the stage takes a new snapshot after the cut, so it would pass the
  check with a stale upstream. Only the host can rerun the pipeline from its source.

**Cost.** Reading `may_resend` needs the endpoint's `Description`, and `describe()` builds one.
The kernel reads it only on misses and only when retry is on. It memoizes the bit per endpoint
`Arc`, cleared by `bindings_changed`, as the floor memo is. The read happens on the invocation
path, so its cost is to be measured in the implementation item. Whether to accept it there is
the one open choice for Brian in this section.

## 3. The bound, and the mark

**The setting.** `Kernel::with_cut_retries(n: u32)`, a builder like the other `with_*`
settings. `with_retry_budget` is taken, by the failure-retry pool (ledger #2238), so this
setting needs a name of its own. It has three states:

| Setting | Behavior |
|---|---|
| not called (the default) | **Today's behavior, byte for byte.** No retry and no mark. |
| `with_cut_retries(0)` | Validate and mark, never retry. For a host that wants to know, not wait. |
| `with_cut_retries(n)` | Up to `n` retries, then return the last answer marked. |

**Recommended n, when a host opts in: 2**, so at most three attempts. The reason, from
`retry_storm` (§7.2): a retry pays off only when a cut is rarer than the computation is long.

- Where cuts came at least about 2.5 times as far apart as the computation took, one retry
  removed every mark: 0 µs of work at 500 µs and 1 ms gaps, and 200 µs of work at 1 ms.
- Where cuts came 1.2 to 1.5 times the computation's length apart, two retries removed 57 to
  83 % of the marks (4.7 % to 2.0 %, and 3.5 % to 0.6 %). Eight retries removed them all.
- When cuts come faster than the computation runs, no bound helps. Every attempt in every row
  was declined, at 100.0 % marked, and each retry costs a full recomputation.

So a bound of 2 settles most of the middle regime, and caps a storm at three times the work.
Eight retries settle the rest of the middle regime, but cost nine times the work in a storm.
Brian decides the default. Until then the default stays off.

**The mark.** An answer that still crossed a cut when the bound ran out, or that could not be
retried (§2), is returned marked. A caller sees the mark three ways:

1. **A representation flag.** `Representation::crossed_cut() -> bool`. It is kernel-local and
   rides in `Facts`, beside the threads: not serialized, and not part of representation
   identity. A hit never carries it, because a stored answer passed the check.
2. **A header on the HTTP face.** That code lives in ikigai-http and is that repository's to
   build. The proposal is `Ikigai-Crossed-Cut: ?1`, an RFC 8941 structured boolean. A
   transport adds it only when the flag is set. The fact reaches the transport typed, through
   the answer wrapper `docs/design/response-metadata.md` recommends, not as a header core
   writes.
3. **The reason `urn:kernel:uncached` gives.** The kind stays `cut-in-flight` (`REASON_KINDS`
   is unchanged, so constraint totals keep counting it). The text gains the attempts, as
   `expired` already carries its deadline: `cut-in-flight after 3 attempts`. One record is kept
   per request, for its final attempt, so a storm does not flush the 64-entry log. Earlier
   attempts are counted in the constraint totals as a new `retried` count, not logged.

An answer that a retry settles is stored like any other, with nothing to say.

## 4. Interaction with B1: answers that caught a depth refusal

An answer that caught a `DepthExceeded` is not clean. It is never stored, because a caught
failure without a stated expiry makes the answer uncacheable (`endpoint.rs` around line 1961),
and nothing built on it is stored either.

**It is not retried because it is not clean.** The depth budget is structural, so the same
request at the same depth meets the same refusal. The one exception is the warm or cold
variation that clean reuse allows, and a retry would only pick between those two at random.
Retrying would spend work and change nothing a caller can rely on.

**It is validated and retried for a cut, like any other answer**, once §5 is adopted. Its
threads are still real, and a cut on one of them makes the answer mixed in the same way. The
retry does not touch the not-clean bit. A retried answer that catches the refusal again is
again not clean, and again not stored. The two facts are independent, and both can be
reported.

## 5. Failures stored with an expiry, and uncacheable answers

**A failure stored with an expiry** (ledger #2657) is already raced exactly as an answer is:
`store_failure` runs the same `cut_since` and declines with `CutInFlight`. At the top it is
treated like an answer. A `NotFound` computed while the door it needed was being bound is a
mixed answer too. It is retried under the same verb and resend rules, and surfaces marked when
the bound runs out. The decline must reach `Crossed`. Today `failed_dependencies` drops it with
`.ok()?` (line 3734).

**An answer that carries no threads cannot be raced.** `cut_since` already returns `false` for
an empty set (line 2276). A pure computation is never validated, retried or marked. Neither is
`Error::Denied`: a grant change has no thread.

**An uncacheable answer that read a cut thread is validated, when retry is on.** Today it is
not (pinned by `an_uncacheable_composite_straddling_a_bind_is_not_validated_at_all`). The
guarantee in §6 is about the answers a caller is handed, not about the entries the cache keeps.
A composite that is volatile because one part reads a clock can still mix the arrangement in
its other parts. The check runs at the top only, after `issue_answer` has decided not to store
the answer, against the same snapshot. It is the race check without the store:
`ReprCache::crossed(threads, taken)`. Its fast path needs no lock. `cut_seq` is an atomic
(`cache.rs` line 1386), and when it still equals `taken`, nothing anywhere was cut, so the
answer is clean. Only when something was cut does the check take the lock and walk the log.
That walk is the cost measured in §7.1.

**One-shot (streamed) bodies.** The check covers everything the computation read before it
returned. Reads a lazy body makes while it streams out, after the return, are outside the
check. A one-shot answer is never stored, so this adds no cache hazard. The guarantee in §6
names it as a limit.

## 6. The guarantee, stated

> **An answer returned unmarked equals a sequential evaluation of the same request, run alone,
> with every cut before its final attempt's snapshot applied first.**

Some cuts land after the snapshot, on threads the answer does not carry. Those cuts commute
with the evaluation, because nothing it read changed.

**The premises:**

- **P1, declared reads.** Every state an endpoint reads either goes through the kernel, or is
  declared with a thread (`depends_on`). Reads that go around the kernel undeclared are absent.
  This is the premise the cache already relies on.
- **P2, bracketed changes.** Every change to state that some answer reads becomes visible
  between an **open** and a **cut** of a thread that answer carries. Readers see no change
  outside that bracket.
- **P3, the log covers the window.** The cut log still holds every cut since the snapshot. When
  it does not (`taken < horizon`), the check answers "cut", which is safe.
- **P4, time excluded.** A live-clock read is not a cut. An answer that reads the clock is a
  sequential evaluation at the instant it read it. `docs/design/time.md` governs that, not this
  note.

**Why it holds.** Take the final attempt's window from its snapshot S to its check C, and
suppose the attempt saw state from both before and after some change m. Then m falls inside
(S, C), and by P2, m sits inside its bracket, between the open and the cut. If the cut came at
or before C, the cut log shows a cut in (S, C] on a thread the answer carries, so the answer is
marked or retried. If the cut came after C, then at C the change is still open on that thread.
The check also looks at open changes, so either way the answer does not pass unmarked.
Otherwise, every read returned its value as of S, and the evaluation is the sequential one at S.

**P2 is not met today, and this is why.** The kernel cuts a write's target *after* the endpoint
returns (line 6002). `DynamicSpace::bind` swaps the doors and then cuts (`dynamic.rs` lines
880 to 895). There is no open, so a reader whose whole window falls between the change and the
cut sees half of the change and passes. `a_reader_entirely_inside_a_write_sees_half_of_it_and_passes_the_check`
reproduces this. The cache is not harmed, because the late cut evicts the entry. Only the
answer handed back is wrong.

**What closes the gap: open changes.** The kernel brackets the changes it makes itself:

- A `Sink` or `Delete` opens its target's thread before it invokes the endpoint, and its
  existing cut closes it.
- `DynamicSpace::bind` opens its thread before the swap, and its existing cut closes it.

The cache keeps a count of open changes per thread, and one global atomic count. When the global
count is zero, the open-change check is a single load. When it is not zero, the check runs once
per thread the answer carries. The store declines while a change is open on a thread the answer
carries, for the same reason, which shortens how long a half-change can sit in the cache.

A host that changes state outside the kernel gets a bracket of its own: `Kernel::changing(thread)`
returns a guard that cuts the thread when it is dropped. A host that only calls `cut` after a
change keeps today's window. P2 is that host's premise, and the docs on `Kernel::cut` say so.

The opt-in setting turns open changes on together with the retry, so a host that does not opt in
pays nothing.

## 7. Cost

Measured on core 0.5.8 at `668c5e9`, with this branch's examples: an 11th Gen Intel Core
i7-11800H (16 hardware threads), Linux x86_64, rustc 1.100.1, release builds. Single runs, so
read the numbers to within a few percent of noise.

### 7.1 The check

```text
cargo run --release -p ikigai-core --example thread_cone_baseline
```

The new table, **race check, per shape**, takes each host shape's top answer, with its real
thread set, and offers it to a cache whose policy admits nothing. The store therefore returns
right after the race check, and only that store is timed. "Hit" is the same shape's kernel hit,
for scale.

| shape | threads | hit | quiet | 64 cuts since | 4,095 cuts since | declined after 4,095 |
|-------|--------:|----:|------:|--------------:|-----------------:|---------------------:|
| ledger read path | 401 | 0.84 µs | 0.07 µs | 0.79 µs | 46.39 µs | 46.32 µs |
| spreadsheet | 1041 | 0.79 µs | 0.07 µs | 0.79 µs | 47.13 µs | 47.25 µs |
| books graph | 8421 | 0.93 µs | 0.08 µs | 0.82 µs | 47.45 µs | 47.38 µs |

What it shows:

- **Quiet, the check is about 70 ns, including the lock**, whatever the size of the answer's
  thread set: 401, 1,041 or 8,421 threads.
- **Once cuts land, the cost is about 11.5 ns per cut since the snapshot**, and it does not
  depend on the size of the set. The worst case is a walk of the whole 4,096-cut log: about
  47 µs, under the cache lock. That is about 9 % of the ledger's read after a cut (531 µs).
- **For a cacheable answer, retry adds no check at all.** It reads the result the store
  already computed (§1).
- **For an uncacheable answer (§5), retry adds this check.** The lock-free fast path is one
  atomic load when nothing was cut.
- **A finding for the implementation.** `cut_since` always walks the log. `cut_after`, which
  judges resident entries, walks the log or the set's members, whichever is cheaper
  (`cache.rs` line 2225). With that rule, the ledger's 401-thread answer under 4,095 cuts would
  need 401 lookups instead of 4,095 walk steps. That is worth adopting in `cut_since`, but it is
  not needed for retry.

### 7.2 A retry storm

```text
cargo run --release -p ikigai-core --example retry_storm
```

The kernel does not retry yet, so `retry_storm` retries from the host, through public API, at
exactly the seam of §1: it issues the page, reads its own `uncached` note, and issues it again
while the note says `cut-in-flight`, up to the bound. The setup:

- `urn:storm:page` reads 100 items, then works for a set time;
- item 0 hangs from `urn:storm:hot`;
- another OS thread cuts `urn:storm:hot` at a fixed gap;
- each row runs for 300 ms, starting at the cutter's first cut.

On its own, the page takes about 205 µs to recompute with no extra work, and about 405 µs with
200 µs of work. The full table (70 rows) is the example's output. The rows that decide the
bound:

| page work | cut every | bound | cuts | requests | served from cache | attempts / request | marked | p50 | p99 |
|----------:|----------:|------:|-----:|---------:|------------------:|-------------------:|-------:|----:|----:|
| 0 µs | 1 ms | 0 | 300 | 212,721 | 99.7 % | 1.00 | 0.1 % | 0.8 µs | 0.9 µs |
| 0 µs | 1 ms | 1 | 300 | 206,090 | 99.9 % | 1.00 | 0.0 % | 0.8 µs | 0.9 µs |
| 0 µs | 300 µs | 0 | 999 | 25,783 | 94.6 % | 1.00 | 3.5 % | 0.9 µs | 205.2 µs |
| 0 µs | 300 µs | 1 | 999 | 25,989 | 96.5 % | 1.02 | 1.5 % | 0.8 µs | 397.2 µs |
| 0 µs | 300 µs | 2 | 1,000 | 30,595 | 97.9 % | 1.02 | 0.6 % | 0.9 µs | 591.7 µs |
| 0 µs | 300 µs | 3 | 1,001 | 27,503 | 98.4 % | 1.03 | 0.0 % | 0.8 µs | 595.7 µs |
| 200 µs | 500 µs | 0 | 600 | 12,103 | 94.1 % | 1.00 | 4.7 % | 0.9 µs | 410.5 µs |
| 200 µs | 500 µs | 2 | 600 | 7,060 | 95.7 % | 1.06 | 2.0 % | 0.9 µs | 1.20 ms |
| 200 µs | 500 µs | 8 | 600 | 6,059 | 97.2 % | 1.09 | 0.0 % | 0.9 µs | 1.99 ms |
| 0 µs | 100 µs | 0 | 2,986 | 1,389 | 0.0 % | 1.00 | 100.0 % | 215.6 µs | 229.1 µs |
| 0 µs | 100 µs | 2 | 2,989 | 465 | 0.0 % | 3.00 | 100.0 % | 645.1 µs | 672.9 µs |
| 0 µs | 100 µs | 8 | 2,987 | 164 | 0.0 % | 9.00 | 100.0 % | 1.83 ms | 1.87 ms |
| 200 µs | continuous | 0 | 1,547,338 | 698 | 0.0 % | 1.00 | 100.0 % | 430.1 µs | 445.0 µs |
| 200 µs | continuous | 2 | 1,525,105 | 229 | 0.0 % | 3.00 | 100.0 % | 1.31 ms | 1.33 ms |
| 200 µs | continuous | 8 | 1,534,763 | 76 | 0.0 % | 9.00 | 100.0 % | 3.94 ms | 4.18 ms |

Three regimes:

- **Cuts much rarer than the computation is long** (1 ms gaps). Almost every request is a hit,
  and the few that cross a cut are settled by one retry.
- **Cuts a little rarer than the computation is long** (gaps 1.2 to 1.5 times its length). Retries settle most of
  the marked answers. The cost shows in the p99, which is one or two extra computations.
- **Cuts more frequent than the computation is long** (any gap shorter than it, down to
  continuous: 200 µs of work at 300 µs gaps is already here). Every
  attempt is declined. Retries buy nothing, throughput falls by the factor (bound + 1), and
  every answer is marked anyway.

Hence the bound of 2 in §3. There is one more refinement, left for the implementation item to
measure: give up early when an attempt's own window saw the same thread cut more than once.
That is a sign of the third regime, and a retry there is wasted.

One mistake from making these numbers, kept as a caution: the first run started timing before
the cutter had made its first cut. The warm-up's stored page was then served as hits, which
looked like retries succeeding in a storm. A storm benchmark has to start at the first cut, as
`retry_storm` now does.

## 8. Tests the implementation must pass

Each test flips an assertion that `tests/validate_and_retry.rs` pins today, on a kernel with
`with_cut_retries(2)`:

1. **A composite straddling a `bind` returns the new arrangement's answer, unmarked.**
   `urn:page` answers `new + new`, with `crossed_cut()` false, and is stored.
2. **A composite straddling a write returns the post-write answer.** `urn:page` answers
   `2 + 2`, unmarked, and is stored.
3. **Continuous cuts exhaust the bound and return a marked answer.** A thread is cut on every
   read of the page's hot item, so each attempt crosses a cut. The answer has `crossed_cut()`
   true; the endpoint ran three times; `urn:kernel:uncached` says `cut-in-flight after 3
   attempts`.
4. **A side-effecting Source is not retried.** It declares `ActionSpec::resend_unsafe` on its
   Source action. The straddle returns marked after one attempt, and the endpoint ran once. The
   same holds when the Source is undeclared but issues a `Sink` inside its computation.
5. **Not opted in, today's behavior.** On a kernel without `with_cut_retries`, every pin in
   `tests/validate_and_retry.rs` stands unchanged.
6. **A reader inside a write is marked or retried** (§6). With open changes on, the reader in
   `a_reader_entirely_inside_a_write_sees_half_of_it_and_passes_the_check` is never stored.
   It is never returned unmarked as `2 + 1`.
7. **A nested composite does not retry.** Only the top's endpoint count rises.
8. **An uncacheable straddle is marked** (§5).

## As built (ledger #4724)

- `Kernel::with_cut_retries(n)` is the one setting. Without it, nothing below runs: the write
  and bind brackets are not opened, and `issue_validated` is the single `issue_answer` call it
  replaces. Every pin in `tests/validate_and_retry.rs` and `tests/swap_cut_schedules.rs` stands.
- **One bracket, two phases** (`cone-lock-hold.md` §5). `ReprCache::open`/`close` keep a count
  per thread and one global atomic. The bracket (`OpenChange`) closes after `Kernel::cut`
  returns, which is after the cut is logged and, with the cone on, after its walk has closed
  and moved the frontier. The walk's close is an RAII guard (`finish_walk`), so a walk that
  panics still closes. A write's bracket also cuts when dropped by a panic.
- **The store's check stays on the flat thread set.** When the flat union is removed, the
  recommended cone-only form is the first of §5's two: wait at the store for the frontier to
  pass the highest open number. It is precise and costs only the miss path.
- **The top check.** The outermost request takes its own snapshot and, unless the answer was a
  hit, asks `ReprCache::crossed(threads, taken)`: one load of the open count and one of the cut
  counter when quiet. This re-reads the log for a cacheable answer the store already declined,
  instead of threading the store's result up (§1.2): simpler, and the cost appears only once
  something was cut.
- **Not resendable** is a run-level flag (`IssueContext::unresendable`), set by a mutating
  sub-request or a Source whose action is not `may_resend`, and preset for a piped upstream.
  `may_resend` is read from `describe()` on every invocation of an opted-in run, not memoized.
- **A bind opens two threads** (`DynamicSpace::bind`): its own and `urn:kernel:bindings`, in one
  bracket, right before the swap. The catalog, the action manifold and descriptions carry only
  the bindings thread, so before this an answer of theirs validated between the swap and the
  bindings cut passed. The bracket closes after the later of the two cuts has propagated, and a
  bind that panics mid-swap cuts both as it unwinds. A candidate the host's check refuses never
  opens, so a slow check holds back no reader. A host that calls `bindings_changed()` itself
  brackets with `changing(BINDINGS_THREAD)` to get the same.
- **Both checks read the changes open at the moment they run** (the store's under the cache
  lock, the top's in `ReprCache::crossed`), never a set taken with the snapshot. A change that
  opens after a computation started and is still open when the top validates stops the answer.
- **The concurrency cases**, one schedule each for what each safeguard is for, are
  `tests/concurrency_cases.rs`, with the bind form of the last case in `src/dynamic.rs`'s tests
  (its window between the swap and the cut has no seam outside the crate).
- **Pin 6** (a plain hit between a change and its cut) stands: a hit is never validated, so it
  counts as read before the change. **Pin 7** flips when the host brackets with `changing`: the
  whole computation is returned marked and never stored. A host that only cuts keeps the window.
- Tests: `tests/cut_retries.rs` and `tests/concurrency_cases.rs`.

## Upgrade from older versions

Nothing is persisted. A host that does not call `with_cut_retries` gets exactly today's
behavior: no retry, no mark, no open changes, and no new cost on any path. Brian decides the
default.
