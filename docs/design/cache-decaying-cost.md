# Decaying cost-aware eviction

`decaying-cost-aware` is opt-in. Existing `cost-aware` and the default LRU keep
their behavior. A cache lookup, including a miss or an unusable entry, advances a
per-cache request clock. Each admitted entry begins with one use; each successful
serve decays its count to that clock and adds one. On eviction its score is
`cost_millis × decayed uses ÷ max(bytes, 1)`. The default half-life is 4096 lookups;
`half_life_requests` sets a positive value for the cache or a partition. It is a
starting point, not an estimate of every host's phase length. A probe does not
advance the clock. Direct stores do not advance it either. Counts are in memory,
not in the public serialized cache-entry format. If all costs are unmeasured,
selection falls back to LRU; in a mixed set an unmeasured entry scores zero, as
in `CostAware`. Equal scores use recency. Extremely old counts can underflow to
zero. A new candidate can evict itself, so recovery from a shift is not instant.

The kernel's existing cost is elapsed wall-clock time from before resolution to
the store, including nested requests and their cache hits, routing and waiting. It
is the whole observed miss, not exclusive CPU time; parent and child charges can
overlap, and saving their costs independently can double-count work. Direct cache
stores supply their own cost. The injected `Clock` exposes whole milliseconds, so
sub-millisecond costs can be zero and the policy cannot distinguish them. A finer
unit needs a clock and cache API extension; multiplying milliseconds would add no
precision. This patch retains that interface and does not claim to solve the
resolution limit.

This policy uses the existing scanning `victim` interface and the borrowed snapshot
from [the eviction cost design](cache-eviction-cost.md). It does not implement that
design's proposed event-maintained ordering or batching. The per-cache count is
updated under the existing lock; sharing a policy does not share counts. Selection
still scans and evaluates an exponential per resident, so eviction overhead can
increase. No timing or energy improvement is claimed.

## Measurement

Run `cargo test -p ikigai-core --lib cost_policy_workload_measurement -- --nocapture`.
The deterministic trace uses the real `ReprCache`, 30 entries and 720 bytes,
16- or 32-byte entries, with synthetic recomputation costs of 1 or 20 ms. Saved
work is the sum of the assigned costs of hits, not measured elapsed time; it
assumes independent recomputations and excludes cache overhead. There is no optimal
offline baseline. The shifted set changes every 3000 lookups for eight phases;
the scan repeats 120 entries in order 20 times; the REPL interleaves repeated
access to eight hot entries with a rotating set. All rates include cold starts.
Half-life is 3000 for all three traces. One run on Linux, rustc 1.100.1, debug
profile, produced:

| Trace | Policy | Hits / lookups | Modeled ms saved / total |
|---|---|---:|---:|
| Shift | LRU | 6411 / 24000 | 24708 / 90766 |
| Shift | CostAware | 972 / 24000 | 14215 / 90766 |
| Shift | DecayingCostAware | 1522 / 24000 | 25424 / 90766 |
| Scan | LRU | 0 / 2400 | 0 / 9240 |
| Scan | CostAware | 342 / 2400 | 6840 / 9240 |
| Scan | DecayingCostAware | 342 / 2400 | 6840 / 9240 |
| REPL | LRU | 4792 / 6000 | 27554 / 31935 |
| REPL | CostAware | 4946 / 6000 | 30634 / 31935 |
| REPL | DecayingCostAware | 4946 / 6000 | 30634 / 31935 |

The shift reproduces an advantage in modeled work saved over the existing
cost-aware policy, but not the external simulation's ratios or a general win:
LRU has many more hits and nearly the same modeled saving here. These are three
synthetic traces, one capacity and one half-life, not a production forecast. The
scan has equal costs and sizes by entry across passes, and the REPL has no nested
requests; neither measures real resolution time. Tune and measure with host traces.
