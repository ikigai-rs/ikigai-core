# Fixed and per-entry cost of one thread cut

Ledger #4765. This extends the [cone lock-hold benchmark](cone-lock-hold.md#6-measurements-the-prototype-thread_cone_baseline-release-one-run-each)
with a refill before each timed cut. The old chain sweep repeatedly cuts the same
leaf without refilling, so the first cut invalidates entries and later cuts
mostly measure repeat cuts of an already-invalid cone. It also changes depth
and entry count together.

## Reproduce

From the repository root, run both settings in release mode:

```sh
unset IKIGAI_CONE IKIGAI_CUT_RETRIES
cargo run --release -p ikigai-core --example thread_cone_baseline -- cut-cost
IKIGAI_CONE=1 cargo run --release -p ikigai-core --example thread_cone_baseline -- cut-cost
```

The cut thread is shared by the leaves of a tree of chains. At depth *d*, there
are *N/d* branches of *d* cached endpoints each, with the first endpoint depending
on the shared thread and each subsequent endpoint sourcing the preceding one.
Depth counts cached endpoints along a branch, so depth 1 is direct dependency on
the thread. For each depth (1, 3, 6), the example measures *N* = 12, 24, 48, 96,
192, and 384 total dependent entries. An unrelated resident entry is a control.

The example fills the cut log once per data point, skips a warm-up batch, and
takes the median of seven batch means of 32 timed cuts each. Before every cut it
refills the tree and verifies all *N* entries are usable. With the cone on it
also checks the answer sets have the expected depth. After every cut it verifies
all *N* are unusable, the unrelated entry still hits, and the resident count is
unchanged. Here **dropped** means no longer usable, not physically removed.

Only the synchronous call to `Kernel::cut` is timed. There are no listeners,
aliases, or concurrent readers. With the cone on, this includes the walk and
frontier publication, even though the walk runs outside the cache lock. It is not
a measurement of lock hold time or of later work to replace stale entries. It
uses the existing example's counting allocator.

An ordinary least-squares line fits cut time against *N* at each depth and switch
setting. The intercept is the fixed cost and the slope is the incremental cost
per dropped entry. The example also times an empty cut (no dependent entries),
but excludes it from the fit because it takes a different path, with no live
thread handle or cone sets for that name. The reference evaluation is a fresh
`Source` through the same kernel setup after cutting a one-entry tree, including
lookup, execution of the one-byte leaf endpoint, and cache admission. The cut
that makes that lookup miss is not timed as part of the evaluation.

## Results

Apple M5 Pro (arm64), macOS 27.2.1 (26B131), rustc 1.100.1, release profile
with default features. Nine process runs per setting, alternating off and on.
Each row gives the median of nine independent fits, with the minimum and maximum
in brackets for the coefficients and fit quality. The fractions are medians of
the ratios to the fresh evaluation measured in the same process. A fraction of
0.10 means one tenth of the fresh evaluation time. For each run, R² is one minus
the residual sum of squares divided by the total sum of squares, computed from
the six printed timings (excluding the empty control).

| Cone validity | Depth | Fixed (µs) [min, max] | Per entry (µs) [min, max] | Fixed / fresh | Per entry / fresh | R² [min, max] |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Off | 1 | 0.1544 [0.1495, 0.2343] | 0.000021 [−0.000246, 0.000039] | 0.0975 | 0.000013 | 0.3487 [0.1671, 0.8447] |
| Off | 3 | 0.1508 [0.1445, 0.1638] | 0.000024 [0.000016, 0.000111] | 0.0946 | 0.000016 | 0.4678 [0.0951, 0.8768] |
| Off | 6 | 0.1524 [0.1479, 0.1596] | 0.000017 [−0.000002, 0.000033] | 0.0959 | 0.000007 | 0.3465 [0.0007, 0.6936] |
| On | 1 | 0.3038 [0.2166, 0.3314] | 0.016421 [0.015914, 0.018105] | 0.1570 | 0.008482 | 0.9999 [0.9986, 1.0000] |
| On | 3 | 0.2431 [0.1439, 0.3511] | 0.016168 [0.014430, 0.020545] | 0.1246 | 0.008185 | 0.9996 [0.9956, 0.9997] |
| On | 6 | 0.2084 [0.1371, 0.2802] | 0.016189 [0.014960, 0.021448] | 0.1021 | 0.008281 | 0.9996 [0.9990, 1.0000] |

Median fresh evaluation was 1.58 µs with the cone off and 1.93 µs with it on.
Median zero-entry controls were 0.124 and 0.146 µs, respectively. The small and
sometimes negative off slopes do not resolve an incremental cut-time cost.
With the cone off, a no-listener cut records the cut without visiting dependent
entries. Validation work is deferred, not eliminated. At lookup, the flat
validity check can [walk the recent cuts](cone-lock-hold.md#hit-memory) or check
the entry's dependency set against the last cut of each thread, whichever is
cheaper. More cuts between storing and reading an entry can lengthen the log
walk before the check switches to the dependency set. This benchmark does not
measure lookup validation time.

With the cone on, the median slope is about 16 ns per entry at all three
depths, with one visited set per dropped entry in this fixture. At depth 3,
the median measured cut was 0.391 µs at 12 entries and 6.425 µs at 384.
The intercepts are extrapolations and should not be read as evidence that
deeper trees reduce the fixed work.

## Implication for fine threads

At depth 3 the fixed cost is below the earlier 1.2–8 µs comparison range.
The [earlier endpoint timings](golden-thread-cost.md#1-the-claim-reproduced)
provide that scale, from about 1.2 µs for an unstored invocation to about 8 µs
for a stored hit at the deepest chain tested. Those are request timings, not
isolated cut timings. A large cone cut can still fall in that range.

If fine threads multiply the cut count by *k*, they add *k* − 1 cuts per coarse
cut. At depth 3 that adds about 0.151 × (*k* − 1) µs in fixed cut time with the
cone off, or 0.243 × (*k* − 1) µs with it on. With the cone on, subtract about
0.0162 µs for each entry that fine threads avoid dropping across those cuts.
With the cone off, the formula gives the cut-time part only. More cuts can
increase read-time validation work even if fewer entries become stale, and that
work is not measured here. Compare the cut-time difference and any read-time
difference with the recomputations actually avoided. This benchmark does not
measure how often invalidated entries are read again, listener costs, or graph
shapes where multiple cache entries can share sets.
