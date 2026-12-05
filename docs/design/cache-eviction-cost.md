# Cache eviction cost — design spike

**Status:** step 1 implemented, 2026-12-05. Steps 2 and 3 remain proposals and
require separate approval and pull requests.

## Evidence and scope

Before step 1, `ReprCache::enforce_bound` collected keys and constructed facts
inside its eviction loop, then asked `victim` to inspect them. LRU, FIFO and cost-aware
scan the slice. A second victim repeated the construction. A partitioned cache needs a
resident view even when the aggregate bound is satisfied because its contest and
partition checks inspect residents.
An instrumented policy at a 100-entry bound received 101 facts for each of two successive
single-victim stores (see the reproduction in the design PR). This establishes the work
performed, not the reported macOS time or energy. The reported 23 µs at 959 residents
and 1.9 µs at 101 are external measurements, not reproduced here.

Step 1 does not change validity, admission decisions, hard bounds, eviction counts,
or the meaning of an existing trait method. A custom policy may return `None`, deliberately
leaving the cache over bound; an invalid index also stops enforcement today. Preserve both
behaviors. Track both entry and byte limits, including a single admission requiring many
victims. A hit means a successful serve, not a probe; cuts and expiration are lazy.

## 1. Stop rebuilding

Keep `victim(&[EntryFacts])` unchanged. Build a borrowed snapshot once per
enforcement call, in map iteration order. While selecting victims, leave the map
intact, tally remaining entries and bytes locally, and remove each selected key
and its facts together before asking again. Do not use `swap_remove`: the first
minimum wins ties, and a custom policy can depend on slice order. Apply selected
removals to the map in selection order once the borrows end. Borrowing avoids
copying resident strings and a single eviction needs no victim-list allocation.
Building the snapshot still costs O(n) per call, and repeated ordered removals
can cost O(n) per victim.

Partitioned contests still need the pre-insert view, and a custom partition
check can inspect the whole post-insert view even below the aggregate bound.
Defer constructing the keys in that case until there is an overflow. The
built-in partition bound check counts entries and bytes without building a
separate member slice. Neither change maintains partition counters across calls.

Compare the old and new paths on the same deterministic operation sequences and exact
victim identities, including multi-victim byte overflow, ties, hits, replacements, custom policies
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

The step 1 measurements are recorded below. Before each later implementation, capture a reproducible release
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
improvements. The original design PR supplied no after benchmark.

### Step 1 measurements (2026-12-05)

Run `cargo run -p ikigai-core --release --example eviction_cost` at benchmark commit
`a91ba78` (before) and at the borrowed-snapshot revision (after). The earlier
[Linux run at `8fb3fd5`](https://github.com/ikigai-rs/ikigai-core/blob/8fb3fd5cb9859798b37a3689a26b4a78e19eb54e/docs/design/cache-eviction-cost.md#step-1-measurements-2026-12-05)
used a different machine, which was unavailable for this rework. Before, the rejected
owned-snapshot revision, and after were all rerun on the same Apple M5 Pro (18 logical
CPUs, 64 GiB), macOS 27.2.1 (26B131, Darwin 27.2.0, arm64), using the system allocator,
rustc 1.100.1/LLVM 23.1.5 and Cargo 1.100.1 release defaults with no RUSTFLAGS. The runs
were sequential and the host was not isolated.

Each row has 5 warmups and 20 timed stores. Equal residents are 64 bytes. Byte
pressure inserts 640 bytes and restores the working set outside timing. The cost of
the larger candidate is 100 ms versus 1 ms for a resident, to avoid CostAware simply
evicting the candidate. For ScanResistant, all residents are hit outside timing so
the protected segment yields and each timed candidate is admitted. Replacements and
refills are hit too. This is a protected working set, not a cold scan. Partitioned
uses the named child for the rest partition. Below-bound adds 64-byte entries with
room in both bounds. Per-victim is total timed insertion time divided by actual
victims, including contest and admission. A dash means no victims. Each cell gives
median (min–max) nanoseconds per insert, mean nanoseconds per victim, and admitted/victims.

| Policy | Workload | Residents | Before median (min–max); per victim; admitted/victims | After median (min–max); per victim; admitted/victims |
|---|---|---:|---|---|
| lru | single | 100 | 4667 (4417–17583); 5329; 20/20 | 2583 (2375–13792); 3241; 20/20 |
| lru | multi | 100 | 32541 (32125–41916); 3342; 20/200 | 6291 (5750–16375); 730; 20/200 |
| fifo | single | 100 | 4583 (4375–8542); 4806; 20/20 | 2417 (2333–6833); 2666; 20/20 |
| fifo | multi | 100 | 32458 (32250–38583); 3308; 20/200 | 5834 (5583–12416); 648; 20/200 |
| cost | single | 100 | 4917 (4500–8625); 5100; 20/20 | 2625 (2500–7125); 2952; 20/20 |
| cost | multi | 100 | 34708 (34000–40084); 3509; 20/200 | 7750 (7500–16500); 877; 20/200 |
| scan | single | 100 | 6000 (5917–6541); 6056; 20/20 | 4167 (4083–8541); 4439; 20/20 |
| scan | multi | 100 | 40708 (40417–46667); 4116; 20/200 | 15083 (14625–21959); 1565; 20/200 |
| partition-lru | single | 100 | 13458 (12625–17292); 13633; 20/20 | 6667 (6417–11459); 6898; 20/20 |
| partition-lru | multi | 100 | 56250 (54958–63166); 5658; 20/200 | 26791 (26042–33458); 2729; 20/200 |
| partition-lru | below | 100 | 8833 (8416–13125); —; 20/0 | 4375 (4084–9291); —; 20/0 |
| partition-fifo | single | 100 | 11667 (11458–12250); 11689; 20/20 | 6542 (6417–7083); 6597; 20/20 |
| partition-fifo | multi | 100 | 50375 (49625–63833); 5141; 20/200 | 23667 (23250–29042); 2413; 20/200 |
| partition-fifo | below | 100 | 7875 (7375–11666); —; 20/0 | 3917 (3708–8333); —; 20/0 |
| partition-cost | single | 100 | 11709 (11500–12125); 11710; 20/20 | 5958 (5792–6334); 5958; 20/20 |
| partition-cost | multi | 100 | 51542 (50833–59333); 5228; 20/200 | 24750 (23917–30333); 2506; 20/200 |
| partition-cost | below | 100 | 7250 (6791–10833); —; 20/0 | 3958 (3625–8167); —; 20/0 |
| partition-scan | single | 100 | 11792 (11458–15083); 11960; 20/20 | 7250 (7084–11333); 7485; 20/20 |
| partition-scan | multi | 100 | 52709 (52000–56916); 5304; 20/200 | 30791 (30125–37042); 3126; 20/200 |
| partition-scan | below | 100 | 6625 (6167–9875); —; 20/0 | 4000 (3667–8333); —; 20/0 |
| lru | single | 1000 | 31791 (31583–39709); 32187; 20/20 | 20583 (20458–21041); 20597; 20/20 |
| lru | multi | 1000 | 255958 (252209–263584); 25622; 20/200 | 35000 (31750–40208); 3479; 20/200 |
| fifo | single | 1000 | 29792 (29583–36625); 30489; 20/20 | 18250 (18042–18792); 18302; 20/20 |
| fifo | multi | 1000 | 236750 (227583–240875); 23381; 20/200 | 34959 (31084–39125); 3471; 20/200 |
| cost | single | 1000 | 29542 (29334–30041); 29556; 20/20 | 19583 (19500–20125); 19649; 20/20 |
| cost | multi | 1000 | 225875 (225042–232667); 22661; 20/200 | 48667 (44750–52375); 4841; 20/200 |
| scan | single | 1000 | 37083 (35500–37625); 36862; 20/20 | 31209 (29417–31709); 31004; 20/20 |
| scan | multi | 1000 | 268042 (265083–282792); 26929; 20/200 | 92666 (87875–106042); 9457; 20/200 |
| partition-lru | single | 1000 | 69875 (69500–70416); 69924; 20/20 | 33000 (32042–34375); 32977; 20/20 |
| partition-lru | multi | 1000 | 324250 (321458–366834); 32645; 20/200 | 106541 (102959–112833); 10738; 20/200 |
| partition-lru | below | 1000 | 41375 (40916–42667); —; 20/0 | 19375 (19125–19708); —; 20/0 |
| partition-fifo | single | 1000 | 68833 (68416–69334); 68804; 20/20 | 28875 (27917–29875); 28922; 20/20 |
| partition-fifo | multi | 1000 | 313375 (308125–335541); 31437; 20/200 | 107625 (103000–114083); 10771; 20/200 |
| partition-fifo | below | 1000 | 40375 (40000–41167); —; 20/0 | 19500 (19167–20125); —; 20/0 |
| partition-cost | single | 1000 | 69542 (69083–69875); 69479; 20/20 | 30125 (29417–31334); 30118; 20/20 |
| partition-cost | multi | 1000 | 360875 (320875–375333); 35501; 20/200 | 117625 (113875–121000); 11755; 20/200 |
| partition-cost | below | 1000 | 40084 (39667–64833); —; 20/0 | 19500 (19250–19917); —; 20/0 |
| partition-scan | single | 1000 | 77084 (75500–101667); 78093; 20/20 | 38291 (37333–39833); 38518; 20/20 |
| partition-scan | multi | 1000 | 366000 (356041–396625); 36897; 20/200 | 154791 (149625–183958); 15648; 20/200 |
| partition-scan | below | 1000 | 40250 (39750–41459); —; 20/0 | 19542 (19291–19833); —; 20/0 |
| lru | single | 10000 | 261583 (259459–281250); 263160; 20/20 | 119916 (119416–125625); 120256; 20/20 |
| lru | multi | 10000 | 2149125 (2120292–2175417); 215010; 20/200 | 285583 (242834–328708); 28269; 20/200 |
| fifo | single | 10000 | 257666 (255708–276208); 258810; 20/20 | 120333 (119750–123083); 120371; 20/20 |
| fifo | multi | 10000 | 2105500 (2050583–2129916); 210096; 20/200 | 273334 (242333–303875); 27726; 20/200 |
| cost | single | 10000 | 256250 (255000–281458); 257658; 20/20 | 127417 (127000–129792); 127462; 20/20 |
| cost | multi | 10000 | 2123875 (2096833–2150750); 212099; 20/200 | 353958 (325583–413750); 35826; 20/200 |
| scan | single | 10000 | 346625 (342417–366667); 347766; 20/20 | 219541 (216958–224250); 219666; 20/20 |
| scan | multi | 10000 | 2595959 (2546000–2649250); 259156; 20/200 | 811334 (747833–883708); 81682; 20/200 |
| partition-lru | single | 10000 | 617584 (612959–650625); 620775; 20/20 | 254958 (245208–262334); 254862; 20/20 |
| partition-lru | multi | 10000 | 2970833 (2939375–3050000); 297647; 20/200 | 932042 (900792–992542); 92963; 20/200 |
| partition-lru | below | 10000 | 358875 (354666–392500); —; 20/0 | 159042 (158000–186833); —; 20/0 |
| partition-fifo | single | 10000 | 617625 (612084–661167); 624670; 20/20 | 258917 (236167–288708); 256060; 20/20 |
| partition-fifo | multi | 10000 | 2966458 (2920833–3061292); 297576; 20/200 | 919875 (891000–988958); 92550; 20/200 |
| partition-fifo | below | 10000 | 360542 (355625–399792); —; 20/0 | 165333 (159625–189500); —; 20/0 |
| partition-cost | single | 10000 | 632333 (620917–682167); 638322; 20/20 | 269166 (258375–277625); 267624; 20/20 |
| partition-cost | multi | 10000 | 3032750 (2988291–3123583); 304583; 20/200 | 1001667 (972000–1079333); 100808; 20/200 |
| partition-cost | below | 10000 | 368208 (355250–395792); —; 20/0 | 170583 (169417–181500); —; 20/0 |
| partition-scan | single | 10000 | 710250 (703125–745958); 717562; 20/20 | 342417 (325542–377875); 340827; 20/20 |
| partition-scan | multi | 10000 | 3483125 (3428750–3723375); 350011; 20/200 | 1451542 (1387084–1508625); 144547; 20/200 |
| partition-scan | below | 10000 | 369708 (356875–390792); —; 20/0 | 169875 (168708–188917); —; 20/0 |

The rejected owned snapshot raised non-partitioned single-victim medians by 71–147%
on this machine. For example, LRU at 100 residents went from 4,667 ns to 11,416 ns.
With borrowed facts it is 2,583 ns. Compared with before, all 24 single-victim
rows improved (16–59% lower median per insert and mean per victim). Multi-victim
mean time per victim fell 41–87%. At 10,000 residents LRU fell from 215,010 to
28,269 ns per victim (87%) under byte pressure. Below-bound partitioned median
inserts improved 40–56%. No row regressed in median per insert or mean per victim.
These are workload measurements, not guarantees. Policy selection and contest still
scan the residents, and ordered removals still shift slice elements.

#### Enforcement snapshot construction

A separate instrumented release run of the same harness brackets each enforcement
key/fact collection with `Instant::now()` and `elapsed()`. In the baseline this covers
every key collection and every fact build off those keys, including the final
within-bound partition check. In the rework it covers the combined key/fact build,
or the facts-only build below the aggregate bound and the deferred key collection
if needed. Sum these intervals per timed store, reset before the next sample, and
divide the totals by timed stores or actual victims. The timers include vector
allocation but exclude admission/contest construction, policy calls, ordered
removal, accounting and vector destruction. They add timer overhead and were not
present in the end-to-end measurements above. Cells below are the range of the
per-policy means in nanoseconds, with per insert first and per actual victim second.

| Policies | Workload | Residents | Before per insert; per victim | After per insert; per victim |
|---|---|---:|---|---|
| Non-partitioned | single | 100 | 1810–5020; 1810–5020 | 781–839; 781–839 |
| Non-partitioned | multi | 100 | 17785–44812; 1778–4481 | 827–845; 82–84 |
| Partitioned children | single | 100 | 4483–4826; 4483–4826 | 706–785; 706–785 |
| Partitioned children | multi | 100 | 20650–23258; 2065–2325 | 760–862; 76–86 |
| Partitioned children | below | 100 | 2564–2849; — | 610–787; — |
| Non-partitioned | single | 1000 | 21689–22214; 21689–22214 | 8191–8977; 8191–8977 |
| Non-partitioned | multi | 1000 | 217654–225595; 21765–22559 | 8016–8895; 801–889 |
| Partitioned children | single | 1000 | 44027–45929; 44027–45929 | 6056–6833; 6056–6833 |
| Partitioned children | multi | 1000 | 235102–248533; 23510–24853 | 6043–6135; 604–613 |
| Partitioned children | below | 1000 | 22058–22670; — | 5277–5339; — |
| Non-partitioned | single | 10000 | 216189–218918; 216189–218918 | 56581–56783; 56581–56783 |
| Non-partitioned | multi | 10000 | 2169873–2193656; 216987–219365 | 56774–57802; 5677–5780 |
| Partitioned children | single | 10000 | 420164–508050; 420164–508050 | 61733–77289; 61733–77289 |
| Partitioned children | multi | 10000 | 2376130–2680870; 237613–268087 | 67602–72820; 6760–7282 |
| Partitioned children | below | 10000 | 194004–241477; — | 61354–62293; — |

Selection and contest were not independently timed. Allocations, bytes allocated,
lock time, throughput, hit-heavy and scan/working-set traces, and energy were not
measured. No fraction of the external 23 µs is inferred from this different workload.

## Recommendation and follow-up

If step 2 is approved, prototype per-cache ordered state for LRU, FIFO and
CostAware and partition accounting, contingent on exact equivalence and end-to-end results.
Treat batching as a separate opt-in experiment after measuring ScanResistant's contest cost
and hit-rate tradeoff. Set the API's identity, tie, lock, nested-partition and invalid-result
contracts in review; build the benchmark harness and differential tests with the respective
implementation PRs. Brian's approval is required before each step; no implementation or
follow-up item is authorized by this note alone.
