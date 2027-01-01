//! **Coalescing concurrent misses on one chain key** (ledger #5124, build item B1 of
//! `docs/design/cut-in-flight-and-coalescing.md`, tests §5). Each caller runs on its own
//! thread under `block_on`; an endpoint that must hold still blocks its thread on a gate,
//! and a test waits for the kernel's own counts (every miss is counted under the lock that
//! registers it in a flight) rather than for time to pass. Every wait has a limit, so a lost
//! wake fails the test instead of stalling it.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, Capability, EndpointSpace, Error, Exact, Iri, Kernel, ReprType,
    Representation, Request, Result, Threaded, Verb,
};

const THREAD: &str = "urn:test:space";
const LIMIT: Duration = Duration::from_secs(20);

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn source(target: &str) -> Request {
    Request::new(Verb::Source, iri(target))
}

fn text(body: &str) -> Representation {
    Representation::new(ReprType::new("text/plain"), body.as_bytes().to_vec())
}

fn body(r: &Representation) -> String {
    String::from_utf8(r.bytes.clone()).unwrap()
}

/// A gate an endpoint blocks on until the test opens it.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.changed.notify_all();
    }

    fn close(&self) {
        *self.open.lock().unwrap() = false;
    }

    fn pass(&self) {
        let open = self.open.lock().unwrap();
        let (open, timeout) = self
            .changed
            .wait_timeout_while(open, LIMIT, |open| !*open)
            .unwrap();
        assert!(*open && !timeout.timed_out(), "the gate was never opened");
    }
}

/// What the endpoint under test does on each run, given the run's number (0 first).
type Act = Arc<dyn Fn(usize) -> Result<Representation> + Send + Sync>;

struct World {
    kernel: Arc<Kernel>,
    runs: Arc<AtomicUsize>,
    gate: Arc<Gate>,
    version: Arc<AtomicUsize>,
}

/// A kernel with coalescing on over `urn:test:e`, hung from [`THREAD`]: each run counts
/// itself, reads the state version, blocks on the gate when `gated(run)`, then does `act`.
fn world(gated: fn(usize) -> bool, act: Act) -> World {
    let runs = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Gate::default());
    let version = Arc::new(AtomicUsize::new(0));
    let endpoint = {
        let (runs, gate, version) = (runs.clone(), gate.clone(), version.clone());
        AsyncFnEndpoint::new("e", move |inv| {
            let (runs, gate, version, act) =
                (runs.clone(), gate.clone(), version.clone(), act.clone());
            let holder = inv.capability.clone();
            Box::pin(async move {
                let run = runs.fetch_add(1, Ordering::SeqCst);
                let seen = version.load(Ordering::SeqCst);
                if gated(run) {
                    gate.pass();
                }
                let answer = act(run)?;
                Ok(text(&format!("{} v{seen} {holder:?}", body(&answer))).cacheable())
            })
        })
    };
    let space = EndpointSpace::new().bind(Exact::new("urn:test:e"), endpoint);
    let kernel = Arc::new(
        Kernel::new(Arc::new(Threaded::new(Arc::new(space), THREAD))).with_coalescing(true),
    );
    World {
        kernel,
        runs,
        gate,
        version,
    }
}

fn ok(_: usize) -> Result<Representation> {
    Ok(text("e"))
}

/// Issue `request` under `capability` on a thread of its own.
fn spawn(
    kernel: &Arc<Kernel>,
    request: Request,
    capability: Capability,
) -> mpsc::Receiver<Result<Representation>> {
    let (tx, rx) = mpsc::channel();
    let kernel = kernel.clone();
    thread::spawn(move || {
        let _ = tx.send(block_on(kernel.issue(request, &capability)));
    });
    rx
}

/// Wait until `done` holds of the kernel's counts.
fn until(kernel: &Kernel, what: &str, done: impl Fn(&ikigai_core::CacheCounts) -> bool) {
    let started = Instant::now();
    while !done(&kernel.cache_counts()) {
        assert!(started.elapsed() < LIMIT, "never: {what}");
        thread::sleep(Duration::from_millis(1));
    }
}

/// Wait until `count` computations have started. A caller that missed has not reached its
/// endpoint yet, so a test that holds "the first run" waits for this, not for the miss,
/// before it lets a caller that will not join compute.
fn until_started(runs: &AtomicUsize, count: usize) {
    let started = Instant::now();
    while runs.load(Ordering::SeqCst) < count {
        assert!(started.elapsed() < LIMIT, "never: {count} computations");
        thread::sleep(Duration::from_millis(1));
    }
}

fn misses(c: &ikigai_core::CacheCounts) -> u64 {
    c.miss_never + c.miss_cut + c.miss_expired + c.miss_evicted + c.miss_unusable
}

fn answer(rx: &mpsc::Receiver<Result<Representation>>) -> Result<Representation> {
    rx.recv_timeout(LIMIT).expect("a caller never returned")
}

fn cap(name: &str) -> Capability {
    Capability::scoped([name])
}

/// T1. The §1.4 scratch test with its assertion flipped.
#[test]
fn concurrent_misses_compute_once_and_all_are_served() {
    const N: usize = 8;
    let w = world(|run| run == 0, Arc::new(ok));
    let callers: Vec<_> = (0..N)
        .map(|_| spawn(&w.kernel, source("urn:test:e"), cap("urn:cap:test:a")))
        .collect();
    until(&w.kernel, "every caller missed", |c| misses(c) == N as u64);
    w.gate.open();
    let answers: Vec<String> = callers
        .iter()
        .map(|rx| body(&answer(rx).unwrap()))
        .collect();
    assert_eq!(w.runs.load(Ordering::SeqCst), 1, "one invocation");
    assert!(answers.iter().all(|a| a == &answers[0]), "{answers:?}");
    let c = w.kernel.cache_counts();
    assert_eq!(c.coalesced_served, (N - 1) as u64);
    let readout = block_on(
        w.kernel
            .issue(source("urn:kernel:cache"), &Capability::root()),
    )
    .unwrap();
    let readout = body(&readout);
    assert!(
        readout.contains(&format!("coalesced served  {}", N - 1)),
        "{readout}"
    );
    assert!(readout.contains("computations shared now  0"), "{readout}");
    assert!(
        readout.contains("\n  released  cut 0, budget 0, failure 0, one-shot 0, abandoned 0\n"),
        "{readout}"
    );
    // Off, the readout has none of these lines.
    let off = Kernel::new(Arc::new(EndpointSpace::new()));
    let readout =
        body(&block_on(off.issue(source("urn:kernel:cache"), &Capability::root())).unwrap());
    assert!(
        !readout.contains("coalesced") && !readout.contains("released"),
        "{readout}"
    );
}

/// T2. Written first: two callers under different capabilities must never wait on, let
/// alone share, one computation. The first caller is held inside its computation; the
/// second must finish on its own while it is held.
#[test]
fn different_capability_fingerprints_never_share() {
    let w = world(|run| run == 0, Arc::new(ok));
    let held = spawn(&w.kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until_started(&w.runs, 1);
    let other = spawn(&w.kernel, source("urn:test:e"), cap("urn:cap:test:b"));
    let other = answer(&other).expect("the second capability answered while the first is held");
    assert!(body(&other).contains("urn:cap:test:b"), "{}", body(&other));
    assert!(!body(&other).contains("urn:cap:test:a"), "{}", body(&other));
    w.gate.open();
    let held = answer(&held).unwrap();
    assert!(body(&held).contains("urn:cap:test:a"), "{}", body(&held));
    assert_eq!(w.runs.load(Ordering::SeqCst), 2, "two invocations");
    assert_eq!(w.kernel.cache_counts().coalesced_served, 0);
}

/// Issue `request` under `capability` in `scope` on a thread of its own.
fn spawn_in(
    kernel: &Arc<Kernel>,
    request: Request,
    capability: Capability,
    scope: ikigai_core::Scope,
) -> mpsc::Receiver<Result<Representation>> {
    let (tx, rx) = mpsc::channel();
    let kernel = kernel.clone();
    thread::spawn(move || {
        let _ = tx.send(block_on(kernel.issue_in(request, &capability, scope)));
    });
    rx
}

/// T2, the rest: the same request under two scopes, and under two argument sets, never
/// waits on the other either.
#[test]
fn different_scope_and_argument_fingerprints_never_share() {
    let corridor = || -> Arc<dyn ikigai_core::Space> { Arc::new(EndpointSpace::new()) };
    let scope = |name: &str| ikigai_core::Scope::empty().with_named(iri(name), corridor());
    // Two scopes.
    let w = world(|run| run == 0, Arc::new(ok));
    let held = spawn_in(
        &w.kernel,
        source("urn:test:e"),
        cap("urn:cap:test:a"),
        scope("urn:ctx:test:one"),
    );
    until_started(&w.runs, 1);
    let other = spawn_in(
        &w.kernel,
        source("urn:test:e"),
        cap("urn:cap:test:a"),
        scope("urn:ctx:test:two"),
    );
    answer(&other).expect("the second scope answered while the first is held");
    w.gate.open();
    answer(&held).unwrap();
    assert_eq!(w.runs.load(Ordering::SeqCst), 2, "two invocations");
    // Two argument sets.
    let w = world(|run| run == 0, Arc::new(ok));
    let with = |value: &[u8]| {
        source("urn:test:e").with_arg("n", ikigai_core::ArgRef::Inline(value.to_vec()))
    };
    let held = spawn(&w.kernel, with(b"1"), cap("urn:cap:test:a"));
    until_started(&w.runs, 1);
    let other = spawn(&w.kernel, with(b"2"), cap("urn:cap:test:a"));
    answer(&other).expect("the second argument set answered while the first is held");
    w.gate.open();
    answer(&held).unwrap();
    assert_eq!(w.runs.load(Ordering::SeqCst), 2, "two invocations");
    assert_eq!(w.kernel.cache_counts().coalesced_served, 0);
}

/// T3. A cut on the leader's dependency set releases every waiter, whether it joined
/// before the cut or after it, and each recomputes and sees the new state. (The note's
/// "a waiter that joined before the cut is served" needs validity intervals, B2; under
/// B1's cheap case any cut since the leader's snapshot releases.) The writer's own read
/// after its write is one such waiter. Of the two, the slower may find the other's new answer
/// already stored when it looks again, and is then served that.
#[test]
fn a_waiter_that_arrived_after_a_cut_is_released() {
    let w = world(|_| true, Arc::new(ok));
    let leader = spawn(&w.kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until(&w.kernel, "the leader missed", |c| misses(c) == 1);
    let before = spawn(&w.kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until(&w.kernel, "the early waiter joined", |c| misses(c) == 2);
    // The write: new state, then its cut.
    w.version.store(1, Ordering::SeqCst);
    w.kernel.cut(THREAD);
    // The writer reads its own key after its write: it joins the leader too.
    let after = spawn(&w.kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until(&w.kernel, "the late waiter joined", |c| misses(c) == 3);
    w.gate.open();
    assert!(body(&answer(&leader).unwrap()).contains(" v0 "));
    assert!(body(&answer(&before).unwrap()).contains(" v1 "));
    assert!(body(&answer(&after).unwrap()).contains(" v1 "));
    let c = w.kernel.cache_counts();
    assert!(c.released_cut >= 1);
    assert_eq!(c.released_cut + c.coalesced_served, 2);
    assert_eq!(w.runs.load(Ordering::SeqCst) as u64, 1 + c.released_cut);
    let served = c.coalesced_served;
    // With no cut, a waiter is served.
    w.gate.close();
    w.kernel.cut(THREAD);
    let runs = w.runs.load(Ordering::SeqCst);
    let base = misses(&w.kernel.cache_counts());
    let leader = spawn(&w.kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    let waiter = spawn(&w.kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until(&w.kernel, "both missed", |c| misses(c) == base + 2);
    w.gate.open();
    assert_eq!(
        body(&answer(&leader).unwrap()),
        body(&answer(&waiter).unwrap())
    );
    assert_eq!(w.runs.load(Ordering::SeqCst), runs + 1);
    assert_eq!(w.kernel.cache_counts().coalesced_served, served + 1);
}

/// T5. Dropping the leader's future hands the key to a waiter, which completes; and a
/// leader that panics releases its waiter during unwinding.
#[test]
fn a_canceled_leader_hands_over() {
    // The leader's run never finishes on its own: it waits for a wake that never comes.
    let runs = Arc::new(AtomicUsize::new(0));
    let endpoint = {
        let runs = runs.clone();
        AsyncFnEndpoint::new("e", move |_| {
            let run = runs.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if run == 0 {
                    futures::future::pending::<()>().await;
                }
                Ok(text("handed over").cacheable())
            })
        })
    };
    let space = EndpointSpace::new().bind(Exact::new("urn:test:e"), endpoint);
    let kernel = Arc::new(
        Kernel::new(Arc::new(Threaded::new(Arc::new(space), THREAD))).with_coalescing(true),
    );
    let capability = cap("urn:cap:test:a");
    let mut leader = Box::pin(kernel.issue(source("urn:test:e"), &capability));
    let waker = futures::task::noop_waker();
    let mut cx = std::task::Context::from_waker(&waker);
    assert!(leader.as_mut().poll(&mut cx).is_pending());
    let waiter = spawn(&kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until(&kernel, "the waiter joined", |c| misses(c) == 2);
    drop(leader);
    assert_eq!(body(&answer(&waiter).unwrap()), "handed over");
    assert_eq!(kernel.cache_counts().released_abandoned, 1);

    // A leader that panics while its waiter waits.
    let w = world(
        |run| run == 0,
        Arc::new(|run| {
            if run == 0 {
                panic!("the leader panics");
            }
            Ok(text("after the panic"))
        }),
    );
    let leader = {
        let kernel = w.kernel.clone();
        thread::spawn(move || block_on(kernel.issue(source("urn:test:e"), &cap("urn:cap:test:a"))))
    };
    until(&w.kernel, "the leader missed", |c| misses(c) == 1);
    let waiter = spawn(&w.kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until(&w.kernel, "the waiter joined", |c| misses(c) == 2);
    w.gate.open();
    // However the kernel reports the panic to the leader's caller, the waiter completes.
    let _ = leader.join();
    assert!(body(&answer(&waiter).unwrap()).starts_with("after the panic"));
}

use std::future::Future;

/// T6. A failure with no stated expiry releases every waiter at once: they compute in
/// parallel (each is inside the endpoint at the same moment), not behind a new leader
/// each. `Timeout` and `OverBudget` are never shared, by the same path.
#[test]
fn an_unshared_failure_releases_every_waiter_at_once() {
    for error in [
        Error::Unavailable("down".into()),
        Error::Timeout("slow".into()),
    ] {
        const N: usize = 5;
        let inside = Arc::new((Mutex::new(0usize), Condvar::new()));
        let act: Act = {
            let inside = inside.clone();
            Arc::new(move |run| {
                if run == 0 {
                    return Err(error.clone());
                }
                // Every released waiter must be in here at once, or this never returns.
                let (count, all) = &*inside;
                let mut count = count.lock().unwrap();
                *count += 1;
                all.notify_all();
                let (count, timeout) = all
                    .wait_timeout_while(count, LIMIT, |count| *count < N - 1)
                    .unwrap();
                assert!(
                    !timeout.timed_out(),
                    "released waiters ran one after another: {count}"
                );
                Ok(text("recomputed"))
            })
        };
        let w = world(|run| run == 0, act);
        let callers: Vec<_> = (0..N)
            .map(|_| spawn(&w.kernel, source("urn:test:e"), cap("urn:cap:test:a")))
            .collect();
        until(&w.kernel, "every caller missed", |c| misses(c) == N as u64);
        w.gate.open();
        let answers: Vec<_> = callers.iter().map(answer).collect();
        assert_eq!(answers.iter().filter(|a| a.is_err()).count(), 1);
        assert_eq!(w.runs.load(Ordering::SeqCst), N);
        let c = w.kernel.cache_counts();
        assert_eq!(c.released_failure, (N - 1) as u64);
        assert_eq!(c.coalesced_served, 0);
    }
}

/// The variable that makes [`stress_child`] run the load; unset, it returns at once.
const STRESS: &str = "IKIGAI_COALESCING_STRESS";

/// Pending once, waking itself: a point where a caller's future can be dropped.
struct YieldOnce(bool);

impl Future for YieldOnce {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.0 {
            return std::task::Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        std::task::Poll::Pending
    }
}

/// A small deterministic generator, so a failure names its seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// The child's half of T8: the load, then one summary line.
#[test]
fn stress_child() {
    let Some(seed) = std::env::var_os(STRESS) else {
        return;
    };
    let seed: u64 = seed.to_str().unwrap().parse().unwrap();
    println!("seed {seed}");
    const READERS: u64 = 32;
    const ROUNDS: u64 = 40;
    let runs = Arc::new(AtomicUsize::new(0));
    let version = Arc::new(AtomicUsize::new(0));
    let fail = Arc::new(Mutex::new(Rng(seed ^ 0x9e37_79b9)));
    let failures = Arc::new(AtomicBool::new(true));
    let mut space = EndpointSpace::new();
    for k in 0..4 {
        let (runs, version, fail) = (runs.clone(), version.clone(), fail.clone());
        let failures = failures.clone();
        space = space.bind(
            Exact::new(format!("urn:test:k{k}")),
            AsyncFnEndpoint::new("k", move |inv| {
                let (runs, version, fail) = (runs.clone(), version.clone(), fail.clone());
                let failures = failures.clone();
                let holder = format!("{:?}", inv.capability);
                Box::pin(async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    let seen = version.load(Ordering::SeqCst);
                    YieldOnce(false).await;
                    let (pause, failing) = {
                        let mut rng = fail.lock().unwrap();
                        (rng.below(2_000), rng.below(100) < 2)
                    };
                    thread::sleep(Duration::from_micros(pause));
                    if failing && failures.load(Ordering::SeqCst) {
                        return Err(Error::Unavailable("a failure with no expiry".into()));
                    }
                    Ok(text(&format!("{holder}|{seen}")).cacheable())
                })
            }),
        );
    }
    let kernel = Arc::new(
        Kernel::new(Arc::new(Threaded::new(Arc::new(space), THREAD)))
            .with_clock(Arc::new(Still))
            .with_timer(Arc::new(ThreadTimer))
            .with_coalescing(true),
    );
    let caps = [cap("urn:cap:test:a"), cap("urn:cap:test:b")];
    // Set by the writer once a write's cut has completed.
    let completed = Arc::new(AtomicUsize::new(0));
    let callers = Arc::new(AtomicUsize::new(0));
    let writer = {
        let (kernel, version, completed, callers) = (
            kernel.clone(),
            version.clone(),
            completed.clone(),
            callers.clone(),
        );
        let capability = caps[0].clone();
        thread::spawn(move || {
            let mut rng = Rng(seed ^ 0x5151);
            for _ in 0..30 {
                thread::sleep(Duration::from_micros(rng.below(3_000)));
                let written = version.fetch_add(1, Ordering::SeqCst) + 1;
                kernel.cut(THREAD);
                completed.store(written, Ordering::SeqCst);
                // The writer reads its own key after its write.
                loop {
                    callers.fetch_add(1, Ordering::SeqCst);
                    match block_on(kernel.issue(source("urn:test:k0"), &capability)) {
                        Ok(answer) => {
                            let seen: usize =
                                body(&answer).rsplit('|').next().unwrap().parse().unwrap();
                            assert!(
                                seen >= written,
                                "the writer read v{seen} after writing v{written}"
                            );
                            break;
                        }
                        Err(_) => continue,
                    }
                }
            }
        })
    };
    let readers: Vec<_> = (0..READERS)
        .map(|r| {
            let (kernel, completed, callers) = (kernel.clone(), completed.clone(), callers.clone());
            let caps = caps.clone();
            thread::spawn(move || {
                let mut rng = Rng(seed.wrapping_add(r * 7919) | 1);
                for _ in 0..ROUNDS {
                    let capability = &caps[rng.below(2) as usize];
                    let target = format!("urn:test:k{}", rng.below(4));
                    let arrived = completed.load(Ordering::SeqCst);
                    callers.fetch_add(1, Ordering::SeqCst);
                    // A tenth of the callers have a deadline shorter than a computation, a
                    // tenth a long one, and the rest none.
                    let run = match rng.below(10) {
                        0 => ikigai_core::IssueContext::new()
                            .with_not_after(ikigai_core::Time::from_millis(START + 1)),
                        1 => ikigai_core::IssueContext::new()
                            .with_not_after(ikigai_core::Time::from_millis(START + 60_000)),
                        _ => ikigai_core::IssueContext::new(),
                    };
                    let mut future =
                        Box::pin(kernel.issue_with_context(source(&target), capability, run));
                    if rng.below(100) < 5 {
                        // Dropped after its first poll: a leader abandons its flight.
                        let waker = futures::task::noop_waker();
                        let mut cx = std::task::Context::from_waker(&waker);
                        let _ = future.as_mut().poll(&mut cx);
                        drop(future);
                        continue;
                    }
                    let answer = match block_on(future) {
                        Ok(answer) => answer,
                        Err(Error::Timeout(_) | Error::Unavailable(_)) => continue,
                        Err(other) => panic!("a reader failed: {other}"),
                    };
                    {
                        let answer = body(&answer);
                        let (holder, seen) = answer.rsplit_once('|').unwrap();
                        assert_eq!(
                            holder,
                            format!("{capability:?}"),
                            "served another capability's answer"
                        );
                        let seen: usize = seen.parse().unwrap();
                        assert!(
                            seen >= arrived,
                            "served v{seen} after v{arrived} was written"
                        );
                    }
                }
            })
        })
        .collect();
    for reader in readers {
        reader.join().expect("a reader failed");
    }
    writer.join().expect("the writer failed");
    let (invoked, asked) = (runs.load(Ordering::SeqCst), callers.load(Ordering::SeqCst));
    assert!(
        invoked <= asked,
        "{invoked} invocations for {asked} callers"
    );
    // With no writes and no failures, concurrent cold misses on one key compute far fewer
    // times than asked. The key is stored once first: a failure during the load may have
    // left it marked as one not to wait for.
    failures.store(false, Ordering::SeqCst);
    kernel.cut(THREAD);
    block_on(kernel.issue(source("urn:test:k3"), &caps[1])).expect("the key stores again");
    kernel.cut(THREAD);
    let before = runs.load(Ordering::SeqCst);
    let quiet: Vec<_> = (0..READERS)
        .map(|_| {
            let kernel = kernel.clone();
            let capability = caps[1].clone();
            thread::spawn(move || {
                block_on(kernel.issue(source("urn:test:k3"), &capability)).unwrap();
            })
        })
        .collect();
    for reader in quiet {
        reader.join().expect("a quiet reader failed");
    }
    let quiet_runs = runs.load(Ordering::SeqCst) - before;
    assert!(
        quiet_runs * 4 <= READERS as usize,
        "{quiet_runs} computations for {READERS} callers with no writes"
    );
    let readout =
        body(&block_on(kernel.issue(source("urn:kernel:cache"), &Capability::root())).unwrap());
    assert!(
        readout.contains("computations shared now  0"),
        "a flight leaked: {readout}"
    );
    let c = kernel.cache_counts();
    println!(
        "\nSUMMARY ok invoked {invoked} asked {asked} quiet {quiet_runs} served {} released cut {} failure {} abandoned {}",
        c.coalesced_served, c.released_cut, c.released_failure, c.released_abandoned
    );
}

/// T8. The load runs in a child process the parent kills at a wall-clock limit, so a lost
/// wake, a guard that never fires or a deadlock fails this test instead of stalling CI, and
/// a panic inside a drop guard is caught as the child's abort.
#[test]
fn coalescing_stress_in_a_child_process() {
    let seed: u64 = std::env::var("IKIGAI_COALESCING_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0x2027_0101);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "stress_child", "--nocapture", "--test-threads=1"])
        .env(STRESS, seed.to_string())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > Duration::from_secs(120) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the stress child (seed {seed}) passed its time limit: a waiter hung");
        }
        thread::sleep(Duration::from_millis(20));
    };
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        status.success(),
        "the stress child (seed {seed}) failed: {status}\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("\nSUMMARY ok "),
        "the stress child (seed {seed}) reported nothing: {stdout}"
    );
}

/// A clock that stands still at [`START`].
struct Still;

const START: u64 = 1_000;

impl ikigai_core::Clock for Still {
    fn now(&self) -> ikigai_core::Time {
        ikigai_core::Time::from_millis(START)
    }
}

/// A timer on a thread of its own.
struct ThreadTimer;

impl ikigai_core::Timer for ThreadTimer {
    fn sleep(&self, duration: Duration) -> ikigai_core::BoxFuture<()> {
        let (tx, rx) = futures::channel::oneshot::channel::<()>();
        thread::spawn(move || {
            thread::sleep(duration);
            let _ = tx.send(());
        });
        Box::pin(async move {
            let _ = rx.await;
        })
    }
}

fn run_until(millis: u64) -> ikigai_core::IssueContext {
    ikigai_core::IssueContext::new().with_not_after(ikigai_core::Time::from_millis(START + millis))
}

/// T4. A waiter's own deadline binds while the leader runs on, and a caller with no
/// deadline does not join a leader that has one.
#[test]
fn a_waiters_deadline_binds_and_a_short_leader_is_not_joined() {
    let runs = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Gate::default());
    let endpoint = {
        let (runs, gate) = (runs.clone(), gate.clone());
        AsyncFnEndpoint::new("e", move |_| {
            let run = runs.fetch_add(1, Ordering::SeqCst);
            if run == 0 {
                gate.pass();
            }
            Box::pin(async move { Ok(text(&format!("run {run}")).cacheable()) })
        })
    };
    let space = EndpointSpace::new().bind(Exact::new("urn:test:e"), endpoint);
    let kernel = Arc::new(
        Kernel::new(Arc::new(Threaded::new(Arc::new(space), THREAD)))
            .with_clock(Arc::new(Still))
            .with_timer(Arc::new(ThreadTimer))
            .with_coalescing(true),
    );
    let issue = |run: Option<ikigai_core::IssueContext>| {
        let (tx, rx) = mpsc::channel();
        let kernel = kernel.clone();
        thread::spawn(move || {
            let capability = cap("urn:cap:test:a");
            let answer = match run {
                Some(run) => {
                    block_on(kernel.issue_with_context(source("urn:test:e"), &capability, run))
                }
                None => block_on(kernel.issue(source("urn:test:e"), &capability)),
            };
            let _ = tx.send(answer);
        });
        rx
    };
    // A leader with a long deadline, held; a waiter with a short one times out on its own.
    let leader = issue(Some(run_until(60_000)));
    until_started(&runs, 1);
    let waiter = issue(Some(run_until(50)));
    let timed_out = answer(&waiter);
    assert!(matches!(timed_out, Err(Error::Timeout(_))), "{timed_out:?}");
    assert_eq!(
        timed_out.unwrap_err().to_string(),
        "timeout: the run's deadline passed while it waited for the same request computed by \
         another caller"
    );
    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "the waiter computed nothing"
    );
    // A caller with no deadline does not join the leader with one: it computes alone.
    let alone = answer(&issue(None)).unwrap();
    assert_eq!(body(&alone), "run 1");
    assert_eq!(kernel.cache_counts().released_budget, 1);
    gate.open();
    assert_eq!(body(&answer(&leader).unwrap()), "run 0");
}

/// T7, for an `Always` answer (the one-shot body takes the same path: the store names it
/// and the flight ends with nothing to share). Its waiter is released, and the hint then
/// lets the next miss on the key compute at once instead of waiting for nothing.
#[test]
fn a_one_shot_answer_is_not_shared_and_the_hint_skips_the_wait() {
    let runs = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Gate::default());
    let endpoint = {
        let (runs, gate) = (runs.clone(), gate.clone());
        AsyncFnEndpoint::new("e", move |_| {
            let run = runs.fetch_add(1, Ordering::SeqCst);
            if run == 0 || run == 2 {
                gate.pass();
            }
            // Not marked cacheable: volatile, never stored.
            Box::pin(async move { Ok(text(&format!("run {run}"))) })
        })
    };
    let space = EndpointSpace::new().bind(Exact::new("urn:test:e"), endpoint);
    let kernel = Arc::new(
        Kernel::new(Arc::new(Threaded::new(Arc::new(space), THREAD))).with_coalescing(true),
    );
    let leader = spawn(&kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until(&kernel, "the leader missed", |c| misses(c) == 1);
    let waiter = spawn(&kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until(&kernel, "the waiter joined", |c| misses(c) == 2);
    gate.open();
    assert_eq!(body(&answer(&leader).unwrap()), "run 0");
    assert_eq!(body(&answer(&waiter).unwrap()), "run 1");
    assert_eq!(kernel.cache_counts().released_one_shot, 1);
    // The hint: a second caller does not wait on a held computation of the key.
    gate.close();
    let held = spawn(&kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until_started(&runs, 3);
    let next = spawn(&kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    assert_eq!(body(&answer(&next).unwrap()), "run 3");
    gate.open();
    assert_eq!(body(&answer(&held).unwrap()), "run 2");
    assert_eq!(kernel.cache_counts().coalesced_served, 0);
}

#[derive(Default)]
struct Collect(Mutex<Vec<ikigai_core::TraceEvent>>);

impl ikigai_core::Tracer for Collect {
    fn record(&self, event: ikigai_core::TraceEvent) {
        self.0.lock().unwrap().push(event);
    }
}

/// The trace note on a served waiter: its event is a hit, and says how it was served.
#[test]
fn a_served_waiter_is_traced_as_coalesced() {
    let w = world(|run| run == 0, Arc::new(ok));
    let leader = spawn(&w.kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until(&w.kernel, "the leader missed", |c| misses(c) == 1);
    let collect = Arc::new(Collect::default());
    let waiter = {
        let (kernel, collect) = (w.kernel.clone(), collect.clone());
        thread::spawn(move || {
            block_on(kernel.issue_traced(source("urn:test:e"), &cap("urn:cap:test:a"), collect))
        })
    };
    until(&w.kernel, "the waiter joined", |c| misses(c) == 2);
    w.gate.open();
    answer(&leader).unwrap();
    waiter.join().unwrap().unwrap();
    let events = collect.0.lock().unwrap();
    let event = events.iter().find(|e| e.target == "urn:test:e").unwrap();
    assert!(event
        .notes
        .iter()
        .any(|(k, v)| k == ikigai_core::COALESCED_NOTE && v == ikigai_core::COALESCED_NOTE_TEXT),
        "{:?}", event.notes);
}

/// T6, the other half: a failure with a stated expiry is stored, so its waiter is served it,
/// as a cached failure would serve it an instant later.
#[test]
fn a_failure_with_a_stated_expiry_is_shared() {
    let runs = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Gate::default());
    let endpoint = {
        let (runs, gate) = (runs.clone(), gate.clone());
        AsyncFnEndpoint::new("e", move |inv| {
            let run = runs.fetch_add(1, Ordering::SeqCst);
            if run == 0 {
                gate.pass();
            }
            inv.failure_expires_in(Duration::from_secs(60));
            Box::pin(async move { Err::<Representation, _>(Error::Unavailable("down".into())) })
        })
    };
    let space = EndpointSpace::new().bind(Exact::new("urn:test:e"), endpoint);
    let kernel = Arc::new(
        Kernel::new(Arc::new(Threaded::new(Arc::new(space), THREAD)))
            .with_clock(Arc::new(Still))
            .with_coalescing(true),
    );
    let leader = spawn(&kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until(&kernel, "the leader missed", |c| misses(c) == 1);
    let waiter = spawn(&kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until(&kernel, "the waiter joined", |c| misses(c) == 2);
    gate.open();
    assert!(matches!(answer(&leader), Err(Error::Unavailable(_))));
    assert!(matches!(answer(&waiter), Err(Error::Unavailable(_))));
    assert_eq!(runs.load(Ordering::SeqCst), 1, "one invocation");
    assert_eq!(kernel.cache_counts().coalesced_served, 1);
}

/// An endpoint whose answer is a one-shot body, declared cacheable: the body still says it
/// cannot be read again.
struct OneShotBody {
    runs: Arc<AtomicUsize>,
    gate: Arc<Gate>,
}

#[async_trait::async_trait]
impl ikigai_core::Endpoint for OneShotBody {
    async fn invoke(&self, inv: &ikigai_core::Invocation<'_>) -> Result<Representation> {
        let budget = inv.memory_budget().expect("the kernel mints a byte pool");
        self.invoke_body(inv).await?.collect_within(budget).await
    }

    async fn invoke_body(
        &self,
        _inv: &ikigai_core::Invocation<'_>,
    ) -> Result<Representation<ikigai_core::Body>> {
        let run = self.runs.fetch_add(1, Ordering::SeqCst);
        if run == 0 {
            self.gate.pass();
        }
        let chunk = ikigai_core::Bytes::from(format!("stream {run}"));
        let body = ikigai_core::Body::once(futures::stream::iter([Ok(chunk)]));
        Ok(Representation::from_body(ReprType::new("text/plain"), body).cacheable())
    }
}

/// T7, for a one-shot body: its waiter is released (`one-shot`) and reads its own stream.
#[test]
fn a_one_shot_body_is_not_shared() {
    let runs = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Gate::default());
    let endpoint = OneShotBody {
        runs: runs.clone(),
        gate: gate.clone(),
    };
    let space = EndpointSpace::new().bind(Exact::new("urn:test:e"), endpoint);
    let kernel = Arc::new(
        Kernel::new(Arc::new(Threaded::new(Arc::new(space), THREAD))).with_coalescing(true),
    );
    let leader = spawn(&kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until(&kernel, "the leader missed", |c| misses(c) == 1);
    let waiter = spawn(&kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until(&kernel, "the waiter joined", |c| misses(c) == 2);
    gate.open();
    assert_eq!(body(&answer(&leader).unwrap()), "stream 0");
    assert_eq!(body(&answer(&waiter).unwrap()), "stream 1");
    let c = kernel.cache_counts();
    assert_eq!((c.released_one_shot, c.coalesced_served), (1, 0));
}

/// T6 for a `Meta`: a description that cannot be rendered is a failure like any other, so its
/// waiters are released together and not handed the key one after another.
#[test]
fn a_failed_meta_releases_every_waiter_at_once() {
    struct Broken(Arc<AtomicUsize>, Arc<Gate>);
    impl ikigai_core::MetaRenderer for Broken {
        fn render(&self, _: &ikigai_core::Description, _: &ReprType) -> Result<Representation> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                self.1.pass();
            }
            Err(Error::Unavailable("no renderer today".into()))
        }
    }
    const N: usize = 5;
    let (renders, gate) = (Arc::new(AtomicUsize::new(0)), Arc::new(Gate::default()));
    let endpoint = AsyncFnEndpoint::new("e", |_| Box::pin(async { Ok(text("e").cacheable()) }));
    let space = EndpointSpace::new().bind(Exact::new("urn:test:e"), endpoint);
    let kernel = Arc::new(
        Kernel::with_meta_renderer(
            Arc::new(Threaded::new(Arc::new(space), THREAD)),
            Arc::new(Broken(renders.clone(), gate.clone())),
        )
        .with_coalescing(true),
    );
    let meta = || Request::new(Verb::Meta, iri("urn:test:e"));
    let callers: Vec<_> = (0..N)
        .map(|_| spawn(&kernel, meta(), cap("urn:cap:test:a")))
        .collect();
    until(&kernel, "every caller missed", |c| misses(c) >= N as u64);
    gate.open();
    assert!(callers.iter().all(|rx| answer(rx).is_err()));
    let c = kernel.cache_counts();
    assert_eq!(
        (c.released_failure, c.released_abandoned),
        (N as u64 - 1, 0)
    );
}

/// A write is never shared, so a failed one says nothing about a read's key: more of them than
/// the hint remembers leave a key that is known not to be shareable known.
#[test]
fn failed_writes_do_not_push_reads_out_of_the_hint() {
    let (runs, gate) = (Arc::new(AtomicUsize::new(0)), Arc::new(Gate::default()));
    let endpoint = {
        let (runs, gate) = (runs.clone(), gate.clone());
        AsyncFnEndpoint::new("e", move |inv| {
            let run = match inv.request.verb {
                Verb::Source => runs.fetch_add(1, Ordering::SeqCst),
                _ => usize::MAX,
            };
            if run == 1 {
                gate.pass();
            }
            // A write fails; a read is not marked cacheable, so there is nothing to share.
            Box::pin(async move {
                if run == usize::MAX {
                    return Err(Error::Unavailable("read-only today".into()));
                }
                Ok(text(&format!("run {run}")))
            })
        })
    };
    let space = EndpointSpace::new().bind(Exact::new("urn:test:e"), endpoint);
    let kernel = Arc::new(
        Kernel::new(Arc::new(Threaded::new(Arc::new(space), THREAD))).with_coalescing(true),
    );
    let capability = cap("urn:cap:test:a");
    block_on(kernel.issue(source("urn:test:e"), &capability)).unwrap();
    for n in 0..4_100 {
        let write = Request::new(Verb::Sink, iri("urn:test:e")).with_arg(
            "content",
            ikigai_core::ArgRef::Inline(format!("{n}").into_bytes()),
        );
        block_on(kernel.issue(write, &capability)).unwrap_err();
    }
    let held = spawn(&kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    until_started(&runs, 2);
    let next = spawn(&kernel, source("urn:test:e"), cap("urn:cap:test:a"));
    assert_eq!(body(&answer(&next).unwrap()), "run 2");
    gate.open();
    assert_eq!(body(&answer(&held).unwrap()), "run 1");
}
