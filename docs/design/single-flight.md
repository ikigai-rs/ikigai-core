# Single-flight for identical cache misses: a spike (ledger #4733)

Status: **measured, prototyped, not merged.** The prototype is `Kernel::with_single_flight`
(off by default; `Flights` in `cache.rs`; the join in `Kernel::issue_answer`). The benchmark is
`crates/ikigai-core/tests/single_flight_bench.rs`.

## Recommendation

**Build a narrowed form, behind a switch, after one more operator measurement; do not build
the general form.** The expected answer ("not much") holds for a slow endpoint with room to run
in parallel, and does not hold where evaluations contend for something (a store slot): there
the burst's tail latency fell 8x to 10x and the evaluations fell from N to 1. The cost to a hit
is nil (below the noise) and to an ordinary miss about 60 ns. The risk is the waiter that finds
nothing stored: it pays the leader's whole duration first.

Narrowed form: wait only for a flight whose key's last answer was stored (a key that has ever
been "uncached" never waits; a one-bit memory per key). That removes the 2x slowdown measured
below. The data question (how many of a real burst share a key) is still open; see "From data".

## Prototype

The flight is only a signal. The first miss at depth 0 leads: it evaluates and stores as today
and holds a guard. An identical miss (same `CacheKey`, capability fingerprint included) awaits
the guard's end, looks the cache up again, and evaluates for itself if it finds nothing. Because
nothing is handed over directly, the three rules fall out:

- **An error is shared only if it would have been cached**: a failure with a stated expiry is in
  the cache and found; any other is not, and the waiter evaluates.
- **A cut during the flight releases the waiters to evaluate afresh**: the leader's store is
  declined, so the waiter finds nothing.
- **A leader that is canceled or panics**: the guard's `Drop` wakes the waiters (test
  `a_canceled_leader_releases_its_waiter`).

Only a top-level request (depth 0) joins a flight. A request an endpoint issues never waits, so a
waits-for cycle between two flights (A holds K1 and needs K2, B holds K2 and needs K1) cannot form.
The cost: sub-request duplicates (a composite fanning out the same inner key from two top-level
requests) are not coalesced.

## Numbers

Release build, this host. **Absolute times are inflated about 3x: a bare `sleep(50ms)` took
182 ms here**, so read the ratios, not the milliseconds. 30 bursts per row; fresh kernel per burst.

| case | N | mode | evals/burst | p50 ms | p99 ms |
|---|---|---|---|---|---|
| slow endpoint (50 ms, no cap) | 2 | before | 2.00 | 191.7 | 200.1 |
| slow endpoint (50 ms, no cap) | 2 | after | 1.00 | 183.1 | 200.1 |
| slow endpoint (50 ms, no cap) | 6 | before | 6.00 | 173.9 | 200.1 |
| slow endpoint (50 ms, no cap) | 6 | after | 1.00 | 184.2 | 213.2 |
| slow endpoint (50 ms, no cap) | 20 | before | 20.00 | 170.2 | 200.1 |
| slow endpoint (50 ms, no cap) | 20 | after | 1.00 | 189.3 | 200.3 |
| store-like (20 ms, 2 slots) | 2 | before | 2.00 | 158.7 | 170.1 |
| store-like (20 ms, 2 slots) | 2 | after | 1.00 | 163.9 | 170.1 |
| store-like (20 ms, 2 slots) | 6 | before | 6.00 | 304.9 | 507.4 |
| store-like (20 ms, 2 slots) | 6 | after | 1.00 | 135.9 | 170.1 |
| store-like (20 ms, 2 slots) | 20 | before | 20.00 | 768.2 | 1474.9 |
| store-like (20 ms, 2 slots) | 20 | after | 1.00 | 142.6 | 170.2 |
| slow, UNCACHEABLE answer (50 ms) | 2 | before | 2.00 | 183.5 | 200.1 |
| slow, UNCACHEABLE answer (50 ms) | 2 | after | 2.00 | 211.5 | 398.4 |
| slow, UNCACHEABLE answer (50 ms) | 6 | before | 6.00 | 187.9 | 200.1 |
| slow, UNCACHEABLE answer (50 ms) | 6 | after | 6.00 | 351.3 | 400.2 |
| slow, UNCACHEABLE answer (50 ms) | 20 | before | 20.00 | 190.3 | 200.1 |
| slow, UNCACHEABLE answer (50 ms) | 20 | after | 20.00 | 363.3 | 400.2 |

| path | mode | ns/request (median of 7) |
|---|---|---|
| miss (uncached answer) | before | 788 |
| miss (uncached answer) | after | 848 |
| hit | before | 524 |
| hit | after | 527 |

Reading them:

1. **Slow endpoint, no contention:** evaluations drop N to 1 (work saved) but latency does not
   move: the burst ran in parallel anyway. The benefit is CPU and load on whatever the endpoint
   calls, not latency.
2. **Store-like, slot cap:** the case in the item. Latency collapses (p99 1475 to 170 ms at N=20,
   p50 768 to 143 ms) because the N-1 duplicates no longer queue for a slot.
3. **Uncacheable answer:** single-flight is *worse*: waiters wake, find nothing and evaluate
   after the leader, so latency doubles (p99 about 400 vs 200 ms) and evaluations are unchanged.
4. **Ordinary miss:** about +60 ns (a map insert and remove under one lock). **Hit:** no change,
   because the lookup precedes the join. (An earlier version of the prototype joined before the
   lookup and cost a hit +100 ns; the order matters.)

## From data (not answered here)

No gonk access log was available to this worker, so the first deliverable is **not done**. What
the estimate needs and how to take it:

- Method: from `log:Access` socket lines, treat each line as an interval `[end - dur - wait, end]`
  (the line is written at completion; check whether `dur=` includes `wait=`). Group by
  `(subject, principal)`. Count a line as an *overlapping miss* when another line of its group
  has an interval that began before it began and ended after it began. Restrict to lines that
  were misses.
- Limits: socket lines carry no `q=`, so two lines on one subject may differ in arguments and
  would not share a key; the count is an **upper bound** on coalescible requests. `principal=` is
  a proxy for the capability fingerprint (two principals with the same grant share a key; one
  principal with a changed grant does not). A hit is indistinguishable from a miss unless the
  line says so.
- Better: the kernel already counts it. `Kernel::with_overlap_counting(true)` (ledger #4751)
  reports `overlapping misses (of N misses)` at `urn:kernel:cache`, keyed on the real cache key,
  so it has none of the limits above. **Turn it on for the operator's host under agent load and
  read that line before building anything.** If overlapping misses are a small share of misses,
  stop here.

## Hazards

- **Leader canceled or panics:** the guard drops, waiters wake and evaluate. Tested for cancel.
  A leader that *hangs* holds its waiters as long as it would have held itself; they do not time
  out sooner (below).
- **Waiter with a different deadline or budget:** the wait is an `await` in the waiter's own
  task, so the host's timeout on the waiter still drops it, and the leader is unaffected. But
  the waiter's *kernel* budget (request pool, byte budget) is not charged for the leader's work,
  and a leader with a larger budget can store an answer a waiter with a smaller one would have
  refused: the waiter is then served what it could not have computed. The lookup's admission
  rules (`Admit`, depth room) still apply to what it finds. Two waiters with the same key but
  different `run` limits are possible only because limits are not in the key; a decision is
  needed on whether they should be.
- **Depth and cycle refusals:** answered by never waiting below depth 0 (above). A refusal is
  not stored, so a waiter behind a leader that was refused evaluates and is refused itself.
- **Streaming (`Body`) answers:** a streamed answer that is not collected is not stored, so the
  waiter finds nothing and evaluates; no sharing of a one-shot stream is attempted, and none
  should be.
- **A waiter's `wait=` and trace events:** the wait is *inside* the request's duration and shows
  as `dur=`, not as store `wait=`. Its trace is a hit (served from the leader's store) with no
  evaluation span, which reads correctly but hides that it waited; a build should add a trace
  note ("waited on a flight, N ms"). The cache counters count a waiter's first lookup as a
  miss and its second as a hit, so one request is counted twice. `overlapping misses` still
  counts it, which is what it should.
- **A known race:** an identical miss that looks up after the leader's last lookup but before
  the leader stores and ends joins as a waiter (fine); one that looks up just *after* the leader
  stored and *before* it is dropped also waits for nothing (fine); one that looks up just before
  the store and joins after the guard ended becomes a second leader and evaluates (a missed
  coalescing, never a wrong answer).

## Not done

- The access-log estimate (no log available); see above.
- A cut-during-flight test and an error-sharing test (argued from construction, not run).
- The real store's slot behavior: the "store-like" endpoint is a semaphore with a sleep.
