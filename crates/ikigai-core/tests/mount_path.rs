//! **A request started at a depth, the path it carries, and the loop refusal** (ledger
//! #5606; build item 4 of the mount-crossing note, sections 2.2, 2.3, 3.1 and 6.3): the two
//! `IssueContext` seams a server needs to carry a forwarded call's path into the kernel, and
//! `Error::Looped`, the refusal a host answers when a request comes back to it.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, Capability, EndpointSpace, Error, Exact, FixedClock, FnEndpoint, Iri,
    IssueContext, Kernel, LoopMount, ReprType, Representation, Request, Time, Verb,
    DEFAULT_MAX_DEPTH,
};

const COMPOSITE: &str = "urn:t:composite";
const LEAF: &str = "urn:t:leaf";

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn source(target: &str) -> Request {
    Request::new(Verb::Source, iri(target))
}

fn text(body: &str) -> Representation {
    Representation::new(ReprType::new("text/plain"), body.as_bytes().to_vec())
}

/// The path a host carries: opaque to the kernel.
#[derive(Clone, Debug, PartialEq)]
struct Via {
    nonce: [u8; 16],
    tags: Vec<[u8; 16]>,
}

fn via() -> Via {
    Via {
        nonce: [7; 16],
        tags: vec![[1; 16], [2; 16]],
    }
}

fn looped(through: Option<LoopMount>) -> Error {
    Error::Looped {
        target: iri("urn:shared:x"),
        hosts: 2,
        through,
    }
}

/// `COMPOSITE` reads `LEAF` once, states a failure expiry and propagates what it read;
/// `LEAF` answers its own depth. Each counts its runs.
fn nested(max_depth: u32) -> (Kernel, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let composite_runs = Arc::new(AtomicUsize::new(0));
    let leaf_runs = Arc::new(AtomicUsize::new(0));
    let (c, l) = (Arc::clone(&composite_runs), Arc::clone(&leaf_runs));
    let space = EndpointSpace::new()
        .bind(
            Exact::new(COMPOSITE),
            AsyncFnEndpoint::new("composite", move |inv| {
                c.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    inv.failure_expires_at(Time::from_millis(500));
                    let leaf = inv.issue(source(LEAF)).await?;
                    let mine = inv.depth();
                    let body = format!("{mine}/{}", String::from_utf8_lossy(&leaf.bytes));
                    Ok(text(&body).cacheable())
                })
            }),
        )
        .bind(
            Exact::new(LEAF),
            FnEndpoint::new("leaf", move |inv| {
                l.fetch_add(1, Ordering::SeqCst);
                Ok(text(&inv.depth().to_string()).cacheable())
            }),
        );
    let kernel = Kernel::new(Arc::new(space))
        .with_clock(Arc::new(FixedClock::at(10)))
        .with_max_depth(max_depth);
    (kernel, composite_runs, leaf_runs)
}

fn at_depth(kernel: &Kernel, target: &str, depth: u32) -> ikigai_core::Result<Representation> {
    block_on(kernel.issue_with_context(
        source(target),
        &Capability::root(),
        IssueContext::new().with_depth(depth),
    ))
}

/// The item's first test: 63 arrives, the request runs at 64, its one sub-request would run
/// at 65, past a budget of 64. The composite stated a failure expiry and propagated the
/// refusal, and it is still never stored.
#[test]
fn a_request_at_depth_63_whose_endpoint_issues_one_sub_request_is_refused_at_65_and_never_stored() {
    let (kernel, composite_runs, leaf_runs) = nested(64);
    for _ in 0..2 {
        let err = at_depth(&kernel, COMPOSITE, 63).unwrap_err();
        assert!(
            matches!(&err, Error::DepthExceeded { depth: 65, target } if target.as_str() == LEAF),
            "{err}"
        );
    }
    assert_eq!(composite_runs.load(Ordering::SeqCst), 2, "never stored");
    assert_eq!(
        leaf_runs.load(Ordering::SeqCst),
        0,
        "refused before it resolved"
    );
    assert!(!kernel.is_cached(&source(COMPOSITE), &Capability::root()));
}

/// One shallower fits: `Invocation::depth` reads back the depth each ran at.
#[test]
fn a_request_started_at_a_depth_runs_one_deeper_and_invocation_depth_reads_it_back() {
    let (kernel, _, _) = nested(64);
    assert_eq!(at_depth(&kernel, COMPOSITE, 62).unwrap().bytes, b"63/64");
    // A fresh kernel, since the depth is not in the cache key.
    let (fresh, _, _) = nested(64);
    assert_eq!(at_depth(&fresh, LEAF, 0).unwrap().bytes, b"1");
}

/// `u32::MAX` has no deeper depth: refused there, with no panic and no wrap to 0.
#[test]
fn a_request_at_u32_max_is_refused_with_no_panic_and_no_wrap() {
    let (kernel, composite_runs, leaf_runs) = nested(64);
    let err = at_depth(&kernel, COMPOSITE, u32::MAX).unwrap_err();
    assert!(
        matches!(&err, Error::DepthExceeded { depth: u32::MAX, target } if target.as_str() == COMPOSITE),
        "{err}"
    );
    assert_eq!(composite_runs.load(Ordering::SeqCst), 0);
    assert_eq!(leaf_runs.load(Ordering::SeqCst), 0);

    // Even with no budget to stop it, an overflow is refused, never wrapped.
    let (unbounded, runs, _) = nested(u32::MAX);
    let err = at_depth(&unbounded, COMPOSITE, u32::MAX).unwrap_err();
    assert!(
        matches!(
            err,
            Error::DepthExceeded {
                depth: u32::MAX,
                ..
            }
        ),
        "{err}"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    // And a request at the last depth issues its sub-request without overflowing.
    let answer = at_depth(&unbounded, COMPOSITE, u32::MAX - 1).unwrap();
    assert_eq!(
        answer.bytes,
        format!("{}/{}", u32::MAX, u32::MAX).into_bytes()
    );
}

/// Which endpoint saw which path, in order.
type Seen = Vec<(String, Option<Via>)>;

/// A sub-request sees its parent's path, unchanged, two levels down; a run with none sees
/// none.
#[test]
fn a_sub_request_sees_its_parents_path() {
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let (top, leaf) = (Arc::clone(&seen), Arc::clone(&seen));
    let space = EndpointSpace::new()
        .bind(
            Exact::new(COMPOSITE),
            AsyncFnEndpoint::new("composite", move |inv| {
                top.lock()
                    .unwrap()
                    .push((COMPOSITE.into(), inv.path::<Via>().cloned()));
                Box::pin(async move { inv.issue(source(LEAF)).await })
            }),
        )
        .bind(
            Exact::new(LEAF),
            FnEndpoint::new("leaf", move |inv| {
                leaf.lock()
                    .unwrap()
                    .push((LEAF.into(), inv.path::<Via>().cloned()));
                Ok(text("leaf"))
            }),
        );
    let kernel = Kernel::new(Arc::new(space));
    let run = IssueContext::new().with_depth(3).with_path(via());
    block_on(kernel.issue_with_context(source(COMPOSITE), &Capability::root(), run)).unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            (COMPOSITE.to_string(), Some(via())),
            (LEAF.to_string(), Some(via())),
        ]
    );
    seen.lock().unwrap().clear();
    block_on(kernel.issue(source(COMPOSITE), &Capability::root())).unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        vec![(COMPOSITE.to_string(), None), (LEAF.to_string(), None)]
    );
}

/// An endpoint at `LEAF` that states a failure expiry and fails with `error`, and a composite
/// that answers a cacheable fallback when its read fails, each counting its runs.
fn failing(error: Error) -> (Kernel, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let leaf_runs = Arc::new(AtomicUsize::new(0));
    let composite_runs = Arc::new(AtomicUsize::new(0));
    let (l, c) = (Arc::clone(&leaf_runs), Arc::clone(&composite_runs));
    let space = EndpointSpace::new()
        .bind(
            Exact::new(LEAF),
            FnEndpoint::new("leaf", move |inv| {
                l.fetch_add(1, Ordering::SeqCst);
                inv.failure_expires_at(Time::from_millis(500));
                Err(error.clone())
            }),
        )
        .bind(
            Exact::new(COMPOSITE),
            AsyncFnEndpoint::new("composite", move |inv| {
                c.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    match inv.issue(source(LEAF)).await {
                        Ok(answer) => Ok(answer),
                        Err(_) => Ok(text("fallback").cacheable()),
                    }
                })
            }),
        );
    let kernel = Kernel::new(Arc::new(space)).with_clock(Arc::new(FixedClock::at(10)));
    (kernel, leaf_runs, composite_runs)
}

fn read(kernel: &Kernel, target: &str) -> ikigai_core::Result<Representation> {
    block_on(kernel.issue(source(target), &Capability::root()))
}

/// A propagated `Looped` with a stated failure expiry is not stored; a `Conflict` under the
/// same expiry is, so the store is live and it is the variant that decides.
#[test]
fn a_propagated_looped_with_a_stated_failure_expiry_is_not_stored() {
    let (kernel, runs, _) = failing(looped(None));
    for _ in 0..2 {
        assert_eq!(read(&kernel, LEAF).unwrap_err(), looped(None));
    }
    assert_eq!(
        runs.load(Ordering::SeqCst),
        2,
        "the loop refusal was never stored"
    );

    let (control, runs, _) = failing(Error::Conflict("taken".into()));
    for _ in 0..2 {
        read(&control, LEAF).unwrap_err();
    }
    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "a conflict under the same expiry is"
    );
}

/// A composite that catches a `Looped` and answers a cacheable fallback is uncacheable.
#[test]
fn a_composite_that_catches_looped_is_uncacheable() {
    let (kernel, _, composite_runs) =
        failing(looped(Some(LoopMount::new("urn:shared:", "b.sock"))));
    for _ in 0..2 {
        assert_eq!(read(&kernel, COMPOSITE).unwrap().bytes, b"fallback");
    }
    assert_eq!(composite_runs.load(Ordering::SeqCst), 2);
    assert!(!kernel.is_cached(&source(COMPOSITE), &Capability::root()));
}

/// The display matches the note's section 3.1 word for word, in both of its forms.
#[test]
fn the_loop_refusal_reads_as_the_note_drafted_it() {
    assert_eq!(
        looped(Some(LoopMount::new("urn:shared:", "b.sock"))).to_string(),
        "loop: the request for urn:shared:x came back to a host it had already passed, 2 hosts \
         later. A mount sends it round; change the mount urn:shared: on this host (to b.sock), \
         or a mount on a host it leads to. Each mount stays as it is until you do."
    );
    assert_eq!(
        looped(None).to_string(),
        "loop: the request for urn:shared:x came back to a host it had already passed, 2 hosts \
         later. A mount sends it round; change a mount on a host this request passed. Each \
         mount stays as it is until you do."
    );
    let one = Error::Looped {
        target: iri("urn:shared:x"),
        hosts: 1,
        through: None,
    };
    assert!(one.to_string().contains(", 1 host later."), "{one}");
}

/// Its JSON face reads back, with and without a mount named.
#[test]
fn the_loop_refusal_round_trips_through_its_json_face() {
    for error in [
        looped(None),
        looped(Some(LoopMount::new("urn:shared:", "b.sock"))),
    ] {
        let json = error.to_json();
        assert_eq!(json["kind"], "looped");
        assert_eq!(Error::from_json(&json).unwrap(), error);
    }
    assert_eq!(
        looped(Some(LoopMount::new("urn:shared:", "b.sock"))).to_json(),
        serde_json::json!({
            "kind": "looped",
            "target": "urn:shared:x",
            "hosts": 2,
            "through": {"prefix": "urn:shared:", "origin": "b.sock"},
        })
    );
    let bad = serde_json::json!({"kind": "looped", "target": "urn:shared:x", "hosts": 2, "through": {"prefix": 1}});
    assert_eq!(
        Error::from_json(&bad).unwrap_err().to_string(),
        "invalid argument `through`: expected an object with a string `prefix`"
    );
}

/// Section 6.3: an older peer keeps working. A host that sets neither seam (everything
/// built before them) runs its requests exactly as before: at depth 0, with no path, and
/// refused at the default budget at the depth it always was.
#[test]
fn a_host_that_sets_neither_seam_runs_as_before() {
    let (kernel, _, _) = nested(DEFAULT_MAX_DEPTH);
    assert_eq!(read(&kernel, COMPOSITE).unwrap().bytes, b"0/1");
    let untouched = block_on(kernel.issue_with_context(
        source(COMPOSITE),
        &Capability::root(),
        IssueContext::new(),
    ))
    .unwrap();
    assert_eq!(untouched.bytes, b"0/1");
    assert_eq!(IssueContext::new().depth(), None);
    assert_eq!(IssueContext::new().path::<Via>(), None);
    // A self-recursive endpoint is still refused one past the default budget.
    let space = EndpointSpace::new().bind(
        Exact::new(LEAF),
        AsyncFnEndpoint::new("self", |inv| {
            Box::pin(async move { inv.issue(source(LEAF)).await })
        }),
    );
    let recursive = Kernel::new(Arc::new(space));
    let err = read(&recursive, LEAF).unwrap_err();
    assert!(
        matches!(err, Error::DepthExceeded { depth, .. } if depth == DEFAULT_MAX_DEPTH + 1),
        "{err}"
    );
}
