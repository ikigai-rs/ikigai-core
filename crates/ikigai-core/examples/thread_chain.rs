//! The dependency-set chain benchmark (ledger #4578): what one request costs at the top of
//! a chain of endpoints, each sourcing the one below it, when the answers are stored and
//! when they are not. The before and after of any change to how threads are carried
//! (`docs/design/golden-thread-cost.md`) is read off this program's table.
//!
//! ```text
//! cargo run --release -p ikigai-core --example thread_chain
//! THREAD_CHAIN_DEPTHS=1000,8000,32000 cargo run --release -p ikigai-core --example thread_chain
//! THREAD_CHAIN_OVERLAP_COUNTING=1 cargo run --release -p ikigai-core --example thread_chain
//! THREAD_CHAIN_CLEAN_REUSE=1 cargo run --release -p ikigai-core --example thread_chain
//! ```
//!
//! `urn:chain:N` sources `urn:chain:N-1`, down to a leaf at `urn:chain:0`. Three numbers
//! per depth D:
//!
//! - **stored, miss**: the chain is first built level by level (each request computes one
//!   new level, its sub-request a cache hit on the level below), then the next levels are
//!   requested once each. One invocation and one cache hit per request, so this is the
//!   kernel's cost per request at depth D. Today it carries D + 1 threads.
//! - **stored, hit**: the top level requested again: the stored entry, checked edge by edge;
//!   and again after one unrelated cut, when each edge's check is a real table lookup.
//! - **not stored**: the same chain with answers that are never stored, requested cold:
//!   D invocations in one request, reported per invocation. Its answers carry no threads,
//!   so this is what depth alone costs.
//!
//! With `THREAD_CHAIN_CLEAN_REUSE=1` the kernel runs with clean reuse on
//! (`Kernel::with_clean_reuse`, ledger #4581) under a nesting budget of [`CLEAN_BUDGET`]
//! instead of an unbounded one: the stored chain still builds to any depth, one level per
//! request over a clean hit, and the cold unstored chain is refused at the budget.
//!
//! The cache is bounded at 64 entries (only the level below is ever read), so memory
//! stays at about 64 × D thread edges and eviction cost is constant; the default bound is
//! 4,096 entries. A release build is what the numbers mean: a debug build's frames are
//! several times larger and its copies several times slower.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, CacheBound, Capability, EndpointSpace, Iri, Kernel, Lru, ReprType,
    Representation, Request, UriTemplate, Verb,
};

/// How many fresh levels the miss is timed over, and how many hits.
const SAMPLES: u32 = 64;

/// Generous per-level stack for the cold, unstored chain: about 5.5 KiB is used per level
/// in a release build (ledger #4578), so a 2 MiB thread holds about 380.
const STACK_PER_LEVEL: usize = 16 << 10;

/// The nesting budget under clean reuse: what one level over a hit needs, with room.
const CLEAN_BUDGET: u32 = 8;

fn clean_reuse() -> bool {
    std::env::var("THREAD_CHAIN_CLEAN_REUSE").is_ok_and(|v| v == "1")
}

fn overlap_counting() -> bool {
    std::env::var("THREAD_CHAIN_OVERLAP_COUNTING").is_ok_and(|v| v == "1")
}

fn chain(stored: bool) -> Kernel {
    let level = AsyncFnEndpoint::new("level", move |inv| {
        let n: u64 = inv
            .bindings
            .get("n")
            .and_then(|n| n.parse().ok())
            .expect("a level number");
        Box::pin(async move {
            let answer = if n == 0 {
                Representation::new(ReprType::new("text/plain"), b"leaf".to_vec())
            } else {
                let below = Iri::parse(format!("urn:chain:{}", n - 1)).expect("an IRI");
                inv.source(&below).await?
            };
            Ok(if stored { answer.cacheable() } else { answer })
        })
    });
    let space = EndpointSpace::new().bind(UriTemplate::parse("urn:chain:{n}").unwrap(), level);
    let kernel = Kernel::new(Arc::new(space))
        .with_cone_validity(cone())
        .with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(64, usize::MAX))));
    let kernel = if overlap_counting() {
        kernel.with_overlap_counting(true)
    } else {
        kernel
    };
    if clean_reuse() {
        // A clean hit is served at any depth (ledger #4581), so one level over the hit on
        // the level below is all a request needs.
        return kernel.with_max_depth(CLEAN_BUDGET).with_clean_reuse(true);
    }
    // A cached level counts the depth below it (δ, ledger #3792): without a budget this
    // large the hit on level D-1 would be refused at the default of 64.
    kernel.with_max_depth(u32::MAX / 2)
}

fn issue(kernel: &Kernel, n: u64) -> ikigai_core::Result<ikigai_core::Representation> {
    let target = Iri::parse(format!("urn:chain:{n}")).expect("an IRI");
    block_on(kernel.issue(Request::new(Verb::Source, target), &Capability::root()))
}

fn source(kernel: &Kernel, n: u64) {
    issue(kernel, n).expect("the chain resolves");
}

fn per(total: Duration, count: u32) -> String {
    let nanos = total.as_nanos() / u128::from(count.max(1));
    if nanos >= 1_000_000 {
        format!("{:.2} ms", nanos as f64 / 1e6)
    } else {
        format!("{:.2} µs", nanos as f64 / 1e3)
    }
}

/// The stored chain at depth `depth`: per request, a miss, a hit, and a hit after one
/// unrelated cut.
fn stored(depth: u64) -> (String, String, String) {
    let kernel = chain(true);
    for n in 0..depth {
        source(&kernel, n);
    }
    let started = Instant::now();
    for n in depth..depth + u64::from(SAMPLES) {
        source(&kernel, n);
    }
    let miss = per(started.elapsed(), SAMPLES);
    let top = depth + u64::from(SAMPLES) - 1;
    let started = Instant::now();
    for _ in 0..SAMPLES {
        source(&kernel, top);
    }
    let hit = per(started.elapsed(), SAMPLES);
    // One unrelated cut: the generations table is no longer empty, so every edge a hit
    // checks is a real lookup (an empty table answers without hashing).
    kernel.cut("urn:elsewhere");
    let started = Instant::now();
    for _ in 0..SAMPLES {
        source(&kernel, top);
    }
    (miss, hit, per(started.elapsed(), SAMPLES))
}

/// The unstored chain at depth `depth`, cold, per invocation: the best of three. Under
/// clean reuse's small budget it is refused, which is the point: nothing is cached.
fn unstored(depth: u64) -> String {
    let kernel = chain(false);
    if clean_reuse() {
        return match issue(&kernel, depth) {
            Err(ikigai_core::Error::DepthExceeded { .. }) => {
                format!("refused at budget {CLEAN_BUDGET}")
            }
            other => panic!("the cold chain under a small budget: {other:?}"),
        };
    }
    let best = (0..3)
        .map(|_| {
            let started = Instant::now();
            source(&kernel, depth);
            started.elapsed()
        })
        .min()
        .expect("three runs");
    per(best, u32::try_from(depth + 1).unwrap_or(u32::MAX))
}

/// Whether the cone decides validity (ledger #4681, Step 4): set `IKIGAI_CONE=1` to measure
/// with the switch on; unset, today's path, as on main.
fn cone() -> bool {
    std::env::var_os("IKIGAI_CONE").is_some()
}

fn main() {
    if overlap_counting() {
        println!("overlap counting on (THREAD_CHAIN_OVERLAP_COUNTING)\n");
    }
    if cone() {
        println!("cone validity ON (IKIGAI_CONE)\n");
    }
    let depths: Vec<u64> = std::env::var("THREAD_CHAIN_DEPTHS")
        .ok()
        .map(|list| {
            list.split(',')
                .map(|d| d.trim().parse().expect("a depth"))
                .collect()
        })
        .unwrap_or_else(|| vec![1_000, 2_000, 4_000, 8_000]);
    let deepest = depths.iter().copied().max().unwrap_or(0) as usize;
    let stack = (deepest + 1_000) * STACK_PER_LEVEL;
    let worker = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            if clean_reuse() {
                println!("clean reuse on, nesting budget {CLEAN_BUDGET}\n");
            }
            println!(
                "| depth | stored, miss | stored, hit | stored, hit after a cut | not stored, per invocation |"
            );
            println!("|------:|-------------:|------------:|------------------------:|---------------------------:|");
            for depth in depths {
                let (miss, hit, after) = stored(depth);
                println!("| {depth} | {miss} | {hit} | {after} | {} |", unstored(depth));
            }
        })
        .expect("a benchmark thread");
    worker.join().expect("the benchmark ran");
}
