//! **Single-flight benchmark** (ledger #4733): a design spike, measured before it is built.
//!
//! Ignored by default. Run with
//! `cargo test -p ikigai-core --release --test single_flight_bench -- --ignored --nocapture --test-threads=1`.
//!
//! N identical top-level requests miss at once over (a) a slow endpoint, (b) a store-like
//! endpoint behind a slot cap, and (c) a slow endpoint whose answer is NOT cacheable (the
//! hazard: nothing is stored for a waiter to find). Each case reports total evaluations and
//! the p50/p99 latency over many bursts, with the prototype off and on. Then the cost the
//! switch adds to an ordinary miss and to a hit.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, Capability, EndpointSpace, Exact, Kernel, ReprType, Representation, Request,
    Verb,
};

const TARGET: &str = "urn:test:listing";

struct Slots {
    free: Mutex<usize>,
    cv: Condvar,
}

impl Slots {
    fn take(&self) {
        let mut free = self.free.lock().unwrap();
        while *free == 0 {
            free = self.cv.wait(free).unwrap();
        }
        *free -= 1;
    }
    fn give(&self) {
        *self.free.lock().unwrap() += 1;
        self.cv.notify_one();
    }
}

#[derive(Clone, Copy)]
struct Shape {
    work: Duration,
    /// `None`: no slot cap.
    slots: Option<usize>,
    cacheable: bool,
}

fn kernel(shape: Shape, evals: &Arc<AtomicUsize>, single_flight: bool) -> Arc<Kernel> {
    let evals = Arc::clone(evals);
    let slots = shape.slots.map(|n| {
        Arc::new(Slots {
            free: Mutex::new(n),
            cv: Condvar::new(),
        })
    });
    let endpoint = AsyncFnEndpoint::new("listing", move |_| {
        let evals = Arc::clone(&evals);
        let slots = slots.clone();
        Box::pin(async move {
            evals.fetch_add(1, Ordering::SeqCst);
            if let Some(s) = &slots {
                s.take();
            }
            std::thread::sleep(shape.work);
            if let Some(s) = &slots {
                s.give();
            }
            let r = Representation::new(ReprType::new("text/plain"), b"x".to_vec());
            Ok(if shape.cacheable { r.cacheable() } else { r })
        })
    });
    let space = EndpointSpace::new().bind(Exact::new(TARGET), endpoint);
    Arc::new(Kernel::new(Arc::new(space)).with_single_flight(single_flight))
}

fn request() -> Request {
    Request::new(Verb::Source, ikigai_core::Iri::parse(TARGET).unwrap())
}

fn pct(sorted: &[Duration], p: f64) -> Duration {
    sorted[(((sorted.len() - 1) as f64) * p).round() as usize]
}

fn burst(shape: Shape, n: usize, single_flight: bool, bursts: usize) -> (f64, Duration, Duration) {
    let mut lat = Vec::new();
    let mut total = 0;
    for _ in 0..bursts {
        let evals = Arc::new(AtomicUsize::new(0));
        let k = kernel(shape, &evals, single_flight);
        let go = Arc::new(std::sync::Barrier::new(n));
        let hands: Vec<_> = (0..n)
            .map(|_| {
                let (k, go) = (Arc::clone(&k), Arc::clone(&go));
                std::thread::spawn(move || {
                    go.wait();
                    let t = Instant::now();
                    block_on(k.issue(request(), &Capability::root())).unwrap();
                    t.elapsed()
                })
            })
            .collect();
        for h in hands {
            lat.push(h.join().unwrap());
        }
        total += evals.load(Ordering::SeqCst);
    }
    lat.sort();
    (
        total as f64 / bursts as f64,
        pct(&lat, 0.50),
        pct(&lat, 0.99),
    )
}

#[test]
#[ignore = "benchmark: run by hand"]
fn bursts_before_and_after() {
    let cases = [
        (
            "slow endpoint (50 ms, no cap)",
            Shape {
                work: Duration::from_millis(50),
                slots: None,
                cacheable: true,
            },
        ),
        (
            "store-like (20 ms, 2 slots)",
            Shape {
                work: Duration::from_millis(20),
                slots: Some(2),
                cacheable: true,
            },
        ),
        (
            "slow, UNCACHEABLE answer (50 ms)",
            Shape {
                work: Duration::from_millis(50),
                slots: None,
                cacheable: false,
            },
        ),
    ];
    println!("\n| case | N | mode | evals/burst | p50 ms | p99 ms |\n|---|---|---|---|---|---|");
    for (name, shape) in cases {
        for n in [2, 6, 20] {
            for (mode, on) in [("before", false), ("after", true)] {
                let (e, p50, p99) = burst(shape, n, on, 30);
                println!(
                    "| {name} | {n} | {mode} | {e:.2} | {:.1} | {:.1} |",
                    p50.as_secs_f64() * 1e3,
                    p99.as_secs_f64() * 1e3
                );
            }
        }
    }
}

#[test]
#[ignore = "benchmark: run by hand"]
fn ordinary_miss_and_hit_cost() {
    println!("\n| path | mode | ns/request (median of 7 runs) |\n|---|---|---|");
    for (path, cacheable, reps) in [
        ("miss (uncached answer)", false, 20_000),
        ("hit", true, 200_000),
    ] {
        for (mode, on) in [("before", false), ("after", true)] {
            let mut runs = Vec::new();
            for _ in 0..7 {
                let evals = Arc::new(AtomicUsize::new(0));
                let k = kernel(
                    Shape {
                        work: Duration::ZERO,
                        slots: None,
                        cacheable,
                    },
                    &evals,
                    on,
                );
                let cap = Capability::root();
                block_on(k.issue(request(), &cap)).unwrap();
                let t = Instant::now();
                for _ in 0..reps {
                    block_on(k.issue(request(), &cap)).unwrap();
                }
                runs.push(t.elapsed().as_nanos() as f64 / reps as f64);
            }
            runs.sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!("| {path} | {mode} | {:.0} |", runs[3]);
        }
    }
}

#[test]
#[ignore = "benchmark: run by hand"]
fn one_request_alone() {
    let shape = Shape {
        work: Duration::from_millis(50),
        slots: None,
        cacheable: true,
    };
    let (e, p50, _) = burst(shape, 1, false, 5);
    println!("N=1: evals {e}, p50 {:.1} ms", p50.as_secs_f64() * 1e3);
    let t = Instant::now();
    std::thread::sleep(Duration::from_millis(50));
    println!(
        "bare sleep(50ms) took {:.1} ms",
        t.elapsed().as_secs_f64() * 1e3
    );
    let zero = Shape {
        work: Duration::ZERO,
        ..shape
    };
    let (_, p50, _) = burst(zero, 1, false, 5);
    println!("N=1 zero work: p50 {:.2} ms", p50.as_secs_f64() * 1e3);
}

/// Hazard: a leader that is canceled. Its guard's `Drop` releases the waiter, which finds
/// nothing stored and evaluates for itself (two evaluations, no hang).
#[test]
fn a_canceled_leader_releases_its_waiter() {
    use futures::FutureExt;
    let evals = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&evals);
    let endpoint = AsyncFnEndpoint::new("listing", move |_| {
        let first = count.fetch_add(1, Ordering::SeqCst) == 0;
        Box::pin(async move {
            if first {
                futures::future::pending::<()>().await;
            }
            Ok(Representation::new(ReprType::new("text/plain"), b"x".to_vec()).cacheable())
        })
    });
    let space = EndpointSpace::new().bind(Exact::new(TARGET), endpoint);
    let k = Kernel::new(Arc::new(space)).with_single_flight(true);
    let cap = Capability::root();
    let mut leader = Box::pin(k.issue(request(), &cap));
    assert!(leader.as_mut().now_or_never().is_none());
    let mut waiter = Box::pin(k.issue(request(), &cap));
    assert!(waiter.as_mut().now_or_never().is_none());
    assert_eq!(
        evals.load(Ordering::SeqCst),
        1,
        "the waiter did not evaluate"
    );
    drop(leader);
    let answer = block_on(waiter).unwrap();
    assert_eq!(answer.bytes, b"x");
    assert_eq!(evals.load(Ordering::SeqCst), 2);
}

/// A completed leader's stored answer is the waiter's: one evaluation, same bytes.
#[test]
fn a_waiter_is_served_the_leaders_stored_answer() {
    use futures::FutureExt;
    let evals = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = futures::channel::oneshot::channel::<()>();
    let rx = Arc::new(Mutex::new(Some(rx)));
    let count = Arc::clone(&evals);
    let endpoint = AsyncFnEndpoint::new("listing", move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        let rx = rx.lock().unwrap().take();
        Box::pin(async move {
            if let Some(rx) = rx {
                let _ = rx.await;
            }
            Ok(Representation::new(ReprType::new("text/plain"), b"x".to_vec()).cacheable())
        })
    });
    let space = EndpointSpace::new().bind(Exact::new(TARGET), endpoint);
    let k = Kernel::new(Arc::new(space)).with_single_flight(true);
    let cap = Capability::root();
    let mut leader = Box::pin(k.issue(request(), &cap));
    assert!(leader.as_mut().now_or_never().is_none());
    let mut waiter = Box::pin(k.issue(request(), &cap));
    assert!(waiter.as_mut().now_or_never().is_none());
    tx.send(()).unwrap();
    assert_eq!(block_on(leader).unwrap().bytes, b"x");
    assert_eq!(block_on(waiter).unwrap().bytes, b"x");
    assert_eq!(evals.load(Ordering::SeqCst), 1);
}
