//! A traced event carries the verb and, when the tracer asks, the digest of the answer
//! (ledger #5709): what a record of a run needs to say, for each request, what was
//! asked and what came back.
//!
//! What these pin: every request of a small composition is seen once, in order, with
//! its verb, and its refusals and failures with their class; the digest is of the bytes
//! the caller received, for a cached answer too; a stream is never read to be hashed;
//! a tracer that does not ask sees no digest; and a request sent and never answered is
//! seen as sent with no event, so a write's outcome shows as unknown.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use futures::executor::block_on;
use futures::StreamExt;
use ikigai_core::Time;
use ikigai_core::{
    ActionSpec, AsyncFnEndpoint, Body, BodyIssue, Capability, ContentId, Description, Endpoint,
    EndpointSpace, Error, Exact, FixedClock, FnEndpoint, Invocation, Iri, Kernel, ReprType,
    Representation, Request, Result, TraceEvent, Tracer, Verb, DENIED_NOTE, DIGEST_NOTE,
    DIGEST_STREAM, FAILED_NOTE, VERB_NOTE,
};

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn text(body: &[u8]) -> Representation {
    Representation::new(ReprType::new("text/plain"), body.to_vec())
}

/// A collector that asks for digests when `DIGESTS` says so.
#[derive(Default)]
struct Collect<const DIGESTS: bool>(Mutex<Vec<TraceEvent>>);

impl<const DIGESTS: bool> Tracer for Collect<DIGESTS> {
    fn record(&self, event: TraceEvent) {
        self.0.lock().unwrap().push(event);
    }

    fn wants_digests(&self) -> bool {
        DIGESTS
    }
}

impl<const DIGESTS: bool> Collect<DIGESTS> {
    fn take(&self) -> Vec<TraceEvent> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

fn note<'e>(event: &'e TraceEvent, key: &str) -> Option<&'e str> {
    event
        .notes
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// A page that reads a cached document, writes a note, reads a guarded name it may not,
/// and reads a feed that fails: each in turn, catching every failure.
fn composition() -> Kernel {
    let page = AsyncFnEndpoint::new("page", |inv| {
        Box::pin(async move {
            let mut out = Vec::new();
            let doc = inv.source(&iri("urn:doc")).await?;
            out.extend_from_slice(&doc.bytes);
            let write = Request::new(Verb::Sink, iri("urn:note"))
                .with_arg("content", ikigai_core::ArgRef::Inline(b"seen".to_vec()));
            inv.issue(write).await?;
            out.push(b'|');
            out.extend_from_slice(match inv.source(&iri("urn:vault")).await {
                Ok(_) => b"vault".as_slice(),
                Err(_) => b"refused".as_slice(),
            });
            out.push(b'|');
            out.extend_from_slice(match inv.source(&iri("urn:feed")).await {
                Ok(_) => b"feed".as_slice(),
                Err(_) => b"failed".as_slice(),
            });
            Ok(text(&out))
        })
    });
    let space = EndpointSpace::new()
        .bind(Exact::new("urn:page"), page)
        .bind(
            Exact::new("urn:doc"),
            FnEndpoint::new("doc", |_| Ok(text(b"the document").cacheable())),
        )
        .bind(
            Exact::new("urn:note"),
            FnEndpoint::new("note", |_| Ok(text(b"written"))),
        )
        .bind(
            Exact::new("urn:vault"),
            FnEndpoint::new("vault", |_| Ok(text(b"secret"))).with_description(
                Description::new("vault")
                    .verb(Verb::Source)
                    .action(ActionSpec::new(Verb::Source).requires("urn:cap:vault:read")),
            ),
        )
        .bind(
            Exact::new("urn:feed"),
            FnEndpoint::new("feed", |_| Err(Error::NotFound("the feed is gone".into()))),
        );
    Kernel::new(Arc::new(space)).with_clock(Arc::new(FixedClock::at(1_000)))
}

/// The events of one resolution in the order the requests were sent: spans are
/// allocated when a request is issued, so span order is issue order.
fn in_issue_order(mut events: Vec<TraceEvent>) -> Vec<TraceEvent> {
    events.sort_by_key(|event| event.span);
    events
}

#[test]
fn every_request_of_a_composition_is_seen_once_in_order_with_its_verb_and_class() {
    let kernel = composition();
    let cap = Capability::scoped(["urn:cap:unrelated"]);
    let collect = Arc::new(Collect::<true>::default());
    let answer = block_on(kernel.issue_traced(
        Request::new(Verb::Source, iri("urn:page")),
        &cap,
        collect.clone(),
    ))
    .unwrap();
    assert_eq!(answer.bytes, b"the document|refused|failed");

    let events = in_issue_order(collect.take());
    let seen: Vec<(&str, &str)> = events
        .iter()
        .map(|e| (e.target.as_str(), note(e, VERB_NOTE).unwrap()))
        .collect();
    assert_eq!(
        seen,
        [
            ("urn:page", "source"),
            ("urn:doc", "source"),
            ("urn:note", "sink"),
            ("urn:vault", "source"),
            ("urn:feed", "source"),
        ],
        "{events:#?}"
    );

    let by = |target: &str| events.iter().find(|e| e.target == target).unwrap();
    // The refusal: its class, no digest, and no times (it was never sent to an endpoint).
    let vault = by("urn:vault");
    assert_eq!(note(vault, DENIED_NOTE), Some("urn:cap:vault:read"));
    assert_eq!(note(vault, DIGEST_NOTE), None);
    assert_eq!((vault.started, vault.ended), (None, None));
    // The failure: its class, no digest, and when it was sent and answered.
    let feed = by("urn:feed");
    assert_eq!(note(feed, FAILED_NOTE), Some("not-found"));
    assert_eq!(note(feed, DIGEST_NOTE), None);
    assert!(feed.started.is_some() && feed.ended.is_some());
    // The answers: the digest of the bytes each caller received, and both times.
    for (target, bytes) in [
        ("urn:doc", b"the document".as_slice()),
        ("urn:note", b"written".as_slice()),
        ("urn:page", answer.bytes.as_slice()),
    ] {
        let event = by(target);
        let digest = ContentId::of(bytes).to_string();
        assert_eq!(note(event, DIGEST_NOTE), Some(digest.as_str()), "{target}");
        assert!(event.started.is_some() && event.ended.is_some(), "{target}");
    }
}

#[test]
fn a_miss_is_seen_with_its_class_on_the_request_that_asked() {
    let asks = AsyncFnEndpoint::new("asks", |inv| {
        Box::pin(async move {
            inv.source(&iri("urn:nothing")).await?;
            Ok(text(b"unreachable"))
        })
    });
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:asks"), asks),
    ));
    let collect = Arc::new(Collect::<true>::default());
    let result = block_on(kernel.issue_traced(
        Request::new(Verb::Source, iri("urn:asks")),
        &Capability::root(),
        collect.clone(),
    ));
    assert!(matches!(result, Err(Error::Unresolved(_))), "{result:?}");
    let events = collect.take();
    let asks = events.iter().find(|e| e.target == "urn:asks").unwrap();
    assert_eq!(note(asks, FAILED_NOTE), Some("unresolved"), "{events:#?}");
    assert_eq!(note(asks, DIGEST_NOTE), None);
}

#[test]
fn a_cached_answer_carries_the_digest_of_the_bytes_served() {
    let kernel = composition();
    let cap = Capability::root();
    let read = || Request::new(Verb::Source, iri("urn:doc"));
    let first = Arc::new(Collect::<true>::default());
    let computed = block_on(kernel.issue_traced(read(), &cap, first.clone())).unwrap();
    let again = Arc::new(Collect::<true>::default());
    let served = block_on(kernel.issue_traced(read(), &cap, again.clone())).unwrap();

    let [computed_event] = first.take().try_into().unwrap();
    let [served_event] = again.take().try_into().unwrap();
    assert!(!computed_event.cache_hit);
    assert!(served_event.cache_hit);
    let digest = ContentId::of(&served.bytes).to_string();
    assert_eq!(served.bytes, computed.bytes);
    assert_eq!(note(&served_event, DIGEST_NOTE), Some(digest.as_str()));
    assert_eq!(note(&computed_event, DIGEST_NOTE), Some(digest.as_str()));
}

#[test]
fn a_tracer_that_does_not_ask_sees_no_digest() {
    let kernel = composition();
    let collect = Arc::new(Collect::<false>::default());
    for _ in 0..2 {
        block_on(kernel.issue_traced(
            Request::new(Verb::Source, iri("urn:page")),
            &Capability::root(),
            collect.clone(),
        ))
        .unwrap();
    }
    let events = collect.take();
    assert!(events.iter().any(|e| e.cache_hit), "{events:#?}");
    for event in &events {
        assert_eq!(note(event, DIGEST_NOTE), None, "{event:?}");
        assert!(note(event, VERB_NOTE).is_some(), "{event:?}");
    }
}

/// An endpoint answering with a one-shot stream that counts the chunks read from it.
struct Streaming(Arc<AtomicUsize>);

#[async_trait]
impl Endpoint for Streaming {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        let budget = inv.memory_budget().expect("the kernel mints a byte pool");
        self.invoke_body(inv).await?.collect_within(budget).await
    }

    async fn invoke_body(&self, _inv: &Invocation<'_>) -> Result<Representation<Body>> {
        let pulled = Arc::clone(&self.0);
        let stream =
            futures::stream::iter([b"one".as_slice(), b"two".as_slice()]).map(move |chunk| {
                pulled.fetch_add(1, Ordering::SeqCst);
                Ok(Bytes::from_static(chunk))
            });
        Ok(Representation::from_body(
            ReprType::new("text/plain"),
            Body::once(stream),
        ))
    }
}

#[test]
fn a_stream_is_never_read_to_be_hashed() {
    let pulled = Arc::new(AtomicUsize::new(0));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:live"), Streaming(Arc::clone(&pulled))),
    ));
    let collect = Arc::new(Collect::<true>::default());
    let answer = block_on(kernel.issue_body_with(
        Request::new(Verb::Source, iri("urn:live")),
        &Capability::root(),
        BodyIssue::new().traced(collect.clone()),
    ))
    .unwrap();
    let [event] = collect.take().try_into().unwrap();
    assert_eq!(note(&event, DIGEST_NOTE), Some(DIGEST_STREAM));
    assert_eq!(
        pulled.load(Ordering::SeqCst),
        0,
        "the kernel read the stream"
    );
    // The caller reads it, whole, after the event was recorded.
    let chunks: Vec<Bytes> = block_on(answer.bytes.into_stream().map(|c| c.unwrap()).collect());
    assert_eq!(chunks.concat(), b"onetwo");
    assert_eq!(pulled.load(Ordering::SeqCst), 2);
}

#[test]
fn a_stream_collected_for_the_caller_is_still_recorded_as_a_stream() {
    let pulled = Arc::new(AtomicUsize::new(0));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:live"), Streaming(Arc::clone(&pulled))),
    ));
    let collect = Arc::new(Collect::<true>::default());
    let answer = block_on(kernel.issue_traced(
        Request::new(Verb::Source, iri("urn:live")),
        &Capability::root(),
        collect.clone(),
    ))
    .unwrap();
    assert_eq!(answer.bytes, b"onetwo");
    let [event] = collect.take().try_into().unwrap();
    assert_eq!(note(&event, DIGEST_NOTE), Some(DIGEST_STREAM));
}

/// One send: span, parent, target, verb and when.
type Sent = (u64, Option<u64>, String, Verb, Option<Time>);

/// A collector of sends and answers: what a record of a run keeps.
#[derive(Default)]
struct Run {
    sent: Mutex<Vec<Sent>>,
    answered: Mutex<Vec<TraceEvent>>,
}

impl Tracer for Run {
    fn record(&self, event: TraceEvent) {
        self.answered.lock().unwrap().push(event);
    }

    fn sent(&self, span: u64, parent: Option<u64>, target: &str, verb: Verb, at: Option<Time>) {
        self.sent
            .lock()
            .unwrap()
            .push((span, parent, target.to_string(), verb, at));
    }
}

#[test]
fn every_request_sent_to_an_endpoint_is_answered_by_an_event_with_its_time() {
    let kernel = composition();
    let run = Arc::new(Run::default());
    block_on(kernel.issue_traced(
        Request::new(Verb::Source, iri("urn:page")),
        &Capability::scoped(["urn:cap:unrelated"]),
        run.clone(),
    ))
    .unwrap();
    let sent = run.sent.lock().unwrap().clone();
    let answered = run.answered.lock().unwrap().clone();
    let targets: Vec<&str> = sent.iter().map(|s| s.2.as_str()).collect();
    // The refusal was never sent; every other request was, once, in order.
    assert_eq!(targets, ["urn:page", "urn:doc", "urn:note", "urn:feed"]);
    for (span, parent, target, _, at) in &sent {
        let event = answered.iter().find(|e| e.span == *span).unwrap();
        assert_eq!(
            (&event.target, event.parent, event.started),
            (target, *parent, *at)
        );
        assert!(event.ended.is_some(), "{target}");
    }
}

#[test]
fn a_write_sent_and_never_answered_has_no_event_so_its_outcome_is_unknown() {
    let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
        Exact::new("urn:slow"),
        AsyncFnEndpoint::new("slow", |_| Box::pin(futures::future::pending())),
    )))
    .with_clock(Arc::new(FixedClock::at(1_000)));
    let run = Arc::new(Run::default());
    let write = Request::new(Verb::Sink, iri("urn:slow"))
        .with_arg("content", ikigai_core::ArgRef::Inline(b"x".to_vec()));
    let root = Capability::root();
    let mut issued = Box::pin(kernel.issue_traced(write, &root, run.clone()));
    assert!(futures::FutureExt::now_or_never(issued.as_mut()).is_none());
    drop(issued);
    let sent = run.sent.lock().unwrap().clone();
    assert_eq!(
        sent,
        [(
            0,
            None,
            "urn:slow".to_string(),
            Verb::Sink,
            Some(Time::from_millis(1_000))
        )]
    );
    assert!(
        run.answered.lock().unwrap().is_empty(),
        "no recorded answer"
    );
}
