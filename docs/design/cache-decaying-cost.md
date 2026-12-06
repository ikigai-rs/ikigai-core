# Decaying cost-aware eviction

`decaying-cost-aware` is opt-in. Existing `cost-aware` and the default LRU keep
their behavior. It is a separate policy because changing `CostAware` would change
behavior for hosts that already chose it. A cache lookup, including a miss or an unusable entry, advances a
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

If step 2 lands, its per-cache `PolicyOrder` should absorb this policy's count
and hit updates and replace the parallel `decay_half_life` and decay-facts seam
for this policy. The transition must preserve the scanning fallback and existing
custom policy behavior, with the API migration and compatibility settled in that
separate design and review.

## Measurement

Run `cargo test -p ikigai-core --release --lib cost_policy_workload_measurement -- --nocapture`.
This deterministic test uses the real cache, 800 possible keys, equal 16-byte
entries, and capacities of 8 and 80 entries (1% and 10%). The shifting hot set
changes every 3,000 requests across eight phases; 90% of requests select its 100
keys and the rest select across all 800. The scan reads all 800 in order 30 times.
The REPL trace interleaves eight hot keys with 792 rotating keys. Each has 24,000
lookups including cold starts. A separate seeded sequence assigns 1 or 20 ms to
each request independently of the key and popularity; a miss records its observed
cost. Thus a later request for the same key can cost something different, and the
stored observation is an imperfect predictor. Saved work sums the assigned cost of
hits (81,152 ms total per trace), not measured elapsed time. It excludes cache
overhead and assumes independent recomputations. No offline optimum was calculated.

One run on Linux x86_64, rustc 1.100.1 and cargo 1.100.1, release profile:
each policy cell gives hit rate and modeled milliseconds saved. Half-life applies
only to the decaying policy; the baseline results are repeated for comparison.

| Trace | Capacity | Half-life | LRU: hits; ms saved | CostAware: hits; ms saved | Decaying: hits; ms saved |
|---|---:|---:|---:|---:|---:|
| Shift | 8 | 1000 | 6.85%; 5,425 | 0.99%; 731 | 3.44%; 2,536 |
| Shift | 8 | 3000 | 6.85%; 5,425 | 0.99%; 731 | 1.60%; 1,124 |
| Shift | 8 | 4096 | 6.85%; 5,425 | 0.99%; 731 | 1.78%; 1,510 |
| Shift | 8 | 12000 | 6.85%; 5,425 | 0.99%; 731 | 0.99%; 731 |
| Shift | 80 | 1000 | 67.75%; 54,242 | 9.62%; 7,440 | 31.48%; 25,263 |
| Shift | 80 | 3000 | 67.75%; 54,242 | 9.62%; 7,440 | 15.38%; 12,203 |
| Shift | 80 | 4096 | 67.75%; 54,242 | 9.62%; 7,440 | 14.87%; 11,643 |
| Shift | 80 | 12000 | 67.75%; 54,242 | 9.62%; 7,440 | 10.17%; 7,988 |
| Scan | 8 | 1000 | 0.00%; 0 | 0.00%; 0 | 0.00%; 0 |
| Scan | 8 | 3000 | 0.00%; 0 | 0.00%; 0 | 0.00%; 0 |
| Scan | 8 | 4096 | 0.00%; 0 | 0.00%; 0 | 0.00%; 0 |
| Scan | 8 | 12000 | 0.00%; 0 | 0.00%; 0 | 0.00%; 0 |
| Scan | 80 | 1000 | 0.00%; 0 | 0.69%; 565 | 0.69%; 565 |
| Scan | 80 | 3000 | 0.00%; 0 | 0.69%; 565 | 0.69%; 565 |
| Scan | 80 | 4096 | 0.00%; 0 | 0.69%; 565 | 0.69%; 565 |
| Scan | 80 | 12000 | 0.00%; 0 | 0.69%; 565 | 0.69%; 565 |
| Repl | 8 | 1000 | 53.33%; 43,143 | 79.80%; 65,133 | 79.75%; 65,083 |
| Repl | 8 | 3000 | 53.33%; 43,143 | 79.80%; 65,133 | 79.80%; 65,133 |
| Repl | 8 | 4096 | 53.33%; 43,143 | 79.80%; 65,133 | 79.80%; 65,133 |
| Repl | 8 | 12000 | 53.33%; 43,143 | 79.80%; 65,133 | 79.80%; 65,133 |
| Repl | 80 | 1000 | 79.97%; 65,286 | 79.97%; 65,286 | 79.97%; 65,286 |
| Repl | 80 | 3000 | 79.97%; 65,286 | 79.97%; 65,286 | 79.97%; 65,286 |
| Repl | 80 | 4096 | 79.97%; 65,286 | 79.97%; 65,286 | 79.97%; 65,286 |
| Repl | 80 | 12000 | 79.97%; 65,286 | 79.97%; 65,286 | 79.97%; 65,286 |

The narrower result holds here: decay saves at least as much modeled work as
CostAware in every shifting cell, and the test asserts that ordering. The broader
claim that it is the best online policy does **not** hold: LRU saves substantially
more on this shifting trace at both capacities and all half-lives. Scan and REPL
mostly tie the cost policies; decay saves slightly less than CostAware in the REPL
at 8 entries and a 1,000-request half-life. The default 4,096 is included, but one
seed and these synthetic workloads do not establish general rankings. Equal sizes,
variable per-request costs, the absence of nested requests, and the lack of an
optimal baseline limit comparison with the original sized-entry simulation. Measure
host traces and real resolution costs before choosing a policy.
