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
The table gives medians of the nine fitted coefficients and of their ratios to
the fresh evaluation measured in the same process. A fraction of 0.10 means
one tenth of the fresh evaluation time.

| Cone validity | Depth | Fixed (µs) | Per entry (µs) | Fixed / fresh | Per entry / fresh |
| --- | ---: | ---: | ---: | ---: | ---: |
| Off | 1 | 0.155 | 0.000032 | 0.095 | 0.000020 |
| Off | 3 | 0.153 | 0.000024 | 0.091 | 0.000015 |
| Off | 6 | 0.151 | 0.000027 | 0.094 | 0.000016 |
| On | 1 | 0.304 | 0.016310 | 0.159 | 0.008595 |
| On | 3 | 0.242 | 0.016341 | 0.126 | 0.008239 |
| On | 6 | 0.193 | 0.016883 | 0.094 | 0.008525 |

Median fresh evaluation was 1.67 µs with the cone off and 1.91 µs with it on.
Median zero-entry controls were 0.132 and 0.143 µs, respectively. The tiny
off slopes are descriptive fits, not a resolved per-entry cost. A no-listener
cut with the cone off records the cut without visiting the dependent rows.
With it on, the slope is roughly 16–17 ns per entry in this fixture, which has
one visited set per dropped entry.

At depth 3 with the cone on, the median measured points were 0.398 µs at
12 entries and 6.518 µs at 384. Across runs the fitted fixed cost at that
depth ranged from 0.211 to 0.315 µs and the slope from 0.0144 to 0.0168 µs per
entry. One depth-6 run's 384-entry point took 18.64 µs, versus 6.68 µs at the
median, and pulled that run's fitted intercept below zero. The medians include
that run. The intercepts are extrapolations and should not be read as evidence
that deeper trees reduce the fixed work.

## Implication for fine threads

At depth 3 the measured fixed cost is below the earlier 1.2–8 µs range used
to motivate the comparison, but the full cost of a large cone cut can still be
in that range. For these no-listener cuts, use the fixed cost against the
number of cuts and, with the cone on, the slope against the total entries
invalidated. If fine threads triple the cut count, the two additional fixed
charges per coarse cut are about 0.31 µs with the cone off or 0.48 µs with it
on. With the cone on, any reduction in total dropped entries also saves walk
work in this model. Compare those costs with the recomputations actually
avoided. This benchmark does not measure how often invalidated entries are read
again, listener costs, or other graph shapes where multiple cache entries can
share sets.
