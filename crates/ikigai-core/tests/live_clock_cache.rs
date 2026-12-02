use futures::executor::block_on;
use ikigai_core::{
    ArgRef, ArgSpec, AsyncFnEndpoint, Capability, Clock, Description, EndpointSpace, Error, Exact,
    FixedClock, FnEndpoint, Iri, Kernel, MetaRenderer, ReprType, Representation, Request, Scope,
    Time, TraceEvent, Tracer, Verb, UNCACHED_NOTE,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// A corridor clock that ticks: it reads whatever `tick` holds.
struct Ticking(Arc<AtomicU64>);
impl Clock for Ticking {
    fn now(&self) -> Time {
        Time::from_millis(self.0.load(Ordering::SeqCst))
    }
}
fn text(t: Time) -> Representation {
    Representation::new(
        ReprType::new("text/plain"),
        t.as_millis().to_string().into_bytes(),
    )
}
#[test]
fn ticking_corridor_recomputes() {
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            // Right: the instant the key covers.
            .bind(
                Exact::new("urn:pinned"),
                FnEndpoint::new("pinned", |inv| {
                    Ok(text(inv.pinned_now().unwrap()).cacheable())
                }),
            )
            // The live reading follows the clock despite the cacheable declaration.
            .bind(
                Exact::new("urn:now"),
                FnEndpoint::new("now", |inv| Ok(text(inv.now().unwrap()).cacheable())),
            ),
    ))
    .with_clock(Arc::new(FixedClock::at(9_000)));
    let cap = Capability::root();
    let source = |name: &str| Request::new(Verb::Source, Iri::parse(name).unwrap());

    let tick = Arc::new(AtomicU64::new(1_000));
    // Injected at 1000: the key covers 1000.
    let corridor = Scope::empty().with_named_at(
        Iri::parse("urn:ctx:time:then").unwrap(),
        Arc::new(EndpointSpace::new()),
        Arc::new(Ticking(Arc::clone(&tick))),
    );
    tick.store(1_005, Ordering::SeqCst); // the corridor's clock moves on

    let read = |name| block_on(kernel.issue_in(source(name), &cap, corridor.clone())).unwrap();
    assert_eq!(read("urn:pinned").bytes, b"1000");
    assert_eq!(
        read("urn:now").bytes,
        b"1005",
        "not the instant the key covers"
    );

    // The pinned answer stays stable, but the live read must see the new time.
    tick.store(1_009, Ordering::SeqCst);
    assert_eq!(read("urn:now").bytes, b"1009");
    assert!(!kernel.is_cached_in(&source("urn:now"), &cap, &corridor));
    assert_eq!(read("urn:pinned").bytes, b"1000");
}

fn source(name: &str) -> Request {
    Request::new(Verb::Source, Iri::parse(name).unwrap())
}

fn clock_reader() -> FnEndpoint {
    FnEndpoint::new("clock", |inv| Ok(text(inv.now().unwrap()).cacheable()))
}

#[test]
fn fixed_corridor_is_cached_but_does_not_serve_a_ticking_corridor() {
    let calls = Arc::new(AtomicU64::new(0));
    let counted = calls.clone();
    let endpoint = FnEndpoint::new("clock", move |inv| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(text(inv.now().unwrap()).cacheable())
    });
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:now"), endpoint),
    ));
    let cap = Capability::root();
    let at = |clock: Arc<dyn Clock>| {
        Scope::empty().with_named_at(
            Iri::parse("urn:ctx:time:then").unwrap(),
            Arc::new(EndpointSpace::new()),
            clock,
        )
    };
    let fixed = at(Arc::new(FixedClock::at(1_000)));
    let read = |scope| block_on(kernel.issue_in(source("urn:now"), &cap, scope)).unwrap();
    assert_eq!(read(fixed.clone()).bytes, b"1000");
    assert!(kernel.is_cached_in(&source("urn:now"), &cap, &fixed));
    assert_eq!(read(fixed).bytes, b"1000");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the second fixed read was served"
    );

    let tick = Arc::new(AtomicU64::new(1_000));
    let ticking = at(Arc::new(Ticking(tick.clone())));
    assert_eq!(read(ticking.clone()).bytes, b"1000");
    assert!(!kernel.is_cached_in(&source("urn:now"), &cap, &ticking));
    tick.store(1_001, Ordering::SeqCst);
    assert_eq!(read(ticking).bytes, b"1001");
}

#[derive(Default)]
struct Events(Mutex<Vec<TraceEvent>>);

impl Tracer for Events {
    fn record(&self, event: TraceEvent) {
        self.0.lock().unwrap().push(event);
    }
}

#[test]
fn composite_recomputes_and_the_uncached_reason_is_named() {
    let tick = Arc::new(AtomicU64::new(1_000));
    let parent = AsyncFnEndpoint::new("parent", |inv| {
        Box::pin(async move { Ok(inv.issue(source("urn:now")).await?.cacheable()) })
    });
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:now"), clock_reader())
            .bind(Exact::new("urn:parent"), parent),
    ))
    .with_clock(Arc::new(Ticking(tick.clone())));
    let cap = Capability::root();

    let trace = Arc::new(Events::default());
    let first = block_on(kernel.issue_traced(source("urn:parent"), &cap, trace.clone())).unwrap();
    assert_eq!(first.bytes, b"1000");
    let events = trace.0.lock().unwrap();
    for (target, reason) in [
        ("urn:now", "read the live clock"),
        ("urn:parent", "dependency urn:now"),
    ] {
        let event = events.iter().find(|event| event.target == target).unwrap();
        assert!(event
            .notes
            .iter()
            .any(|(key, value)| key == UNCACHED_NOTE && value == reason));
        assert!(!kernel.is_cached(&source(target), &cap));
    }

    tick.store(2_000, Ordering::SeqCst);
    let second = block_on(kernel.issue(source("urn:parent"), &cap)).unwrap();
    assert_eq!(second.bytes, b"2000");

    let readout = block_on(kernel.issue(source("urn:kernel:uncached"), &cap)).unwrap();
    let output = std::str::from_utf8(&readout.bytes).unwrap();
    assert!(output
        .lines()
        .any(|line| line.contains("urn:now") && line.contains("read the live clock")));
    assert!(output
        .lines()
        .any(|line| line.contains("urn:parent") && line.contains("dependency urn:now")));
    assert!(!output.chars().any(|ch| ch.is_control() && ch != '\n'));
}

#[test]
fn live_read_prevents_explicit_negative_caching_and_recomputes_a_fallback() {
    let tick = Arc::new(AtomicU64::new(1_000));
    let failing = FnEndpoint::new("failing", |inv| {
        let now = inv.now().unwrap();
        if now.as_millis() == 1_000 {
            inv.failure_expires_at(now.plus_millis(60_000));
            Err(Error::Unavailable("not ready".into()))
        } else {
            Ok(text(now).cacheable())
        }
    });
    let fallback = AsyncFnEndpoint::new("fallback", |inv| {
        Box::pin(async move {
            match inv.issue(source("urn:failing")).await {
                Err(Error::Unavailable(_)) => Ok(text(Time::from_millis(0)).cacheable()),
                result => result,
            }
        })
    });
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:failing"), failing)
            .bind(Exact::new("urn:fallback"), fallback),
    ))
    .with_clock(Arc::new(Ticking(tick.clone())));
    let cap = Capability::root();
    let read = || block_on(kernel.issue(source("urn:fallback"), &cap)).unwrap();
    assert_eq!(read().bytes, b"0");
    assert!(!kernel.is_cached(&source("urn:fallback"), &cap));

    tick.store(1_001, Ordering::SeqCst);
    assert_eq!(read().bytes, b"1001");
}

#[test]
fn meta_rendered_through_a_live_transreptor_recomputes() {
    struct TurtleOnly;
    impl MetaRenderer for TurtleOnly {
        fn render(
            &self,
            _: &Description,
            target: &ReprType,
        ) -> ikigai_core::Result<Representation> {
            if target.media_type == "text/turtle" {
                Ok(Representation::new(
                    target.clone(),
                    b"# description".to_vec(),
                ))
            } else {
                Err(Error::Endpoint("only Turtle is rendered directly".into()))
            }
        }
    }

    let tick = Arc::new(AtomicU64::new(1_000));
    let encoder = clock_reader().with_description(
        Description::new("clock")
            .transreptor(["text/turtle"], ["text/plain"])
            .verb(Verb::Source)
            .input(ArgSpec::new("content"))
            .input(ArgSpec::new("as").optional()),
    );
    let kernel = Kernel::with_meta_renderer(
        Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:now"), encoder)
                .bind(
                    Exact::new("urn:described"),
                    FnEndpoint::new("described", |_| unreachable!("Meta never invokes this")),
                ),
        ),
        Arc::new(TurtleOnly),
    )
    .with_clock(Arc::new(Ticking(tick.clone())));
    let cap = Capability::root();
    let meta = Request::new(Verb::Meta, Iri::parse("urn:described").unwrap())
        .with_arg("as", ArgRef::Inline(b"text/plain".to_vec()));
    let read = || block_on(kernel.issue(meta.clone(), &cap)).unwrap();
    assert_eq!(read().bytes, b"1000");
    assert!(!kernel.is_cached(&meta, &cap));
    tick.store(1_001, Ordering::SeqCst);
    assert_eq!(read().bytes, b"1001");
}
