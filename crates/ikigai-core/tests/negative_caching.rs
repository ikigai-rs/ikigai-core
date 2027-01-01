//! **Negative caching** (ledger #2657): a failure cached for a STATED time, so a
//! composite that catches one failing branch caches around it and retries on schedule,
//! instead of recomputing on every read for as long as that branch fails.
//!
//! Before it, a caller that caught any failure but a miss was uncacheable at once
//! (`Recorded::record` in `endpoint.rs`): a feed stream that returned one failed feed
//! as a value recomputed the whole stream on every read. What these pin: an expiring
//! failure keeps its catcher cacheable until the expiry and then recomputes; a failure
//! with no stated expiry is never cached, as before; a cut drops a cached failure; the
//! host's ceiling clamps a stated expiry; and the readouts name a cached failure.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, Capability, Clock, EndpointSpace, Error, Exact, FnEndpoint, Iri, Kernel,
    ReprType, Representation, Request, Time, TraceEvent, Tracer, Verb, DEFAULT_FAILURE_CEILING,
    FAILED_NOTE, FAILURE_CACHED_NOTE, UNCACHED_NOTE,
};

const START: u64 = 1_000;

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn source(target: &str) -> Request {
    Request::new(Verb::Source, iri(target))
}

fn text(body: &str) -> Representation {
    Representation::new(ReprType::new("text/plain"), body.as_bytes().to_vec())
}

/// A clock a test moves forward.
#[derive(Default)]
struct Moving(AtomicU64);
impl Clock for Moving {
    fn now(&self) -> Time {
        Time::from_millis(self.0.load(Ordering::SeqCst))
    }
}
impl Moving {
    fn at(millis: u64) -> Arc<Moving> {
        Arc::new(Moving(AtomicU64::new(millis)))
    }
    fn set(&self, millis: u64) {
        self.0.store(millis, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct Collect(Mutex<Vec<TraceEvent>>);
impl Tracer for Collect {
    fn record(&self, event: TraceEvent) {
        self.0.lock().unwrap().push(event);
    }
}

/// How a failing feed states (or does not state) its failure's expiry.
#[derive(Clone, Copy)]
enum Stated {
    Nothing,
    In(Duration),
}

/// A feed that always fails with `error`, stating `stated`, counting its calls.
fn failing(calls: Arc<AtomicUsize>, stated: Stated, error: Error) -> AsyncFnEndpoint {
    AsyncFnEndpoint::new("failing feed", move |inv| {
        let calls = Arc::clone(&calls);
        let error = error.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            if let Stated::In(ttl) = stated {
                inv.failure_expires_in(ttl);
            }
            Err(error)
        })
    })
}

/// A stream over two feeds that returns a failed feed as a VALUE, counting its calls.
fn stream(calls: Arc<AtomicUsize>) -> AsyncFnEndpoint {
    AsyncFnEndpoint::new("stream", move |inv| {
        let calls = Arc::clone(&calls);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let mut out = Vec::new();
            for feed in ["urn:feed:ok", "urn:feed:down"] {
                match inv.source(&iri(feed)).await {
                    Ok(r) => out.push(String::from_utf8_lossy(&r.bytes).into_owned()),
                    Err(e) => out.push(format!("failed: {e}")),
                }
            }
            Ok(text(&out.join("\n")).cacheable())
        })
    })
}

struct Fixture {
    kernel: Kernel,
    clock: Arc<Moving>,
    stream: Arc<AtomicUsize>,
    down: Arc<AtomicUsize>,
}

fn fixture_with(stated: Stated, error: Error, clock: Option<Arc<Moving>>) -> Fixture {
    let stream_calls = Arc::new(AtomicUsize::new(0));
    let down_calls = Arc::new(AtomicUsize::new(0));
    let space = EndpointSpace::new()
        .bind(Exact::new("urn:stream"), stream(Arc::clone(&stream_calls)))
        .bind(
            Exact::new("urn:feed:ok"),
            FnEndpoint::new("ok feed", |_| Ok(text("ok").cacheable())),
        )
        .bind(
            Exact::new("urn:feed:down"),
            failing(Arc::clone(&down_calls), stated, error),
        );
    let moving = clock.clone().unwrap_or_else(|| Moving::at(START));
    let mut kernel = Kernel::new(Arc::new(space));
    if clock.is_some() {
        kernel = kernel.with_clock(moving.clone());
    }
    Fixture {
        kernel,
        clock: moving,
        stream: stream_calls,
        down: down_calls,
    }
}

fn fixture(stated: Stated) -> Fixture {
    fixture_with(
        stated,
        Error::Unavailable("origin answered 500".into()),
        Some(Moving::at(START)),
    )
}

impl Fixture {
    fn read(&self) -> String {
        let r = block_on(self.kernel.issue(source("urn:stream"), &Capability::root())).unwrap();
        String::from_utf8(r.bytes).unwrap()
    }

    fn calls(&self) -> (usize, usize) {
        (
            self.stream.load(Ordering::SeqCst),
            self.down.load(Ordering::SeqCst),
        )
    }

    fn readout(&self, target: &str) -> String {
        let r = block_on(self.kernel.issue(source(target), &Capability::root())).unwrap();
        String::from_utf8(r.bytes).unwrap()
    }
}

#[test]
fn a_composite_catching_an_expiring_failure_is_cached_until_the_expiry_then_recomputes() {
    let f = fixture(Stated::In(Duration::from_secs(60)));
    let first = f.read();
    assert!(first.contains("failed: unavailable"), "{first}");
    assert_eq!(f.calls(), (1, 1));

    // Within the minute: the stream is served from the cache, and nothing recomputes.
    f.clock.set(START + 59_999);
    assert_eq!(f.read(), first);
    assert_eq!(
        f.calls(),
        (1, 1),
        "the stream cached around the failing feed"
    );

    // Past it: the stream recomputes and the feed is asked again, on schedule.
    f.clock.set(START + 60_000);
    f.read();
    assert_eq!(f.calls(), (2, 2), "the expiry passed: retried");
}

#[test]
fn a_failure_with_no_stated_expiry_is_never_cached() {
    let f = fixture(Stated::Nothing);
    f.read();
    f.read();
    assert_eq!(f.calls(), (2, 2), "every read recomputes, as before");

    let collect = Arc::new(Collect::default());
    block_on(
        f.kernel
            .issue_traced(source("urn:stream"), &Capability::root(), collect.clone()),
    )
    .unwrap();
    let events = collect.0.lock().unwrap();
    let event = events.iter().find(|e| e.target == "urn:stream").unwrap();
    let why = event.notes.iter().find(|(k, _)| k == UNCACHED_NOTE);
    assert_eq!(
        why.map(|(_, v)| v.as_str()),
        Some("failed urn:feed:down"),
        "{:?}",
        event.notes
    );
    assert!(!f.readout("urn:kernel:cache").contains("failures"));
}

#[test]
fn a_cut_on_the_failing_resource_drops_the_cached_failure() {
    let f = fixture(Stated::In(Duration::from_secs(60)));
    f.read();
    f.read();
    assert_eq!(f.calls(), (1, 1));

    f.kernel.cut("urn:feed:down");
    f.read();
    assert_eq!(
        f.calls(),
        (2, 2),
        "the cut dropped the failure and the stream"
    );

    // And the failure the recompute cached is served again.
    f.read();
    assert_eq!(f.calls(), (2, 2));
}

#[test]
fn the_ceiling_clamps_a_stated_expiry() {
    let day = Stated::In(Duration::from_secs(24 * 60 * 60));

    // The default: five minutes.
    let f = fixture(day);
    f.read();
    let ceiling = DEFAULT_FAILURE_CEILING.as_millis() as u64;
    assert_eq!(ceiling, 300_000);
    f.clock.set(START + ceiling - 1);
    f.read();
    assert_eq!(f.calls(), (1, 1));
    f.clock.set(START + ceiling);
    f.read();
    assert_eq!(
        f.calls(),
        (2, 2),
        "a day was clamped to the default ceiling"
    );

    // A host's own ceiling.
    let mut f = fixture(day);
    f.kernel = f.kernel.with_failure_ceiling(Duration::from_secs(10));
    f.read();
    f.clock.set(START + 9_999);
    f.read();
    assert_eq!(f.calls(), (1, 1));
    f.clock.set(START + 10_000);
    f.read();
    assert_eq!(
        f.calls(),
        (2, 2),
        "a day was clamped to the host's ten seconds"
    );

    // A ceiling of zero caches no failure at all.
    let mut f = fixture(day);
    f.kernel = f.kernel.with_failure_ceiling(Duration::ZERO);
    f.read();
    f.read();
    assert_eq!(f.calls(), (2, 2));
}

#[test]
fn the_failing_resource_itself_is_served_from_the_cache_and_says_so() {
    let f = fixture(Stated::In(Duration::from_secs(60)));
    let feed = || block_on(f.kernel.issue(source("urn:feed:down"), &Capability::root()));
    assert!(matches!(feed(), Err(Error::Unavailable(_))));
    let collect = Arc::new(Collect::default());
    let again = block_on(f.kernel.issue_traced(
        source("urn:feed:down"),
        &Capability::root(),
        collect.clone(),
    ));
    assert_eq!(again, Err(Error::Unavailable("origin answered 500".into())));
    assert_eq!(f.down.load(Ordering::SeqCst), 1);
    let events = collect.0.lock().unwrap();
    let event = &events[0];
    assert!(event.cache_hit);
    assert!(event
        .notes
        .contains(&(FAILED_NOTE.to_string(), "unavailable".to_string())));
    assert!(event.notes.contains(&(
        FAILURE_CACHED_NOTE.to_string(),
        format!("until {}", START + 60_000)
    )));
}

#[test]
fn the_readouts_name_a_cached_failure_and_its_expiry() {
    let f = fixture(Stated::In(Duration::from_secs(60)));
    f.read();
    let line = format!("until {}  failed unavailable", START + 60_000);
    for readout in ["urn:kernel:cache", "urn:kernel:uncached"] {
        let body = f.readout(readout);
        assert!(
            body.contains("failures (cached until a stated expiry)"),
            "{readout}:\n{body}"
        );
        let row = body
            .lines()
            .find(|l| l.contains("urn:feed:down"))
            .unwrap_or_else(|| panic!("{readout}:\n{body}"));
        assert!(row.contains("live"), "{row}");
        assert!(row.contains(&line), "{row}");
    }
    f.kernel.cut("urn:feed:down");
    let body = f.readout("urn:kernel:cache");
    let row = body.lines().find(|l| l.contains("urn:feed:down")).unwrap();
    assert!(
        row.contains("cut"),
        "a cut failure is marked, not hidden: {row}"
    );
}

#[test]
fn uncached_turtle_mirrors_the_cached_failure_footer() {
    use oxrdf::{NamedOrBlankNode, Term};

    let f = fixture(Stated::In(Duration::from_secs(60)));
    f.read();
    assert_eq!(
        f.readout("urn:kernel:uncached"),
        concat!(
            "uncached (why a computed read was not cached; the last 64, most recent first)\n",
            "  (nothing computed uncached)\n",
            "failures (cached until a stated expiry)\n",
            "  entries  1 (0 stale)\n",
            "  urn:feed:down  live     until 61000  failed unavailable\n",
        )
    );
    let graph = |target: Option<&str>| {
        let mut request = source("urn:kernel:uncached")
            .with_arg("as", ikigai_core::ArgRef::Inline(b"text/turtle".to_vec()));
        if let Some(target) = target {
            request = request.with_arg(
                "target",
                ikigai_core::ArgRef::Inline(target.as_bytes().to_vec()),
            );
        }
        let answer = block_on(f.kernel.issue(request, &Capability::root())).unwrap();
        oxttl::TurtleParser::new()
            .for_slice(&answer.bytes)
            .map(Result::unwrap)
            .collect::<Vec<_>>()
    };
    let live = graph(None);
    assert_eq!(live, graph(Some("urn:not:the:failure")));
    let node = &live[0].subject;
    assert!(matches!(node, NamedOrBlankNode::NamedNode(_)));
    assert!(live.iter().all(|triple| &triple.subject == node));
    assert!(live.iter().any(|t| {
        t.predicate.as_str() == "https://ikigai-rs.dev/ns#resolvedFrom"
            && matches!(&t.object, Term::NamedNode(n) if n.as_str() == "urn:feed:down")
    }));
    let assert_property = |graph: &[oxrdf::Triple], property, expected| {
        assert!(graph.iter().any(|t| {
            &t.subject == node
                && t.predicate.as_str() == format!("https://ikigai-rs.dev/ns#{property}")
                && matches!(&t.object, Term::Literal(l) if l.value() == expected)
        }));
    };
    assert_property(&live, "entryState", "live");
    assert_property(&live, "cachedUntilMillis", "61000");
    assert_property(&live, "failureKind", "unavailable");
    f.kernel.cut("urn:feed:down");
    assert_property(&graph(None), "entryState", "cut");
}

#[test]
fn a_denial_a_miss_a_depth_refusal_or_a_clock_free_kernel_caches_no_failure() {
    for error in [
        Error::Denied("no".into()),
        Error::NotFound("gone".into()),
        // An endpoint's OWN `Unresolved` with a stated expiry, beside the kernel's
        // (ledger #3869): excluded since negative caching began, pinned here.
        Error::Unresolved(iri("urn:feed:elsewhere")),
        Error::DepthExceeded {
            depth: 3,
            target: iri("urn:deep"),
        },
    ] {
        let f = fixture_with(
            Stated::In(Duration::from_secs(60)),
            error.clone(),
            Some(Moving::at(START)),
        );
        let feed = || block_on(f.kernel.issue(source("urn:feed:down"), &Capability::root()));
        assert!(feed().is_err());
        assert!(feed().is_err());
        assert_eq!(f.down.load(Ordering::SeqCst), 2, "{error:?} was cached");
    }

    let f = fixture_with(
        Stated::In(Duration::from_secs(60)),
        Error::Unavailable("down".into()),
        None,
    );
    f.read();
    f.read();
    assert_eq!(f.calls(), (2, 2), "no clock: nothing could tell it expired");
}

#[test]
fn a_failure_that_read_something_volatile_is_not_cached() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let space = EndpointSpace::new()
        .bind(
            Exact::new("urn:volatile"),
            FnEndpoint::new("volatile", |_| Ok(text("now"))),
        )
        .bind(
            Exact::new("urn:feed:down"),
            AsyncFnEndpoint::new("reads then fails", move |inv| {
                let counted = Arc::clone(&counted);
                Box::pin(async move {
                    counted.fetch_add(1, Ordering::SeqCst);
                    inv.source(&iri("urn:volatile")).await?;
                    inv.failure_expires_in(Duration::from_secs(60));
                    Err(Error::Unavailable("down".into()))
                })
            }),
        );
    let kernel = Kernel::new(Arc::new(space)).with_clock(Moving::at(START));
    for _ in 0..2 {
        assert!(block_on(kernel.issue(source("urn:feed:down"), &Capability::root())).is_err());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn an_answer_supersedes_a_cached_failure_under_the_same_key() {
    // The failure is cached; a cut drops it; the resource recovers and its answer is
    // cached in its place — the readout lists no failure for it any more.
    let recovered = Arc::new(AtomicUsize::new(0));
    let flag = Arc::clone(&recovered);
    let space = EndpointSpace::new().bind(
        Exact::new("urn:feed:flaky"),
        AsyncFnEndpoint::new("flaky", move |inv| {
            let flag = Arc::clone(&flag);
            Box::pin(async move {
                if flag.load(Ordering::SeqCst) == 0 {
                    inv.failure_expires_in(Duration::from_secs(60));
                    // Not a `Timeout`: a run-context refusal is never cached (ledger #3869).
                    Err(Error::Unavailable("down".into()))
                } else {
                    Ok(text("back").cacheable())
                }
            })
        }),
    );
    let kernel = Kernel::new(Arc::new(space)).with_clock(Moving::at(START));
    let read = || block_on(kernel.issue(source("urn:feed:flaky"), &Capability::root()));
    assert!(read().is_err());
    recovered.store(1, Ordering::SeqCst);
    assert!(read().is_err(), "still the cached failure");
    kernel.cut("urn:feed:flaky");
    assert_eq!(read().unwrap().bytes, b"back");
    let cache = String::from_utf8(
        block_on(kernel.issue(source("urn:kernel:cache"), &Capability::root()))
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert!(!cache.contains("failures"), "{cache}");
}

#[test]
fn a_cached_failure_costs_one_request() {
    let calls = Arc::new(AtomicUsize::new(0));
    let runs = calls.clone();
    let failing = AsyncFnEndpoint::new("failing", move |inv| {
        runs.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            inv.issue(source("urn:leaf")).await?;
            inv.failure_expires_in(Duration::from_secs(10));
            Err(Error::Unavailable("down".into()))
        })
    });
    let runner = AsyncFnEndpoint::new("runner", |inv| {
        Box::pin(async move { inv.issue(source("urn:down")).await })
    });
    let space = EndpointSpace::new()
        .bind(Exact::new("urn:runner"), runner)
        .bind(Exact::new("urn:down"), failing)
        .bind(
            Exact::new("urn:leaf"),
            FnEndpoint::new("leaf", |_| Ok(text("ok").cacheable())),
        );
    let kernel = Kernel::new(Arc::new(space)).with_clock(Moving::at(START));
    assert!(matches!(
        block_on(kernel.issue(source("urn:down"), &Capability::root())),
        Err(Error::Unavailable(_))
    ));
    let run = ikigai_core::IssueContext::new().with_request_limit(1);
    let result =
        block_on(kernel.issue_with_context(source("urn:runner"), &Capability::root(), run.clone()));
    assert!(matches!(result, Err(Error::Unavailable(_))));
    assert_eq!(run.requests_remaining(), Some(0));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

fn row_limit() -> Error {
    Error::OverBudget {
        detail: "row limit".into(),
    }
}

#[test]
fn endpoint_bound_refusal_can_be_reused() {
    for (state_bound, state_expiry, expected) in
        [(true, true, 1), (false, true, 2), (true, false, 2)]
    {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
            Exact::new("urn:bound"),
            AsyncFnEndpoint::new("bound", move |inv| {
                let counted = Arc::clone(&counted);
                Box::pin(async move {
                    counted.fetch_add(1, Ordering::SeqCst);
                    if state_expiry {
                        inv.failure_expires_in(Duration::from_secs(60));
                    }
                    if state_bound {
                        inv.failure_is_own_bound();
                    }
                    let original = row_limit();
                    Err(original.clone())
                })
            }),
        )))
        .with_clock(Moving::at(START));
        for _ in 0..2 {
            assert!(matches!(
                block_on(kernel.issue(source("urn:bound"), &Capability::root())),
                Err(Error::OverBudget { .. })
            ));
        }
        assert_eq!(calls.load(Ordering::SeqCst), expected);
    }
}

#[test]
fn endpoint_bound_obeys_cut_expiry_ceiling_and_composite() {
    let clock = Moving::at(START);
    let bound_calls = Arc::new(AtomicUsize::new(0));
    let composite_calls = Arc::new(AtomicUsize::new(0));
    let counted = bound_calls.clone();
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(
                Exact::new("urn:feed:down"),
                AsyncFnEndpoint::new("bound", move |inv| {
                    let counted = counted.clone();
                    Box::pin(async move {
                        counted.fetch_add(1, Ordering::SeqCst);
                        inv.source(&iri("urn:feed:ok")).await?;
                        inv.failure_expires_in(Duration::from_secs(60));
                        inv.failure_is_own_bound();
                        Err(row_limit())
                    })
                }),
            )
            .bind(
                Exact::new("urn:feed:ok"),
                FnEndpoint::new("ok", |_| Ok(text("ok").cacheable())),
            )
            .bind(Exact::new("urn:stream"), stream(composite_calls.clone())),
    ))
    .with_clock(clock.clone())
    .with_failure_ceiling(Duration::from_secs(10));
    let read = || block_on(kernel.issue(source("urn:stream"), &Capability::root())).unwrap();
    read();
    read();
    assert_eq!(
        (
            bound_calls.load(Ordering::SeqCst),
            composite_calls.load(Ordering::SeqCst)
        ),
        (1, 1)
    );
    kernel.cut("urn:feed:down");
    read();
    assert_eq!(
        (
            bound_calls.load(Ordering::SeqCst),
            composite_calls.load(Ordering::SeqCst)
        ),
        (2, 2)
    );
    kernel.cut("urn:feed:ok");
    read();
    assert_eq!(bound_calls.load(Ordering::SeqCst), 3);
    clock.set(START + 9_999);
    read();
    assert_eq!(bound_calls.load(Ordering::SeqCst), 3);
    clock.set(START + 10_000);
    read();
    assert_eq!(
        (
            bound_calls.load(Ordering::SeqCst),
            composite_calls.load(Ordering::SeqCst)
        ),
        (4, 4)
    );
}

#[test]
fn endpoint_bound_expires_at_its_stated_time() {
    let clock = Moving::at(START);
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
        Exact::new("urn:bound"),
        AsyncFnEndpoint::new("bound", move |inv| {
            let counted = counted.clone();
            Box::pin(async move {
                counted.fetch_add(1, Ordering::SeqCst);
                inv.failure_expires_in(Duration::from_secs(2));
                inv.failure_is_own_bound();
                Err(row_limit())
            })
        }),
    )))
    .with_clock(clock.clone());
    let read = || {
        let _ = block_on(kernel.issue(source("urn:bound"), &Capability::root()));
    };
    read();
    clock.set(START + 1_999);
    read();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    clock.set(START + 2_000);
    read();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn run_limits_override_the_own_bound_statement() {
    use ikigai_core::IssueContext;
    for deadline in [false, true] {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
            Exact::new("urn:bound"),
            AsyncFnEndpoint::new("bound", move |inv| {
                let counted = counted.clone();
                Box::pin(async move {
                    counted.fetch_add(1, Ordering::SeqCst);
                    inv.failure_expires_in(Duration::from_secs(60));
                    inv.failure_is_own_bound();
                    if deadline {
                        if inv.time_left_checked()? == Some(Duration::ZERO) {
                            return Err(Error::Timeout("deadline passed".into()));
                        }
                    } else {
                        let _held = inv.memory_budget().unwrap().reserve(10)?;
                    }
                    Ok(text("ok").cacheable())
                })
            }),
        )))
        .with_clock(Moving::at(START))
        .with_stream_memory(100, 100);
        let first = if deadline {
            IssueContext::new().with_not_after(Time::from_millis(START))
        } else {
            IssueContext::new().with_memory_limit(1)
        };
        assert!(block_on(kernel.issue_with_context(
            source("urn:bound"),
            &Capability::root(),
            first
        ))
        .is_err());
        assert!(block_on(
            kernel.issue_with_context(
                source("urn:bound"),
                &Capability::root(),
                IssueContext::new()
                    .with_memory_limit(100)
                    .with_not_after(Time::from_millis(START + 10_000))
            )
        )
        .is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}

#[test]
fn own_bound_statement_does_not_cache_other_refusals_or_subrequests() {
    for error in [
        Error::Timeout("deadline".into()),
        Error::GaveUp {
            attempts: 1,
            elapsed: Duration::ZERO,
            detail: "stopped".into(),
        },
        Error::DepthExceeded {
            depth: 1,
            target: iri("urn:other"),
        },
        Error::OverBudget {
            detail: "subrequest limit".into(),
        },
    ] {
        // Also return the three unconditional exclusions directly, without
        // a volatile sub-request that would independently prevent storage.
        for direct in [false, true] {
            if direct && matches!(error, Error::OverBudget { .. }) {
                continue;
            }
            let child_error = error.clone();
            let own_error = error.clone();
            let calls = Arc::new(AtomicUsize::new(0));
            let counted = calls.clone();
            let kernel = Kernel::new(Arc::new(
                EndpointSpace::new()
                    .bind(
                        Exact::new("urn:other"),
                        AsyncFnEndpoint::new("other", move |_| {
                            let error = child_error.clone();
                            Box::pin(async move { Err(error) })
                        }),
                    )
                    .bind(
                        Exact::new("urn:bound"),
                        AsyncFnEndpoint::new("bound", move |inv| {
                            let counted = counted.clone();
                            let own_error = own_error.clone();
                            Box::pin(async move {
                                counted.fetch_add(1, Ordering::SeqCst);
                                inv.failure_expires_in(Duration::from_secs(60));
                                inv.failure_is_own_bound();
                                if direct {
                                    Err(own_error)
                                } else {
                                    inv.source(&iri("urn:other")).await
                                }
                            })
                        }),
                    ),
            ))
            .with_clock(Moving::at(START));
            for _ in 0..2 {
                assert!(block_on(kernel.issue(source("urn:bound"), &Capability::root())).is_err());
            }
            assert_eq!(calls.load(Ordering::SeqCst), 2);
        }
    }
}

#[test]
fn body_pool_failure_after_an_own_bound_statement_is_not_cached() {
    use ikigai_core::{Body, IssueContext};
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
        Exact::new("urn:body"),
        AsyncFnEndpoint::new("body", move |inv| {
            let counted = counted.clone();
            Box::pin(async move {
                counted.fetch_add(1, Ordering::SeqCst);
                inv.failure_expires_in(Duration::from_secs(60));
                inv.failure_is_own_bound();
                let bytes = Body::once(futures::stream::iter([Ok(b"123456".to_vec().into())]))
                    .collect_within(inv.memory_budget().unwrap())
                    .await?;
                Ok(Representation::new(ReprType::new("text/plain"), bytes).cacheable())
            })
        }),
    )))
    .with_clock(Moving::at(START))
    .with_stream_memory(100, 100);
    let read = |limit| {
        block_on(kernel.issue_with_context(
            source("urn:body"),
            &Capability::root(),
            IssueContext::new().with_memory_limit(limit),
        ))
    };
    assert!(matches!(read(1), Err(Error::OverBudget { .. })));
    assert_eq!(read(100).unwrap().bytes, b"123456");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn endpoint_bound_remains_uncacheable_after_a_volatile_read_or_on_a_write() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(
                Exact::new("urn:volatile"),
                FnEndpoint::new("volatile", |_| Ok(text("v"))),
            )
            .bind(
                Exact::new("urn:bound"),
                AsyncFnEndpoint::new("bound", move |inv| {
                    let counted = counted.clone();
                    Box::pin(async move {
                        counted.fetch_add(1, Ordering::SeqCst);
                        if inv.request.verb == Verb::Source {
                            inv.source(&iri("urn:volatile")).await?;
                        }
                        inv.failure_expires_in(Duration::from_secs(60));
                        inv.failure_is_own_bound();
                        Err(row_limit())
                    })
                }),
            ),
    ))
    .with_clock(Moving::at(START));
    for verb in [Verb::Source, Verb::Sink] {
        for _ in 0..2 {
            let req = Request::new(verb, iri("urn:bound"));
            assert!(matches!(
                block_on(kernel.issue(req, &Capability::root())),
                Err(Error::OverBudget { .. })
            ));
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}

// A caught limit must veto the statement even when the endpoint builds a fresh
// error. Count calls independently of the text the endpoint chooses to return.
fn check_bound_reads(
    space: EndpointSpace,
    expected_calls: usize,
    answer: impl for<'a, 'b> Fn(&'a ikigai_core::Invocation<'b>) -> ikigai_core::InvokeFuture<'a>
        + Send
        + Sync
        + 'static,
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let kernel = Kernel::new(Arc::new(space.bind(
        Exact::new("urn:bound"),
        AsyncFnEndpoint::new("bound", move |inv| {
            counted.fetch_add(1, Ordering::SeqCst);
            inv.failure_expires_in(Duration::from_secs(60));
            inv.failure_is_own_bound();
            answer(inv)
        }),
    )))
    .with_clock(Moving::at(START))
    .with_stream_memory(100, 100)
    .with_max_requests(1)
    .with_retry_budget(1, 1);
    for _ in 0..3 {
        assert!(matches!(
            block_on(kernel.issue(source("urn:bound"), &Capability::root())),
            Err(Error::OverBudget { .. })
        ));
    }
    assert_eq!(calls.load(Ordering::SeqCst), expected_calls);
}

#[test]
fn caught_subrequest_refusal_even_from_cache_vetoes_own_bound() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let space = EndpointSpace::new().bind(
        Exact::new("urn:child"),
        AsyncFnEndpoint::new("child", move |inv| {
            counted.fetch_add(1, Ordering::SeqCst);
            inv.failure_is_own_bound();
            inv.failure_expires_in(Duration::from_secs(30));
            Box::pin(async { Err(row_limit()) })
        }),
    );
    check_bound_reads(space, 3, |inv| {
        Box::pin(async move {
            let caught = inv.source(&iri("urn:child")).await.unwrap_err();
            assert_eq!(caught.to_string(), row_limit().to_string());
            drop(caught);
            Err(row_limit())
        })
    });
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

// Free the original string before allocating another with the same text.
// The result must be independent of whether the allocator reuses its address.
fn rebuild_refusal(caught: Error) -> Error {
    let Error::OverBudget { ref detail } = caught else {
        panic!("expected a budget refusal, got {caught:?}")
    };
    let text = detail.clone();
    drop(caught);
    let rebuilt = Error::OverBudget {
        detail: text.clone(),
    };
    assert_eq!(rebuilt.to_string(), format!("over budget: {text}"));
    rebuilt
}

#[test]
fn dropped_error_and_same_text_cannot_hide_a_pool_refusal() {
    check_bound_reads(EndpointSpace::new(), 3, |inv| {
        Box::pin(async move {
            let caught = inv.memory_budget().unwrap().reserve(101).unwrap_err();
            inv.failure_is_own_bound();
            Err(rebuild_refusal(caught))
        })
    });
}

#[test]
fn derived_pool_refusal_on_another_task_vetoes_own_bound() {
    check_bound_reads(EndpointSpace::new(), 3, |inv| {
        Box::pin(async move {
            let narrow = inv.with_memory_limit(1);
            let pool = narrow
                .with_not_after(Time::from_millis(START + 1))
                .memory_budget()
                .unwrap()
                .clone();
            let caught = std::thread::spawn(move || {
                let mut held = pool.reserve(1).unwrap();
                held.try_grow(1).unwrap_err()
            })
            .join()
            .unwrap();
            assert_eq!(inv.memory_budget().unwrap().remaining(), 100);
            Err(rebuild_refusal(caught))
        })
    });
}

#[test]
fn forwarded_request_limit_vetoes_own_bound() {
    // Forward the run to another kernel. Only its request pool reports back to
    // this endpoint, so a volatile dependency cannot mask a missing charge record.
    let forward = Arc::new(Kernel::new(Arc::new(EndpointSpace::new().bind(
        Exact::new("urn:forward"),
        AsyncFnEndpoint::new("forward", |inv| {
            Box::pin(async move { inv.source(&iri("urn:leaf")).await })
        }),
    ))));
    check_bound_reads(EndpointSpace::new(), 3, move |inv| {
        let forward = forward.clone();
        Box::pin(async move {
            let context = inv.with_request_limit(0).issue_context().clone();
            let refused = forward
                .issue_with_context(source("urn:forward"), inv.capability, context)
                .await;
            Err(rebuild_refusal(refused.unwrap_err()))
        })
    });
}

#[test]
fn known_length_pool_refusal_vetoes_own_bound() {
    struct Large;
    impl ikigai_core::Replay for Large {
        fn open(&self) -> ikigai_core::ByteStream {
            panic!("length alone exceeds the pool")
        }
        fn len_hint(&self) -> Option<u64> {
            Some(101)
        }
    }
    check_bound_reads(EndpointSpace::new(), 3, |inv| {
        Box::pin(async move {
            assert!(matches!(
                inv.collect(ikigai_core::Body::replay(Large)).await,
                Err(Error::OverBudget { .. })
            ));
            Err(row_limit())
        })
    });
}

#[test]
fn derived_deadline_vetoes_own_bound() {
    check_bound_reads(EndpointSpace::new(), 3, |inv| {
        Box::pin(async move {
            let expired = inv.with_not_after(Time::from_millis(START));
            assert_eq!(expired.not_after(), Some(Time::from_millis(START)));
            Err(row_limit())
        })
    });
}

#[test]
fn endpoint_collect_size_limit_is_its_own_bound() {
    check_bound_reads(EndpointSpace::new(), 1, |_| {
        Box::pin(async {
            let body = ikigai_core::Body::Bytes(b"123".to_vec().into());
            Err(body.collect(2).await.unwrap_err())
        })
    });
}

#[test]
fn refused_retry_pool_vetoes_own_bound() {
    check_bound_reads(EndpointSpace::new(), 3, |inv| {
        Box::pin(async move {
            assert!(!inv.with_retries(0).retry_budget().unwrap().try_spend());
            Err(row_limit())
        })
    });
}
