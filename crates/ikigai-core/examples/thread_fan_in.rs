//! The dependency-set fan-in benchmark (`docs/design/golden-thread-cost.md` §8): what one
//! request costs when a composite merges two large thread sets that were built separately.
//! `thread_chain` measures the chain, where each level adds one thread to one child's set;
//! this program measures the merge of two.
//!
//! ```text
//! cargo run --release -p ikigai-core --example thread_fan_in
//! THREAD_FAN_IN_SIZES=1000,4000,16000 cargo run --release -p ikigai-core --example thread_fan_in
//! ```
//!
//! Each column is the cost of one request at size N, over fresh requests whose two
//! sub-requests are cache hits; the request merges two sets of about N threads (2N for a
//! ladder rung):
//!
//! - **disjoint, interleaved**: two chains, `urn:left:{k}` and `urn:right:{k}`, built in
//!   alternation (left 0, right 0, left 1, …), so their threads were interned alternately and
//!   their ids interleave. `urn:join:{k}` sources both: one union of two sets that share no
//!   member.
//! - **disjoint, contiguous**: the same, but each chain is built whole before the other, so
//!   every id of one chain is below every id of the other. The control for interleaving.
//! - **ladder, one order**: `urn:same:{side}:{k}` (side `a` or `b`) sources `a` and then `b`
//!   at `k - 1`. Each answer depends on everything below it, and its two children's sets are
//!   equal but for one thread each. The recursive composition whose answers depend on most of
//!   what is below them, fanning in two large sets.
//! - **ladder, crossed**: the same ladder, `urn:crossed:{side}:{k}`, except that side `b`
//!   sources `b` before `a`. The same sets, merged in the other order on one side.
//! - **accumulator**: `urn:acc:{k}` sources `urn:acc:{k-1}` and then `urn:seq:{k}`, a chain
//!   built beside it. The accumulator already holds every thread of `seq:{k-1}` but none of
//!   its tree.
//! - **accumulator, stride 3**: the same, except that `urn:acc3:{k}` reads `urn:seq3:{3k}`, so
//!   the chain has grown by three threads since the accumulator last read it.
//!
//! The build column is the time to build the accumulator to N steps, one request per step:
//! quadratic in N when its per-request cost is linear in N, linear when that cost is flat.
//!
//! The joins' cache holds both chains whole; every other shape reads only the level below,
//! and its cache is bounded at 64 entries. The nesting budget is unbounded, because a cached
//! level counts the depth below it (δ, ledger #3792). Release builds only.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, CacheBound, Capability, EndpointSpace, Iri, Kernel, Lru, ReprType,
    Representation, Request, UriTemplate, Verb,
};

/// How many fresh requests each size is timed over.
const SAMPLES: u64 = 64;

fn number(inv: &ikigai_core::Invocation, name: &str) -> u64 {
    inv.bindings
        .get(name)
        .and_then(|n| n.parse().ok())
        .expect("a level number")
}

fn iri(text: String) -> Iri {
    Iri::parse(text).expect("an IRI")
}

fn fresh() -> Representation {
    Representation::new(ReprType::new("text/plain"), b"level".to_vec()).cacheable()
}

/// A chain level on `side`: sources the one below it.
fn chain(side: &'static str) -> AsyncFnEndpoint {
    AsyncFnEndpoint::new(side, move |inv| {
        let n = number(inv, "n");
        Box::pin(async move {
            if n > 0 {
                inv.source(&iri(format!("urn:{side}:{}", n - 1))).await?;
            }
            Ok(fresh())
        })
    })
}

/// A ladder rung of `ladder`: sources both sides of the rung below, `b` first when
/// `b_first`.
fn rung(ladder: &'static str, b_first: bool) -> AsyncFnEndpoint {
    AsyncFnEndpoint::new(ladder, move |inv| {
        let n = number(inv, "n");
        Box::pin(async move {
            if n > 0 {
                let order = if b_first { ["b", "a"] } else { ["a", "b"] };
                for side in order {
                    inv.source(&iri(format!("urn:{ladder}:{side}:{}", n - 1)))
                        .await?;
                }
            }
            Ok(fresh())
        })
    })
}

/// A fan-in of `first` and `second` at the same level `n`, or at `n - 1` for `first` when
/// `first_below` (the accumulator reading its previous value). `second` is read at
/// `stride × n`.
fn fan_in(
    first: &'static str,
    first_below: bool,
    second: &'static str,
    stride: u64,
) -> AsyncFnEndpoint {
    AsyncFnEndpoint::new(first, move |inv| {
        let n = number(inv, "n");
        Box::pin(async move {
            let at = if first_below {
                n.checked_sub(1)
            } else {
                Some(n)
            };
            if let Some(at) = at {
                inv.source(&iri(format!("urn:{first}:{at}"))).await?;
            }
            inv.source(&iri(format!("urn:{second}:{}", stride * n)))
                .await?;
            Ok(fresh())
        })
    })
}

/// The kernel, its cache bounded at `bound` entries.
fn kernel(bound: usize) -> Kernel {
    let bind = |space: EndpointSpace, template: &str, endpoint: AsyncFnEndpoint| {
        space.bind(UriTemplate::parse(template).expect("a template"), endpoint)
    };
    let space = EndpointSpace::new();
    let space = bind(space, "urn:left:{n}", chain("left"));
    let space = bind(space, "urn:right:{n}", chain("right"));
    let space = bind(space, "urn:seq:{n}", chain("seq"));
    let space = bind(space, "urn:seq3:{n}", chain("seq3"));
    let space = bind(space, "urn:join:{n}", fan_in("left", false, "right", 1));
    let space = bind(space, "urn:acc:{n}", fan_in("acc", true, "seq", 1));
    let space = bind(space, "urn:acc3:{n}", fan_in("acc3", true, "seq3", 3));
    let space = bind(space, "urn:same:a:{n}", rung("same", false));
    let space = bind(space, "urn:same:b:{n}", rung("same", false));
    let space = bind(space, "urn:crossed:a:{n}", rung("crossed", false));
    let space = bind(space, "urn:crossed:b:{n}", rung("crossed", true));
    Kernel::new(Arc::new(space))
        .with_cone_validity(cone())
        .with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(
            bound,
            usize::MAX,
        ))))
        // Each step pays for the entire cached accumulator and chain below it.
        .with_max_requests(u64::MAX)
        .with_max_depth(u32::MAX / 2)
}

fn source(kernel: &Kernel, target: String) -> Duration {
    let started = Instant::now();
    block_on(kernel.issue(Request::new(Verb::Source, iri(target)), &Capability::root()))
        .expect("the composition resolves");
    started.elapsed()
}

fn per(total: Duration, count: u64) -> String {
    let nanos = total.as_nanos() / u128::from(count.max(1));
    if nanos >= 1_000_000 {
        format!("{:.2} ms", nanos as f64 / 1e6)
    } else {
        format!("{:.2} µs", nanos as f64 / 1e3)
    }
}

/// The join over two chains of `size` levels, per request; `interleaved` builds the chains
/// in alternation, otherwise one after the other. The cache holds both chains whole, so
/// every join's two sub-requests are hits.
fn disjoint(size: u64, interleaved: bool) -> String {
    let levels = size + SAMPLES;
    let kernel = kernel(usize::try_from(4 * levels).unwrap_or(usize::MAX));
    if interleaved {
        for k in 0..levels {
            source(&kernel, format!("urn:left:{k}"));
            source(&kernel, format!("urn:right:{k}"));
        }
    } else {
        for side in ["left", "right"] {
            for k in 0..levels {
                source(&kernel, format!("urn:{side}:{k}"));
            }
        }
    }
    let timed = (size..levels)
        .map(|k| source(&kernel, format!("urn:join:{k}")))
        .sum();
    per(timed, SAMPLES)
}

/// `ladder` at `size` rungs, per request over the next rungs.
fn ladder(name: &str, size: u64) -> String {
    // Rung k costs 2^(k+1) - 2 sub-requests. Even the largest pool cannot
    // cover rung 64. Report this explicitly instead of timing a partial sample.
    if size > u64::BITS as u64 - SAMPLES / 2 {
        return "exceeds the 64-bit request limit".into();
    }
    let kernel = kernel(64);
    for k in 0..size {
        source(&kernel, format!("urn:{name}:a:{k}"));
        source(&kernel, format!("urn:{name}:b:{k}"));
    }
    let mut timed = Duration::ZERO;
    for k in size..size + SAMPLES / 2 {
        timed += source(&kernel, format!("urn:{name}:a:{k}"));
        timed += source(&kernel, format!("urn:{name}:b:{k}"));
    }
    per(timed, SAMPLES)
}

/// The accumulator `name` at `size` steps: per request over the next steps, and the time to
/// build it. Each step's request also computes the chain's new levels (each one level over a
/// hit), which are timed with it.
fn accumulator(name: &str, size: u64) -> (String, Duration) {
    let kernel = kernel(64);
    let started = Instant::now();
    for k in 0..size {
        source(&kernel, format!("urn:{name}:{k}"));
    }
    let build = started.elapsed();
    let timed = (size..size + SAMPLES)
        .map(|k| source(&kernel, format!("urn:{name}:{k}")))
        .sum();
    (per(timed, SAMPLES), build)
}

/// Whether the cone decides validity (ledger #4681, Step 4): set `IKIGAI_CONE=1` to measure
/// with the switch on; unset, today's path, as on main.
fn cone() -> bool {
    std::env::var_os("IKIGAI_CONE").is_some()
}

fn main() {
    if cone() {
        println!("cone validity ON (IKIGAI_CONE)\n");
    }
    let sizes: Vec<u64> = std::env::var("THREAD_FAN_IN_SIZES")
        .ok()
        .map(|list| {
            list.split(',')
                .map(|d| d.trim().parse().expect("a size"))
                .collect()
        })
        .unwrap_or_else(|| vec![32, 1_000, 2_000, 4_000, 8_000]);
    println!(
        "| size | disjoint, interleaved | disjoint, contiguous | ladder, one order | ladder, crossed | accumulator | accumulator, build | accumulator, stride 3 |"
    );
    println!(
        "|-----:|----------------------:|---------------------:|------------------:|----------------:|------------:|-------------------:|---------------------:|"
    );
    for size in sizes {
        let same = ladder("same", size);
        let crossed = ladder("crossed", size);
        let (acc, build) = accumulator("acc", size);
        let (acc3, _) = accumulator("acc3", size);
        let build = if build.as_millis() >= 1_000 {
            format!("{:.2} s", build.as_secs_f64())
        } else {
            format!("{} ms", build.as_millis())
        };
        println!(
            "| {size} | {} | {} | {same} | {crossed} | {acc} | {build} | {acc3} |",
            disjoint(size, true),
            disjoint(size, false),
        );
    }
}
