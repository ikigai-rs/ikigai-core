//! The listener resource, `urn:kernel:listener:id:{id}`, and its long-poll drain
//! (ledger #4112; design note `docs/design/events-and-resources.md`, sections 8.3 and 9.1).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::executor::block_on;
use ikigai_core::{
    is_listener_id, ArgRef, BoxFuture, Capability, EndpointSpace, Error, Exact, FnEndpoint, Iri,
    Kernel, ReprType, Representation, Request, Timer, Verb, CAP_LISTEN, LISTENERS_PER_CAPABILITY,
    LISTENER_ID_PREFIX, MAX_LISTENER_ID_LEN,
};

/// A timer that sleeps on a real thread: enough for a test, and what a host does.
struct ThreadTimer;

impl Timer for ThreadTimer {
    fn sleep(&self, duration: Duration) -> BoxFuture<()> {
        let (tx, rx) = futures::channel::oneshot::channel::<()>();
        std::thread::spawn(move || {
            std::thread::sleep(duration);
            let _ = tx.send(());
        });
        Box::pin(async move {
            let _ = rx.await;
        })
    }
}

/// A timer whose every deadline has already passed.
struct Elapsed;

impl Timer for Elapsed {
    fn sleep(&self, _: Duration) -> BoxFuture<()> {
        Box::pin(async {})
    }
}

/// A timer whose deadlines the test can observe and fire without sleeping.
struct ManualTimer(std::sync::mpsc::Sender<futures::channel::oneshot::Sender<()>>);
impl Timer for ManualTimer {
    fn sleep(&self, _: Duration) -> BoxFuture<()> {
        let (tx, rx) = futures::channel::oneshot::channel();
        self.0.send(tx).unwrap();
        Box::pin(async move {
            let _ = rx.await;
        })
    }
}
fn manual_timer() -> (
    Arc<dyn Timer>,
    std::sync::mpsc::Receiver<futures::channel::oneshot::Sender<()>>,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    (Arc::new(ManualTimer(tx)), rx)
}

const CELL: &str = "urn:example:cell";

fn kernel_with(timer: Option<Arc<dyn Timer>>, reads: Arc<AtomicUsize>) -> Arc<Kernel> {
    let value = Arc::new(Mutex::new(0u32));
    let cell = FnEndpoint::new("cell", move |inv| match inv.request.verb {
        Verb::Sink => {
            *value.lock().unwrap() += 1;
            Ok(Representation::new(
                ReprType::new("text/plain"),
                b"ok".to_vec(),
            ))
        }
        _ => {
            reads.fetch_add(1, Ordering::SeqCst);
            let v = *value.lock().unwrap();
            Ok(
                Representation::new(ReprType::new("text/plain"), v.to_string().into_bytes())
                    .cacheable(),
            )
        }
    });
    let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(Exact::new(CELL), cell)));
    Arc::new(match timer {
        Some(timer) => kernel.with_timer(timer),
        None => kernel,
    })
}

fn kernel() -> Arc<Kernel> {
    kernel_with(Some(Arc::new(ThreadTimer)), Arc::default())
}

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn issue(kernel: &Kernel, request: Request, cap: &Capability) -> Result<String, Error> {
    block_on(kernel.issue(request, cap)).map(|r| String::from_utf8(r.bytes).unwrap())
}

fn create(kernel: &Kernel, cap: &Capability) -> Result<String, Error> {
    let request = Request::new(Verb::Sink, iri("urn:kernel:listener"))
        .with_arg("exact", ArgRef::Inline(CELL.as_bytes().to_vec()));
    issue(kernel, request, cap).map(|body| body.trim().to_string())
}

fn drain(kernel: &Kernel, listener: &str, wait: u64, cap: &Capability) -> Result<String, Error> {
    let request = Request::new(Verb::Source, iri(listener))
        .with_arg("wait", ArgRef::Inline(wait.to_string().into_bytes()));
    issue(kernel, request, cap)
}

fn read(kernel: &Kernel, cap: &Capability) -> String {
    issue(kernel, Request::new(Verb::Source, iri(CELL)), cap).unwrap()
}

fn write(kernel: &Kernel, cap: &Capability) {
    let request =
        Request::new(Verb::Sink, iri(CELL)).with_arg("content", ArgRef::Inline(b"x".to_vec()));
    issue(kernel, request, cap).unwrap();
}

/// A reader that may listen and may read the cell (non-root: it hears only what its
/// own cached reads rest on).
fn reader() -> Capability {
    Capability::scoped([CAP_LISTEN, "urn:cap:example:reader"])
}

#[test]
fn a_created_listener_is_named_inside_the_events_alphabet_and_drains_a_cut() {
    let kernel = kernel();
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    let id = listener
        .strip_prefix(LISTENER_ID_PREFIX)
        .expect("{listener}");
    assert!(is_listener_id(id), "{id}");
    assert!(id.len() <= MAX_LISTENER_ID_LEN);
    assert_eq!(
        drain(&kernel, &listener, 0, &root).unwrap(),
        "cuts 0\ndropped 0\n"
    );
    kernel.cut(CELL);
    let body = drain(&kernel, &listener, 0, &root).unwrap();
    assert!(body.starts_with("cuts 1\ndropped 0\ncut "), "{body}");
    assert!(body.ends_with(&format!(" {CELL}\n")), "{body}");
    // Deleted, then gone.
    issue(&kernel, Request::new(Verb::Delete, iri(&listener)), &root).unwrap();
    assert!(matches!(
        drain(&kernel, &listener, 0, &root),
        Err(Error::Denied(_))
    ));
}

#[test]
fn the_id_alphabet_is_rfc_3986_unreserved_and_at_most_128() {
    assert!(is_listener_id("aZ09-._~"));
    assert!(is_listener_id(&"a".repeat(128)));
    assert!(!is_listener_id(&"a".repeat(129)));
    for bad in ["", "a/b", "a:b", "a%20", "a b", "é"] {
        assert!(!is_listener_id(bad), "{bad:?}");
    }
}

#[test]
fn a_wait_wakes_on_a_cut_and_answers_it() {
    let (timer, armed) = manual_timer();
    let kernel = kernel_with(Some(timer), Arc::default());
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    let request =
        Request::new(Verb::Source, iri(&listener)).with_arg("wait", ArgRef::Inline(b"30".to_vec()));
    let mut wait = std::pin::pin!(kernel.issue(request, &root));
    #[derive(Default)]
    struct WakeCount(AtomicUsize);
    impl futures::task::ArcWake for WakeCount {
        fn wake_by_ref(this: &Arc<Self>) {
            this.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let wakes = Arc::new(WakeCount::default());
    let waker = futures::task::waker(wakes.clone());
    let mut cx = std::task::Context::from_waker(&waker);
    assert!(std::future::Future::poll(wait.as_mut(), &mut cx).is_pending());
    let _deadline = armed.try_recv().expect("wait did not arm");
    let before = wakes.0.load(Ordering::SeqCst);
    kernel.cut(CELL);
    assert!(wakes.0.load(Ordering::SeqCst) > before, "no wake on cut");
    let std::task::Poll::Ready(body) = std::future::Future::poll(wait.as_mut(), &mut cx) else {
        panic!("cut did not wake the drain");
    };
    let body = String::from_utf8(body.unwrap().bytes).unwrap();
    assert!(body.starts_with("cuts 1\n"), "{body}");
}

#[test]
fn a_wait_ends_on_its_deadline_with_no_cuts() {
    let kernel = kernel_with(Some(Arc::new(Elapsed)), Arc::default());
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    assert_eq!(
        drain(&kernel, &listener, 5, &root).unwrap(),
        "cuts 0\ndropped 0\n"
    );
}

#[test]
fn a_kernel_with_no_timer_refuses_a_wait_rather_than_block() {
    let kernel = kernel_with(None, Arc::default());
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    let error = drain(&kernel, &listener, 5, &root).unwrap_err();
    assert!(matches!(error, Error::Unsupported { .. }), "{error}");
    assert!(error.to_string().contains("no timer"), "{error}");
    // A drain without a wait still answers.
    assert_eq!(
        drain(&kernel, &listener, 0, &root).unwrap(),
        "cuts 0\ndropped 0\n"
    );
}

#[test]
fn the_id_is_not_a_bearer_token() {
    let kernel = kernel();
    let mine = reader();
    let theirs = Capability::scoped([CAP_LISTEN, "urn:cap:example:other"]);
    let listener = create(&kernel, &mine).unwrap();
    for error in [
        drain(&kernel, &listener, 0, &theirs).unwrap_err(),
        issue(&kernel, Request::new(Verb::Delete, iri(&listener)), &theirs).unwrap_err(),
        // The root authority does not get someone else's listener by its id either.
        drain(&kernel, &listener, 0, &Capability::root()).unwrap_err(),
    ] {
        assert!(matches!(error, Error::Denied(_)), "{error}");
        assert!(error.to_string().contains("not a bearer token"), "{error}");
    }
    // An unknown id is refused in the same words: an id cannot be probed.
    let unknown = format!("{LISTENER_ID_PREFIX}0-0000000000000000");
    let error = drain(&kernel, &unknown, 0, &mine).unwrap_err();
    assert!(error.to_string().contains("not a bearer token"), "{error}");
    // Still the creator's.
    assert!(drain(&kernel, &listener, 0, &mine).is_ok());
    // And without the listen scope, nothing at all.
    let no_listen = Capability::scoped(["urn:cap:example:reader"]);
    assert!(matches!(create(&kernel, &no_listen), Err(Error::Denied(_))));
}

#[test]
fn revoking_mid_wait_refuses_that_drain_and_the_next() {
    let (timer, armed) = manual_timer();
    let kernel = kernel_with(Some(timer), Arc::default());
    let mine = reader();
    read(&kernel, &mine);
    let listener = create(&kernel, &mine).unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let waiter = {
        let (kernel, listener, mine) = (kernel.clone(), listener.clone(), mine.clone());
        std::thread::spawn(move || {
            done_tx.send(drain(&kernel, &listener, 30, &mine)).unwrap();
        })
    };
    let deadline = armed.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(kernel.revoke_listeners(&mine), 1);
    // If revocation did not wake the waiter, firing its timer still makes the test finish.
    let (result, woke) = match done_rx.recv_timeout(Duration::from_secs(2)) {
        Ok(result) => (result, true),
        Err(_) => {
            let _ = deadline.send(());
            (done_rx.recv_timeout(Duration::from_secs(2)).unwrap(), false)
        }
    };
    waiter.join().unwrap();
    assert!(woke, "revocation did not wake the waiter");
    let error = result.unwrap_err();
    assert!(matches!(error, Error::Denied(_)), "{error}");
    assert!(error.to_string().contains("revoked"), "{error}");
    assert!(
        error.to_string().contains("removed at the next create"),
        "{error}"
    );
    kernel.cut(CELL);
    let error = drain(&kernel, &listener, 0, &mine).unwrap_err();
    assert!(error.to_string().contains("revoked"), "{error}");
}

#[test]
fn listeners_and_waits_are_bounded_and_the_refusal_names_the_bound() {
    let kernel = kernel();
    let root = Capability::root();
    let mut made = Vec::new();
    for _ in 0..LISTENERS_PER_CAPABILITY {
        made.push(create(&kernel, &root).unwrap());
    }
    let error = create(&kernel, &root).unwrap_err();
    assert!(
        error
            .to_string()
            .contains(&format!("({LISTENERS_PER_CAPABILITY})")),
        "{error}"
    );
    // Another capability has its own bound.
    assert!(create(&kernel, &reader()).is_ok());
    let quick = kernel_with(Some(Arc::new(Elapsed)), Arc::default());
    let quick_listener = create(&quick, &root).unwrap();
    let error = drain(&quick, &quick_listener, 61, &root).unwrap_err();
    assert!(error.to_string().contains("(60 seconds)"), "{error}");
    // Deleting one frees a place.
    issue(&kernel, Request::new(Verb::Delete, iri(&made[0])), &root).unwrap();
    assert!(create(&kernel, &root).is_ok());
}

#[test]
fn one_wait_at_a_time_per_listener() {
    let (timer, armed) = manual_timer();
    let kernel = kernel_with(Some(timer), Arc::default());
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    let first = {
        let (kernel, listener) = (kernel.clone(), listener.clone());
        std::thread::spawn(move || drain(&kernel, &listener, 30, &Capability::root()))
    };
    let deadline = armed.recv_timeout(Duration::from_secs(2)).unwrap();
    let error = drain(&kernel, &listener, 5, &root).unwrap_err();
    assert!(matches!(error, Error::Conflict(_)), "{error}");
    kernel.cut(CELL);
    // Firing the deadline also prevents a broken wake from hanging the test.
    let _ = deadline.send(());
    assert!(first.join().unwrap().unwrap().starts_with("cuts 1\n"));
}

/// The acceptance test (section 8.3): a worker that reads, waits and reads again on a
/// wake makes one read per change, not one per poll interval. Three writes, spread out;
/// the worker's reads are the first one and one per change.
#[test]
fn a_worker_makes_one_request_per_change() {
    let reads = Arc::new(AtomicUsize::new(0));
    let (timer, armed) = manual_timer();
    let kernel = kernel_with(Some(timer), reads.clone());
    let mine = reader();
    assert_eq!(read(&kernel, &mine), "0");
    let listener = create(&kernel, &mine).unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let worker = {
        let (kernel, listener, mine) = (kernel.clone(), listener.clone(), mine.clone());
        std::thread::spawn(move || {
            let mut seen = Vec::new();
            let mut drains = 0;
            while seen.last().map(String::as_str) != Some("3") {
                let body = drain(&kernel, &listener, 30, &mine).unwrap();
                drains += 1;
                assert!(body.starts_with("cuts 1\n"), "{body}");
                seen.push(read(&kernel, &mine));
            }
            done_tx.send((drains, seen)).unwrap();
        })
    };
    let mut deadlines = Vec::new();
    for _ in 0..3 {
        let deadline = armed
            .recv_timeout(Duration::from_secs(2))
            .expect("worker did not arm its next wait");
        write(&kernel, &Capability::root());
        // Keep the timer alive until the next wait confirms the wake was consumed.
        deadlines.push(deadline);
    }
    let (drains, seen) = done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker did not finish");
    worker.join().unwrap();
    assert_eq!(drains, 3, "one drain per change");
    assert_eq!(seen, ["1", "2", "3"]);
    assert_eq!(
        reads.load(Ordering::SeqCst),
        4,
        "one initial read and one per change"
    );
}

/// Pins today's behavior; the owner's decision on identity may change it. A listener's
/// "creator" is the caller's scope set, not a capability value: two separately minted
/// capabilities with equal scope sets drain and delete each other's listeners, share one
/// bound, and are both stopped by one `revoke_listeners` call.
#[test]
fn capabilities_with_equal_scope_sets_share_listeners_today() {
    let kernel = kernel();
    let first = Capability::scoped([CAP_LISTEN, "urn:cap:example:twin"]);
    let second = Capability::scoped([CAP_LISTEN, "urn:cap:example:twin"]);
    let listener = create(&kernel, &first).unwrap();
    assert!(drain(&kernel, &listener, 0, &second).is_ok());
    for _ in 1..LISTENERS_PER_CAPABILITY {
        create(&kernel, &first).unwrap();
    }
    let error = create(&kernel, &second).unwrap_err();
    assert!(
        error
            .to_string()
            .contains(&format!("({LISTENERS_PER_CAPABILITY})")),
        "{error}"
    );
    assert_eq!(kernel.revoke_listeners(&second), LISTENERS_PER_CAPABILITY);
    let error = drain(&kernel, &listener, 0, &first).unwrap_err();
    assert!(error.to_string().contains("revoked"), "{error}");
    issue(&kernel, Request::new(Verb::Delete, iri(&listener)), &second).unwrap();
}

/// Pins today's behavior; the owner's decision on hearing may change it. A non-root
/// listener hears a cut only while a cache entry computed under its partition is
/// resident. A cut that lands while the caller's re-read is computing leaves no entry
/// behind, so neither that cut nor any later one is heard: every drain says `cuts 0`.
/// A correct client therefore re-reads after every `cuts 0` deadline too.
#[test]
fn a_cut_during_the_re_read_is_not_heard_today() {
    use std::sync::atomic::AtomicBool;
    use std::sync::{OnceLock, Weak};
    let value = Arc::new(Mutex::new(0u32));
    let cut_mid_read = Arc::new(AtomicBool::new(false));
    let handle: Arc<OnceLock<Weak<Kernel>>> = Arc::default();
    let cell = {
        let (value, cut_mid_read, handle) = (value.clone(), cut_mid_read.clone(), handle.clone());
        FnEndpoint::new("cell", move |inv| {
            let v = *value.lock().unwrap();
            if inv.request.verb == Verb::Source && cut_mid_read.swap(false, Ordering::SeqCst) {
                // A write lands while this read is computing.
                *value.lock().unwrap() += 1;
                handle.get().unwrap().upgrade().unwrap().cut(CELL);
            }
            Ok(
                Representation::new(ReprType::new("text/plain"), v.to_string().into_bytes())
                    .cacheable(),
            )
        })
    };
    let kernel = Arc::new(
        Kernel::new(Arc::new(EndpointSpace::new().bind(Exact::new(CELL), cell)))
            .with_timer(Arc::new(Elapsed)),
    );
    handle.set(Arc::downgrade(&kernel)).unwrap();
    let mine = reader();
    assert_eq!(read(&kernel, &mine), "0");
    let listener = create(&kernel, &mine).unwrap();
    // A change the listener hears.
    *value.lock().unwrap() += 1;
    kernel.cut(CELL);
    assert!(drain(&kernel, &listener, 0, &mine)
        .unwrap()
        .starts_with("cuts 1\n"));
    // The re-read; a write lands while it computes.
    cut_mid_read.store(true, Ordering::SeqCst);
    assert_eq!(
        read(&kernel, &mine),
        "1",
        "the re-read answers the value before the mid-read write"
    );
    let heard_mid_read = drain(&kernel, &listener, 0, &mine).unwrap();
    assert_eq!(
        heard_mid_read, "cuts 0\ndropped 0\n",
        "the mid-read cut is not heard"
    );
    // A later write, with nothing of this partition resident.
    *value.lock().unwrap() += 1;
    kernel.cut(CELL);
    let heard_later = drain(&kernel, &listener, 1, &mine).unwrap();
    assert_eq!(
        heard_later, "cuts 0\ndropped 0\n",
        "the later cut is not heard"
    );
    // Only a re-read after the `cuts 0` deadline sees the current value.
    assert_eq!(read(&kernel, &mine), "3");
}

fn list(kernel: &Kernel, cap: &Capability) -> Vec<String> {
    issue(
        kernel,
        Request::new(Verb::Source, iri("urn:kernel:listener")),
        cap,
    )
    .unwrap()
    .lines()
    .map(str::to_owned)
    .collect()
}

#[test]
fn the_kernel_holds_a_bounded_number_of_listeners_in_all() {
    let kernel = kernel();
    let per = LISTENERS_PER_CAPABILITY;
    for n in 0..ikigai_core::MAX_LISTENERS / per {
        let cap = Capability::scoped([CAP_LISTEN.to_string(), format!("urn:cap:example:{n}")]);
        for _ in 0..per {
            create(&kernel, &cap).unwrap();
        }
    }
    let error = create(&kernel, &reader()).unwrap_err();
    assert!(matches!(error, Error::Refused(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains(&format!("({})", ikigai_core::MAX_LISTENERS)),
        "{error}"
    );
    assert!(!error.to_string().contains("delete one"), "{error}");
    let full = Capability::scoped([CAP_LISTEN.to_string(), "urn:cap:example:0".to_string()]);
    let error = create(&kernel, &full).unwrap_err();
    assert!(error.to_string().contains("scope set"), "{error}");
    assert!(
        error
            .to_string()
            .contains(&format!("({LISTENERS_PER_CAPABILITY})")),
        "{error}"
    );
}

#[test]
fn a_listener_names_a_bounded_number_of_threads() {
    let kernel = kernel();
    let max = ikigai_core::MAX_LISTENER_NAMES;
    let names = |n: usize| {
        (0..n)
            .map(|i| format!("urn:example:t{i}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    let sink = |exact: String, prefix: &str| {
        let request = Request::new(Verb::Sink, iri("urn:kernel:listener"))
            .with_arg("exact", ArgRef::Inline(exact.into_bytes()))
            .with_arg("prefix", ArgRef::Inline(prefix.as_bytes().to_vec()));
        issue(&kernel, request, &Capability::root())
    };
    let prefix_only = Request::new(Verb::Sink, iri("urn:kernel:listener"))
        .with_arg("prefix", ArgRef::Inline(names(max + 1).into_bytes()));
    let error = issue(&kernel, prefix_only, &Capability::root()).unwrap_err();
    assert!(matches!(error, Error::InvalidArgument { name, .. } if name == "prefix"));
    assert!(sink("x".repeat(4096), "").is_ok());
    assert!(sink("x".repeat(4097), "").is_err());
    assert!(sink(String::new(), &"x".repeat(4096)).is_ok());
    assert!(sink(String::new(), &"x".repeat(4097)).is_err());
    assert!(sink(names(max - 1), "urn:example:p").is_ok());
    let error = sink(names(max), "urn:example:p").unwrap_err();
    assert!(error.to_string().contains(&format!("({max},")), "{error}");
}

/// A clock the test moves.
struct TestClock(std::sync::atomic::AtomicU64);

impl ikigai_core::Clock for TestClock {
    fn now(&self) -> ikigai_core::Time {
        ikigai_core::Time::from_millis(self.0.load(Ordering::SeqCst))
    }
}

#[test]
fn an_idle_listener_and_a_revoked_one_are_reclaimed() {
    let clock = Arc::new(TestClock(1_000_000.into()));
    let kernel = Kernel::new(Arc::new(EndpointSpace::new())).with_clock(clock.clone());
    let root = Capability::root();
    let made: Vec<String> = (0..LISTENERS_PER_CAPABILITY)
        .map(|_| create(&kernel, &root).unwrap())
        .collect();
    assert!(create(&kernel, &root).is_err());
    // Drained listeners stay; undrained ones are reclaimed after the idle time.
    clock.0.fetch_add(
        (ikigai_core::LISTENER_IDLE_SECS - 1) * 1000,
        Ordering::SeqCst,
    );
    drain(&kernel, &made[0], 0, &root).unwrap();
    clock.0.fetch_add(1000, Ordering::SeqCst);
    let fresh = create(&kernel, &root).unwrap();
    let mut expected = vec![made[0].clone(), fresh.clone()];
    expected.sort();
    assert_eq!(list(&kernel, &root), expected);
    let error = drain(&kernel, &made[1], 0, &root).unwrap_err();
    assert!(error.to_string().contains("not a bearer token"), "{error}");
    // Revoked: after revocation a holder who never saw the ids can create again.
    while list(&kernel, &root).len() < LISTENERS_PER_CAPABILITY {
        create(&kernel, &root).unwrap();
    }
    assert!(create(&kernel, &root).is_err());
    kernel.revoke_listeners(&root);
    assert!(create(&kernel, &root).is_ok());
    assert_eq!(list(&kernel, &root).len(), 1);
}

#[test]
fn a_caller_lists_only_its_own_listeners() {
    let kernel = kernel();
    let mine = reader();
    let listener = create(&kernel, &mine).unwrap();
    create(&kernel, &Capability::root()).unwrap();
    assert_eq!(list(&kernel, &mine), [listener]);
}

#[test]
fn long_thread_names_are_refused_and_name_the_supplied_argument() {
    let kernel = kernel();
    let request = Request::new(Verb::Sink, iri("urn:kernel:listener"))
        .with_arg("prefix", ArgRef::Inline(vec![b'a'; 1_000_000]));
    let error = issue(&kernel, request, &Capability::root()).unwrap_err();
    assert!(
        matches!(&error, Error::InvalidArgument { name, .. } if name == "prefix"),
        "{error}"
    );
    assert!(error.to_string().contains("4096"), "{error}");
}

#[test]
fn parked_wait_survives_idle_reclamation() {
    use std::future::Future;
    use std::task::{Context, Poll};
    let (timer, armed) = manual_timer();
    let clock = Arc::new(TestClock(1_000_000.into()));
    let kernel = Kernel::new(Arc::new(EndpointSpace::new()))
        .with_clock(clock.clone())
        .with_timer(timer);
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    let request =
        Request::new(Verb::Source, iri(&listener)).with_arg("wait", ArgRef::Inline(b"60".to_vec()));
    let mut wait = std::pin::pin!(kernel.issue(request, &root));
    let waker = futures::task::noop_waker();
    let mut cx = Context::from_waker(&waker);
    assert!(matches!(wait.as_mut().poll(&mut cx), Poll::Pending));
    let _deadline = armed.try_recv().expect("wait did not arm");
    clock
        .0
        .fetch_add(ikigai_core::LISTENER_IDLE_SECS * 1000, Ordering::SeqCst);
    create(&kernel, &root).unwrap();
    kernel.cut(CELL);
    let Poll::Ready(result) = wait.as_mut().poll(&mut cx) else {
        panic!("cut did not wake the drain");
    };
    let result = result.unwrap();
    assert!(String::from_utf8(result.bytes)
        .unwrap()
        .starts_with("cuts 1\n"));
}

#[test]
fn list_omits_revoked_listeners_and_is_uncacheable() {
    let kernel = kernel();
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    let request = || Request::new(Verb::Source, iri("urn:kernel:listener"));
    let result = block_on(kernel.issue(request(), &root)).unwrap();
    assert_eq!(result.expiry, ikigai_core::Expiry::Always);
    assert!(String::from_utf8(result.bytes).unwrap().contains(&listener));
    kernel.revoke_listeners(&root);
    assert!(list(&kernel, &root).is_empty());
}

#[test]
fn idle_interval_exceeds_maximum_wait() {
    assert!(
        std::hint::black_box(ikigai_core::LISTENER_IDLE_SECS) > ikigai_core::MAX_LISTENER_WAIT_SECS
    );
}

#[test]
fn documented_limits_match_the_constants() {
    let changelog = include_str!("../../../CHANGELOG.md");
    struct SummaryRenderer;
    impl ikigai_core::MetaRenderer for SummaryRenderer {
        fn render(
            &self,
            description: &ikigai_core::Description,
            _: &ReprType,
        ) -> ikigai_core::Result<Representation> {
            Ok(Representation::new(
                ReprType::new("text/plain"),
                description.summary.as_bytes().to_vec(),
            ))
        }
    }
    let kernel =
        Kernel::with_meta_renderer(Arc::new(EndpointSpace::new()), Arc::new(SummaryRenderer));
    let meta = issue(
        &kernel,
        Request::new(Verb::Meta, iri("urn:kernel:listener")),
        &Capability::root(),
    )
    .unwrap();
    for phrase in [
        format!("{} listeners per scope set", LISTENERS_PER_CAPABILITY),
        format!("{} in the kernel", ikigai_core::MAX_LISTENERS),
        format!("{} names per listener", ikigai_core::MAX_LISTENER_NAMES),
        format!("{} bytes per name", ikigai_core::MAX_LISTENER_NAME_LEN),
        format!("{} seconds", ikigai_core::LISTENER_IDLE_SECS),
    ] {
        assert!(meta.contains(&phrase), "Meta missing {phrase}: {meta}");
        assert!(changelog.contains(&phrase), "CHANGELOG missing {phrase}");
    }
}

#[test]
fn listener_requests_follow_kernel_aliases() {
    let kernel = Kernel::new(Arc::new(EndpointSpace::new())).with_aliases(Arc::new(
        ikigai_core::AliasTable::new().exact("urn:example:listener", "urn:kernel:listener"),
    ));
    let request = Request::new(Verb::Sink, iri("urn:example:listener"))
        .with_arg("exact", ArgRef::Inline(CELL.as_bytes().to_vec()));
    let created = issue(&kernel, request, &Capability::root()).unwrap();
    let list = issue(
        &kernel,
        Request::new(Verb::Source, iri("urn:example:listener")),
        &Capability::root(),
    )
    .unwrap();
    assert_eq!(list, created);
}

#[derive(Default)]
struct TraceRecorder(Mutex<Vec<ikigai_core::TraceEvent>>);
impl ikigai_core::Tracer for TraceRecorder {
    fn record(&self, event: ikigai_core::TraceEvent) {
        self.0.lock().unwrap().push(event);
    }
}

#[test]
fn listener_operations_and_denials_have_trace_nodes() {
    let kernel = kernel();
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    let create_req = || {
        Request::new(Verb::Sink, iri("urn:kernel:listener"))
            .with_arg("exact", ArgRef::Inline(CELL.as_bytes().to_vec()))
    };
    let requests = [
        create_req(),
        Request::new(Verb::Source, iri("urn:kernel:listener")),
        Request::new(Verb::Source, iri(&listener)),
        Request::new(Verb::Delete, iri(&listener)),
    ];
    for request in requests {
        let recorder = Arc::new(TraceRecorder::default());
        block_on(kernel.issue_traced(request, &root, recorder.clone())).unwrap();
        assert_eq!(recorder.0.lock().unwrap().len(), 1);
    }
    let denied = Capability::scoped(["urn:cap:other"]);
    for request in [
        create_req(),
        Request::new(Verb::Source, iri("urn:kernel:listener")),
        Request::new(Verb::Source, iri(&listener)),
        Request::new(Verb::Delete, iri(&listener)),
    ] {
        let recorder = Arc::new(TraceRecorder::default());
        assert!(block_on(kernel.issue_traced(request, &denied, recorder.clone())).is_err());
        assert_eq!(recorder.0.lock().unwrap().len(), 1);
    }
}

#[test]
fn listener_respects_nesting_budget() {
    let forward = ikigai_core::AsyncFnEndpoint::new("forward", |inv| {
        Box::pin(async move { inv.source(&iri("urn:kernel:listener")).await })
    });
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:forward"), forward),
    ))
    .with_max_depth(0);
    assert!(matches!(
        issue(
            &kernel,
            Request::new(Verb::Source, iri("urn:forward")),
            &Capability::root()
        ),
        Err(Error::DepthExceeded { .. })
    ));
}

#[test]
fn listener_wait_respects_run_deadline() {
    let kernel = Kernel::new(Arc::new(EndpointSpace::new()))
        .with_clock(Arc::new(ikigai_core::FixedClock::at(1000)))
        .with_timer(Arc::new(Elapsed));
    let listener = create(&kernel, &Capability::root()).unwrap();
    let request =
        Request::new(Verb::Source, iri(&listener)).with_arg("wait", ArgRef::Inline(b"60".to_vec()));
    let run = ikigai_core::IssueContext::new().with_not_after(ikigai_core::Time::from_millis(1000));
    kernel.cut(CELL);
    let error = block_on(kernel.issue_with_context(request, &Capability::root(), run)).unwrap_err();
    assert!(matches!(error, Error::Timeout(_)), "{error}");
    assert_eq!(
        error.to_string(),
        "timeout: the listener run's deadline passed"
    );
    assert!(drain(&kernel, &listener, 0, &Capability::root())
        .unwrap()
        .starts_with("cuts 1\n"));
}

#[test]
fn a_listener_run_deadline_needs_a_clock_even_with_a_timer() {
    let kernel = kernel_with(Some(Arc::new(Elapsed)), Arc::default());
    let listener = create(&kernel, &Capability::root()).unwrap();
    let request =
        Request::new(Verb::Source, iri(&listener)).with_arg("wait", ArgRef::Inline(b"60".to_vec()));
    let run = ikigai_core::IssueContext::new().with_not_after(ikigai_core::Time::from_millis(1000));
    let error = block_on(kernel.issue_with_context(request, &Capability::root(), run)).unwrap_err();
    assert!(matches!(error, Error::Unsupported { .. }), "{error}");
    assert!(error.to_string().contains("no clock"), "{error}");
}

#[test]
fn listener_mutations_prevent_retry_of_a_crossed_read() {
    for verb in [Verb::Sink, Verb::Delete] {
        let calls = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = futures::channel::oneshot::channel();
        let resume_rx = Arc::new(Mutex::new(Some(resume_rx)));
        let listener_target = Arc::new(Mutex::new(String::new()));
        let endpoint = {
            let calls = calls.clone();
            let listener_target = listener_target.clone();
            ikigai_core::AsyncFnEndpoint::new("composite", move |inv| {
                let calls = calls.clone();
                let entered_tx = entered_tx.clone();
                let rx = resume_rx.lock().unwrap().take();
                let target = listener_target.lock().unwrap().clone();
                Box::pin(async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let request = if verb == Verb::Sink {
                        Request::new(verb, iri("urn:kernel:listener"))
                            .with_arg("exact", ArgRef::Inline(CELL.as_bytes().to_vec()))
                    } else {
                        Request::new(verb, iri(&target))
                    };
                    inv.issue(request).await?;
                    if let Some(rx) = rx {
                        entered_tx.send(()).unwrap();
                        let _ = rx.await;
                    }
                    Ok(
                        Representation::new(ReprType::new("text/plain"), b"value".to_vec())
                            .cacheable()
                            .depends_on(CELL),
                    )
                })
            })
        };
        let kernel = Arc::new(
            Kernel::new(Arc::new(
                EndpointSpace::new().bind(Exact::new("urn:composite"), endpoint),
            ))
            .with_cut_retries(2),
        );
        *listener_target.lock().unwrap() = create(&kernel, &Capability::root()).unwrap();
        let running = {
            let kernel = kernel.clone();
            std::thread::spawn(move || {
                block_on(kernel.issue(
                    Request::new(Verb::Source, iri("urn:composite")),
                    &Capability::root(),
                ))
                .unwrap()
            })
        };
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        kernel.cut(CELL);
        resume_tx.send(()).unwrap();
        let answer = running.join().unwrap();
        assert!(answer.crossed_cut());
        assert_eq!(calls.load(Ordering::SeqCst), 1, "{verb:?}");
    }
}

#[test]
fn listener_rejects_unsupported_arguments_and_faces() {
    let kernel = kernel();
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    for (target, verb, name, arg) in [
        (
            listener.as_str(),
            Verb::Source,
            "as",
            ArgRef::Inline(b"text/turtle".to_vec()),
        ),
        (
            "urn:kernel:listener",
            Verb::Source,
            "as",
            ArgRef::Inline(b"text/turtle".to_vec()),
        ),
        (
            listener.as_str(),
            Verb::Source,
            "timeout",
            ArgRef::Inline(b"5".to_vec()),
        ),
        (
            "urn:kernel:listener",
            Verb::Source,
            "wait",
            ArgRef::Inline(b"999".to_vec()),
        ),
        (
            "urn:kernel:listener",
            Verb::Source,
            "nonsense",
            ArgRef::Inline(b"1".to_vec()),
        ),
        (
            listener.as_str(),
            Verb::Source,
            "wait",
            ArgRef::Reference(iri(CELL)),
        ),
        (
            "urn:kernel:listener",
            Verb::Sink,
            "exact",
            ArgRef::Reference(iri(CELL)),
        ),
        (
            "urn:kernel:listener",
            Verb::Sink,
            "content",
            ArgRef::Inline(b"unexpected".to_vec()),
        ),
    ] {
        let mut request = Request::new(verb, iri(target));
        if verb == Verb::Sink && name != "exact" {
            request = request.with_arg("exact", ArgRef::Inline(CELL.as_bytes().to_vec()));
        }
        let error = issue(&kernel, request.with_arg(name, arg), &root).unwrap_err();
        assert!(error.to_string().contains(name), "{name}: {error}");
        if name == "nonsense" {
            assert!(
                // The listener refuses by its declared contract (ledger #5328), in the
                // kernel's sentence.
                error
                    .to_string()
                    .contains("Source on urn:kernel:listener does not take `nonsense`"),
                "{error}"
            );
        }
    }
}

#[test]
fn listener_actions_are_discoverable_and_wait_is_validated() {
    let kernel = kernel();
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    let validate = |args: &str| {
        let request = Request::new(Verb::Source, iri("urn:kernel:validate"))
            .with_arg("endpoint", ArgRef::Inline(listener.as_bytes().to_vec()))
            .with_arg("verb", ArgRef::Inline(b"source".to_vec()))
            .with_arg("args", ArgRef::Inline(args.as_bytes().to_vec()));
        issue(&kernel, request, &root).unwrap()
    };
    assert!(validate("wait=60").contains("sh:conforms true"));
    let report = validate("wait=999");
    assert!(report.contains("sh:conforms false"), "{report}");
    assert!(report.contains("wait"), "{report}");
    let actions = issue(
        &kernel,
        Request::new(Verb::Source, iri("urn:kernel:actions")),
        &root,
    )
    .unwrap();
    assert!(actions.contains("listener:id:"), "{actions}");
}

#[test]
fn listener_scope_and_id_are_checked_on_both_verbs() {
    let kernel = kernel();
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    let no_listen = Capability::scoped(["urn:cap:example:reader"]);
    for verb in [Verb::Source, Verb::Delete] {
        let err = issue(&kernel, Request::new(verb, iri(&listener)), &no_listen).unwrap_err();
        assert!(
            matches!(err, Error::Denied(ref detail) if detail.contains(CAP_LISTEN)),
            "{err}"
        );
        let malformed = format!("{LISTENER_ID_PREFIX}bad:extra");
        let err = issue(&kernel, Request::new(verb, iri(&malformed)), &root).unwrap_err();
        assert!(
            matches!(err, Error::InvalidArgument { ref name, .. } if name == "id"),
            "{err}"
        );
    }
}

#[test]
fn resource_drain_reports_dropped_cuts() {
    let kernel = kernel();
    let listener = create(&kernel, &Capability::root()).unwrap();
    for _ in 0..(ikigai_core::LISTEN_CAPACITY + 3) {
        kernel.cut(CELL);
    }
    let body = drain(&kernel, &listener, 0, &Capability::root()).unwrap();
    assert!(
        body.starts_with(&format!(
            "cuts {}\ndropped 3\n",
            ikigai_core::LISTEN_CAPACITY
        )),
        "{body}"
    );
}

#[test]
fn dropping_a_parked_wait_releases_the_listener() {
    use std::future::Future;
    use std::task::{Context, Poll};
    let (timer, armed) = manual_timer();
    let kernel = kernel_with(Some(timer), Arc::default());
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    let request =
        Request::new(Verb::Source, iri(&listener)).with_arg("wait", ArgRef::Inline(b"30".to_vec()));
    let mut future = Box::pin(kernel.issue(request, &root));
    let waker = futures::task::noop_waker();
    assert!(matches!(
        future.as_mut().poll(&mut Context::from_waker(&waker)),
        Poll::Pending
    ));
    let deadline = armed.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(future);
    drop(deadline);
    let next = {
        let (kernel, listener) = (kernel.clone(), listener.clone());
        std::thread::spawn(move || drain(&kernel, &listener, 30, &Capability::root()))
    };
    let deadline = armed.recv_timeout(Duration::from_secs(2)).unwrap();
    kernel.cut(CELL);
    let _ = deadline.send(());
    assert!(next.join().unwrap().unwrap().starts_with("cuts 1\n"));
}

#[test]
fn run_deadline_cancels_a_parked_listener_wait() {
    let (timer, armed) = manual_timer();
    let kernel = Arc::new(
        Kernel::new(Arc::new(EndpointSpace::new()))
            .with_clock(Arc::new(ikigai_core::FixedClock::at(1000)))
            .with_timer(timer),
    );
    let listener = create(&kernel, &Capability::root()).unwrap();
    let running = {
        let (kernel, listener) = (kernel.clone(), listener.clone());
        std::thread::spawn(move || {
            let request = Request::new(Verb::Source, iri(&listener))
                .with_arg("wait", ArgRef::Inline(b"60".to_vec()));
            let run = ikigai_core::IssueContext::new()
                .with_not_after(ikigai_core::Time::from_millis(2000));
            block_on(kernel.issue_with_context(request, &Capability::root(), run))
        })
    };
    let deadline = armed.recv_timeout(Duration::from_secs(2)).unwrap();
    let listener_timeout = armed.recv_timeout(Duration::from_secs(2)).unwrap();
    deadline.send(()).unwrap();
    assert!(matches!(running.join().unwrap(), Err(Error::Timeout(_))));
    drop(listener_timeout);
    assert_eq!(
        drain(&kernel, &listener, 0, &Capability::root()).unwrap(),
        "cuts 0\ndropped 0\n"
    );
}

#[test]
fn an_idle_drain_arms_one_sixty_second_sleep_and_reports_no_cuts() {
    struct RecordTimer(Arc<Mutex<Vec<Duration>>>);
    impl Timer for RecordTimer {
        fn sleep(&self, duration: Duration) -> BoxFuture<()> {
            self.0.lock().unwrap().push(duration);
            Box::pin(async {})
        }
    }
    let durations = Arc::new(Mutex::new(Vec::new()));
    let kernel = kernel_with(
        Some(Arc::new(RecordTimer(durations.clone()))),
        Arc::default(),
    );
    let mine = reader();
    read(&kernel, &mine);
    let listener = create(&kernel, &mine).unwrap();
    assert_eq!(
        drain(&kernel, &listener, 60, &mine).unwrap(),
        "cuts 0\ndropped 0\n"
    );
    assert_eq!(*durations.lock().unwrap(), [Duration::from_secs(60)]);
}

#[test]
fn listener_delete_accepts_empty_command_line_content() {
    let kernel = kernel();
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    let delete = |content: &[u8]| {
        issue(
            &kernel,
            Request::new(Verb::Delete, iri(&listener))
                .with_arg("content", ArgRef::Inline(content.to_vec())),
            &root,
        )
    };
    let error = delete(b"unexpected body").unwrap_err();
    assert!(error.to_string().contains("content"), "{error}");
    assert!(
        error.to_string().contains("delete accepts only blank"),
        "{error}"
    );
    delete(b"").unwrap();
    let listener = create(&kernel, &root).unwrap();
    issue(
        &kernel,
        Request::new(Verb::Delete, iri(&listener))
            .with_arg("content", ArgRef::Inline(b" \t".to_vec()))
            .with_arg("as", ArgRef::Inline(b"text/plain".to_vec())),
        &root,
    )
    .unwrap();
}

#[test]
fn unsupported_listener_verbs_are_not_argument_errors() {
    let kernel = kernel();
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    for target in ["urn:kernel:listener", &listener] {
        for request in [
            Request::new(Verb::Exists, iri(target)),
            Request::new(Verb::Exists, iri(target))
                .with_arg("nonsense", ArgRef::Inline(b"1".to_vec())),
        ] {
            let error = issue(&kernel, request, &root).unwrap_err();
            assert!(
                matches!(
                    error,
                    Error::Unsupported {
                        verb: Some(Verb::Exists),
                        ..
                    }
                ),
                "{error}"
            );
        }
    }
}

#[test]
fn validate_and_listener_operations_agree_on_wait_and_create_content() {
    let kernel = kernel_with(Some(Arc::new(Elapsed)), Arc::default());
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    let validate = |target: &str, verb: &str, args: &str| {
        let request = Request::new(Verb::Source, iri("urn:kernel:validate"))
            .with_arg("endpoint", ArgRef::Inline(target.as_bytes().to_vec()))
            .with_arg("verb", ArgRef::Inline(verb.as_bytes().to_vec()))
            .with_arg("args", ArgRef::Inline(args.as_bytes().to_vec()));
        issue(&kernel, request, &root).unwrap()
    };
    for (value, conforms) in [
        ("0", true),
        ("5", true),
        ("60", true),
        ("05", false),
        ("+5", false),
        ("00", false),
        (" 5", true),
        ("5 ", true),
        ("61", false),
        ("", false),
        (" ", false),
    ] {
        let report = validate(&listener, "source", &format!("wait={value}"));
        assert!(
            report.contains(&format!("sh:conforms {conforms}")),
            "{value:?}: {report}"
        );
        let request = Request::new(Verb::Source, iri(&listener))
            .with_arg("wait", ArgRef::Inline(value.as_bytes().to_vec()));
        let result = issue(&kernel, request, &root);
        assert_eq!(result.is_ok(), conforms, "{value:?}: {result:?}");
        if ["+5", "05", "00"].contains(&value) {
            let error = result.unwrap_err().to_string();
            assert!(
                error.contains("without a sign or leading zeroes"),
                "{error}"
            );
        }
    }
    let target = "urn:kernel:listener";
    // The validate args field is plain key=value text, not URL-encoded.
    for (value, conforms) in [("", true), (" ", true), ("%20", false), ("body", false)] {
        let report = validate(target, "sink", &format!("exact={CELL}&content={value}"));
        assert!(
            report.contains(&format!("sh:conforms {conforms}")),
            "{value:?}: {report}"
        );
        let request = Request::new(Verb::Sink, iri(target))
            .with_arg("exact", ArgRef::Inline(CELL.as_bytes().to_vec()))
            .with_arg("content", ArgRef::Inline(value.as_bytes().to_vec()))
            .with_arg("as", ArgRef::Inline(b"text/plain".to_vec()));
        let result = issue(&kernel, request, &root);
        assert_eq!(result.is_ok(), conforms, "{value:?}: {result:?}");
    }
}

#[test]
fn listener_faces_use_standard_refusals_including_empty_as() {
    let kernel = kernel();
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    for (target, verb) in [
        ("urn:kernel:listener", Verb::Source),
        ("urn:kernel:listener", Verb::Sink),
        (&listener, Verb::Source),
        (&listener, Verb::Delete),
    ] {
        for face in ["", "text/turtle"] {
            let request = Request::new(verb, iri(target))
                .with_arg("as", ArgRef::Inline(face.as_bytes().to_vec()));
            let error = issue(&kernel, request, &root).unwrap_err();
            assert!(
                error.to_string().contains(&format!(
                    "`{face}` is not a face of `{target}` (text/plain)"
                )),
                "{error}"
            );
        }
    }
}

/// A listener resource registers through `Kernel::listen`, so it hears what that hears: for an
/// action shared by scope set (ledger #5016), the cut of an entry ANOTHER principal on the same
/// scope set read.
#[test]
fn a_listener_resource_hears_the_cut_of_a_shared_entry_another_principal_read() {
    const SHARED: &str = "urn:example:shared";
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&reads);
    let shared = FnEndpoint::new("shared", move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(Representation::new(ReprType::new("text/plain"), b"same".to_vec()).cacheable())
    })
    .with_description(
        ikigai_core::Description::new("shared")
            .verb(Verb::Source)
            .action(ikigai_core::ActionSpec::new(Verb::Source).shared_by_scope_set()),
    );
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new(SHARED), shared),
    ))
    .with_timer(Arc::new(Elapsed));
    let person = |who: &str| {
        Capability::scoped([CAP_LISTEN, "urn:cap:example:reader"])
            .with_principal(who)
            .unwrap()
    };
    let alice = person("urn:example:person:alice");
    let bob = person("urn:example:person:bob");
    let create = Request::new(Verb::Sink, iri("urn:kernel:listener"))
        .with_arg("exact", ArgRef::Inline(SHARED.as_bytes().to_vec()));
    let listener = issue(&kernel, create, &alice).unwrap().trim().to_string();

    // Nothing resident yet: a cut is not heard.
    kernel.cut(SHARED);
    assert_eq!(
        drain(&kernel, &listener, 0, &alice).unwrap(),
        "cuts 0\ndropped 0\n"
    );

    // Bob computes the shared entry; Alice, who has never read it, hears its cut.
    issue(&kernel, Request::new(Verb::Source, iri(SHARED)), &bob).unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    kernel.cut(SHARED);
    let body = drain(&kernel, &listener, 0, &alice).unwrap();
    assert!(body.starts_with("cuts 1\ndropped 0\ncut "), "{body}");
    assert!(body.ends_with(&format!(" {SHARED}\n")), "{body}");
}
