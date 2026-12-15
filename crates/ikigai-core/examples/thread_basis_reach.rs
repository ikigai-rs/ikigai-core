//! How far back a union's basis can be before it walks (ledger #4681): the containment
//! witnesses of `thread_set.rs` (`docs/design/golden-thread-cost.md` §8.2.5) remember at most
//! six sets a set was made from (`BASES`), so an accumulator that reads a chain more than six
//! set operations after it last read it merges by walking, linear in the set's size. This
//! program measures that cliff, the column the cone (§8.2.6) must make flat.
//!
//! ```text
//! cargo run --release -p ikigai-core --example thread_basis_reach
//! THREAD_BASIS_REACH_SIZES=1000,16000 cargo run --release -p ikigai-core --example thread_basis_reach
//! ```
//!
//! `urn:acc:{s}:{k}` sources `urn:acc:{s}:{k-1}` and then the chain at level `s × k`, so the
//! chain has grown by `s` steps since the accumulator last read it. Two chains:
//!
//! - **plain**: each step sources the one below and adds its own target name, one set
//!   operation per step. Stride 6 is six operations back, stride 7 is seven.
//! - **declaring**: each step also declares one thread of its own (`depends_on`), two set
//!   operations per step. Stride 3 is six operations back, stride 4 is eight.
//!
//! Each column is the cost of one accumulator request when the accumulator holds about N
//! threads of the chain (N / stride steps built), timed over fresh requests; each request also computes the chain's
//! `stride` new levels, each one level over a hit, which are timed with it. The cache is
//! bounded at 64 entries and the nesting budget is unbounded. Release builds only.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, CacheBound, Capability, EndpointSpace, Iri, Kernel, Lru, ReprType,
    Representation, Request, UriTemplate, Verb,
};

/// How many fresh requests each size is timed over.
const SAMPLES: u64 = 64;

/// The columns: chain, stride, and the set operations back that stride is.
const COLUMNS: [(&str, u64, u64); 4] = [
    ("plain", 6, 6),
    ("plain", 7, 7),
    ("declaring", 3, 6),
    ("declaring", 4, 8),
];

fn number(inv: &ikigai_core::Invocation, name: &str) -> u64 {
    inv.bindings
        .get(name)
        .and_then(|n| n.parse().ok())
        .expect("a level number")
}

fn iri(text: String) -> Iri {
    Iri::parse(text).expect("an IRI")
}

/// A chain step: sources the one below, and declares a thread of its own when `declares`.
fn step(chain: &'static str, declares: bool) -> AsyncFnEndpoint {
    AsyncFnEndpoint::new(chain, move |inv| {
        let n = number(inv, "n");
        Box::pin(async move {
            if n > 0 {
                inv.source(&iri(format!("urn:{chain}:{}", n - 1))).await?;
            }
            let answer =
                Representation::new(ReprType::new("text/plain"), b"step".to_vec()).cacheable();
            Ok(if declares {
                answer.depends_on(format!("urn:declared:{chain}:{n}"))
            } else {
                answer
            })
        })
    })
}

/// The accumulator over `chain` at `stride`.
fn accumulator(chain: &'static str) -> AsyncFnEndpoint {
    AsyncFnEndpoint::new("acc", move |inv| {
        let stride = number(inv, "s");
        let n = number(inv, "n");
        Box::pin(async move {
            if let Some(below) = n.checked_sub(1) {
                inv.source(&iri(format!("urn:acc:{chain}:{stride}:{below}")))
                    .await?;
            }
            inv.source(&iri(format!("urn:{chain}:{}", stride * n)))
                .await?;
            Ok(Representation::new(ReprType::new("text/plain"), b"acc".to_vec()).cacheable())
        })
    })
}

fn kernel() -> Kernel {
    let bind = |space: EndpointSpace, template: &str, endpoint: AsyncFnEndpoint| {
        space.bind(UriTemplate::parse(template).expect("a template"), endpoint)
    };
    let space = EndpointSpace::new();
    let space = bind(space, "urn:plain:{n}", step("plain", false));
    let space = bind(space, "urn:declaring:{n}", step("declaring", true));
    let space = bind(space, "urn:acc:plain:{s}:{n}", accumulator("plain"));
    let space = bind(space, "urn:acc:declaring:{s}:{n}", accumulator("declaring"));
    Kernel::new(Arc::new(space))
        .with_cone_validity(cone())
        .with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(64, usize::MAX))))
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

/// The accumulator over `chain` at `stride`, built until it holds about `size` of the chain's
/// threads, per request over the next steps.
fn measure(chain: &str, stride: u64, size: u64) -> String {
    let kernel = kernel();
    let steps = size / stride;
    for k in 0..steps {
        source(&kernel, format!("urn:acc:{chain}:{stride}:{k}"));
    }
    let timed = (steps..steps + SAMPLES)
        .map(|k| source(&kernel, format!("urn:acc:{chain}:{stride}:{k}")))
        .sum();
    per(timed, SAMPLES)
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
    let sizes: Vec<u64> = std::env::var("THREAD_BASIS_REACH_SIZES")
        .ok()
        .map(|list| {
            list.split(',')
                .map(|d| d.trim().parse().expect("a size"))
                .collect()
        })
        .unwrap_or_else(|| vec![1_000, 2_000, 4_000, 8_000, 16_000]);
    let mut header = String::from("| size |");
    let mut rule = String::from("|-----:|");
    for (chain, stride, back) in COLUMNS {
        header.push_str(&format!(" {chain}, stride {stride} ({back} ops back) |"));
        rule.push_str("---:|");
    }
    println!("{header}\n{rule}");
    for size in sizes {
        let mut row = format!("| {size} |");
        for (chain, stride, _) in COLUMNS {
            row.push_str(&format!(" {} |", measure(chain, stride, size)));
        }
        println!("{row}");
    }
}
