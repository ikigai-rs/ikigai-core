//! The kernel's verb and dependency notes describe the answers it actually resolved.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use futures::executor::block_on;
use ikigai_core::{
    ArgRef, AsyncFnEndpoint, Capability, Description, EndpointSpace, Error, Exact, Expiry,
    FixedClock, FnEndpoint, Iri, Kernel, MetaRenderer, Provenance, ReprType, Representation,
    Request, Time, TraceEvent, Tracer, Verb, DEPENDS_ON_MORE_NOTE, DEPENDS_ON_NOTE, FAILED_NOTE,
    VERB_NOTE,
};

#[derive(Default)]
struct Recorder<const DEPENDENCIES: bool>(Mutex<Vec<TraceEvent>>);

impl<const DEPENDENCIES: bool> Tracer for Recorder<DEPENDENCIES> {
    fn wants_dependencies(&self) -> bool {
        DEPENDENCIES
    }

    fn record(&self, event: TraceEvent) {
        self.0.lock().unwrap().push(event);
    }
}

impl<const DEPENDENCIES: bool> Recorder<DEPENDENCIES> {
    fn take(&self) -> Vec<TraceEvent> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

fn request(verb: Verb, target: &str) -> Request {
    Request::new(verb, Iri::parse(target).unwrap())
}

fn answer() -> Representation {
    Representation::new(
        ReprType::new("text/plain"),
        b"body-not-for-tracing".to_vec(),
    )
}

fn values<'a>(event: &'a TraceEvent, note: &str) -> Vec<&'a str> {
    event
        .notes
        .iter()
        .filter_map(|(key, value)| (key == note).then_some(value.as_str()))
        .collect()
}

fn dependencies(event: &TraceEvent) -> BTreeSet<&str> {
    let names = values(event, DEPENDS_ON_NOTE);
    let unique = names.iter().copied().collect::<BTreeSet<_>>();
    assert_eq!(names.len(), unique.len(), "one note per thread");
    unique
}

struct Render;

impl MetaRenderer for Render {
    fn render(&self, _: &Description, _: &ReprType) -> ikigai_core::Result<Representation> {
        Ok(answer())
    }
}

#[test]
fn all_five_verbs_get_one_note() {
    let space = EndpointSpace::new().bind(
        Exact::new("urn:trace:verbs"),
        FnEndpoint::new("verbs", |inv| {
            // Reserved keys cannot impersonate kernel notes.
            inv.trace_note("verb", "not-the-verb");
            inv.trace_note("depends-on", "not-a-dependency");
            inv.trace_note("depends-on-more", "not-a-count");
            Ok(answer())
        }),
    );
    let kernel = Kernel::with_meta_renderer(Arc::new(space), Arc::new(Render));
    let tracer = Arc::new(Recorder::<true>::default());
    for (verb, label) in [
        (Verb::Source, "source"),
        (Verb::Sink, "sink"),
        (Verb::Exists, "exists"),
        (Verb::Delete, "delete"),
        (Verb::Meta, "meta"),
    ] {
        block_on(kernel.issue_traced(
            request(verb, "urn:trace:verbs"),
            &Capability::root(),
            tracer.clone(),
        ))
        .unwrap();
        let events = tracer.take();
        assert_eq!(events.len(), 1);
        assert_eq!(values(&events[0], VERB_NOTE), [label]);
        assert!(values(&events[0], DEPENDS_ON_MORE_NOTE).is_empty());
        if verb != Verb::Meta {
            assert!(dependencies(&events[0]).is_empty());
        }
    }
}

#[test]
fn composed_and_cached_answers_use_their_recorded_sets() {
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(
                Exact::new("urn:trace:leaf"),
                FnEndpoint::new("leaf", |_| {
                    Ok(answer().cacheable().depends_on("origin state"))
                }),
            )
            .bind(
                Exact::new("urn:trace:parent"),
                AsyncFnEndpoint::new("parent", |inv| {
                    Box::pin(async move {
                        inv.issue(request(Verb::Source, "urn:trace:leaf")).await?;
                        Ok(answer().cacheable().depends_on("urn:trace:own"))
                    })
                }),
            ),
    ));
    let cap = Capability::root();
    let req = request(Verb::Source, "urn:trace:parent").with_arg(
        "input",
        ArgRef::Inline(b"argument-not-for-tracing".to_vec()),
    );
    let tracer = Arc::new(Recorder::<true>::default());
    let repr = block_on(kernel.issue_traced(req.clone(), &cap, tracer.clone())).unwrap();
    let expected = BTreeSet::from([
        "origin state",
        "urn:trace:leaf",
        "urn:trace:own",
        "urn:trace:parent",
    ]);
    assert_eq!(
        expected,
        repr.threads().iter().map(|t| t.as_str()).collect()
    );

    let events = tracer.take();
    let parent = events.iter().find(|e| e.parent.is_none()).unwrap();
    let leaf = events
        .iter()
        .find(|e| e.parent == Some(parent.span))
        .unwrap();
    assert_eq!(events.len(), 2);
    assert!(!parent.cache_hit && !leaf.cache_hit);
    assert_eq!(dependencies(parent), expected);
    assert!(events
        .iter()
        .flat_map(|event| &event.notes)
        .all(|(key, value)| {
            !key.contains("not-for-tracing") && !value.contains("not-for-tracing")
        }));
    assert_eq!(
        dependencies(leaf),
        BTreeSet::from(["origin state", "urn:trace:leaf"])
    );

    block_on(kernel.issue_traced(req.clone(), &cap, tracer.clone())).unwrap();
    let events = tracer.take();
    assert_eq!(events.len(), 1);
    assert!(events[0].cache_hit);
    assert_eq!(values(&events[0], VERB_NOTE), ["source"]);
    assert_eq!(dependencies(&events[0]), expected);

    #[derive(Default)]
    struct DefaultTracer(Recorder<false>);
    impl Tracer for DefaultTracer {
        fn record(&self, event: TraceEvent) {
            self.0.record(event);
        }
    }
    let default = Arc::new(DefaultTracer::default());
    block_on(kernel.issue_traced(req, &cap, default.clone())).unwrap();
    let events = default.0.take();
    assert_eq!(events.len(), 1);
    assert!(events[0].cache_hit);
    assert_eq!(values(&events[0], VERB_NOTE), ["source"]);
    assert!(dependencies(&events[0]).is_empty());
    assert!(values(&events[0], DEPENDS_ON_MORE_NOTE).is_empty());
}

#[test]
fn intrinsic_answers_also_report_their_recorded_sets_on_compute_and_hit() {
    let kernel = Kernel::with_meta_renderer(Arc::new(EndpointSpace::new()), Arc::new(Render));
    let tracer = Arc::new(Recorder::<true>::default());
    for cache_hit in [false, true] {
        let repr = block_on(kernel.issue_traced(
            request(Verb::Source, "urn:kernel:catalog"),
            &Capability::root(),
            tracer.clone(),
        ))
        .unwrap();
        let events = tracer.take();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].cache_hit, cache_hit);
        assert_eq!(values(&events[0], VERB_NOTE), ["source"]);
        let expected = BTreeSet::from(["urn:kernel:bindings"]);
        assert_eq!(
            repr.threads()
                .iter()
                .map(|t| t.as_str())
                .collect::<BTreeSet<_>>(),
            expected
        );
        assert_eq!(dependencies(&events[0]), expected);
    }
}

#[test]
fn dependency_notes_stop_at_32_and_report_the_remainder() {
    let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
        Exact::new("urn:trace:many"),
        FnEndpoint::new("many", |inv| {
            let count = match inv.request.verb {
                Verb::Source => 37,
                Verb::Sink => 33,
                _ => 32,
            };
            Ok((0..count).fold(answer(), |r, n| {
                r.depends_on(format!("urn:trace:thread:{n}"))
            }))
        }),
    )));
    // Exercise the globally installed tracer too.
    let tracer = Arc::new(Recorder::<true>::default());
    kernel.set_tracer(tracer.clone());
    for (verb, remainder) in [
        (Verb::Source, &["5"][..]),
        (Verb::Sink, &["1"][..]),
        (Verb::Exists, &[][..]),
    ] {
        let repr =
            block_on(kernel.issue(request(verb, "urn:trace:many"), &Capability::root())).unwrap();
        let events = tracer.take();
        assert_eq!(events.len(), 1);
        let names = dependencies(&events[0]);
        let expected: BTreeSet<_> = repr.threads().iter().map(|t| t.as_str()).collect();
        assert_eq!(names.len(), 32);
        assert!(names.is_subset(&expected));
        assert_eq!(values(&events[0], DEPENDS_ON_MORE_NOTE), remainder);
    }
}

#[test]
fn a_failed_subrequest_keeps_its_verb_and_dependencies_even_on_a_hit() {
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(
                Exact::new("urn:trace:error"),
                FnEndpoint::new("error", |inv| {
                    inv.depends_on("urn:trace:failed-origin");
                    inv.failure_expires_at(Time::from_millis(2_000));
                    Err(Error::Endpoint("private error detail".into()))
                }),
            )
            .bind(
                Exact::new("urn:trace:catch"),
                AsyncFnEndpoint::new("catch", |inv| {
                    Box::pin(async move {
                        inv.issue(request(Verb::Source, "urn:trace:error"))
                            .await
                            .unwrap_err();
                        Ok(answer())
                    })
                }),
            ),
    ))
    .with_clock(Arc::new(FixedClock::at(1_000)));
    let tracer = Arc::new(Recorder::<true>::default());
    for cache_hit in [false, true] {
        block_on(kernel.issue_traced(
            request(Verb::Source, "urn:trace:catch"),
            &Capability::root(),
            tracer.clone(),
        ))
        .unwrap();
        let events = tracer.take();
        let parent = events.iter().find(|e| e.parent.is_none()).unwrap();
        let failed = events
            .iter()
            .find(|e| e.parent == Some(parent.span))
            .unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(failed.target, "urn:trace:error");
        assert_eq!(failed.cache_hit, cache_hit);
        assert_eq!(values(failed, VERB_NOTE), ["source"]);
        assert_eq!(values(failed, FAILED_NOTE), ["endpoint"]);
        assert_eq!(
            dependencies(failed),
            BTreeSet::from(["urn:trace:error", "urn:trace:failed-origin"]),
        );
        assert!(failed
            .notes
            .iter()
            .all(|(_, value)| value != "private error detail"));
    }
}

#[test]
fn a_piped_failure_notes_the_same_set_on_compute_and_hit() {
    let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
        Exact::new("urn:trace:piped"),
        FnEndpoint::new("piped", |inv| {
            inv.depends_on("urn:trace:failed-origin");
            inv.failure_expires_at(Time::from_millis(2_000));
            Err(Error::Endpoint("piped failure".into()))
        }),
    )))
    .with_clock(Arc::new(FixedClock::at(1_000)));
    let tracer = Arc::new(Recorder::<true>::default());
    kernel.set_tracer(tracer.clone());
    let incoming = Provenance::new(Expiry::Never, BTreeSet::from(["urn:up:stream".into()]));
    for cache_hit in [false, true] {
        let error = block_on(kernel.issue_with_incoming(
            request(Verb::Source, "urn:trace:piped"),
            &Capability::root(),
            incoming.clone(),
        ))
        .unwrap_err();
        assert!(matches!(error, Error::Endpoint(_)));
        let events = tracer.take();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].cache_hit, cache_hit);
        assert_eq!(
            dependencies(&events[0]),
            BTreeSet::from([
                "urn:trace:piped",
                "urn:trace:failed-origin",
                "urn:up:stream"
            ]),
        );
    }
}
