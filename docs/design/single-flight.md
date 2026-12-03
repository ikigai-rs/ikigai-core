# Single-flight for identical cache misses: measured, and a recommendation (ledger #4733)

A design spike. The prototype is behind `Kernel::with_single_flight` (hidden, off by default);
nothing here changes a default, and nothing persisted changes.

## Recommendation

**Do not build it as a kernel default now.** Build it only if the data below, which this spike
could not get, shows bursts of identical misses on one grant. The prototype is small (about
100 lines) and correct on the hazards tested, so keeping it behind the switch is cheap. But its
benefit is bounded by two things the item named, and its cost is real for answers that are not
cached.

- It helps exactly when N requests with the **same key** (same capability fingerprint) overlap
  one evaluation. The benchmark shows that case is a large win (below).
- It does nothing for different grants (a different key; tested), and it **doubles the latency
  of every waiter whose answer is not stored** (volatile answers, one-shot bodies, errors with no
  expiry, a cut during the flight): they wait for the leader, then evaluate.
- Making the evaluation fast (ledger #4732) shrinks the overlap window and with it the win.

## What the access log can and cannot say

No gonk access log is in this checkout, and this worker was not given one, so **the overlap rate
is not measured here.** To estimate it from `log:Access` lines:

1. For each line take the start (`ts - dur`) and end (`ts`) of the request, the `principal=` and
   the subject.
2. Group by (subject, principal). Within a group, sort by start; two requests overlap when one
   starts before the other ends. The share of lines that overlap an earlier line in their group
   is an upper bound on what single-flight could coalesce.
3. Limits: socket lines carry no `q=`, so two lines for one subject may differ in arguments (an
   upper bound again); `principal=` stands in for the capability fingerprint, and two principals
   can hold the same grants (a lower bound on sharing, so the true figure can be higher there);
   a hit is not a miss, and the log does not say which lines missed. Counting only lines with
   `dur` above the hit latency is a rough filter. `wait=` (queueing for a store slot) is the
   signal that bursts happen: a line with a large `wait=` was one of several concurrent misses.
4. It would need `q=` (or the request id) on socket lines, and an explicit hit/miss field.

## The prototype

`ReprCache::enter_flight` (cache.rs) and the miss path in `issue_answer` (kernel.rs):

- After a lookup miss for a cacheable verb, the request **leads** (nothing in flight under its
  key) or **follows**.
- A follower awaits the leader's end, then looks the cache up again, as an ordinary request. So
  it is served exactly what the cache kept: an answer the store accepted, a failure with a stated
  expiry. "An error is shared only if it would have been cached" holds by construction.
- A cut during the flight makes the store decline the leader's answer (`CutInFlight`); the
  waiters' lookup misses and each evaluates afresh.
- The leader's `FlightGuard` releases waiters in `Drop`, so cancel and panic are covered.
- A waiter that misses after waking evaluates **without joining another flight**, so waiters
  never evaluate in turn.
- Flights are keyed by (cache key, depth).

## Benchmark

`cargo test -p ikigai-core --release --test single_flight -- --ignored --nocapture`. N identical
misses on N threads at once, 100 ms of work per evaluation, 10 bursts per row, fresh kernel per
burst. `store/2` is the same endpoint behind a 2-slot semaphore. (One measuring note: on the host
used `thread::sleep(60 ms)` took up to 200 ms, so the test sleeps in 1 ms steps.)

| endpoint | N | single-flight | evaluations | p50 ms | p99 ms |
|---|---|---|---|---|---|
| slow | 2 | off | 2 | 107.0 | 107.2 |
| slow | 2 | on | 1 | 104.7 | 108.0 |
| slow | 6 | off | 6 | 107.0 | 107.3 |
| slow | 6 | on | 1 | 106.8 | 107.9 |
| slow | 20 | off | 20 | 106.9 | 108.0 |
| slow | 20 | on | 1 | 106.3 | 107.7 |
| store/2 | 2 | off | 2 | 106.9 | 107.6 |
| store/2 | 2 | on | 1 | 106.8 | 107.8 |
| store/2 | 6 | off | 6 | 212.7 | 321.0 |
| store/2 | 6 | on | 1 | 106.8 | 107.0 |
| store/2 | 20 | off | 20 | 622.5 | 1063.2 |
| store/2 | 20 | on | 1 | 106.8 | 108.0 |

Over an endpoint with no shared bottleneck, latency does not change (the evaluations ran in
parallel anyway) and the win is the work saved: N evaluations become 1. Behind a slot cap the win
is latency too: six identical misses go from 213/321 ms to 107 ms, twenty from 623/1063 ms to
107 ms, the shape of the hub's 368 to 734 ms for six.

A volatile (never stored) answer, six at once, 60 ms of work: off, every request about 65 ms; on,
the leader 61 ms and the five waiters about 122 ms. This is the cost.

Ordinary miss and hit (an instant cacheable endpoint, 2 000 names, five rounds, median per
request including building it): miss 114.4 µs off, 113.7 µs on; hit 710 ns off, 616 ns on. Both
differences are inside the run's noise. The hit path does not touch the flight table at all. A
miss with the switch off adds one relaxed atomic load; on, it adds one lock, one map insert and
remove and one allocation, small against the ~114 µs a miss costs.

## Hazards

| Hazard | Behavior in the prototype |
|---|---|
| Leader canceled | The guard drops with the future; waiters wake, miss, evaluate. Tested. |
| Leader panics | Same, on unwind. Tested. |
| Waiter's deadline or budget differs from the leader's | **Not handled.** A waiter waits for the leader's whole evaluation, past its own deadline. It needs a bounded wait (the run's deadline) before this ships. A leader that fails over budget stores nothing, so waiters then evaluate under their own budget. |
| Depth and cycle refusals | A flight is per depth, so a request that issues itself waits on nothing it holds: waits only go one level deeper. The depth refusal is as before. Tested. A refusal is never stored, so waiters evaluate. |
| Streaming (`Body`) answers | A one-shot body is never stored, so waiters evaluate (the 2x cost above). A replayable body is stored and shared as any entry. |
| A waiter's `wait=` and trace | A waiter's span covers its wait plus a cache hit and is recorded as a hit, so its latency honestly includes waiting on the leader. No event says it waited; a trace note naming the flight would be needed for it to make sense in a trace. Not done. |
| Different grants | Different key, never coalesced. Tested. |

Not tested: leader under a different `incoming` provenance than a waiter (a stored entry is served
only under the upstream it was stored under, so the waiter's lookup misses and it evaluates, which
is correct, not coalesced).
