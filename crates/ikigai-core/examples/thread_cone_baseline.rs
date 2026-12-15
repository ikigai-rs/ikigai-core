//! The rest of the cone's baseline (ledger #4681, `docs/design/golden-thread-cost.md` §8.2.6):
//! what a hit, a cut and a resident entry cost today, under last-cut validity (§7.2), so the
//! cone's numbers can be read against measured behavior. `thread_chain`, `thread_fan_in` and
//! `thread_basis_reach` cover the stored miss and the merges; this program covers the rest.
//!
//! ```text
//! cargo run --release -p ikigai-core --example thread_cone_baseline
//! ```
//!
//! Pass `-- cut-cost` to run only the fixed/per-entry cut benchmark (ledger #4765),
//! described in `docs/design/cut-cost.md`. The default run keeps the original four tables:
//!
//! - **chain, by depth**: a chain of stored levels (`urn:chain:{n}` sources `n - 1`), the cache
//!   bounded at 4,096 entries so the whole chain up to 4,096 levels stays resident. A hit at the
//!   top; a cut of the leaf's name with no listener, which is what a cut holds the cache lock for
//!   today (the cut is recorded, nothing is searched); the same cut with a listener that hears
//!   everything, which holds the lock for one pass over every resident entry's set (C5); and the
//!   heap held per resident entry, read off a counting allocator.
//! - **cut storm**: four readers hit a stored entry that does not hang from the leaf while the
//!   leaf of a 1,000-level chain is cut 1,000 times; the readers' hit latency with and without
//!   the storm.
//! - **host shapes**, each run in process from this file rather than a live service:
//!   - *ledger read path*: `urn:ledger:list` sources 200 items, each declaring its own row
//!     thread, as a ledger lists items. A hit on the list, and an edit (cut one row's thread,
//!     read the list again: the list and one item recompute).
//!   - *spreadsheet*: a 40 × 26 grid where each cell sources the cell above it and the one to
//!     its left, and a total that sources the bottom row. Every edit cuts one cell and reads the
//!     total again, as the tutorial spreadsheet does on every keystroke.
//!   - *books graph*: a library of 20 books of 20 chapters of 10 sections, each section
//!     declaring its own thread, as a CMS composes a long document. Cold build, hit, and an
//!     edit of one section followed by a read of the library.
//!
//! - **race check, per shape** (ledger #4696, `docs/design/validate-and-retry.md` §7): the
//!   check validate-and-retry reads at the top, which every store already runs. Each host
//!   shape's top answer, with its real thread set, is offered to a cache of its own whose policy
//!   admits nothing, so the store returns right after the check: quiet (no cut since the
//!   snapshot), with 64 or 4,095 cuts of other live threads since it, and declined (a cut of one
//!   of its own threads, then 4,095 others, so the whole log is walked before it is found).
//!
//! `IKIGAI_CONE=1` measures with the cone deciding validity, and `IKIGAI_CUT_RETRIES=n` with
//! the kernels validating at the top (`Kernel::with_cut_retries(n)`, ledger #4724).
//!
//! Release builds only; single runs, so read the numbers within a few percent of noise.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, CacheBound, CacheKey, CachePolicy, Capability, EndpointSpace, EntryFacts, Iri,
    Kernel, ListenSpec, Lru, ReprCache, ReprType, Representation, Request, UriTemplate, Verb,
};

/// Bytes currently allocated by the process.
static LIVE: AtomicIsize = AtomicIsize::new(0);

struct Counting;

// SAFETY: every call is forwarded to `System` unchanged; the counter is a side effect only.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        // SAFETY: forwarded with the caller's layout.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
        // SAFETY: forwarded with the caller's pointer and layout.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LIVE.fetch_add(
            new_size as isize - layout.size() as isize,
            Ordering::Relaxed,
        );
        // SAFETY: forwarded with the caller's pointer and layout.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// How many times each hit or cut is timed.
const SAMPLES: u32 = 256;

/// Per-level stack for the chain's cold build, as `thread_chain` uses.
const STACK_PER_LEVEL: usize = 16 << 10;

fn iri(text: &str) -> Iri {
    Iri::parse(text).expect("an IRI")
}

fn binding(inv: &ikigai_core::Invocation, name: &str) -> u64 {
    inv.bindings
        .get(name)
        .and_then(|n| n.parse().ok())
        .expect("a number")
}

fn answer(declared: Option<String>) -> Representation {
    let answer = Representation::new(ReprType::new("text/plain"), b"x".to_vec()).cacheable();
    match declared {
        Some(thread) => answer.depends_on(thread),
        None => answer,
    }
}

fn kernel(space: EndpointSpace, bound: usize) -> Kernel {
    let kernel = Kernel::new(Arc::new(space))
        .with_cone_validity(cone())
        .with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(
            bound,
            usize::MAX,
        ))))
        .with_max_depth(u32::MAX / 2);
    match cut_retries() {
        Some(n) => kernel.with_cut_retries(n),
        None => kernel,
    }
}

fn bind(space: EndpointSpace, template: &str, endpoint: AsyncFnEndpoint) -> EndpointSpace {
    space.bind(UriTemplate::parse(template).expect("a template"), endpoint)
}

fn source(kernel: &Kernel, target: &str) -> Duration {
    let started = Instant::now();
    block_on(kernel.issue(Request::new(Verb::Source, iri(target)), &Capability::root()))
        .expect("the composition resolves");
    started.elapsed()
}

fn show(d: Duration) -> String {
    let nanos = d.as_nanos();
    if nanos >= 1_000_000 {
        format!("{:.2} ms", nanos as f64 / 1e6)
    } else {
        format!("{:.2} µs", nanos as f64 / 1e3)
    }
}

fn per(total: Duration, count: u32) -> String {
    show(total / count.max(1))
}

fn chain_space() -> EndpointSpace {
    let level = AsyncFnEndpoint::new("level", |inv| {
        let n = binding(inv, "n");
        Box::pin(async move {
            if n > 0 {
                inv.source(&iri(&format!("urn:chain:{}", n - 1))).await?;
            }
            Ok(answer(None))
        })
    });
    bind(EndpointSpace::new(), "urn:chain:{n}", level)
}

/// The chain to `depth`, every level resident; built one level per request.
fn chain(depth: u64) -> Kernel {
    let kernel = kernel(chain_space(), 4_096);
    for n in 0..=depth {
        source(&kernel, &format!("urn:chain:{n}"));
    }
    kernel
}

fn by_depth() {
    println!("### chain, by depth\n");
    println!(
        "| depth | hit | cut, no listener | cut, listener hears all | heap per resident entry | top's cone set (nodes, edges) |"
    );
    println!(
        "|------:|----:|-----------------:|------------------------:|------------------------:|------------------------------:|"
    );
    for depth in [10u64, 100, 1_000, 4_000] {
        let before = LIVE.load(Ordering::Relaxed);
        let kernel = chain(depth);
        let held = LIVE.load(Ordering::Relaxed) - before;
        let entries = depth + 1;
        let top = format!("urn:chain:{depth}");
        let shape =
            block_on(kernel.issue(Request::new(Verb::Source, iri(&top)), &Capability::root()))
                .expect("the top")
                .cone_shape()
                .map_or_else(|| "–".to_string(), |(n, e)| format!("{n}, {e}"));
        let hit: Duration = (0..SAMPLES).map(|_| source(&kernel, &top)).sum();
        // Distinct unrelated names would be cheaper; the leaf is what the cone pays most for.
        let started = Instant::now();
        for _ in 0..SAMPLES {
            kernel.cut("urn:chain:0");
        }
        let quiet = started.elapsed();
        let listener = kernel
            .listen(ListenSpec::new().prefix(""), &Capability::root())
            .expect("a root listener");
        let started = Instant::now();
        for _ in 0..SAMPLES {
            kernel.cut("urn:chain:0");
        }
        let heard = started.elapsed();
        drop(listener);
        println!(
            "| {depth} | {} | {} | {} | {} B | {shape} |",
            per(hit, SAMPLES),
            per(quiet, SAMPLES),
            per(heard, SAMPLES),
            held / entries as isize,
        );
        if cone() {
            println!("<!-- depth {depth}: {:?} -->", kernel.cone_census());
        }
    }
    println!();
}

/// Four readers hit `urn:chain:other` for `window`; their hits, sorted.
fn readers(kernel: &Arc<Kernel>, stop: &Arc<AtomicBool>) -> Vec<Duration> {
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let kernel = Arc::clone(kernel);
            let stop = Arc::clone(stop);
            std::thread::spawn(move || {
                let mut seen = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    seen.push(source(&kernel, "urn:other:0"));
                }
                seen
            })
        })
        .collect();
    let mut all: Vec<Duration> = handles
        .into_iter()
        .flat_map(|h| h.join().expect("a reader"))
        .collect();
    all.sort();
    all
}

fn quantile(sorted: &[Duration], q: f64) -> String {
    let at = ((sorted.len() as f64 - 1.0) * q).round() as usize;
    sorted.get(at).map_or_else(|| "–".into(), |d| show(*d))
}

fn cut_storm() {
    println!("### cut storm (1,000 cuts of a 1,000-level chain's leaf, four readers)\n");
    let other = AsyncFnEndpoint::new("other", |_| Box::pin(async { Ok(answer(None)) }));
    let space = bind(chain_space(), "urn:other:{n}", other);
    let kernel = Arc::new(kernel(space, 4_096));
    for n in 0..=1_000u64 {
        source(&kernel, &format!("urn:chain:{n}"));
    }
    source(&kernel, "urn:other:0");
    println!("| readers | hits | p50 | p99 | max | storm took |");
    println!("|--------|-----:|----:|----:|----:|-----------:|");
    for storm in [false, true] {
        let stop = Arc::new(AtomicBool::new(false));
        let (k, s) = (Arc::clone(&kernel), Arc::clone(&stop));
        let reading = std::thread::spawn(move || readers(&k, &s));
        let started = Instant::now();
        if storm {
            for _ in 0..1_000 {
                kernel.cut("urn:chain:0");
            }
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
        let took = started.elapsed();
        std::thread::sleep(Duration::from_millis(1));
        stop.store(true, Ordering::Relaxed);
        let hits = reading.join().expect("the readers");
        println!(
            "| {} | {} | {} | {} | {} | {} |",
            if storm { "during the storm" } else { "quiet" },
            hits.len(),
            quantile(&hits, 0.5),
            quantile(&hits, 0.99),
            quantile(&hits, 1.0),
            if storm { show(took) } else { "–".into() },
        );
    }
    println!();
}

fn ledger() -> Kernel {
    let item = AsyncFnEndpoint::new("item", |inv| {
        let i = binding(inv, "i");
        Box::pin(async move { Ok(answer(Some(format!("urn:ledger:row:{i}")))) })
    });
    let list = AsyncFnEndpoint::new("list", |inv| {
        Box::pin(async move {
            for i in 0..200 {
                inv.source(&iri(&format!("urn:ledger:item:{i}"))).await?;
            }
            Ok(answer(None))
        })
    });
    let space = bind(EndpointSpace::new(), "urn:ledger:item:{i}", item);
    let space = space.bind(ikigai_core::Exact::new("urn:ledger:list"), list);
    kernel(space, 4_096)
}

fn sheet() -> Kernel {
    let cell = AsyncFnEndpoint::new("cell", |inv| {
        let (r, c) = (binding(inv, "r"), binding(inv, "c"));
        Box::pin(async move {
            if r > 0 {
                inv.source(&iri(&format!("urn:sheet:{}:{c}", r - 1)))
                    .await?;
            }
            if c > 0 {
                inv.source(&iri(&format!("urn:sheet:{r}:{}", c - 1)))
                    .await?;
            }
            Ok(answer(None))
        })
    });
    let total = AsyncFnEndpoint::new("total", |inv| {
        Box::pin(async move {
            for c in 0..26 {
                inv.source(&iri(&format!("urn:sheet:39:{c}"))).await?;
            }
            Ok(answer(None))
        })
    });
    let space = bind(EndpointSpace::new(), "urn:sheet:{r}:{c}", cell);
    let space = space.bind(ikigai_core::Exact::new("urn:sheet:total"), total);
    // Each cell charges both predecessors, including their shared subtrees.
    // The total over the bottom row costs 2,703,342,303,382,594,077 requests.
    kernel(space, 4_096).with_max_requests(u64::MAX)
}

fn books() -> Kernel {
    let section = AsyncFnEndpoint::new("section", |inv| {
        let (b, c, s) = (binding(inv, "b"), binding(inv, "c"), binding(inv, "s"));
        Box::pin(async move { Ok(answer(Some(format!("urn:cms:text:{b}:{c}:{s}")))) })
    });
    let chapter = AsyncFnEndpoint::new("chapter", |inv| {
        let (b, c) = (binding(inv, "b"), binding(inv, "c"));
        Box::pin(async move {
            for s in 0..10 {
                inv.source(&iri(&format!("urn:cms:section:{b}:{c}:{s}")))
                    .await?;
            }
            Ok(answer(None))
        })
    });
    let book = AsyncFnEndpoint::new("book", |inv| {
        let b = binding(inv, "b");
        Box::pin(async move {
            for c in 0..20 {
                inv.source(&iri(&format!("urn:cms:chapter:{b}:{c}")))
                    .await?;
            }
            Ok(answer(None))
        })
    });
    let library = AsyncFnEndpoint::new("library", |inv| {
        Box::pin(async move {
            for b in 0..20 {
                inv.source(&iri(&format!("urn:cms:book:{b}"))).await?;
            }
            Ok(answer(None))
        })
    });
    let space = bind(EndpointSpace::new(), "urn:cms:section:{b}:{c}:{s}", section);
    let space = bind(space, "urn:cms:chapter:{b}:{c}", chapter);
    let space = bind(space, "urn:cms:book:{b}", book);
    let space = space.bind(ikigai_core::Exact::new("urn:cms:library"), library);
    kernel(space, 8_192)
}

/// Cold build, hit, and an edit (cut, read again), each per request, for a host shape whose
/// top is `top`; `edit(i)` names the thread the `i`-th edit cuts.
fn shape(name: &str, kernel: &Kernel, top: &str, edit: impl Fn(u32) -> String) {
    let before = LIVE.load(Ordering::Relaxed);
    let cold = source(kernel, top);
    let held = LIVE.load(Ordering::Relaxed) - before;
    let hit: Duration = (0..SAMPLES).map(|_| source(kernel, top)).sum();
    let mut cut = Duration::ZERO;
    let mut read = Duration::ZERO;
    for i in 0..SAMPLES {
        let started = Instant::now();
        kernel.cut(edit(i));
        cut += started.elapsed();
        read += source(kernel, top);
    }
    println!(
        "| {name} | {} | {} | {} | {} | {} | {} B |",
        kernel.cache_len(),
        show(cold),
        per(hit, SAMPLES),
        per(cut, SAMPLES),
        per(read, SAMPLES),
        held / kernel.cache_len().max(1) as isize,
    );
}

fn hosts() {
    println!("### host shapes\n");
    println!("| shape | entries | cold build | hit | cut | read after the cut | heap per entry |");
    println!("|-------|--------:|-----------:|----:|----:|-------------------:|---------------:|");
    shape("ledger read path", &ledger(), "urn:ledger:list", |i| {
        format!("urn:ledger:row:{}", (i * 37) % 200)
    });
    shape("spreadsheet", &sheet(), "urn:sheet:total", |i| {
        format!("urn:sheet:{}:{}", (i * 7) % 40, (i * 11) % 26)
    });
    shape("books graph", &books(), "urn:cms:library", |i| {
        format!("urn:cms:text:{}:{}:{}", i % 20, (i * 7) % 20, (i * 3) % 10)
    });
    println!();
}

/// A policy that admits nothing: a store it is offered returns right after the race check.
struct AdmitNothing;

impl CachePolicy for AdmitNothing {
    fn admit(&self, _: &EntryFacts<'_>) -> bool {
        false
    }

    fn victim(&self, _: &[EntryFacts<'_>]) -> Option<usize> {
        None
    }
}

/// The race check on `top`'s threads, per store: `SAMPLES` stores, each after a fresh snapshot,
/// when `own` a cut of one of them, and then `others` cuts of live threads outside it.
/// Only the store is timed.
fn check(top: &Representation, others: usize, own: bool) -> Duration {
    let cache = ReprCache::new(Arc::new(AdmitNothing));
    let member = top.threads().iter().next().cloned();
    // The other threads are held by a representation, as threads entries hang from are, so
    // each logged cut is judged by a live handle rather than looked up by name.
    let noise: Vec<String> = (0..others).map(|i| format!("urn:noise:{i}")).collect();
    let _held = noise
        .iter()
        .fold(answer(None), |held, name| held.depends_on(name.as_str()));
    let key = CacheKey::new(Request::new(Verb::Source, iri("urn:top")).id(), 0);
    let mut total = Duration::ZERO;
    for _ in 0..SAMPLES {
        let taken = cache.snapshot();
        if own {
            cache.cut(member.clone().expect("a thread"));
        }
        for name in &noise {
            cache.cut(name.as_str().into());
        }
        let offered = top.clone();
        let started = Instant::now();
        let stored = cache.store(key, "urn:top".into(), offered, taken, None);
        total += started.elapsed();
        assert!(!stored, "the policy admits nothing");
    }
    total / SAMPLES
}

fn race_check() {
    println!("### race check, per shape\n");
    println!(
        "| shape | threads | hit | quiet | 64 cuts since | 4,095 cuts since | declined after 4,095 |"
    );
    println!(
        "|-------|--------:|----:|------:|--------------:|-----------------:|---------------------:|"
    );
    let shapes: [(&str, Kernel, &str); 3] = [
        ("ledger read path", ledger(), "urn:ledger:list"),
        ("spreadsheet", sheet(), "urn:sheet:total"),
        ("books graph", books(), "urn:cms:library"),
    ];
    // The cut log holds 4,096 cuts (`CUT_LOG` in cache.rs): one more and a snapshot taken
    // before them reads as cut, with no walk at all.
    let most = 4_095;
    for (name, kernel, top) in shapes {
        let request = Request::new(Verb::Source, iri(top));
        let answer = block_on(kernel.issue(request, &Capability::root())).expect("it resolves");
        let hit: Duration = (0..SAMPLES).map(|_| source(&kernel, top)).sum();
        println!(
            "| {name} | {} | {} | {} | {} | {} | {} |",
            answer.threads().len(),
            per(hit, SAMPLES),
            show(check(&answer, 0, false)),
            show(check(&answer, 64, false)),
            show(check(&answer, most, false)),
            show(check(&answer, most, true)),
        );
    }
    println!();
}

const CUT_THREAD: &str = "urn:cut-cost:shared";
const CUT_BATCHES: usize = 7;
const CUTS_PER_BATCH: u32 = 32;

fn cut_cost_space() -> EndpointSpace {
    // Each branch is a chain. Its leaf declares the common thread, and each level
    // above it inherits that dependency by sourcing its child.
    let control = AsyncFnEndpoint::new("unrelated control", |_| {
        Box::pin(async { Ok(answer(None)) })
    });
    let level = AsyncFnEndpoint::new("cut cost level", |inv| {
        let (branch, level) = (binding(inv, "branch"), binding(inv, "level"));
        Box::pin(async move {
            if level == 1 {
                Ok(answer(Some(CUT_THREAD.to_owned())))
            } else {
                inv.source(&iri(&format!("urn:cut-cost:{branch}:{}", level - 1)))
                    .await?;
                Ok(answer(None))
            }
        })
    });
    let space = EndpointSpace::new().bind(ikigai_core::Exact::new("urn:cut-cost:control"), control);
    bind(space, "urn:cut-cost:{branch}:{level}", level)
}

/// The median of batch means, in microseconds. Setup and assertions are untimed.
fn cut_sample(mut sample: impl FnMut() -> Duration) -> f64 {
    for _ in 0..CUTS_PER_BATCH {
        sample();
    }
    let mut means: [f64; CUT_BATCHES] = std::array::from_fn(|_| {
        let elapsed: Duration = (0..CUTS_PER_BATCH).map(|_| sample()).sum();
        elapsed.as_secs_f64() * 1e6 / f64::from(CUTS_PER_BATCH)
    });
    means.sort_by(f64::total_cmp);
    means[CUT_BATCHES / 2]
}

fn cut_point(depth: usize, entries: usize) -> f64 {
    assert_eq!(entries % depth, 0);
    let kernel = kernel(cut_cost_space(), entries + 1);
    let cap = Capability::root();
    let control = Request::new(Verb::Source, iri("urn:cut-cost:control"));
    block_on(kernel.issue(control.clone(), &cap)).expect("the unrelated control entry");
    let requests: Vec<_> = (0..entries / depth)
        .flat_map(|branch| {
            (1..=depth).map(move |level| {
                Request::new(Verb::Source, iri(&format!("urn:cut-cost:{branch}:{level}")))
            })
        })
        .collect();
    // Start after the cut log reaches capacity so its allocations do not depend
    // on where a sample happens to fall in the log's growth.
    for _ in 0..4_096 {
        kernel.cut(CUT_THREAD);
    }

    let cone_on = cone();
    cut_sample(|| {
        for (i, request) in requests.iter().enumerate() {
            let fresh = block_on(kernel.issue(request.clone(), &cap)).expect("a tree entry");
            let level = i % depth + 1;
            assert_eq!(fresh.cone_shape(), cone_on.then_some((level, level - 1)));
            assert!(
                kernel.is_cached(request, &cap),
                "tree entry must be usable before cut"
            );
        }
        assert_eq!(kernel.cache_len(), entries + 1);
        let started = Instant::now();
        kernel.cut(CUT_THREAD);
        let elapsed = started.elapsed();
        // Cuts invalidate entries lazily, rather than removing the resident rows.
        assert_eq!(kernel.cache_len(), entries + 1);
        for request in &requests {
            assert!(
                !kernel.is_cached(request, &cap),
                "tree entry must be unusable after cut"
            );
        }
        assert!(
            kernel.is_cached(&control, &cap),
            "unrelated entry must survive cut"
        );
        elapsed
    })
}

fn cheap_evaluation() -> f64 {
    let kernel = kernel(cut_cost_space(), 1);
    let request = Request::new(Verb::Source, iri("urn:cut-cost:0:1"));
    let cap = Capability::root();
    // Prime routing and admission so this measures reevaluating a stale entry.
    block_on(kernel.issue(request.clone(), &cap)).expect("the cheap endpoint");
    cut_sample(|| {
        kernel.cut(CUT_THREAD);
        assert!(!kernel.is_cached(&request, &cap));
        let request = request.clone();
        let started = Instant::now();
        let result = block_on(kernel.issue(request, &cap));
        let elapsed = started.elapsed();
        std::hint::black_box(result.expect("the cheap endpoint"));
        elapsed
    })
}

/// Least-squares fit of cut time in microseconds against entries invalidated.
fn fit_cut(points: &[(f64, f64)]) -> (f64, f64) {
    let count = points.len() as f64;
    let mean_x = points.iter().map(|p| p.0).sum::<f64>() / count;
    let mean_y = points.iter().map(|p| p.1).sum::<f64>() / count;
    let slope = points
        .iter()
        .map(|(x, y)| (x - mean_x) * (y - mean_y))
        .sum::<f64>()
        / points
            .iter()
            .map(|(x, _)| (x - mean_x).powi(2))
            .sum::<f64>();
    (mean_y - slope * mean_x, slope)
}

fn cut_cost() {
    let fresh = cheap_evaluation();
    println!(
        "### Cut cost without listeners (cone {})",
        if cone() { "on" } else { "off" }
    );
    println!("Fresh evaluation of the cheap endpoint: {fresh:.4} µs.\n");
    println!("| Depth | Entries invalidated | Cut time (µs) |");
    println!("| ---: | ---: | ---: |");
    let mut fits = Vec::new();
    let empty = cut_point(1, 0);
    for depth in [1, 3, 6] {
        println!("| {depth} | 0 | {empty:.4} |");
        let points = [12, 24, 48, 96, 192, 384].map(|entries| {
            let time = cut_point(depth, entries);
            println!("| {depth} | {entries} | {time:.4} |");
            (entries as f64, time)
        });
        fits.push((depth, fit_cut(&points)));
    }

    println!(
        "\n| Depth | Fixed cost (µs) | Cost per entry (µs) | Fixed / fresh | Per entry / fresh |"
    );
    println!("| ---: | ---: | ---: | ---: | ---: |");
    for (depth, (fixed, per_entry)) in fits {
        println!(
            "| {depth} | {fixed:.4} | {per_entry:.6} | {:.4} | {:.6} |",
            fixed / fresh,
            per_entry / fresh,
        );
    }
}

/// Whether the cone decides validity (ledger #4681, Step 4): set `IKIGAI_CONE=1` to measure
/// with the switch on; unset, today's path, as on main.
fn cone() -> bool {
    std::env::var_os("IKIGAI_CONE").is_some()
}

/// Whether the kernels validate at the top (ledger #4724): set `IKIGAI_CUT_RETRIES=n` to
/// measure with `Kernel::with_cut_retries(n)`; unset, the setting is off, as on main.
fn cut_retries() -> Option<u32> {
    std::env::var("IKIGAI_CUT_RETRIES")
        .ok()
        .map(|n| n.parse().expect("IKIGAI_CUT_RETRIES is a number"))
}

fn main() {
    if cone() {
        println!("cone validity ON (IKIGAI_CONE)\n");
    }
    if let Some(n) = cut_retries() {
        println!("validate at the top ON: with_cut_retries({n}) (IKIGAI_CUT_RETRIES)\n");
    }
    if std::env::args().nth(1).as_deref() == Some("cut-cost") {
        cut_cost();
        return;
    }
    let worker = std::thread::Builder::new()
        .stack_size(5_000 * STACK_PER_LEVEL)
        .spawn(|| {
            by_depth();
            hosts();
            race_check();
        })
        .expect("a benchmark thread");
    worker.join().expect("the benchmark ran");
    let storm = std::thread::Builder::new()
        .stack_size(2_000 * STACK_PER_LEVEL)
        .spawn(cut_storm)
        .expect("a storm thread");
    storm.join().expect("the storm ran");
}
