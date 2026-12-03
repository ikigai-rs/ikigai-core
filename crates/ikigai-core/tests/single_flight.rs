//! **Single-flight: identical concurrent cache misses evaluate once** (ledger #4733, a design
//! spike and prototype behind `Kernel::with_single_flight`, off by default).
//!
//! The first miss for a cache key evaluates; identical misses that arrive during it wait for
//! it to end and look the cache up again. What the store kept is a hit for them; anything
//! else (an answer not stored, an error with no stated expiry, a cut that landed during the
//! flight, a leader dropped or panicked) is a miss, and they evaluate for themselves.
//!
//! The tests pin that behavior. The measurements are `#[ignore]`d; run
//! `cargo test -p ikigai-core --release --test single_flight -- --ignored --nocapture`
//! and read `docs/design/single-flight.md` for the numbers and the recommendation.

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, Capability, EndpointSpace, Error, Exact, Iri, Kernel, ReprType,
    Representation, Request, Verb,
};

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn source(target: &str) -> Request {
    Request::new(Verb::Source, iri(target))
}

/// Wait `work` accurately. `thread::sleep` is coalesced by some hosts' timers (a 60 ms sleep
/// measured 200 ms here), which would drown the effect measured; so sleep in 1 ms steps.
fn nap(work: Duration) {
    let end = Instant::now() + work;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        thread::sleep(left.min(Duration::from_millis(1)));
    }
}

/// A counting semaphore over blocking threads: a store with a slot cap.
struct Slots {
    free: Mutex<usize>,
    freed: Condvar,
}

impl Slots {
    fn new(cap: usize) -> Self {
        Slots {
            free: Mutex::new(cap),
            freed: Condvar::new(),
        }
    }
    fn hold(&self, work: Duration) {
        let mut free = self.free.lock().unwrap();
        while *free == 0 {
            free = self.freed.wait(free).unwrap();
        }
        *free -= 1;
        drop(free);
        nap(work);
        *self.free.lock().unwrap() += 1;
        self.freed.notify_one();
    }
}

/// `urn:slow` answers after `work`, through `slots` when given; cacheable or volatile.
fn slow(
    runs: &Arc<AtomicUsize>,
    work: Duration,
    slots: Option<Arc<Slots>>,
    cacheable: bool,
) -> EndpointSpace {
    let runs = Arc::clone(runs);
    EndpointSpace::new().bind(
        Exact::new("urn:slow"),
        AsyncFnEndpoint::new("slow", move |_inv| {
            let runs = Arc::clone(&runs);
            let slots = slots.clone();
            Box::pin(async move {
                runs.fetch_add(1, Ordering::SeqCst);
                match &slots {
                    Some(slots) => slots.hold(work),
                    None => nap(work),
                }
                let repr = Representation::new(ReprType::new("text/plain"), b"answer".to_vec());
                Ok(if cacheable { repr.cacheable() } else { repr })
            })
        }),
    )
}

/// `n` identical requests at once on `n` threads; each one's latency.
fn burst(
    kernel: &Arc<Kernel>,
    n: usize,
    capability: impl Fn(usize) -> Capability,
) -> Vec<Duration> {
    let gate = Arc::new(std::sync::Barrier::new(n));
    let handles: Vec<_> = (0..n)
        .map(|i| {
            let (kernel, gate, capability) = (Arc::clone(kernel), Arc::clone(&gate), capability(i));
            thread::spawn(move || {
                gate.wait();
                let at = Instant::now();
                let answer = block_on(kernel.issue(source("urn:slow"), &capability)).unwrap();
                assert_eq!(answer.bytes, b"answer");
                at.elapsed()
            })
        })
        .collect();
    handles.into_iter().map(|h| h.join().unwrap()).collect()
}

fn kernel(space: EndpointSpace, on: bool) -> Arc<Kernel> {
    Arc::new(Kernel::new(Arc::new(space)).with_single_flight(on))
}

const WORK: Duration = Duration::from_millis(60);

#[test]
fn off_every_identical_miss_evaluates() {
    let runs = Arc::new(AtomicUsize::new(0));
    let k = kernel(slow(&runs, WORK, None, true), false);
    burst(&k, 6, |_| Capability::root());
    assert!(
        runs.load(Ordering::SeqCst) > 1,
        "the defect: no coalescing today"
    );
}

#[test]
fn on_identical_misses_evaluate_once() {
    let runs = Arc::new(AtomicUsize::new(0));
    let k = kernel(slow(&runs, WORK, None, true), true);
    burst(&k, 6, |_| Capability::root());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    // …and the next is an ordinary hit.
    block_on(k.issue(source("urn:slow"), &Capability::root())).unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn a_different_capability_is_a_different_key_and_does_not_coalesce() {
    let runs = Arc::new(AtomicUsize::new(0));
    let k = kernel(slow(&runs, WORK, None, true), true);
    burst(&k, 4, |i| {
        Capability::scoped([format!("urn:cap:test:{}", i % 2)])
    });
    assert_eq!(
        runs.load(Ordering::SeqCst),
        2,
        "one flight per distinct grant"
    );
}

#[test]
fn an_uncacheable_answer_is_evaluated_by_every_request_after_the_leader_not_in_turn() {
    let runs = Arc::new(AtomicUsize::new(0));
    let k = kernel(slow(&runs, WORK, None, false), true);
    let started = Instant::now();
    burst(&k, 6, |_| Capability::root());
    assert_eq!(runs.load(Ordering::SeqCst), 6);
    assert!(
        started.elapsed() < WORK * 3,
        "the leader, then every waiter at once (about 2x one evaluation), never serially: {:?}",
        started.elapsed()
    );
}

#[test]
fn a_cut_during_the_flight_releases_the_waiters_to_evaluate_afresh() {
    let runs = Arc::new(AtomicUsize::new(0));
    let k = kernel(slow(&runs, Duration::from_millis(150), None, true), true);
    let cutter = {
        let k = Arc::clone(&k);
        thread::spawn(move || {
            nap(Duration::from_millis(50));
            k.cut("urn:slow");
        })
    };
    burst(&k, 4, |_| Capability::root());
    cutter.join().unwrap();
    // The leader's answer predates the cut, so the store declined it: the three waiters
    // found no entry and evaluated (each fresh, after the cut).
    assert!(runs.load(Ordering::SeqCst) >= 2);
}

#[test]
fn a_leader_that_panics_releases_the_waiters() {
    let runs = Arc::new(AtomicUsize::new(0));
    let space = {
        let runs = Arc::clone(&runs);
        EndpointSpace::new().bind(
            Exact::new("urn:slow"),
            AsyncFnEndpoint::new("slow", move |_inv| {
                let runs = Arc::clone(&runs);
                Box::pin(async move {
                    if runs.fetch_add(1, Ordering::SeqCst) == 0 {
                        nap(Duration::from_millis(50));
                        panic!("the leader fails");
                    }
                    Ok(
                        Representation::new(ReprType::new("text/plain"), b"answer".to_vec())
                            .cacheable(),
                    )
                })
            }),
        )
    };
    let k = kernel(space, true);
    let leader = {
        let k = Arc::clone(&k);
        thread::spawn(move || block_on(k.issue(source("urn:slow"), &Capability::root())))
    };
    nap(Duration::from_millis(15));
    let waiter = block_on(k.issue(source("urn:slow"), &Capability::root())).unwrap();
    assert_eq!(waiter.bytes, b"answer");
    assert!(leader.join().is_err(), "the leader panicked");
}

#[test]
fn a_leader_that_is_canceled_releases_the_waiters() {
    use std::task::{Context, Poll};
    let runs = Arc::new(AtomicUsize::new(0));
    let space = {
        let runs = Arc::clone(&runs);
        EndpointSpace::new().bind(
            Exact::new("urn:slow"),
            AsyncFnEndpoint::new("slow", move |_inv| {
                let runs = Arc::clone(&runs);
                Box::pin(async move {
                    if runs.fetch_add(1, Ordering::SeqCst) == 0 {
                        futures::future::pending::<()>().await;
                    }
                    Ok(
                        Representation::new(ReprType::new("text/plain"), b"answer".to_vec())
                            .cacheable(),
                    )
                })
            }),
        )
    };
    let k = kernel(space, true);
    let capability = Capability::root();
    let mut leader = Box::pin(k.issue(source("urn:slow"), &capability));
    let mut cx = Context::from_waker(futures::task::noop_waker_ref());
    assert!(matches!(leader.as_mut().poll(&mut cx), Poll::Pending));
    let waiter = {
        let k = Arc::clone(&k);
        thread::spawn(move || block_on(k.issue(source("urn:slow"), &Capability::root())))
    };
    nap(Duration::from_millis(30));
    drop(leader); // canceled while evaluating
    assert_eq!(waiter.join().unwrap().unwrap().bytes, b"answer");
}

#[test]
fn a_cycle_is_still_refused_by_depth_and_never_waits_on_itself() {
    let space = EndpointSpace::new().bind(
        Exact::new("urn:loop"),
        AsyncFnEndpoint::new("loop", |inv| {
            Box::pin(async move {
                inv.source(&iri("urn:loop")).await?;
                Ok(Representation::new(ReprType::new("text/plain"), b"x".to_vec()).cacheable())
            })
        }),
    );
    let k = Kernel::new(Arc::new(space))
        .with_max_depth(4)
        .with_single_flight(true);
    let got = block_on(k.issue(source("urn:loop"), &Capability::root()));
    assert!(matches!(got, Err(Error::DepthExceeded { .. })), "{got:?}");
}

// ───────────────────────── measurements (ignored) ─────────────────────────

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i]
}

/// The burst, `reps` times over fresh kernels: evaluations per burst, latency p50 and p99.
fn measure(n: usize, on: bool, slots: Option<usize>, reps: usize) -> (f64, Duration, Duration) {
    let (mut lat, mut evals) = (Vec::new(), 0usize);
    for _ in 0..reps {
        let runs = Arc::new(AtomicUsize::new(0));
        let work = Duration::from_millis(100);
        let k = kernel(
            slow(&runs, work, slots.map(|c| Arc::new(Slots::new(c))), true),
            on,
        );
        lat.extend(burst(&k, n, |_| Capability::root()));
        evals += runs.load(Ordering::SeqCst);
    }
    lat.sort();
    (
        evals as f64 / reps as f64,
        percentile(&lat, 0.50),
        percentile(&lat, 0.99),
    )
}

#[test]
#[ignore = "measurement: run with --release --ignored --nocapture"]
fn bench_identical_bursts() {
    println!("endpoint: 100 ms of work per evaluation; 10 bursts per row");
    println!(
        "{:<10} {:>3} {:>7} {:>7} {:>9} {:>9}",
        "endpoint", "N", "single", "evals", "p50 ms", "p99 ms"
    );
    for (name, slots) in [("slow", None), ("store/2", Some(2))] {
        for n in [2, 6, 20] {
            for on in [false, true] {
                let (evals, p50, p99) = measure(n, on, slots, 10);
                println!(
                    "{:<10} {:>3} {:>7} {:>7.1} {:>9.1} {:>9.1}",
                    name,
                    n,
                    if on { "on" } else { "off" },
                    evals,
                    p50.as_secs_f64() * 1e3,
                    p99.as_secs_f64() * 1e3
                );
            }
        }
    }
}

/// An instant cacheable endpoint over many names: what an ordinary miss, then an ordinary
/// hit, costs with the switch off and on.
#[test]
#[ignore = "measurement: run with --release --ignored --nocapture"]
fn bench_ordinary_miss_and_hit_cost() {
    const NAMES: usize = 2_000;
    for on in [false, true] {
        let mut space = EndpointSpace::new();
        space = space.bind(
            ikigai_core::UriTemplate::parse("urn:fast:{round}:{i}").unwrap(),
            AsyncFnEndpoint::new("fast", |_inv| {
                Box::pin(async move {
                    Ok(Representation::new(ReprType::new("text/plain"), b"x".to_vec()).cacheable())
                })
            }),
        );
        let k = Kernel::new(Arc::new(space))
            .with_cache_policy(Arc::new(ikigai_core::Lru::with_bound(
                ikigai_core::CacheBound::new(NAMES * 2, usize::MAX / 2),
            )))
            .with_single_flight(on);
        let root = Capability::root();
        let (mut miss, mut hit) = (Vec::new(), Vec::new());
        for round in 0..5 {
            let at = Instant::now();
            for i in 0..NAMES {
                block_on(k.issue(source(&format!("urn:fast:{round}:{i}")), &root)).unwrap();
            }
            miss.push(at.elapsed().as_nanos() as f64 / NAMES as f64);
            let at = Instant::now();
            for i in 0..NAMES {
                block_on(k.issue(source(&format!("urn:fast:{round}:{i}")), &root)).unwrap();
            }
            hit.push(at.elapsed().as_nanos() as f64 / NAMES as f64);
        }
        miss.sort_by(|a, b| a.partial_cmp(b).unwrap());
        hit.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "single-flight {:<3}: miss median {:>7.0} ns, hit median {:>7.0} ns (includes request build + format!)",
            if on { "on" } else { "off" }, miss[2], hit[2]
        );
    }
}
