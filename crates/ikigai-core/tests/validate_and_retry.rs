//! **An answer computed across a change it depends on** (ledger #4696, design spike;
//! `docs/design/validate-and-retry.md`). What these pin is TODAY's behavior, which the
//! design keeps as the default: a request does not see a fixed arrangement or a fixed
//! world, so a composite that reads `x`, then has a `DynamicSpace` swap or a write land,
//! then reads `y` returns an answer no sequential run produces. The kernel already
//! detects that exactly, at the store: the answer hangs from a thread cut since the
//! request's snapshot, the store declines it (`cut-in-flight`), and the answer is
//! returned, unmarked, to the caller.
//!
//! The tests named in the design doc's last section are the implementation's; each pin
//! below names the assertion an opted-in kernel flips.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use futures::executor::block_on;
use ikigai_core::{
    ArgRef, AsyncFnEndpoint, Capability, DynamicSpace, EndpointSpace, Exact, Fallback, FnEndpoint,
    Iri, Kernel, Registry, ReprType, Representation, Request, Space, Topology, TraceEvent, Tracer,
    Verb, UNCACHED_NOTE,
};

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn source(target: &str) -> Request {
    Request::new(Verb::Source, iri(target))
}

fn sink(target: &str, content: &str) -> Request {
    Request::new(Verb::Sink, iri(target))
        .with_arg("content", ArgRef::Inline(content.as_bytes().to_vec()))
}

fn text(body: &str) -> Representation {
    Representation::new(ReprType::new("text/plain"), body.as_bytes().to_vec())
}

#[derive(Default)]
struct Collect(Mutex<Vec<TraceEvent>>);

impl Tracer for Collect {
    fn record(&self, event: TraceEvent) {
        self.0.lock().unwrap().push(event);
    }
}

/// Issue `target` traced; its answer and the `uncached` note on each event for a target in
/// `notes_for` (`None` when that event says nothing: stored, or served from the cache).
fn traced(kernel: &Kernel, target: &str, notes_for: &[&str]) -> (String, Vec<Option<String>>) {
    let collect = Arc::new(Collect::default());
    let answer =
        block_on(kernel.issue_traced(source(target), &Capability::root(), collect.clone()))
            .unwrap();
    let events = collect.0.lock().unwrap();
    let notes = notes_for
        .iter()
        .map(|name| {
            let event = events.iter().rev().find(|e| e.target == *name).unwrap();
            event
                .notes
                .iter()
                .find(|(k, _)| k == UNCACHED_NOTE)
                .map(|(_, v)| v.clone())
        })
        .collect();
    (String::from_utf8(answer.bytes).unwrap(), notes)
}

/// A composite that sources `first`, runs `between` once (the first time only: the change
/// that lands while it is in flight), then sources `second`, answering `"<first> + <second>"`.
fn straddling(
    first: &'static str,
    second: &'static str,
    cacheable: bool,
    between: Between,
) -> AsyncFnEndpoint {
    let once = Arc::new(AtomicBool::new(true));
    AsyncFnEndpoint::new("straddling", move |inv| {
        let once = Arc::clone(&once);
        let between = Arc::clone(&between);
        Box::pin(async move {
            let a = inv.source(&iri(first)).await?;
            if once.swap(false, Ordering::SeqCst) {
                between().await;
            }
            let b = inv.source(&iri(second)).await?;
            let body = format!(
                "{} + {}",
                String::from_utf8_lossy(&a.bytes),
                String::from_utf8_lossy(&b.bytes)
            );
            Ok(if cacheable {
                text(&body).cacheable()
            } else {
                text(&body)
            })
        })
    })
}

/// A cacheable door answering its own name.
fn door(name: &'static str) -> Arc<FnEndpoint> {
    Arc::new(FnEndpoint::new(name, move |_| Ok(text(name).cacheable())))
}

/// The arrangement binding `urn:test:x` and `urn:test:y` both to `endpoint`.
fn both_to(endpoint: &Arc<FnEndpoint>) -> Topology {
    EndpointSpace::new()
        .bind_arc(Exact::new("urn:test:x"), Arc::clone(endpoint) as _)
        .bind_arc(Exact::new("urn:test:y"), Arc::clone(endpoint) as _)
        .topology()
}

/// A kernel whose root is `composites` ahead of a `DynamicSpace` binding `x` and `y` to
/// door `old`; `between` swaps them both to door `new` through `DynamicSpace::install_topology`
/// (`DynamicSpace::bind`: swap, then cut the space's thread).
struct Swap {
    kernel: Arc<Kernel>,
}

/// What lands while a straddling composite is in flight.
type Between = Arc<dyn Fn() -> futures::future::BoxFuture<'static, ()> + Send + Sync>;

fn swap_world(composites: impl FnOnce(Between) -> EndpointSpace) -> Swap {
    let old = door("old");
    let new = door("new");
    let mut registry = Registry::new();
    registry.register(old.clone()).unwrap();
    registry.register(new.clone()).unwrap();
    let dynamic = Arc::new(DynamicSpace::new("test", iri("urn:test:decl"), registry));
    let handle: Arc<OnceLock<Arc<Kernel>>> = Arc::new(OnceLock::new());
    let swap = {
        let (dynamic, handle) = (Arc::clone(&dynamic), Arc::clone(&handle));
        let arrangement = both_to(&new);
        Arc::new(move || {
            let (dynamic, handle, arrangement) = (
                Arc::clone(&dynamic),
                Arc::clone(&handle),
                arrangement.clone(),
            );
            Box::pin(async move {
                let kernel = handle.get().unwrap();
                dynamic
                    .install_topology(kernel, &arrangement)
                    .await
                    .unwrap();
            }) as futures::future::BoxFuture<'static, ()>
        })
    };
    let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![
        Arc::new(composites(swap)),
        dynamic.clone(),
    ]));
    let kernel = Arc::new(Kernel::new(root));
    handle.set(Arc::clone(&kernel)).ok().unwrap();
    block_on(dynamic.install_topology(&kernel, &both_to(&old))).unwrap();
    Swap { kernel }
}

#[test]
fn a_composite_straddling_a_bind_returns_a_mixed_answer_that_is_not_stored() {
    let world = swap_world(|swap| {
        EndpointSpace::new().bind(
            Exact::new("urn:page"),
            straddling("urn:test:x", "urn:test:y", true, swap),
        )
    });
    let (answer, notes) = traced(&world.kernel, "urn:page", &["urn:page"]);
    // Neither arrangement answers this: the old one says "old + old", the new "new + new".
    // The implementation flips this to "new + new", unmarked, when retry is on.
    assert_eq!(answer, "old + new");
    // Detected exactly, at the store: the answer hangs from the space's thread, which the
    // swap cut after the request's snapshot.
    assert_eq!(notes[0].as_deref(), Some("cut-in-flight"));
    assert!(!world
        .kernel
        .is_cached(&source("urn:page"), &Capability::root()));
    // The next request is computed under the new arrangement throughout, and is stored.
    let (again, notes) = traced(&world.kernel, "urn:page", &["urn:page"]);
    assert_eq!(again, "new + new");
    assert_eq!(notes[0], None);
    assert!(world
        .kernel
        .is_cached(&source("urn:page"), &Capability::root()));
}

#[test]
fn a_nested_straddle_is_declined_at_every_level_up_to_the_top() {
    // The straddling composite is `urn:inner`; `urn:outer` only reads it. The inner store
    // declines, and so does the outer's, through the threads the outer inherits: the top
    // sees every cut anything below it saw, so a retry at the top alone is enough.
    let world = swap_world(|swap| {
        let outer = AsyncFnEndpoint::new("outer", |inv| {
            Box::pin(async move {
                let inner = inv.source(&iri("urn:inner")).await?;
                Ok(text(&format!("[{}]", String::from_utf8_lossy(&inner.bytes))).cacheable())
            })
        });
        EndpointSpace::new()
            .bind(
                Exact::new("urn:inner"),
                straddling("urn:test:x", "urn:test:y", true, swap),
            )
            .bind(Exact::new("urn:outer"), outer)
    });
    let (answer, notes) = traced(&world.kernel, "urn:outer", &["urn:inner", "urn:outer"]);
    assert_eq!(answer, "[old + new]");
    assert_eq!(
        notes[0].as_deref(),
        Some("cut-in-flight"),
        "the inner store"
    );
    assert_eq!(
        notes[1].as_deref(),
        Some("cut-in-flight"),
        "the outer store"
    );
}

#[test]
fn an_uncacheable_composite_straddling_a_bind_is_not_validated_at_all() {
    // An answer the endpoint declared volatile (`Expiry::Always`) never reaches the store,
    // so the race check never runs on it: the mixed answer is returned and the only reason
    // given is the declaration. Question 5 of the design asks whether to validate it.
    let world = swap_world(|swap| {
        EndpointSpace::new().bind(
            Exact::new("urn:page"),
            straddling("urn:test:x", "urn:test:y", false, swap),
        )
    });
    let (answer, notes) = traced(&world.kernel, "urn:page", &["urn:page"]);
    assert_eq!(answer, "old + new");
    assert_eq!(notes[0].as_deref(), Some("declared"));
}

#[test]
fn a_composite_straddling_a_write_returns_a_mixed_answer_that_is_not_stored() {
    // A cell, and a mirror that reads it: the two always agree in any sequential run. The
    // composite reads the cell, a write to the cell lands (the kernel cuts its thread),
    // then it reads the mirror.
    let held = Arc::new(Mutex::new("1".to_string()));
    let cell = {
        let held = Arc::clone(&held);
        FnEndpoint::new("cell", move |inv| match inv.request.verb {
            Verb::Sink => {
                let value = String::from_utf8(inv.inline_arg("content")?.to_vec()).unwrap();
                *held.lock().unwrap() = value;
                Ok(text("ok"))
            }
            _ => Ok(text(&held.lock().unwrap()).cacheable()),
        })
    };
    let mirror = AsyncFnEndpoint::new("mirror", |inv| {
        Box::pin(async move {
            let cell = inv.source(&iri("urn:cell")).await?;
            Ok(text(&String::from_utf8_lossy(&cell.bytes)).cacheable())
        })
    });
    let handle: Arc<OnceLock<Arc<Kernel>>> = Arc::new(OnceLock::new());
    let write = {
        let handle = Arc::clone(&handle);
        Arc::new(move || {
            let handle = Arc::clone(&handle);
            Box::pin(async move {
                let kernel = handle.get().unwrap();
                kernel
                    .issue(sink("urn:cell", "2"), &Capability::root())
                    .await
                    .unwrap();
            }) as futures::future::BoxFuture<'static, ()>
        })
    };
    let space = EndpointSpace::new()
        .bind(Exact::new("urn:cell"), cell)
        .bind(Exact::new("urn:mirror"), mirror)
        .bind(
            Exact::new("urn:page"),
            straddling("urn:cell", "urn:mirror", true, write),
        );
    let kernel = Arc::new(Kernel::new(Arc::new(space)));
    handle.set(Arc::clone(&kernel)).ok().unwrap();

    let (answer, notes) = traced(&kernel, "urn:page", &["urn:page"]);
    // No sequential run answers this: before the write "1 + 1", after it "2 + 2". The
    // implementation flips this to "2 + 2", unmarked, when retry is on.
    assert_eq!(answer, "1 + 2");
    assert_eq!(notes[0].as_deref(), Some("cut-in-flight"));
    assert!(!kernel.is_cached(&source("urn:page"), &Capability::root()));
    let (again, notes) = traced(&kernel, "urn:page", &["urn:page"]);
    assert_eq!(again, "2 + 2");
    assert_eq!(notes[0], None);
}

#[test]
fn a_reader_entirely_inside_a_write_sees_half_of_it_and_passes_the_check() {
    // The race check sees a cut, and a kernel write cuts its target AFTER its endpoint
    // returns. A reader whose snapshot and store both fall between the write's first
    // change and that cut sees no cut at all: here the write sets `a`, then `b`, and the
    // reader runs between the two. Its answer is half the write, and it is STORED (the
    // write's cut evicts it a moment later). This is why the guarantee in the design doc
    // needs writes bracketed (§6): validate-and-retry alone would return it unmarked.
    let cells = Arc::new(Mutex::new((1u32, 1u32)));
    let seen: Arc<Mutex<Option<Read>>> = Arc::new(Mutex::new(None));
    let handle: Arc<OnceLock<Arc<Kernel>>> = Arc::new(OnceLock::new());
    let pair = {
        let (cells, seen, handle) = (Arc::clone(&cells), Arc::clone(&seen), Arc::clone(&handle));
        AsyncFnEndpoint::new("pair", move |_| {
            let (cells, seen, handle) =
                (Arc::clone(&cells), Arc::clone(&seen), Arc::clone(&handle));
            Box::pin(async move {
                cells.lock().unwrap().0 = 2;
                let kernel = handle.get().unwrap();
                let read = traced_async(kernel, "urn:reader").await;
                *seen.lock().unwrap() = Some(read);
                cells.lock().unwrap().1 = 2;
                Ok(text("ok"))
            })
        })
    };
    let cell = |which: usize| {
        let cells = Arc::clone(&cells);
        FnEndpoint::new("cell", move |_| {
            let (a, b) = *cells.lock().unwrap();
            let value = if which == 0 { a } else { b };
            Ok(text(&value.to_string()).cacheable().depends_on("urn:pair"))
        })
    };
    let reader = AsyncFnEndpoint::new("reader", |inv| {
        Box::pin(async move {
            let a = inv.source(&iri("urn:pair:a")).await?;
            let b = inv.source(&iri("urn:pair:b")).await?;
            let body = format!(
                "{} + {}",
                String::from_utf8_lossy(&a.bytes),
                String::from_utf8_lossy(&b.bytes)
            );
            Ok(text(&body).cacheable())
        })
    });
    let space = EndpointSpace::new()
        .bind(Exact::new("urn:pair"), pair)
        .bind(Exact::new("urn:pair:a"), cell(0))
        .bind(Exact::new("urn:pair:b"), cell(1))
        .bind(Exact::new("urn:reader"), reader);
    let kernel = Arc::new(Kernel::new(Arc::new(space)));
    handle.set(Arc::clone(&kernel)).ok().unwrap();

    block_on(kernel.issue(sink("urn:pair", "2"), &Capability::root())).unwrap();
    let (answer, note) = seen.lock().unwrap().clone().unwrap();
    // Before the write "1 + 1", after it "2 + 2"; this is neither, and the store took it.
    assert_eq!(answer, "2 + 1");
    assert_eq!(
        note, None,
        "stored: no cut landed inside the reader's own window"
    );
    // The write's cut, after its endpoint returned, evicted it: the cache stays right.
    assert!(!kernel.is_cached(&source("urn:reader"), &Capability::root()));
    let (again, _) = traced(&kernel, "urn:reader", &["urn:reader"]);
    assert_eq!(again, "2 + 2");
}

/// An answer and its own `uncached` note.
type Read = (String, Option<String>);

/// [`traced`] for one target, from inside an endpoint: its answer and its own `uncached` note.
async fn traced_async(kernel: &Kernel, target: &str) -> Read {
    let collect = Arc::new(Collect::default());
    let answer = kernel
        .issue_traced(source(target), &Capability::root(), collect.clone())
        .await
        .unwrap();
    let events = collect.0.lock().unwrap();
    let event = events.iter().rev().find(|e| e.target == target).unwrap();
    let note = event
        .notes
        .iter()
        .find(|(k, _)| k == UNCACHED_NOTE)
        .map(|(_, v)| v.clone());
    (String::from_utf8(answer.bytes).unwrap(), note)
}
