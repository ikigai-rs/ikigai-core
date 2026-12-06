# Decaying cost-aware eviction

`decaying-cost-aware` is opt-in. Existing `cost-aware` and the default LRU keep
their behavior. It is a separate policy because changing `CostAware` would change
behavior for hosts that already chose it. A cache lookup, including a miss or an
unusable entry, advances a per-cache request clock. Each admitted entry begins
with one use, and each successful serve decays its count to that clock and adds
one. On eviction its score is
`cost_millis × decayed uses ÷ (lookups since last use + 1) ÷ max(bytes, 1)`.
The last-use tick is set at store and refreshed on a successful hit. Decay alone can
let a previously popular entry hold its place for several half-lives after its last
use. The extra divisor makes it lose priority sooner. The default half-life is 4,096
lookups. Set `half_life_requests` to a positive value for the cache or a partition.
The default is a starting point, not an estimate of every host's phase length. A probe does not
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

If step 2 lands, its per-cache `PolicyOrder` should absorb this policy's count
and hit updates and replace the parallel `decay_half_life` and decay-facts seam
for this policy. The transition must preserve the scanning fallback and existing
custom policy behavior, with the API migration and compatibility settled in that
separate design and review. Because the recency divisor can change the relative order
of untouched entries as lookups advance, a heap updated only on hits is not an
exact implementation. Keep scanning unless an ordered implementation can preserve
victim selection.

## Measurement

Run `cargo test -p ikigai-core --release --lib cost_policy_ -- --nocapture`.
The tests replay these traces through the real cache, with an empty cache at
the start of each run and no reset between phases. Measurements below are from
one macOS arm64 machine with rustc and cargo 1.100.1 in the release profile.

### Shifting popularity, sized entries

Each of three seeds generates 1,000 keys and eight phases of 10,000 lookups.
Demand follows a Zipf distribution with exponent 0.8 over a shuffled key ranking.
At each phase boundary, half of the top 200 ranks swap keys with distinct
randomly selected ranks from the other 800. Each key gets a fixed cost and size
from independent log-normal draws with sigma 1 and medians of 4 ms and 64 bytes.
Both are rounded to integers and clamped to at least 1. Capacity is 1% or 10%
of the sum of those sizes, rounded down, with no binding entry-count limit.
The decay half-lives are one tenth of a phase, one phase, ten phases, and the
shipped default of 4,096 lookups.

Saved work is the modeled recomputation cost of hits. No-cache work is the sum
of costs of all requests. The greedy fixed-set reference looks ahead for each
phase, ranking keys by requests × cost ÷ size and taking the keys that fit,
skipping those that do not. It charges the first request for each chosen key
as a miss, independently for every phase. This is a greedy fixed-set reference,
not an exact optimum or an upper bound on a changing cache.

Cells show **hit rate / share of no-cache work saved / share of greedy reference
work saved**. The mean weights each seed equally.

| Capacity | Policy or decay half-life | Mean | Seed 4764 | Seed 4765 | Seed 4766 |
|---:|---|---:|---:|---:|---:|
| 1% | LRU | 8.18% / 8.82% / 23.13% | 7.86% / 6.05% / 18.48% | 8.31% / 9.93% / 25.08% | 8.38% / 10.47% / 25.84% |
| 1% | CostAware | 9.35% / 20.01% / 53.19% | 11.91% / 17.15% / 52.34% | 7.94% / 24.06% / 60.78% | 8.21% / 18.82% / 46.45% |
| 1% | Decay 1,000 | 15.64% / 25.23% / 66.40% | 15.20% / 18.54% / 56.57% | 15.01% / 27.36% / 69.10% | 16.71% / 29.79% / 73.54% |
| 1% | Decay 4,096 (default) | 15.79% / 25.81% / 67.92% | 15.42% / 18.86% / 57.56% | 15.12% / 28.42% / 71.77% | 16.83% / 30.16% / 74.44% |
| 1% | Decay 10,000 | 15.62% / 25.79% / 67.88% | 15.43% / 18.92% / 57.73% | 14.72% / 28.25% / 71.35% | 16.72% / 30.21% / 74.56% |
| 1% | Decay 100,000 | 15.11% / 25.36% / 66.77% | 15.12% / 18.74% / 57.19% | 13.69% / 27.24% / 68.80% | 16.53% / 30.11% / 74.32% |
| 10% | LRU | 37.37% / 38.74% / 55.99% | 37.08% / 34.86% / 51.52% | 37.56% / 40.68% / 57.66% | 37.45% / 40.68% / 58.78% |
| 10% | CostAware | 31.82% / 54.00% / 78.07% | 33.45% / 52.24% / 77.20% | 32.07% / 57.96% / 82.15% | 29.92% / 51.80% / 74.84% |
| 10% | Decay 1,000 | 47.99% / 59.60% / 86.20% | 48.21% / 58.06% / 85.80% | 47.86% / 61.03% / 86.50% | 47.92% / 59.73% / 86.29% |
| 10% | Decay 4,096 (default) | 48.71% / 62.16% / 89.91% | 49.05% / 60.92% / 90.04% | 48.27% / 63.48% / 89.97% | 48.79% / 62.09% / 89.71% |
| 10% | Decay 10,000 | 48.39% / 62.64% / 90.60% | 48.66% / 61.28% / 90.57% | 48.18% / 64.37% / 91.24% | 48.32% / 62.27% / 89.97% |
| 10% | Decay 100,000 | 47.40% / 62.42% / 90.26% | 47.48% / 60.91% / 90.02% | 47.64% / 64.39% / 91.27% | 47.09% / 61.95% / 89.51% |

The denominators below give the modeled recomputation time in milliseconds for
each seed. Multiply by the corresponding saved-work percentage to convert a
share back to milliseconds.

| Seed | No-cache work (ms) | Greedy reference work saved at 1% (ms) | Greedy reference work saved at 10% (ms) |
|---:|---:|---:|---:|
| 4764 | 534,326 | 175,082 | 361,527 |
| 4765 | 531,877 | 210,581 | 375,252 |
| 4766 | 526,649 | 213,360 | 364,525 |

### Adverse shift, repeated scan, and REPL-like reads

Each trace has 24,000 lookups over 800 keys. The adverse shift preserves the
previous trace: equal 16-byte entries, a 100-key block replaced wholesale every
3,000 lookups, and 1 ms or 20 ms costs sampled independently for each request.
The original modulo split sends about 90% of requests to nonmultiples of ten in
the active block and the rest to multiples of ten across all 800 keys. A stored
cost is not predictive. Recency is the useful signal for detecting the abrupt
shift. At 80 entries, LRU hits 67.75% of requests, versus 82.65% covered by the
80 most requested keys per phase with lookahead (79.99% after cold misses).

The scan walks all 800 keys in order 30 times. The REPL trace interleaves
requests to eight hot keys (80% of lookups) with requests rotating across the
other 792 keys. Both use the fixed per-key size and cost model above with seed
4764 and byte capacities of 1% and 10%. Cells show **hit rate / modeled
recomputation time saved**.

| Trace | Capacity | LRU | CostAware | Decay 1,000 | Decay 3,000 | Decay 4,096 (default) | Decay 12,000 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Adverse shift | 1% | 6.85% / 5,425 ms | 0.99% / 731 ms | 7.32% / 5,633 ms | 7.14% / 5,646 ms | 7.13% / 5,645 ms | 7.16% / 5,765 ms |
| Adverse shift | 10% | 67.75% / 54,242 ms | 9.62% / 7,440 ms | 59.31% / 46,839 ms | 53.39% / 41,637 ms | 52.42% / 40,987 ms | 50.05% / 39,106 ms |
| Scan | 1% | 0.00% / 0 ms | 5.56% / 26,970 ms | 0.00% / 0 ms | 0.00% / 0 ms | 0.00% / 0 ms | 0.00% / 0 ms |
| Scan | 10% | 0.00% / 0 ms | 26.95% / 82,157 ms | 2.90% / 17,864 ms | 4.23% / 22,446 ms | 4.71% / 24,186 ms | 5.08% / 25,810 ms |
| REPL | 1% | 55.97% / 62,123 ms | 60.60% / 87,413 ms | 76.48% / 87,925 ms | 76.48% / 87,925 ms | 76.53% / 87,937 ms | 76.53% / 87,937 ms |
| REPL | 10% | 79.97% / 88,763 ms | 84.52% / 102,842 ms | 79.97% / 88,763 ms | 80.26% / 91,265 ms | 80.37% / 91,640 ms | 80.58% / 92,292 ms |

### What holds

On the sized shifting trace, the opt-in policy saved more modeled work than both
baselines at every tested half-life and capacity on all three seeds. The test
asserts that ordering. At 10% capacity, the one-phase half-life saved 62.64% of
no-cache work, against 54.00% for CostAware and 38.74% for LRU. With a tenth-phase
half-life the earlier score without the recency divisor saved more on this trace
(64.21% versus 59.60% with the divisor). At the one-phase half-life, the divisor
improved savings (57.20% to 62.64%). The measurement supports the new policy on
this shifting workload, not a universal best half-life or a universal gain from
the divisor.

On the adverse shift at 10% capacity and a 3,000-lookup half-life, the divisor
raised hits from 15.38% to 53.39%, still below LRU's 67.75%. CostAware saved more
work on the scan and the larger REPL cache. The smaller REPL cache had more hits
with decay, but little additional work saved over CostAware. These results
support leaving defaults unchanged.

The traces are flat and their recomputation costs are modeled, not timed.
Savings exclude the overhead of the cache itself and do not model nested costs.
The reference is not an exact optimum, and the results are from one machine.
Measure host traces and real resolution costs before choosing a policy.
