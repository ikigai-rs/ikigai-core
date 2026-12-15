//! **Validate at the top, and retry** (ledger #4724, `docs/design/validate-and-retry.md` §8),
//! on kernels built with `Kernel::with_cut_retries`. The same worlds as
//! `tests/validate_and_retry.rs`, whose pins (today's behavior) stand unchanged there.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use futures::executor::block_on;
use ikigai_core::{
    ActionSpec, ArgRef, AsyncFnEndpoint, Capability, Description, DynamicSpace, EndpointSpace,
    Exact, Fallback, FnEndpoint, Iri, Kernel, ListenSpec, Registry, ReprType, Representation,
    Request, Space, Threaded, Topology, TraceEvent, Tracer, Verb, BINDINGS_THREAD, UNCACHED_NOTE,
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
    swap_world_with(2, composites)
}

fn swap_world_with(retries: u32, composites: impl FnOnce(Between) -> EndpointSpace) -> Swap {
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
    let kernel = Arc::new(Kernel::new(root).with_cut_retries(retries));
    handle.set(Arc::clone(&kernel)).ok().unwrap();
    block_on(dynamic.install_topology(&kernel, &both_to(&old))).unwrap();
    Swap { kernel }
}

/// Issue `target` at the top, untraced.
fn read(kernel: &Kernel, target: &str) -> Representation {
    block_on(kernel.issue(source(target), &Capability::root())).unwrap()
}

fn body(r: &Representation) -> String {
    String::from_utf8(r.bytes.clone()).unwrap()
}

#[test]
fn one_a_composite_straddling_a_bind_returns_the_new_arrangement_unmarked() {
    let world = swap_world(|swap| {
        EndpointSpace::new().bind(
            Exact::new("urn:page"),
            straddling("urn:test:x", "urn:test:y", true, swap),
        )
    });
    let answer = read(&world.kernel, "urn:page");
    assert_eq!(body(&answer), "new + new");
    assert!(!answer.crossed_cut());
    assert!(world
        .kernel
        .is_cached(&source("urn:page"), &Capability::root()));
    assert_eq!(world.kernel.open_changes(), 0);
}

/// The cell, the mirror and the page of the write world, on `kernel_of`'s kernel.
fn write_world(retries: u32) -> Arc<Kernel> {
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
    let kernel = Arc::new(Kernel::new(Arc::new(space)).with_cut_retries(retries));
    handle.set(Arc::clone(&kernel)).ok().unwrap();
    kernel
}

#[test]
fn two_a_composite_straddling_a_write_returns_the_post_write_answer() {
    let kernel = write_world(2);
    let answer = read(&kernel, "urn:page");
    assert_eq!(body(&answer), "2 + 2");
    assert!(!answer.crossed_cut());
    assert!(kernel.is_cached(&source("urn:page"), &Capability::root()));
    assert_eq!(kernel.open_changes(), 0);
}

#[test]
fn zero_retries_validates_and_marks_without_retrying() {
    let kernel = write_world(0);
    let answer = read(&kernel, "urn:page");
    assert_eq!(body(&answer), "1 + 2");
    assert!(answer.crossed_cut());
    assert_eq!(answer.crossed_cut_attempts(), Some(1));
    assert!(!kernel.is_cached(&source("urn:page"), &Capability::root()));
}

#[test]
fn three_continuous_cuts_exhaust_the_bound_and_return_a_marked_answer() {
    let runs = Arc::new(AtomicUsize::new(0));
    let handle: Arc<OnceLock<Arc<Kernel>>> = Arc::new(OnceLock::new());
    let hot = {
        let handle = Arc::clone(&handle);
        FnEndpoint::new("hot", move |_| {
            // Every read of the hot item is followed by a cut of its thread.
            handle.get().unwrap().cut("urn:hot");
            Ok(text("h").cacheable().depends_on("urn:hot"))
        })
    };
    let page = {
        let runs = Arc::clone(&runs);
        AsyncFnEndpoint::new("page", move |inv| {
            runs.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let h = inv.source(&iri("urn:item:hot")).await?;
                Ok(text(&String::from_utf8_lossy(&h.bytes)).cacheable())
            })
        })
    };
    let space = EndpointSpace::new()
        .bind(Exact::new("urn:item:hot"), hot)
        .bind(Exact::new("urn:page"), page);
    let kernel = Arc::new(Kernel::new(Arc::new(space)).with_cut_retries(2));
    handle.set(Arc::clone(&kernel)).ok().unwrap();
    let (answer, notes) = traced(&kernel, "urn:page", &["urn:page"]);
    assert_eq!(answer, "h");
    assert_eq!(runs.load(Ordering::SeqCst), 3, "three attempts");
    assert_eq!(notes[0].as_deref(), Some("cut-in-flight after 3 attempts"));
    let marked = read(&kernel, "urn:page");
    assert!(marked.crossed_cut());
    assert_eq!(marked.crossed_cut_attempts(), Some(3));
    let uncached = read(&kernel, "urn:kernel:uncached");
    assert!(
        body(&uncached).contains("cut-in-flight after 3 attempts"),
        "{}",
        body(&uncached)
    );
}

#[test]
fn four_a_side_effecting_source_is_not_retried() {
    // Declared: its Source action is `resend_unsafe`.
    let runs = Arc::new(AtomicUsize::new(0));
    let world = swap_world(|swap| {
        let inner = straddling("urn:test:x", "urn:test:y", true, swap);
        let counted = {
            let runs = Arc::clone(&runs);
            let inner = Arc::new(inner);
            AsyncFnEndpoint::new("unsafe", move |inv| {
                runs.fetch_add(1, Ordering::SeqCst);
                let inner = Arc::clone(&inner);
                Box::pin(async move {
                    use ikigai_core::Endpoint;
                    inner.invoke(inv).await
                })
            })
            .with_description(
                Description::new("unsafe").action(ActionSpec::new(Verb::Source).resend_unsafe()),
            )
        };
        EndpointSpace::new().bind(Exact::new("urn:page"), counted)
    });
    let answer = read(&world.kernel, "urn:page");
    assert_eq!(body(&answer), "old + new");
    assert!(answer.crossed_cut());
    assert_eq!(answer.crossed_cut_attempts(), Some(1));
    assert_eq!(runs.load(Ordering::SeqCst), 1);

    // Undeclared, but it issues a Sink inside its computation.
    let runs = Arc::new(AtomicUsize::new(0));
    let world = swap_world(|swap| {
        let once = Arc::new(AtomicBool::new(true));
        let runs = Arc::clone(&runs);
        let writer = AsyncFnEndpoint::new("writer", move |inv| {
            runs.fetch_add(1, Ordering::SeqCst);
            let (once, swap) = (Arc::clone(&once), Arc::clone(&swap));
            Box::pin(async move {
                let a = inv.source(&iri("urn:test:x")).await?;
                inv.issue(sink("urn:log", "ran")).await?;
                if once.swap(false, Ordering::SeqCst) {
                    swap().await;
                }
                let b = inv.source(&iri("urn:test:y")).await?;
                Ok(text(&format!(
                    "{} + {}",
                    String::from_utf8_lossy(&a.bytes),
                    String::from_utf8_lossy(&b.bytes)
                ))
                .cacheable())
            })
        });
        EndpointSpace::new()
            .bind(Exact::new("urn:page"), writer)
            .bind(
                Exact::new("urn:log"),
                FnEndpoint::new("log", |_| Ok(text("ok"))),
            )
    });
    let answer = read(&world.kernel, "urn:page");
    assert_eq!(body(&answer), "old + new");
    assert!(answer.crossed_cut());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn six_a_reader_inside_a_write_is_never_stored_and_never_unmarked_half() {
    let cells = Arc::new(Mutex::new((1u32, 1u32)));
    let seen: Arc<Mutex<Option<Representation>>> = Arc::new(Mutex::new(None));
    let handle: Arc<OnceLock<Arc<Kernel>>> = Arc::new(OnceLock::new());
    let pair = {
        let (cells, seen, handle) = (Arc::clone(&cells), Arc::clone(&seen), Arc::clone(&handle));
        AsyncFnEndpoint::new("pair", move |_| {
            let (cells, seen, handle) =
                (Arc::clone(&cells), Arc::clone(&seen), Arc::clone(&handle));
            Box::pin(async move {
                cells.lock().unwrap().0 = 2;
                let kernel = handle.get().unwrap();
                let read = kernel
                    .issue(source("urn:reader"), &Capability::root())
                    .await
                    .unwrap();
                assert!(!kernel.is_cached(&source("urn:reader"), &Capability::root()));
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
            Ok(text(&format!(
                "{} + {}",
                String::from_utf8_lossy(&a.bytes),
                String::from_utf8_lossy(&b.bytes)
            ))
            .cacheable())
        })
    });
    let space = EndpointSpace::new()
        .bind(Exact::new("urn:pair"), pair)
        .bind(Exact::new("urn:pair:a"), cell(0))
        .bind(Exact::new("urn:pair:b"), cell(1))
        .bind(Exact::new("urn:reader"), reader);
    let kernel = Arc::new(Kernel::new(Arc::new(space)).with_cut_retries(2));
    handle.set(Arc::clone(&kernel)).ok().unwrap();

    block_on(kernel.issue(sink("urn:pair", "2"), &Capability::root())).unwrap();
    let read = seen.lock().unwrap().clone().unwrap();
    assert!(
        read.crossed_cut() || body(&read) != "2 + 1",
        "never returned unmarked as half the write"
    );
    assert!(read.crossed_cut(), "the write was open on every attempt");
    assert_eq!(kernel.open_changes(), 0);
    let again = read_top(&kernel, "urn:reader");
    assert_eq!(body(&again), "2 + 2");
    assert!(!again.crossed_cut());
}

fn read_top(kernel: &Kernel, target: &str) -> Representation {
    read(kernel, target)
}

#[test]
fn seven_a_nested_composite_does_not_retry() {
    let inner_runs = Arc::new(AtomicUsize::new(0));
    let outer_runs = Arc::new(AtomicUsize::new(0));
    let world = swap_world(|swap| {
        let inner = Arc::new(straddling("urn:test:x", "urn:test:y", true, swap));
        let counted_inner = {
            let runs = Arc::clone(&inner_runs);
            AsyncFnEndpoint::new("inner", move |inv| {
                runs.fetch_add(1, Ordering::SeqCst);
                let inner = Arc::clone(&inner);
                Box::pin(async move {
                    use ikigai_core::Endpoint;
                    inner.invoke(inv).await
                })
            })
        };
        let outer = {
            let runs = Arc::clone(&outer_runs);
            AsyncFnEndpoint::new("outer", move |inv| {
                runs.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    let inner = inv.source(&iri("urn:inner")).await?;
                    Ok(text(&format!("[{}]", String::from_utf8_lossy(&inner.bytes))).cacheable())
                })
            })
        };
        EndpointSpace::new()
            .bind(Exact::new("urn:inner"), counted_inner)
            .bind(Exact::new("urn:outer"), outer)
    });
    let answer = read(&world.kernel, "urn:outer");
    assert_eq!(body(&answer), "[new + new]");
    assert!(!answer.crossed_cut());
    // One retry at the top: each level ran once per attempt, and the inner never retried
    // on its own.
    assert_eq!(outer_runs.load(Ordering::SeqCst), 2);
    assert_eq!(inner_runs.load(Ordering::SeqCst), 2);
}

#[test]
fn eight_an_uncacheable_straddle_is_retried_and_settles() {
    let world = swap_world(|swap| {
        EndpointSpace::new().bind(
            Exact::new("urn:page"),
            straddling("urn:test:x", "urn:test:y", false, swap),
        )
    });
    let answer = read(&world.kernel, "urn:page");
    assert_eq!(body(&answer), "new + new");
    assert!(!answer.crossed_cut());
}

#[test]
fn eight_an_uncacheable_straddle_is_marked_with_zero_retries() {
    let world = swap_world_with(0, |swap| {
        EndpointSpace::new().bind(
            Exact::new("urn:page"),
            straddling("urn:test:x", "urn:test:y", false, swap),
        )
    });
    let answer = read(&world.kernel, "urn:page");
    assert_eq!(body(&answer), "old + new");
    assert!(answer.crossed_cut());
}

// ---- #4695's swap-to-cut schedules (tests/swap_cut_schedules.rs), with open changes ----

const THREAD: &str = "urn:test:space";

#[derive(Default)]
struct Held(Mutex<EndpointSpace>);
impl Space for Held {
    fn resolve(&self, request: &Request, scope: &ikigai_core::Scope) -> ikigai_core::Resolution {
        self.0.lock().unwrap().resolve(request, scope)
    }
}

fn atoms(a: &'static str, b: &'static str, e: AsyncFnEndpoint) -> EndpointSpace {
    let atom = |name: &'static str| FnEndpoint::new(name, move |_| Ok(text(name).cacheable()));
    EndpointSpace::new()
        .bind(Exact::new("urn:test:a"), atom(a))
        .bind(Exact::new("urn:test:b"), atom(b))
        .bind(Exact::new("urn:test:e"), e)
}

/// `e` reads `a`, runs `between`, then reads `b`.
fn e_endpoint(between: Arc<dyn Fn() + Send + Sync>) -> AsyncFnEndpoint {
    AsyncFnEndpoint::new("e", move |inv| {
        let between = Arc::clone(&between);
        Box::pin(async move {
            let a = inv.source(&iri("urn:test:a")).await?;
            between();
            let b = inv.source(&iri("urn:test:b")).await?;
            Ok(text(&format!(
                "e[{}, {}]",
                String::from_utf8_lossy(&a.bytes),
                String::from_utf8_lossy(&b.bytes)
            ))
            .cacheable())
        })
    })
}

#[test]
fn pin_six_a_plain_hit_between_the_swap_and_its_cut_stands_unchanged() {
    let held = Arc::new(Held::default());
    *held.0.lock().unwrap() = atoms("a0", "b0", e_endpoint(Arc::new(|| {})));
    let k = Kernel::new(Arc::new(Threaded::new(held.clone(), THREAD))).with_cut_retries(2);
    assert_eq!(body(&read(&k, "urn:test:a")), "a0");
    let changing = k.changing(THREAD);
    *held.0.lock().unwrap() = atoms("a1", "b1", e_endpoint(Arc::new(|| {})));
    // A stored answer counts as read before the change: served, and unmarked.
    let hit = read(&k, "urn:test:a");
    assert_eq!(body(&hit), "a0");
    assert!(!hit.crossed_cut());
    drop(changing);
    k.bindings_changed();
    assert_eq!(body(&read(&k, "urn:test:a")), "a1");
}

#[test]
fn pin_seven_flips_a_whole_computation_between_the_swap_and_its_cut_is_marked() {
    let held = Arc::new(Held::default());
    *held.0.lock().unwrap() = atoms("a0", "b0", e_endpoint(Arc::new(|| {})));
    let k = Kernel::new(Arc::new(Threaded::new(held.clone(), THREAD))).with_cut_retries(2);
    assert_eq!(body(&read(&k, "urn:test:a")), "a0");
    let changing = k.changing(THREAD);
    *held.0.lock().unwrap() = atoms("a1", "b1", e_endpoint(Arc::new(|| {})));
    let e = read(&k, "urn:test:e");
    assert_eq!(body(&e), "e[a0, b1]");
    assert!(e.crossed_cut(), "never returned unmarked");
    assert!(!k.is_cached(&source("urn:test:e"), &Capability::root()));
    drop(changing);
    k.bindings_changed();
    let settled = read(&k, "urn:test:e");
    assert_eq!(body(&settled), "e[a1, b1]");
    assert!(!settled.crossed_cut());
}

type Slot = Arc<OnceLock<Arc<dyn Fn() + Send + Sync>>>;

/// `e` over a slot that holds what runs between its reads.
fn e_slot(slot: &Slot) -> AsyncFnEndpoint {
    let slot = Arc::clone(slot);
    e_endpoint(Arc::new(move || {
        if let Some(between) = slot.get() {
            between();
        }
    }))
}

#[test]
fn exhausted_retries_can_return_an_answer_from_neither_arrangement() {
    // A swap of both `a` and `b` lands between the composite's reads on every attempt,
    // alternating the arrangement: attempt 1 reads `a0`, the swap to arrangement 1, `b1`;
    // attempt 2 (the one retry) reads `a1`, the swap back to arrangement 0, `b0`.
    let held = Arc::new(Held::default());
    let slot: Slot = Arc::new(OnceLock::new());
    *held.0.lock().unwrap() = atoms("a0", "b0", e_slot(&slot));
    let k =
        Arc::new(Kernel::new(Arc::new(Threaded::new(held.clone(), THREAD))).with_cut_retries(1));
    let storming = Arc::new(AtomicBool::new(true));
    let swaps = Arc::new(AtomicUsize::new(0));
    {
        let weak_k = Arc::downgrade(&k);
        let weak_held = Arc::downgrade(&held);
        let (slot2, storming, swaps) =
            (Arc::clone(&slot), Arc::clone(&storming), Arc::clone(&swaps));
        slot.set(Arc::new(move || {
            if !storming.load(Ordering::SeqCst) {
                return;
            }
            let (kernel, held) = (weak_k.upgrade().unwrap(), weak_held.upgrade().unwrap());
            let n = swaps.fetch_add(1, Ordering::SeqCst) + 1;
            let (a, b) = if n % 2 == 1 {
                ("a1", "b1")
            } else {
                ("a0", "b0")
            };
            let _changing = kernel.changing(THREAD);
            *held.0.lock().unwrap() = atoms(a, b, e_slot(&slot2));
        }))
        .ok()
        .unwrap();
    }
    let e = read(&k, "urn:test:e");
    assert_eq!(body(&e), "e[a1, b0]", "neither arrangement");
    assert!(e.crossed_cut());
    assert_eq!(e.crossed_cut_attempts(), Some(2));
    assert_eq!(swaps.load(Ordering::SeqCst), 2);
    assert!(!k.is_cached(&source("urn:test:e"), &Capability::root()));
    // The storm ends with its last change, to arrangement 1; the next quiet read settles.
    storming.store(false, Ordering::SeqCst);
    {
        let _changing = k.changing(THREAD);
        *held.0.lock().unwrap() = atoms("a1", "b1", e_slot(&slot));
    }
    let quiet = read(&k, "urn:test:e");
    assert_eq!(body(&quiet), "e[a1, b1]");
    assert!(!quiet.crossed_cut());
    assert!(k.is_cached(&source("urn:test:e"), &Capability::root()));
}

#[test]
fn a_change_that_errors_or_panics_still_closes() {
    let fails = FnEndpoint::new("fails", |inv| match inv.request.verb {
        Verb::Sink => Err(ikigai_core::Error::Endpoint("refused".into())),
        _ => Ok(text("v").cacheable()),
    });
    let panics = FnEndpoint::new("panics", |inv| match inv.request.verb {
        Verb::Sink => panic!("the endpoint panicked"),
        _ => Ok(text("p").cacheable()),
    });
    let space = EndpointSpace::new()
        .bind(Exact::new("urn:fails"), fails)
        .bind(Exact::new("urn:panics"), panics);
    let k = Arc::new(Kernel::new(Arc::new(space)).with_cut_retries(2));
    assert!(block_on(k.issue(sink("urn:fails", "x"), &Capability::root())).is_err());
    assert_eq!(k.open_changes(), 0, "an erroring write closed");
    let k2 = Arc::clone(&k);
    let panicked = std::thread::spawn(move || {
        block_on(k2.issue(sink("urn:panics", "x"), &Capability::root())).ok();
    })
    .join();
    assert!(panicked.is_err());
    assert_eq!(k.open_changes(), 0, "a panicking write closed");
    for target in ["urn:fails", "urn:panics"] {
        let answer = read(&k, target);
        assert!(!answer.crossed_cut());
        assert!(
            k.is_cached(&source(target), &Capability::root()),
            "{target} passes"
        );
    }
    // A host bracket dropped by a panic closes too.
    let k3 = Arc::clone(&k);
    let _ = std::thread::spawn(move || {
        let _changing = k3.changing("urn:fails");
        panic!("the host panicked mid-change");
    })
    .join();
    assert_eq!(k.open_changes(), 0);
}

// ---- The bindings thread is opened with the space's (ledger #4724, change 1) ----

/// A waker that runs its closure on the thread that wakes it. A cut wakes a waiting
/// listener synchronously, on the cutting thread, after the cut and with every kernel lock
/// released (`CutListener::wait`), so a listener on a `DynamicSpace`'s thread runs this
/// inside `bind`: after the swap and its cut, and before the bindings cut that follows.
struct RunOnWake(Mutex<Option<Box<dyn FnOnce() + Send>>>);

impl futures::task::ArcWake for RunOnWake {
    fn wake_by_ref(arc_self: &Arc<Self>) {
        let run = arc_self.0.lock().unwrap().take();
        if let Some(run) = run {
            run();
        }
    }
}

#[test]
fn a_reader_of_the_bindings_validated_between_a_swap_and_the_bindings_cut_is_refused() {
    use std::future::Future;
    use std::sync::mpsc;

    let old = door("old");
    let new = door("new");
    let mut registry = Registry::new();
    registry.register(old.clone()).unwrap();
    registry.register(new.clone()).unwrap();
    let dynamic = Arc::new(DynamicSpace::new("test", iri("urn:test:decl"), registry));
    // A face derived from the arrangement, as the catalog, the manifold and a description
    // are: it carries `urn:kernel:bindings` and not the space's own thread. It reads the
    // arrangement twice, and the first time it waits between the two reads.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let reader = {
        let dynamic = Arc::clone(&dynamic);
        let once = AtomicBool::new(true);
        let (entered_tx, go_rx) = (Mutex::new(entered_tx), Mutex::new(go_rx));
        FnEndpoint::new("reader", move |_| {
            let first = dynamic.status().installs;
            if once.swap(false, Ordering::SeqCst) {
                entered_tx.lock().unwrap().send(()).unwrap();
                go_rx.lock().unwrap().recv().unwrap();
            }
            let second = dynamic.status().installs;
            Ok(text(&format!("e[{first}, {second}]"))
                .cacheable()
                .depends_on(BINDINGS_THREAD))
        })
    };
    let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![
        Arc::new(EndpointSpace::new().bind(Exact::new("urn:reader"), reader)),
        dynamic.clone(),
    ]));
    let kernel = Arc::new(Kernel::new(root).with_cut_retries(2));
    let cap = Capability::root();
    block_on(dynamic.install_topology(&kernel, &both_to(&old))).unwrap();

    // The reader starts before the swap, reads the first arrangement, and waits.
    let reading = {
        let kernel = Arc::clone(&kernel);
        std::thread::spawn(move || {
            block_on(kernel.issue(source("urn:reader"), &Capability::root())).unwrap()
        })
    };
    entered_rx.recv().unwrap();

    // When the swap's cut of the space's thread lands, let the reader finish and validate,
    // and look at the cache, all before `bind` cuts the bindings.
    let window: Arc<Mutex<Option<(Representation, bool)>>> = Arc::new(Mutex::new(None));
    let listener = kernel
        .listen(ListenSpec::new().exact(dynamic.thread().as_str()), &cap)
        .unwrap();
    let waker = futures::task::waker(Arc::new(RunOnWake(Mutex::new(Some(Box::new({
        let (kernel, window) = (Arc::clone(&kernel), Arc::clone(&window));
        move || {
            go_tx.send(()).unwrap();
            let answer = reading.join().unwrap();
            let stored = kernel.is_cached(&source("urn:reader"), &Capability::root());
            *window.lock().unwrap() = Some((answer, stored));
        }
    }))))));
    let mut wait = listener.wait();
    let mut cx = std::task::Context::from_waker(&waker);
    assert!(std::pin::Pin::new(&mut wait).poll(&mut cx).is_pending());

    block_on(dynamic.install_topology(&kernel, &both_to(&new))).unwrap();
    let (answer, stored) = window.lock().unwrap().take().expect("ran inside the bind");
    assert!(
        answer.crossed_cut(),
        "never returned unmarked inside the window: {}",
        body(&answer)
    );
    assert_eq!(answer.crossed_cut_attempts(), Some(3));
    assert!(!stored, "never stored inside the window");
    assert_eq!(kernel.open_changes(), 0);

    // Once the bind has finished, the next read is quiet: unmarked, and stored.
    let quiet = read(&kernel, "urn:reader");
    assert_eq!(body(&quiet), "e[2, 2]");
    assert!(!quiet.crossed_cut());
    assert!(kernel.is_cached(&source("urn:reader"), &cap));
}

/// A clock that panics from its second reading on: `DynamicSpace::bind` reads it inside the
/// swap, after the new doors are in place and before either cut.
#[derive(Default)]
struct PanickingClock(AtomicUsize);

impl ikigai_core::Clock for PanickingClock {
    fn now(&self) -> ikigai_core::Time {
        if self.0.fetch_add(1, Ordering::SeqCst) > 0 {
            panic!("the clock panicked inside the swap");
        }
        ikigai_core::Time::from_millis(0)
    }
}

#[test]
fn a_bind_that_panics_mid_swap_cuts_and_closes_both_threads() {
    let old = door("old");
    let new = door("new");
    let mut registry = Registry::new();
    registry.register(old.clone()).unwrap();
    registry.register(new.clone()).unwrap();
    let dynamic = Arc::new(
        DynamicSpace::new("test", iri("urn:test:decl"), registry)
            .with_clock(Arc::new(PanickingClock::default())),
    );
    let kernel = Arc::new(Kernel::new(dynamic.clone()).with_cut_retries(2));
    block_on(dynamic.install_topology(&kernel, &both_to(&old))).unwrap();
    assert_eq!(body(&read(&kernel, "urn:test:x")), "old");
    assert!(kernel.is_cached(&source("urn:test:x"), &Capability::root()));

    let (k, space) = (Arc::clone(&kernel), Arc::clone(&dynamic));
    let second = std::thread::spawn(move || {
        block_on(space.install_topology(&k, &both_to(&new))).ok();
    })
    .join();
    assert!(second.is_err(), "the second bind panicked mid-swap");
    assert_eq!(kernel.open_changes(), 0, "both threads closed");
    // The swap happened before the panic, and the bracket cut as it unwound: what the old
    // doors served is gone, the new doors answer, and the read is quiet.
    assert!(!kernel.is_cached(&source("urn:test:x"), &Capability::root()));
    let x = read(&kernel, "urn:test:x");
    assert_eq!(body(&x), "new");
    assert!(!x.crossed_cut());
}

#[test]
fn a_refused_bind_opens_nothing_while_its_check_runs() {
    let old = door("old");
    let mut registry = Registry::new();
    registry.register(old.clone()).unwrap();
    let handle: Arc<OnceLock<Arc<Kernel>>> = Arc::new(OnceLock::new());
    let during: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
    let check: ikigai_core::SpaceCheck = {
        let (handle, during) = (Arc::clone(&handle), Arc::clone(&during));
        Arc::new(move |_| {
            let (handle, during) = (Arc::clone(&handle), Arc::clone(&during));
            Box::pin(async move {
                let kernel = handle.get().unwrap();
                during.lock().unwrap().push(kernel.open_changes());
                Err("refused by the host".to_string())
            })
        })
    };
    let dynamic =
        Arc::new(DynamicSpace::new("test", iri("urn:test:decl"), registry).with_check(check));
    let kernel = Arc::new(Kernel::new(dynamic.clone()).with_cut_retries(2));
    handle.set(Arc::clone(&kernel)).ok().unwrap();
    assert!(block_on(dynamic.install_topology(&kernel, &both_to(&old))).is_err());
    assert_eq!(
        *during.lock().unwrap(),
        vec![0],
        "nothing open during the check"
    );
    assert_eq!(kernel.open_changes(), 0);
}

#[test]
fn a_change_opened_after_the_computation_started_and_still_open_at_validation_stops_it() {
    // Validation reads the changes open WHEN IT VALIDATES, not those open when the
    // computation took its snapshot. `e` reads `a0`; then a change opens on the space's
    // thread and swaps both doors, and is still open (uncut) when `e` reads `b1` and the
    // top validates.
    let held = Arc::new(Held::default());
    let slot: Slot = Arc::new(OnceLock::new());
    *held.0.lock().unwrap() = atoms("a0", "b0", e_slot(&slot));
    let k =
        Arc::new(Kernel::new(Arc::new(Threaded::new(held.clone(), THREAD))).with_cut_retries(2));
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let changer: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(None));
    {
        let (weak_k, weak_held, slot2) =
            (Arc::downgrade(&k), Arc::downgrade(&held), Arc::clone(&slot));
        let release_rx = Mutex::new(Some(release_rx));
        let changer = Arc::clone(&changer);
        slot.set(Arc::new(move || {
            let Some(release_rx) = release_rx.lock().unwrap().take() else {
                return; // only the first attempt's computation sees the change open
            };
            let (kernel, held) = (weak_k.upgrade().unwrap(), weak_held.upgrade().unwrap());
            let slot2 = Arc::clone(&slot2);
            let (opened_tx, opened_rx) = std::sync::mpsc::channel();
            *changer.lock().unwrap() = Some(std::thread::spawn(move || {
                let _changing = kernel.changing(THREAD);
                *held.0.lock().unwrap() = atoms("a1", "b1", e_slot(&slot2));
                opened_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            }));
            opened_rx.recv().unwrap();
        }))
        .ok()
        .unwrap();
    }
    assert_eq!(body(&read(&k, "urn:test:a")), "a0");
    let e = read(&k, "urn:test:e");
    assert_eq!(body(&e), "e[a0, b1]");
    assert!(
        e.crossed_cut(),
        "a change open at validation stops the answer"
    );
    assert_eq!(e.crossed_cut_attempts(), Some(3));
    assert!(!k.is_cached(&source("urn:test:e"), &Capability::root()));
    assert_eq!(k.open_changes(), 1);
    release_tx.send(()).unwrap();
    changer.lock().unwrap().take().unwrap().join().unwrap();
    assert_eq!(k.open_changes(), 0);
    let quiet = read(&k, "urn:test:e");
    assert_eq!(body(&quiet), "e[a1, b1]");
    assert!(!quiet.crossed_cut());
}

#[test]
fn request_exhaustion_during_retry_returns_the_last_crossed_answer() {
    let world = swap_world(|swap| {
        EndpointSpace::new().bind(
            Exact::new("urn:page"),
            straddling("urn:test:x", "urn:test:y", true, swap),
        )
    });
    let run = ikigai_core::IssueContext::new().with_request_limit(3);
    let answer = block_on(world.kernel.issue_with_context(
        source("urn:page"),
        &Capability::root(),
        run.clone(),
    ))
    .unwrap();
    assert_eq!(body(&answer), "old + new");
    assert_eq!(answer.crossed_cut_attempts(), Some(1));
    assert_eq!(run.requests_remaining(), Some(0));
}
