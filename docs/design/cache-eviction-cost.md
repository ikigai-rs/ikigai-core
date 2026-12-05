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
`a91ba78` and again with step 1. Pop!_OS 24.04 LTS, Linux 7.2.15 x86_64, Intel
Core i7-11800H (16 logical CPUs), rustc 1.100.1/LLVM 23.1.5, system allocator,
Cargo 1.100.1 release defaults and no
RUSTFLAGS. The machine was shared and not isolated; variability and interference limit
comparisons. Each row has 5 warmups and 20 timed stores. Equal residents are 64 bytes;
byte pressure inserts 640 bytes and restores the working set outside timing. The cost
of the larger candidate is 100 ms versus 1 ms for a resident, to avoid CostAware simply
evicting the candidate. For ScanResistant, all residents are hit outside timing so the
protected segment yields and each timed candidate is admitted; replacements and refills
are hit too. This is a protected working set, not a cold scan. Partitioned uses the named
child for the rest partition. Below-bound adds 64-byte entries with room in both bounds.
Per-victim is total timed insertion time divided by actual victims; it includes contest
and admission work and is not selection time alone. A dash means no victims. Median and
min–max are nanoseconds per insert, followed by mean nanoseconds per victim and
admitted/victims. The raw summaries follow, with before and after side by side.

| Policy | Workload | Residents | Before median (min–max); per victim; admitted/victims | After median (min–max); per victim; admitted/victims |
|---|---|---:|---|---|
| lru | single | 100 | 5724 (5579–9287); 5949; 20/20 | 8627 (7947–23868); 9353; 20/20 |
| lru | multi | 100 | 42057 (33298–63851); 4203; 20/200 | 10087 (9864–22253); 1092; 20/200 |
| fifo | single | 100 | 4536 (4375–5164); 4571; 20/20 | 8075 (7965–8632); 8120; 20/20 |
| fifo | multi | 100 | 33247 (32914–39478); 3432; 20/200 | 10174 (9852–16099); 1085; 20/200 |
| cost | single | 100 | 4628 (4517–5041); 4663; 20/20 | 8206 (8002–8728); 8212; 20/20 |
| cost | multi | 100 | 35196 (34735–42147); 3634; 20/200 | 13249 (12123–20003); 1366; 20/200 |
| scan | single | 100 | 5159 (5014–5494); 5192; 20/20 | 8889 (8570–9369); 8907; 20/20 |
| scan | multi | 100 | 37125 (36449–46062); 3791; 20/200 | 14288 (13672–21512); 1499; 20/200 |
| partition-lru | single | 100 | 11401 (10773–13370); 11524; 20/20 | 12316 (11375–13397); 12119; 20/20 |
| partition-lru | multi | 100 | 53897 (51886–73691); 5588; 20/200 | 25187 (23408–40662); 2662; 20/200 |
| partition-lru | below | 100 | 9057 (7599–16396); —; 20/0 | 5482 (4716–19185); —; 20/0 |
| partition-fifo | single | 100 | 11671 (11354–12520); 11815; 20/20 | 12614 (11713–13724); 12513; 20/20 |
| partition-fifo | multi | 100 | 53155 (50959–73788); 5487; 20/200 | 24902 (24245–38341); 2616; 20/200 |
| partition-fifo | below | 100 | 8435 (7811–14511); —; 20/0 | 5375 (5067–13826); —; 20/0 |
| partition-cost | single | 100 | 11958 (11611–20896); 12461; 20/20 | 12532 (11908–15889); 12674; 20/20 |
| partition-cost | multi | 100 | 57181 (55753–69573); 5837; 20/200 | 28024 (25431–33011); 2804; 20/200 |
| partition-cost | below | 100 | 9286 (7681–14427); —; 20/0 | 5157 (4527–8229); —; 20/0 |
| partition-scan | single | 100 | 12823 (12445–16223); 13046; 20/20 | 13039 (12293–15660); 13238; 20/20 |
| partition-scan | multi | 100 | 59622 (57410–68627); 6008; 20/200 | 29067 (27237–36553); 2958; 20/200 |
| partition-scan | below | 100 | 8643 (7973–12227); —; 20/0 | 5296 (4918–8291); —; 20/0 |
| lru | single | 1000 | 41178 (39636–66123); 43580; 20/20 | 71650 (70026–94264); 74062; 20/20 |
| lru | multi | 1000 | 337522 (328457–344652); 33688; 20/200 | 88322 (83230–93436); 8798; 20/200 |
| fifo | single | 1000 | 41504 (41234–43897); 41641; 20/20 | 72210 (70817–77073); 72789; 20/20 |
| fifo | multi | 1000 | 339628 (337095–354571); 34184; 20/200 | 87930 (84835–95450); 8804; 20/200 |
| cost | single | 1000 | 43629 (43365–75168); 45309; 20/20 | 73595 (72522–76436); 73773; 20/20 |
| cost | multi | 1000 | 358855 (356792–365418); 35960; 20/200 | 105144 (102765–114305); 10561; 20/200 |
| scan | single | 1000 | 47932 (47537–49861); 47989; 20/20 | 77319 (75922–78913); 77282; 20/20 |
| scan | multi | 1000 | 374250 (364262–380846); 37344; 20/200 | 119991 (115862–125798); 12004; 20/200 |
| partition-lru | single | 1000 | 101330 (100020–103702); 101537; 20/20 | 99503 (95986–104434); 99435; 20/20 |
| partition-lru | multi | 1000 | 487501 (479785–497093); 48790; 20/200 | 194854 (186850–211372); 19767; 20/200 |
| partition-lru | below | 1000 | 59482 (58909–64318); —; 20/0 | 34974 (33178–36453); —; 20/0 |
| partition-fifo | single | 1000 | 102542 (101495–105046); 102639; 20/20 | 98507 (97665–100359); 98557; 20/20 |
| partition-fifo | multi | 1000 | 481082 (475175–501207); 48406; 20/200 | 191526 (186576–199417); 19184; 20/200 |
| partition-fifo | below | 1000 | 61961 (60458–95485); —; 20/0 | 35015 (33307–36452); —; 20/0 |
| partition-cost | single | 1000 | 105979 (104645–107903); 105991; 20/20 | 100261 (98722–102302); 100263; 20/20 |
| partition-cost | multi | 1000 | 507944 (502095–513026); 50785; 20/200 | 214388 (206117–229708); 21671; 20/200 |
| partition-cost | below | 1000 | 61512 (59655–63137); —; 20/0 | 35131 (33454–36489); —; 20/0 |
| partition-scan | single | 1000 | 112538 (109748–114110); 111900; 20/20 | 105783 (102562–108008); 105641; 20/20 |
| partition-scan | multi | 1000 | 523132 (519957–562117); 52658; 20/200 | 229319 (219281–237805); 22917; 20/200 |
| partition-scan | below | 1000 | 60838 (60050–62583); —; 20/0 | 35013 (33180–36572); —; 20/0 |
| lru | single | 10000 | 473871 (469488–774969); 489915; 20/20 | 866086 (855622–1190597); 884878; 20/20 |
| lru | multi | 10000 | 3770370 (3738295–3855999); 377528; 20/200 | 1047503 (1025090–1123062); 105107; 20/200 |
| fifo | single | 10000 | 471368 (468520–481101); 473588; 20/20 | 869475 (854538–891758); 869787; 20/20 |
| fifo | multi | 10000 | 3766569 (3735242–3818442); 376224; 20/200 | 1061386 (972696–1097116); 105283; 20/200 |
| cost | single | 10000 | 490986 (482626–494582); 489306; 20/20 | 882302 (869106–896073); 881406; 20/20 |
| cost | multi | 10000 | 3922879 (3868220–3976230); 392107; 20/200 | 1227098 (1191531–1271611); 123106; 20/200 |
| scan | single | 10000 | 546800 (543147–556978); 547584; 20/20 | 945694 (937330–965242); 948728; 20/20 |
| scan | multi | 10000 | 4188838 (4140645–4219685); 418050; 20/200 | 1427282 (1361360–1500884); 142732; 20/200 |
| partition-lru | single | 10000 | 1192562 (1111847–1226111); 1173368; 20/20 | 1250871 (1230739–1277640); 1249370; 20/20 |
| partition-lru | multi | 10000 | 5729251 (5692755–5852351); 575257; 20/200 | 2522184 (2446735–2622087); 252440; 20/200 |
| partition-lru | below | 10000 | 749371 (728933–763868); —; 20/0 | 523001 (483757–529031); —; 20/0 |
| partition-fifo | single | 10000 | 1226860 (1181110–1236179); 1208017; 20/20 | 1221736 (1192008–1240169); 1217921; 20/20 |
| partition-fifo | multi | 10000 | 5583564 (5543335–5645383); 558142; 20/200 | 2441316 (2357359–2504758); 243367; 20/200 |
| partition-fifo | below | 10000 | 742902 (736967–750492); —; 20/0 | 518769 (416370–801086); —; 20/0 |
| partition-cost | single | 10000 | 1139208 (1118998–1149689); 1133472; 20/20 | 1249962 (1229386–1276984); 1247334; 20/20 |
| partition-cost | multi | 10000 | 5930808 (5904352–6058925); 594000; 20/200 | 2874335 (2777402–2961237); 286646; 20/200 |
| partition-cost | below | 10000 | 717628 (711749–732466); —; 20/0 | 506952 (408627–514240); —; 20/0 |
| partition-scan | single | 10000 | 1304363 (1249563–1338546); 1298883; 20/20 | 1275432 (1262087–1296462); 1277688; 20/20 |
| partition-scan | multi | 10000 | 6191446 (6146495–6247124); 619288; 20/200 | 2813390 (2730797–2904174); 281981; 20/200 |
| partition-scan | below | 10000 | 747607 (735904–761733); —; 20/0 | 519143 (484060–527055); —; 20/0 |

At 10,000 residents, LRU multi-victim time fell from 377,528 to 105,107 ns
per actual victim (72%); its single-victim mean rose from 489,915 to 884,878 ns
(81%). At 100 residents the LRU single-victim mean rose from 5,949 to 9,353 ns
(57%). Ownership and construction still cost O(n) per call, so this step substantially
helps the multi-victim workload but regresses these single-victim workloads. Partition
and contest work remains. The shared machine and ranges limit the strength of these
comparisons; they are measurements, not a controlled performance guarantee.

Fact construction and selection time, allocations, bytes allocated, lock time, throughput,
hit-heavy and working-set traces, and energy were not measured separately. No fraction of
the external 23 µs measurement is inferred from this different machine and workload.

## Recommendation and follow-up

Approve and measure step 1 first. Then prototype per-cache ordered state for LRU, FIFO and
CostAware and partition accounting, contingent on exact equivalence and end-to-end results.
Treat batching as a separate opt-in experiment after measuring ScanResistant's contest cost
and hit-rate tradeoff. Set the API's identity, tie, lock, nested-partition and invalid-result
contracts in review; build the benchmark harness and differential tests with the respective
implementation PRs. Brian's approval is required before each step; no implementation or
follow-up item is authorized by this note alone.
