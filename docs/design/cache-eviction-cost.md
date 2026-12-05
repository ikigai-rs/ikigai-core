# Cache eviction cost — design spike

**Status:** proposal, 2026-12-05. Design only; implementation requires Brian's approval
for each step. The three steps compose and should be reviewed in order, as separate pull
requests. The existing code is authoritative until then.

## Evidence and scope

`ReprCache::enforce_bound` collects keys and constructs facts inside its eviction loop,
then asks `victim` to inspect them. LRU, FIFO and cost-aware scan the slice; a second
victim repeats the construction. A partitioned cache constructs the slice even when the
aggregate bound is satisfied, and its contest and partition checks also inspect residents.
An instrumented policy at a 100-entry bound received 101 facts for each of two successive
single-victim stores (see the reproduction in the design PR). This establishes the work
performed, not the reported macOS time or energy. The reported 23 µs at 959 residents
and 1.9 µs at 101 are external measurements, not reproduced here.

This proposal does not change validity, admission decisions, hard bounds, eviction counts,
or the meaning of an existing trait method. A custom policy may return `None`, deliberately
leaving the cache over bound; an invalid index also stops enforcement today. Preserve both
behaviors. Track both entry and byte limits, including a single admission requiring many
victims. A hit means a successful serve, not a probe; cuts and expiration are lazy.

## 1. Stop rebuilding

Keep `victim(&[EntryFacts])` unchanged. For one enforcement call, snapshot keys and owned
facts once, in the same iteration order, and remove the selected key and facts together
with order-preserving removal before asking again. Borrowed facts cannot outlive removal
from the map; use owned backing data or an equivalent safe representation. Do not use
`swap_remove`: the first minimum wins ties, and a custom policy can depend on slice order.
Rebuilding once still costs O(n) per call, and repeated ordered removals can cost O(n) per
victim. Incremental maintenance is another implementation option only if it preserves the
same slice ordering and all custom policy observations. Partitioned contest and enforcement
need separate attention; this step alone does not eliminate their scans.

Compare the old and new paths on the same deterministic operation sequences and exact
victim identities, including multi-victim byte overflow, ties, replacements, custom policies
that depend on order or return `None` or an invalid index, and partitioned bounds. Check
admission and final residents as well as each victim. Measure construction and total
per-victim cost separately; do not promise a reduction of the reported 23 µs before a
comparable measurement.

## 2. Event-maintained order

Add an optional interface beside `victim`, with defaults that opt out and preserve every
existing implementation. Illustrative shape, with names and ownership to be settled in the
implementation review:

```text
CachePolicy::new_order() -> Option<Box<dyn PolicyOrder>>  // default None
PolicyOrder::{admit(id, facts), hit(id, facts), remove(id), victim() -> Option<id>}
```

The order belongs to **one cache**, not to the shared `Arc<dyn CachePolicy>`: one policy
may be used by multiple caches. `id` must identify the full `CacheKey`, including scope and
capability, not only the request ID. The cache owns lifecycle and calls these hooks under
its existing state lock, in the same order as mutations. Define a non-reentrant contract
and failure behavior before exposing hooks; arbitrary policy code already runs under that
lock. Notify on every actual removal, including eviction, replacement, stale/expired lookup,
revalidation discard and explicit removal, and on every successful serving path. Rejected
admissions and observation-only probes must not create or update entries. Replacement is
remove plus admission with fresh facts. Test interleavings and two caches sharing a policy.
An order's victim must still be resident; specify and test the fallback for an invalid ID
without turning a policy's `None` into an unwanted eviction.

- **LRU:** order by `last_used_tick`; move on successful serve.
- **FIFO:** order by `stored_tick`; hits do not move it.
- **CostAware:** ordered map or indexed heap by the exact existing saturated integer
  density and `last_used_tick`; update on hit. Maintain the count of measured costs:
  when it becomes zero, the current implementation falls back to LRU for *all* entries.
  Mixed measured and unmeasured entries use zero density for the latter. Preserve zero-byte,
  saturation and tie behavior, not an approximation using floating point.
- **ScanResistant:** retain scanning initially; its protected rate depends on the maximum
  resident last-use tick, so relative scores can change when that tick changes. Its
  admission contest also scans and must be accounted for separately.
- **Partitioned:** route events and victims to per-partition orders, maintaining counts and
  bytes for each longest-prefix partition. Select the most over-budget partition with the
  existing byte-overflow, entry-overflow and partition-index tie rules. Fall back to the
  scanning interface for a child that opts out. A child may itself be shared. Maintain
  counts for replacements and all removal paths; avoid building a resident slice merely to
  establish that nothing is over. An optional contest fast path must opt in explicitly:
  custom `contest` can inspect all residents even below the aggregate bound. Nested
  partition policies and their semantics need explicit tests before claiming support.

The desired cost is O(log n) or better per order update and victim for the first three
policies, plus the cost of partition selection and admission. Exact equivalence includes
the existing first-in-slice tie rule, including tick saturation; if an order cannot retain
that ordering, it must fall back to scanning in that case. Run scanning and ordered forms
against identical seeded request sequences and compare **every victim**, admission,
resident set and accounting after each operation. Include mixed sizes and costs, no clock,
hits, replacement, expiration, cuts, multiple victims, ties and tick/counter saturation,
partition routing, shared policy instances and custom fallback. Benchmark hit and admission
overhead and memory too: moving work from eviction to every hit may not be a net win.

## 3. Opt-in batch eviction

For time-dependent or custom scoring, add an optional `victims(resident, k)` with a
default built on repeated `victim` calls against an order-preserving shrinking view,
returning original resident indices. Validate indices and duplicates; stop on `None` or
invalid output, as the single-victim path does. The default preserves existing policy
behavior when used for the minimum required victims, and does not authorize early
removal. Opt in separately to batching: a configurable fraction, disabled by default,
chooses a target number of extra entries (with rounding and a minimum of one) when a
bound is exceeded. Restrict it to the over-budget partition, honor both byte and count
bounds, and stop if the policy declines. State whether `k` is a target or a maximum and
how insufficient candidates are handled in the implementation contract.

For ScanResistant, one snapshot can rank candidates at its current tick, including the
probation/protected rules, and select a threshold and up to `k` victims in one pass or
linear-time selection. Recheck bounds after removal and repeat if bytes still exceed the
limit. This deliberately differs from repeatedly recomputing protected share and current
tick: the cache falls below its bound, refills, and its victim sequence and hit rate can
change. The extra victims are the cost for ScanResistant and each custom policy that opts
in; report measured hit-rate and work-saved changes per policy and workload, not a presumed
universal penalty. LRU, FIFO and CostAware retain one-at-a-time ordered eviction by default;
any batching for them is a separate explicit choice with the same hit-rate cost. A
simulation must model the same batch size and threshold before comparing saved work with a
real cache. The amortized claim requires a fixed positive batch fraction and sustained
refills; it does not apply to isolated evictions, rejection-heavy contests, byte-skewed
workloads or total contest cost without measurement.

## Benchmark and acceptance plan

No after numbers exist yet. Before each implementation, capture a reproducible release
baseline and rerun the same harness and environment after it. Report raw results and
confidence intervals or distributions, hardware, OS, compiler, allocator, build flags,
cache configuration, sample count and warmup. Use 100, 1,000 and 10,000 resident entries
for LRU, FIFO, CostAware, ScanResistant and Partitioned with each child path. Measure both
steady single-victim insertions and multi-victim byte pressure, plus below-bound partition
inserts, hit-heavy traffic and scan/working-set traces. Count admitted and rejected stores,
victims, allocations, bytes, lock time, throughput and latency per insertion and per actual
victim; for batching also report latency spikes, batch sizes, occupancy, hit rate and saved
work. Include all policy and contest work, with a breakdown for selection and fact building.
Use equal payloads for the size scaling and a skewed-size case; keep other work constant.
Compare exact victims for steps 1 and 2 separately from timing. For step 3 compare both
non-batched baseline and a simulator with identical batching. If available, repeat the
original kernel and macOS per-process and whole-CPU energy methodology; otherwise label
energy and the fraction of 23 µs removed as unmeasured, never infer them from timings.

| Policy | Baseline | Step 1 | Step 2 | Step 3 |
|---|---|---|---|---|
| LRU, FIFO, CostAware | scan | same victims, less rebuilding | ordered, same victims | off by default |
| ScanResistant | scan and contest | same victims, less rebuilding | scan fallback | optional batch; changed victims |
| Partitioned | partition scans | same victims | child path and counters, fallback for custom behavior | only opted-in child; changed victims |
| Custom | trait-defined | same observations | optional order or existing scan | optional batch or existing behavior |

Each cell is a benchmark to run at all three sizes, not a result. Report unavailable
combinations and reasons rather than inventing numbers. Require correctness tests and green
CI for each implementation PR; performance evidence should include regressions as well as
improvements. The design PR itself supplies no after benchmark.

## Recommendation and follow-up

Approve and measure step 1 first. Then prototype per-cache ordered state for LRU, FIFO and
CostAware and partition accounting, contingent on exact equivalence and end-to-end results.
Treat batching as a separate opt-in experiment after measuring ScanResistant's contest cost
and hit-rate tradeoff. Set the API's identity, tie, lock, nested-partition and invalid-result
contracts in review; build the benchmark harness and differential tests with the respective
implementation PRs. Brian's approval is required before each step; no implementation or
follow-up item is authorized by this note alone.
