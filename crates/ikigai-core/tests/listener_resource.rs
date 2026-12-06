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
    let kernel = kernel();
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    let cutter = {
        let kernel = kernel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            kernel.cut(CELL);
        })
    };
    let started = std::time::Instant::now();
    let body = drain(&kernel, &listener, 30, &root).unwrap();
    cutter.join().unwrap();
    assert!(body.starts_with("cuts 1\n"), "{body}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "woke on the cut, not the deadline"
    );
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
    let kernel = kernel();
    let mine = reader();
    read(&kernel, &mine); // the reader hears only threads its own reads rest on
    let listener = create(&kernel, &mine).unwrap();
    let waiter = {
        let (kernel, listener, mine) = (kernel.clone(), listener.clone(), mine.clone());
        std::thread::spawn(move || drain(&kernel, &listener, 30, &mine))
    };
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(kernel.revoke_listeners(&mine), 1);
    let started = std::time::Instant::now();
    let error = waiter.join().unwrap().unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the wait woke on the revocation"
    );
    assert!(matches!(error, Error::Denied(_)), "{error}");
    assert!(error.to_string().contains("revoked"), "{error}");
    // A cut after revocation is not heard, and the next drain is refused too.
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
    let error = drain(&kernel, &made[0], 61, &root).unwrap_err();
    assert!(error.to_string().contains("(60 seconds)"), "{error}");
    // Deleting one frees a place.
    issue(&kernel, Request::new(Verb::Delete, iri(&made[0])), &root).unwrap();
    assert!(create(&kernel, &root).is_ok());
}

#[test]
fn one_wait_at_a_time_per_listener() {
    let kernel = kernel();
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    let first = {
        let (kernel, listener) = (kernel.clone(), listener.clone());
        std::thread::spawn(move || drain(&kernel, &listener, 30, &Capability::root()))
    };
    std::thread::sleep(Duration::from_millis(100));
    let error = drain(&kernel, &listener, 5, &root).unwrap_err();
    assert!(matches!(error, Error::Conflict(_)), "{error}");
    kernel.cut(CELL);
    assert!(first.join().unwrap().unwrap().starts_with("cuts 1\n"));
}

/// The acceptance test (section 8.3): a worker that reads, waits and reads again on a
/// wake makes one read per change, not one per poll interval. Three writes, spread out;
/// the worker's reads are the first one and one per change.
#[test]
fn a_worker_makes_one_request_per_change() {
    let reads = Arc::new(AtomicUsize::new(0));
    let kernel = kernel_with(Some(Arc::new(ThreadTimer)), reads.clone());
    let mine = reader();
    let writer = Capability::root();

    assert_eq!(read(&kernel, &mine), "0");
    let listener = create(&kernel, &mine).unwrap();
    let writes = {
        let kernel = kernel.clone();
        std::thread::spawn(move || {
            for _ in 0..3 {
                std::thread::sleep(Duration::from_millis(150));
                write(&kernel, &writer);
            }
        })
    };
    let mut seen = Vec::new();
    let mut drains = 0;
    while seen.len() < 3 {
        let body = drain(&kernel, &listener, 30, &mine).unwrap();
        drains += 1;
        // A wake is a hint: read again to learn what changed.
        if !body.starts_with("cuts 0\n") {
            seen.push(read(&kernel, &mine));
        }
    }
    writes.join().unwrap();
    assert_eq!(seen, ["1", "2", "3"]);
    assert_eq!(
        reads.load(Ordering::SeqCst),
        4,
        "one read first, then one per change"
    );
    assert_eq!(drains, 3, "one drain per change: no wake without a cut");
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
    let clock = Arc::new(TestClock(1_000_000.into()));
    let kernel = Kernel::new(Arc::new(EndpointSpace::new()))
        .with_clock(clock.clone())
        .with_timer(Arc::new(ThreadTimer));
    let root = Capability::root();
    let listener = create(&kernel, &root).unwrap();
    let request =
        Request::new(Verb::Source, iri(&listener)).with_arg("wait", ArgRef::Inline(b"60".to_vec()));
    let mut wait = Box::pin(kernel.issue(request, &root));
    let waker = futures::task::noop_waker();
    let mut cx = Context::from_waker(&waker);
    assert!(matches!(wait.as_mut().poll(&mut cx), Poll::Pending));
    clock
        .0
        .fetch_add(ikigai_core::LISTENER_IDLE_SECS * 1000, Ordering::SeqCst);
    create(&kernel, &root).unwrap();
    kernel.cut(CELL);
    let result = block_on(wait).unwrap();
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
    for n in [
        LISTENERS_PER_CAPABILITY as u64,
        ikigai_core::MAX_LISTENERS as u64,
        ikigai_core::MAX_LISTENER_NAMES as u64,
        ikigai_core::LISTENER_IDLE_SECS,
    ] {
        assert!(meta.contains(&n.to_string()), "Meta missing {n}: {meta}");
        assert!(changelog.contains(&n.to_string()), "CHANGELOG missing {n}");
    }
}
