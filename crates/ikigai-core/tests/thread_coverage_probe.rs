//! **Probe: a composite cannot cover a sub-request's threads with one of its own**
//! (ledger #5077, from ledger #5038; design in `docs/design/thread-coverage.md`).
//!
//! The ledger's `next` reads the ledger graph and ranks the ready items. It would like
//! to hang its answer from one readiness thread that every readiness writer cuts, and
//! not from the graph's own thread, which every comment and body edit cuts. Today a
//! composite's dependency set is its declared threads UNIONED with the threads of every
//! sub-request it resolved (`Recorded::record` in `endpoint.rs`, the union in
//! `Kernel::invoked` in `kernel.rs`), on every public issue path. So whatever thread
//! `next` declares, a comment still cuts it.
//!
//! These tests pin that behavior as it is. They are a probe, not a proposal: nothing
//! here adds API. The last test shows what a WRONG coverage claim would look like, and
//! the recompute oracle that would catch it, simulated today by a composite that reads
//! state outside the kernel.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType,
    Representation, Request, Thread, Verb,
};

/// The ledger's graph: a resource whose thread every write cuts.
const GRAPH: &str = "urn:demo:ledger:graph";
/// The thread a readiness writer cuts, and only a readiness writer.
const READINESS: &str = "urn:demo:ledger:readiness";
/// The composite: the next ready item.
const NEXT: &str = "urn:demo:ledger:next";

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn text(body: &str) -> Representation {
    Representation::new(ReprType::new("text/plain"), body.as_bytes().to_vec())
}

fn source(target: &str) -> Request {
    Request::new(Verb::Source, iri(target))
}

/// How a composite issues its read of the graph: every public path an endpoint has.
#[derive(Clone, Copy, Debug)]
enum Path {
    Issue,
    FanOut,
    ScopeSync,
}

/// One ledger item: its name, whether it is ready, and its comment count (which a
/// comment changes and readiness never reads).
#[derive(Clone)]
struct Item {
    name: &'static str,
    ready: bool,
    comments: u32,
}

type Graph = Arc<Mutex<Vec<Item>>>;

fn graph() -> Graph {
    Arc::new(Mutex::new(vec![
        Item {
            name: "a",
            ready: false,
            comments: 0,
        },
        Item {
            name: "b",
            ready: true,
            comments: 0,
        },
    ]))
}

/// The graph rendered as the graph endpoint serves it: one line per item.
fn render(items: &[Item]) -> String {
    items
        .iter()
        .map(|i| format!("{} {} {}", i.name, i.ready, i.comments))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The first ready item, from the graph's rendering.
fn first_ready(rendered: &str) -> String {
    rendered
        .lines()
        .find(|line| line.split(' ').nth(1) == Some("true"))
        .and_then(|line| line.split(' ').next())
        .unwrap_or("none")
        .to_string()
}

/// A kernel with the graph and `next`, which declares `READINESS` and reads the graph by
/// `path`. `runs` counts `next`'s invocations.
fn kernel(state: Graph, path: Path, runs: Arc<AtomicUsize>) -> Kernel {
    let read = state.clone();
    let graph = FnEndpoint::new("graph", move |inv| {
        inv.depends_on(GRAPH);
        Ok(text(&render(&read.lock().unwrap())).cacheable())
    });
    let next = AsyncFnEndpoint::new("next", move |inv| {
        let runs = runs.clone();
        Box::pin(async move {
            runs.fetch_add(1, Ordering::SeqCst);
            inv.depends_on(READINESS);
            let rendered = match path {
                Path::Issue => inv.source(&iri(GRAPH)).await?,
                Path::FanOut => inv
                    .fan_out(vec![source(GRAPH)])
                    .await
                    .pop()
                    .expect("one result")?,
                Path::ScopeSync => {
                    inv.scope_sync(|issuer| issuer.source(&iri(GRAPH)))
                        .await??
                }
            };
            let rendered = String::from_utf8(rendered.bytes.to_vec()).unwrap();
            Ok(text(&first_ready(&rendered)).cacheable())
        })
    });
    Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new(GRAPH), graph)
            .bind(Exact::new(NEXT), next),
    ))
}

fn root() -> Capability {
    Capability::root()
}

/// A comment: it changes the graph, so the writer cuts the graph's thread. It changes
/// neither readiness nor ranking, so it does not cut `READINESS`.
fn comment(kernel: &Kernel, state: &Graph, name: &str) {
    for item in state.lock().unwrap().iter_mut() {
        if item.name == name {
            item.comments += 1;
        }
    }
    kernel.cut(GRAPH);
}

/// Baseline: the thread `next` declares is in its answer's dependency set, and a cut on
/// it drops the cached answer.
#[test]
fn a_cut_on_the_declared_readiness_thread_drops_next() {
    let state = graph();
    let runs = Arc::new(AtomicUsize::new(0));
    let kernel = kernel(state, Path::Issue, runs.clone());
    let answer = block_on(kernel.issue(source(NEXT), &root())).unwrap();
    assert_eq!(&answer.bytes[..], b"b");
    assert!(answer.threads().contains(&Thread::from(READINESS)));
    assert!(kernel.is_cached(&source(NEXT), &root()));

    kernel.cut(READINESS);
    assert!(!kernel.is_cached(&source(NEXT), &root()));
    block_on(kernel.issue(source(NEXT), &root())).unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

/// THE PROBE. On every public path an endpoint can issue by, the graph's thread joins
/// `next`'s dependency set beside the thread `next` declared, and a comment, which
/// changes nothing `next` answers, drops the cached answer and makes `next` run again.
#[test]
fn a_comment_still_drops_next_on_every_issue_path() {
    for path in [Path::Issue, Path::FanOut, Path::ScopeSync] {
        let state = graph();
        let runs = Arc::new(AtomicUsize::new(0));
        let kernel = kernel(state.clone(), path, runs.clone());

        let answer = block_on(kernel.issue(source(NEXT), &root())).unwrap();
        assert_eq!(&answer.bytes[..], b"b", "{path:?}");
        let threads = answer.threads();
        assert!(threads.contains(&Thread::from(READINESS)), "{path:?}");
        assert!(
            threads.contains(&Thread::from(GRAPH)),
            "{path:?}: the sub-request's thread is recorded beside the declared one"
        );
        assert!(kernel.is_cached(&source(NEXT), &root()), "{path:?}");

        comment(&kernel, &state, "b");
        assert!(
            !kernel.is_cached(&source(NEXT), &root()),
            "{path:?}: a comment cuts `next` though it cannot change its answer"
        );
        let again = block_on(kernel.issue(source(NEXT), &root())).unwrap();
        assert_eq!(
            &again.bytes[..],
            b"b",
            "{path:?}: the same answer, computed again"
        );
        assert_eq!(runs.load(Ordering::SeqCst), 2, "{path:?}");
    }
}

/// Ten comments, ten recomputations: the cliff ledger #5038 measured, in miniature.
#[test]
fn every_comment_costs_a_cold_next() {
    let state = graph();
    let runs = Arc::new(AtomicUsize::new(0));
    let kernel = kernel(state.clone(), Path::Issue, runs.clone());
    for _ in 0..10 {
        block_on(kernel.issue(source(NEXT), &root())).unwrap();
        comment(&kernel, &state, "a");
    }
    block_on(kernel.issue(source(NEXT), &root())).unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 11);
}

/// What coverage would buy and what it would risk, simulated today without new API: a
/// `next` that reads the graph OUTSIDE the kernel records only `READINESS`, which is
/// exactly what a coverage claim over the graph read would record. A comment no longer
/// cuts it. But a readiness writer that forgets to cut `READINESS` leaves a stale
/// answer cached, and nothing in the kernel notices: only an oracle that recomputes
/// the answer fresh and compares it with what the kernel serves catches the wrong claim.
#[test]
fn a_covered_read_survives_comments_and_a_missed_readiness_cut_serves_stale() {
    let state = graph();
    let runs = Arc::new(AtomicUsize::new(0));
    let read = state.clone();
    let counted = runs.clone();
    let next = FnEndpoint::new("next", move |inv| {
        counted.fetch_add(1, Ordering::SeqCst);
        inv.depends_on(READINESS);
        let rendered = render(&read.lock().unwrap());
        Ok(text(&first_ready(&rendered)).cacheable())
    });
    let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(Exact::new(NEXT), next)));
    let served = || {
        String::from_utf8(
            block_on(kernel.issue(source(NEXT), &root()))
                .unwrap()
                .bytes
                .to_vec(),
        )
        .unwrap()
    };
    // The oracle: the answer computed from the state now, with no cache.
    let fresh = || first_ready(&render(&state.lock().unwrap()));

    assert_eq!(served(), "b");
    let threads = block_on(kernel.issue(source(NEXT), &root()))
        .unwrap()
        .threads()
        .clone();
    assert!(!threads.contains(&Thread::from(GRAPH)));

    // Comments: the covered read is not cut, and the answer is still right.
    for _ in 0..5 {
        comment(&kernel, &state, "b");
        assert_eq!(served(), fresh());
    }
    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "no comment recomputed `next`"
    );

    // A readiness write that cuts `READINESS`: recomputed, right.
    state.lock().unwrap()[0].ready = true;
    kernel.cut(GRAPH);
    kernel.cut(READINESS);
    assert_eq!(served(), "a");
    assert_eq!(served(), fresh());

    // A readiness write that FORGETS the readiness cut (the wrong claim: this writer was
    // assumed not to change readiness). The kernel serves the old answer, silently.
    state.lock().unwrap()[0].ready = false;
    kernel.cut(GRAPH);
    assert_eq!(served(), "a", "stale: `a` is no longer ready");
    assert_ne!(served(), fresh(), "the oracle catches it");
}
