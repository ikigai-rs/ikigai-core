//! **Probe for `docs/design/thread-coverage.md` (ledger #5077): a composite that declares
//! its own thread still hangs from every sub-request's threads.**
//!
//! Test only; no API is proposed here. `next` stands for the ledger's `urn:iki:ledger:next`:
//! it reads a broad `graph` (every write cuts it) and declares a narrow `READINESS` thread of
//! its own. The ablation: with the declared thread narrow, a cut of the BROAD thread still
//! drops the cached answer, because `Recorded::record` unions the sub-request's threads in.
//! The day a covered read exists, `a_cut_to_an_uncovered_subrequest_still_cuts_the_composite`
//! is the test that must keep passing for every read NOT named as covered.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType,
    Representation, Request, Verb,
};

const GRAPH: &str = "urn:demo:graph";
const NEXT: &str = "urn:demo:next";
const READINESS: &str = "urn:demo:readiness";

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn text(body: &str) -> Representation {
    Representation::new(ReprType::new("text/plain"), body.as_bytes().to_vec())
}

/// A kernel and the count of times `next` computed.
fn kernel() -> (Kernel, Arc<AtomicUsize>) {
    let computed = Arc::new(AtomicUsize::new(0));
    let graph = FnEndpoint::new("graph", |_| Ok(text("items").cacheable()));
    let seen = computed.clone();
    let next = AsyncFnEndpoint::new("next", move |inv| {
        let seen = seen.clone();
        Box::pin(async move {
            seen.fetch_add(1, Ordering::SeqCst);
            let items = inv.source(&iri(GRAPH)).await?;
            Ok(text(&String::from_utf8_lossy(&items.bytes))
                .cacheable()
                .depends_on(READINESS))
        })
    });
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new(GRAPH), graph)
            .bind(Exact::new(NEXT), next),
    ));
    (kernel, computed)
}

fn read(kernel: &Kernel) -> Representation {
    block_on(kernel.issue(Request::new(Verb::Source, iri(NEXT)), &Capability::root())).unwrap()
}

#[test]
fn a_cut_to_an_uncovered_subrequest_still_cuts_the_composite() {
    let (kernel, computed) = kernel();
    let first = read(&kernel);
    // The declared thread is there, and so is the sub-request's: the union is the rule.
    let names: Vec<&str> = first.threads().iter().map(|t| t.as_str()).collect();
    assert!(names.contains(&READINESS), "declared thread: {names:?}");
    assert!(
        names.contains(&GRAPH),
        "inherited sub-request thread: {names:?}"
    );

    read(&kernel);
    assert_eq!(computed.load(Ordering::SeqCst), 1, "served from the cache");

    // A write the readiness thread does not care about: it cuts only the broad thread.
    kernel.cut(GRAPH);
    read(&kernel);
    assert_eq!(
        computed.load(Ordering::SeqCst),
        2,
        "the composite's own narrow thread does not shield it from the broad cut"
    );
}

#[test]
fn the_declared_thread_cuts_it_too_and_an_unrelated_one_does_not() {
    let (kernel, computed) = kernel();
    read(&kernel);
    kernel.cut("urn:demo:unrelated");
    read(&kernel);
    assert_eq!(computed.load(Ordering::SeqCst), 1);
    kernel.cut(READINESS);
    read(&kernel);
    assert_eq!(computed.load(Ordering::SeqCst), 2);
}
