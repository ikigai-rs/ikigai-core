//! The resolution hot path's time (ledger #4672): what one nested request costs, so a change
//! to how `Kernel::issue_answer` is laid out (out-of-line helpers, to shrink its debug
//! frame) can be checked for a time regression in release.
//!
//! ```text
//! cargo run --release -p ikigai-core --example hot_path
//! HOT_PATH_OVERLAP_COUNTING=1 cargo run --release -p ikigai-core --example hot_path
//! HOT_PATH_PREFIX_SHADOW=1 cargo run --release -p ikigai-core --example hot_path
//! ```
//!
//! `HOT_PATH_PREFIX_SHADOW=1` turns the consulted-prefix shadow on in every kernel
//! (ledger #4984, `Kernel::with_prefix_shadow`), to time what it costs; without it the
//! switch is off, as by default.
//!
//! Three kinds of point, each the median of [`REPS`] timed runs in this process:
//!
//! - **chain D, not stored / stored**: `urn:chain:D` sources `urn:chain:D-1`, down to
//!   `urn:chain:0`, issued cold on a fresh kernel: D + 1 invocations in one request,
//!   reported per invocation. Not stored: the answers are never cacheable. Stored: every
//!   answer is cacheable, so each level also stores its entry.
//! - **hit at depth d**: an endpoint at depth d - 1 sources one stored leaf [`HITS`] times,
//!   reported per hit.
//! - **Ackermann A(3,10)**: `urn:ack:m:n` computes A(m, n) from its sub-requests, every
//!   answer cacheable, so the recursion is memoized by the kernel's cache. Issued cold on a
//!   fresh kernel, reported per request (every sub-request, hit or miss, plus the host's).
//!
//! A release build is what the numbers mean.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, CacheBound, Capability, EndpointSpace, Iri, Kernel, Lru, ReprType,
    Representation, Request, UriTemplate, Verb,
};

/// Timed runs per point; the median is reported.
const REPS: usize = 21;
/// Hits one driver invocation issues.
const HITS: u64 = 10_000;

fn text(bytes: Vec<u8>) -> Representation {
    Representation::new(ReprType::new("text/plain"), bytes)
}

fn iri(s: String) -> Iri {
    Iri::parse(s).expect("an IRI")
}

fn kernel(space: EndpointSpace) -> Kernel {
    let kernel = Kernel::new(Arc::new(space))
        .with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(
            1 << 20,
            usize::MAX,
        ))))
        .with_max_depth(u32::MAX / 2);
    let kernel = if std::env::var("HOT_PATH_PREFIX_SHADOW").is_ok_and(|value| value == "1") {
        kernel.with_prefix_shadow(true)
    } else {
        kernel
    };
    if std::env::var("HOT_PATH_OVERLAP_COUNTING").is_ok_and(|value| value == "1") {
        kernel.with_overlap_counting(true)
    } else {
        kernel
    }
}

fn source(kernel: &Kernel, target: String) -> Representation {
    block_on(kernel.issue(Request::new(Verb::Source, iri(target)), &Capability::root()))
        .expect("the request resolves")
}

fn chain(stored: bool) -> Kernel {
    let level = AsyncFnEndpoint::new("level", move |inv| {
        let n: u64 = inv
            .bindings
            .get("n")
            .and_then(|n| n.parse().ok())
            .expect("n");
        Box::pin(async move {
            let answer = if n == 0 {
                text(b"leaf".to_vec())
            } else {
                inv.source(&iri(format!("urn:chain:{}", n - 1))).await?
            };
            Ok(if stored { answer.cacheable() } else { answer })
        })
    });
    kernel(EndpointSpace::new().bind(UriTemplate::parse("urn:chain:{n}").unwrap(), level))
}

fn hits() -> Kernel {
    let wrap = AsyncFnEndpoint::new("wrap", |inv| {
        let k: u64 = inv
            .bindings
            .get("k")
            .and_then(|k| k.parse().ok())
            .expect("k");
        Box::pin(async move {
            if k > 0 {
                return inv.source(&iri(format!("urn:wrap:{}", k - 1))).await;
            }
            let leaf = iri("urn:leaf".to_string());
            let mut total = 0usize;
            for _ in 0..HITS {
                total += inv.source(&leaf).await?.bytes.len();
            }
            Ok(text(total.to_string().into_bytes()))
        })
    });
    let leaf = AsyncFnEndpoint::new("leaf", |_inv| {
        Box::pin(async { Ok(text(b"leaf".to_vec()).cacheable()) })
    });
    kernel(
        EndpointSpace::new()
            .bind(UriTemplate::parse("urn:wrap:{k}").unwrap(), wrap)
            .bind(ikigai_core::Exact::new("urn:leaf"), leaf),
    )
}

fn ackermann(requests: Arc<AtomicU64>) -> Kernel {
    let ack = AsyncFnEndpoint::new("ack", move |inv| {
        let m: u64 = inv
            .bindings
            .get("m")
            .and_then(|v| v.parse().ok())
            .expect("m");
        let n: u64 = inv
            .bindings
            .get("n")
            .and_then(|v| v.parse().ok())
            .expect("n");
        let requests = Arc::clone(&requests);
        Box::pin(async move {
            let ask = |m: u64, n: u64| {
                requests.fetch_add(1, Ordering::Relaxed);
                iri(format!("urn:ack:{m}:{n}"))
            };
            let value: u64 = if m == 0 {
                n + 1
            } else if n == 0 {
                number(&inv.source(&ask(m - 1, 1)).await?)
            } else {
                let inner = number(&inv.source(&ask(m, n - 1)).await?);
                number(&inv.source(&ask(m - 1, inner)).await?)
            };
            Ok(text(value.to_string().into_bytes()).cacheable())
        })
    });
    kernel(EndpointSpace::new().bind(UriTemplate::parse("urn:ack:{m}:{n}").unwrap(), ack))
}

fn number(rep: &Representation) -> u64 {
    std::str::from_utf8(&rep.bytes)
        .ok()
        .and_then(|s| s.parse().ok())
        .expect("a number")
}

fn median(mut runs: Vec<Duration>) -> Duration {
    runs.sort();
    runs[runs.len() / 2]
}

fn ns(total: Duration, count: u64) -> f64 {
    total.as_nanos() as f64 / count as f64
}

fn chain_point(depth: u64, stored: bool) -> f64 {
    let runs = (0..REPS)
        .map(|_| {
            let kernel = chain(stored);
            let started = Instant::now();
            source(&kernel, format!("urn:chain:{depth}"));
            started.elapsed()
        })
        .collect();
    ns(median(runs), depth + 1)
}

fn hit_point(depth: u64) -> f64 {
    let kernel = hits();
    source(&kernel, "urn:leaf".to_string());
    let runs = (0..REPS)
        .map(|_| {
            let started = Instant::now();
            source(&kernel, format!("urn:wrap:{}", depth - 1));
            started.elapsed()
        })
        .collect();
    ns(median(runs), HITS)
}

fn ackermann_point() -> (f64, u64) {
    let mut count = 0;
    let runs = (0..REPS)
        .map(|_| {
            let requests = Arc::new(AtomicU64::new(1));
            let kernel = ackermann(Arc::clone(&requests));
            let started = Instant::now();
            let rep = source(&kernel, "urn:ack:3:10".to_string());
            let took = started.elapsed();
            assert_eq!(number(&rep), 8_189);
            count = requests.load(Ordering::Relaxed);
            took
        })
        .collect();
    let total = median(runs);
    (ns(total, count), count)
}

fn main() {
    std::thread::Builder::new()
        .stack_size(1 << 30)
        .spawn(|| {
            println!("| point | ns per request |");
            println!("|---|---:|");
            for depth in [64, 1_000] {
                for stored in [false, true] {
                    let label = if stored { "stored" } else { "not stored" };
                    println!(
                        "| chain {depth}, {label} | {:.0} |",
                        chain_point(depth, stored)
                    );
                }
            }
            for depth in [1, 32] {
                println!("| hit at depth {depth} | {:.0} |", hit_point(depth));
            }
            let (per, count) = ackermann_point();
            println!("| Ackermann A(3,10), {count} requests | {per:.0} |");
        })
        .expect("a benchmark thread")
        .join()
        .expect("the benchmark ran");
}
