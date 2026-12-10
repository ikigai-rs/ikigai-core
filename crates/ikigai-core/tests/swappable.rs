//! Pins `Swappable`: one `swap` replaces, cuts and reports bindings; the observer sees each swap
//! (and cannot fail one); the topology node round-trips and a declaration cannot build it.
use futures::executor::block_on;
use ikigai_core::*;
use std::sync::{mpsc, Arc, Mutex};

fn doors(name: &'static str) -> Arc<dyn Space> {
    Arc::new(EndpointSpace::new().bind(
        Exact::new(format!("urn:t:{name}")),
        FnEndpoint::new(name, |_| {
            Ok(Representation::new(ReprType::new("text/plain"), b"x".to_vec()).cacheable())
        }),
    ))
}
struct Dbg;
impl MetaRenderer for Dbg {
    fn render(&self, d: &Description, _t: &ReprType) -> ikigai_core::Result<Representation> {
        Ok(
            Representation::new(ReprType::new("text/plain"), format!("{d:?}").into_bytes())
                .cacheable(),
        )
    }
}
fn source(s: &str) -> Request {
    Request::new(Verb::Source, Iri::parse(s).unwrap())
}

#[test]
fn swap_refreshes_the_catalog_without_another_call() {
    let swap = Arc::new(Swappable::new("roots").with_initial(doors("old")));
    let kernel = Kernel::with_meta_renderer(swap.clone(), Arc::new(Dbg));
    let cap = Capability::root();
    let cat = || {
        String::from_utf8(
            block_on(kernel.issue(source("urn:kernel:catalog"), &cap))
                .unwrap()
                .bytes,
        )
        .unwrap()
    };
    assert!(cat().contains("id: \"old\""));
    swap.swap(&kernel, doors("new"));
    let c = cat();
    assert!(!c.contains("id: \"old\""), "{c}");
    assert!(c.contains("id: \"new\""), "{c}");
}

#[test]
fn an_inflight_request_keeps_the_old_door_but_is_not_cached() {
    let (started_tx, started_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    let go_rx = Mutex::new(go_rx);
    let old = EndpointSpace::new().bind(
        Exact::new("urn:t:slow"),
        FnEndpoint::new("slow", move |_| {
            started_tx.send(()).unwrap();
            go_rx.lock().unwrap().recv().unwrap();
            Ok(Representation::new(ReprType::new("text/plain"), b"old".to_vec()).cacheable())
        }),
    );
    let swap = Arc::new(Swappable::new("running").with_initial(Arc::new(old)));
    let kernel = Arc::new(Kernel::new(swap.clone()));
    let running = {
        let kernel = kernel.clone();
        std::thread::spawn(move || {
            block_on(kernel.issue(source("urn:t:slow"), &Capability::root()))
                .unwrap()
                .bytes
        })
    };
    started_rx.recv().unwrap();
    swap.swap(&kernel, doors("new"));
    go_tx.send(()).unwrap();
    assert_eq!(running.join().unwrap(), b"old");
    assert!(!kernel.is_cached(&source("urn:t:slow"), &Capability::root()));
}

#[test]
fn observer_reports_each_swap_with_its_name_count_and_instant() {
    let space = Arc::new(Swappable::new("observed").with_clock(Arc::new(FixedClock::at(123))));
    let kernel = Kernel::new(space.clone());
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = events.clone();
    kernel.set_swap_observer(Arc::new(move |event| captured.lock().unwrap().push(event)));
    space.swap(&kernel, doors("old"));
    space.swap(&kernel, doors("new"));
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[0].status.space.as_str(),
        "urn:iki:space:swappable:observed"
    );
    assert_eq!(events[0].status.swaps, 1);
    assert_eq!(events[1].status, space.status());
    assert_eq!(events[1].status.swapped_at, Some(FixedClock::at(123).now()));
    assert_eq!(events[1].declaration_digest, None);
}

#[test]
fn a_panicking_observer_does_not_undo_the_swap_or_stop_a_replacement_observer() {
    let space = Arc::new(Swappable::new("panicky").with_initial(doors("old")));
    let kernel = Kernel::new(space.clone());
    kernel.set_swap_observer(Arc::new(|_| panic!("observer panic")));
    let old = space.swap(&kernel, doors("new"));
    assert!(old.entries().is_some());
    assert_eq!(space.status().swaps, 1);
    let cap = Capability::root();
    assert!(block_on(kernel.issue(source("urn:t:new"), &cap)).is_ok());
    assert!(block_on(kernel.issue(source("urn:t:old"), &cap)).is_err());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let captured = seen.clone();
    kernel.set_swap_observer(Arc::new(move |e| {
        captured.lock().unwrap().push(e.status.swaps)
    }));
    space.swap(&kernel, doors("old"));
    assert_eq!(*seen.lock().unwrap(), vec![2]);
    assert!(block_on(kernel.issue(source("urn:t:old"), &cap)).is_ok());
}

/// One swap's instant, as the status and the observer's event report it.
fn instant_of_one_swap(
    space: Swappable,
    kernel_clock: Option<Arc<dyn Clock>>,
) -> (Option<Time>, Option<Time>) {
    let space = Arc::new(space);
    let mut kernel = Kernel::new(space.clone());
    if let Some(clock) = kernel_clock {
        kernel = kernel.with_clock(clock);
    }
    let seen = Arc::new(Mutex::new(None));
    let captured = seen.clone();
    kernel.set_swap_observer(Arc::new(move |e| {
        *captured.lock().unwrap() = Some(e.status.swapped_at)
    }));
    space.swap(&kernel, doors("x"));
    let observed = seen.lock().unwrap().take().unwrap();
    (space.status().swapped_at, observed)
}

#[test]
fn the_swap_instant_is_the_spaces_own_clock_first() {
    let (status, event) = instant_of_one_swap(
        Swappable::new("own").with_clock(Arc::new(FixedClock::at(123))),
        Some(Arc::new(FixedClock::at(999))),
    );
    assert_eq!(status, Some(FixedClock::at(123).now()));
    assert_eq!(event, status);
}

#[test]
fn the_swap_instant_falls_back_to_the_kernels_clock() {
    let (status, event) = instant_of_one_swap(
        Swappable::new("kernel"),
        Some(Arc::new(FixedClock::at(999))),
    );
    assert_eq!(status, Some(FixedClock::at(999).now()));
    assert_eq!(event, status);
}

#[test]
fn the_swap_instant_is_none_when_neither_has_a_clock() {
    let (status, event) = instant_of_one_swap(Swappable::new("none"), None);
    assert_eq!(status, None);
    assert_eq!(event, None);
}

#[cfg(feature = "declare")]
#[test]
fn topology_round_trips_and_declaration_refuses_the_named_node() {
    let space = Swappable::new("topology").with_initial(doors("old"));
    let topology = space.topology();
    assert!(matches!(topology.kind, SpaceKind::Swappable));
    assert_eq!(topology.children.len(), 1);
    assert_eq!(
        topology.id.as_ref().unwrap().as_str(),
        "urn:iki:space:swappable:topology"
    );
    let turtle = topology.to_turtle();
    let read = Topology::from_turtle(&turtle).unwrap();
    assert_eq!(read, topology);
    let error = match build(&read, &Registry::new()) {
        Ok(_) => panic!("built a swappable"),
        Err(error) => error,
    };
    assert!(matches!(error, DeclarationError::Swappable { .. }));
    assert_eq!(error.to_string(), "<urn:iki:space:swappable:topology> is a swappable space: its doors are supplied by a running host, so a declaration cannot build one (declare what it holds, or create a Swappable in code)");
}

#[test]
fn fixed_identity_and_cached_hit_are_preserved_and_cut() {
    let inner: Arc<dyn Space> = Arc::new(
        EndpointSpace::new()
            .bind(
                Exact::new("urn:t:old"),
                FnEndpoint::new("old", |_| {
                    Ok(
                        Representation::new(ReprType::new("text/plain"), b"old".to_vec())
                            .cacheable(),
                    )
                }),
            )
            .named(Iri::parse("urn:t:inner").unwrap()),
    );
    let space = Arc::new(Swappable::new("identity:one").with_initial(inner));
    assert_eq!(
        space.id().unwrap().as_str(),
        "urn:iki:space:swappable:identity:one"
    );
    assert_eq!(
        space.thread().as_str(),
        "urn:iki:space:swappable:identity:one"
    );
    assert_eq!(space.status().swaps, 0);
    assert_eq!(space.status().swapped_at, None);
    let kernel = Kernel::new(space.clone());
    let cap = Capability::root();
    assert_eq!(
        block_on(kernel.issue(source("urn:t:old"), &cap))
            .unwrap()
            .bytes,
        b"old"
    );
    assert!(kernel.is_cached(&source("urn:t:old"), &cap));
    let old = space.swap(&kernel, doors("new"));
    assert_eq!(old.id().unwrap().as_str(), "urn:t:inner");
    assert!(!kernel.is_cached(&source("urn:t:old"), &cap));
    assert_eq!(
        space.id().unwrap().as_str(),
        "urn:iki:space:swappable:identity:one"
    );
    assert!(std::panic::catch_unwind(|| Swappable::new("bad name")).is_err());
}

#[test]
fn observer_runs_after_the_cache_and_catalog_are_refreshed() {
    let space = Arc::new(Swappable::new("order").with_initial(doors("old")));
    let kernel = Arc::new(Kernel::with_meta_renderer(space.clone(), Arc::new(Dbg)));
    let cap = Capability::root();
    block_on(kernel.issue(source("urn:t:old"), &cap)).unwrap();
    block_on(kernel.issue(source("urn:kernel:catalog"), &cap)).unwrap();
    let observed = Arc::new(Mutex::new(None));
    let captured = observed.clone();
    let weak = Arc::downgrade(&kernel);
    kernel.set_swap_observer(Arc::new(move |_| {
        let kernel = weak.upgrade().unwrap();
        let cap = Capability::root();
        let old_cached = kernel.is_cached(&source("urn:t:old"), &cap);
        let catalog = String::from_utf8(
            block_on(kernel.issue(source("urn:kernel:catalog"), &cap))
                .unwrap()
                .bytes,
        )
        .unwrap();
        *captured.lock().unwrap() = Some((old_cached, catalog));
    }));
    space.swap(&kernel, doors("new"));
    let observed = observed.lock().unwrap();
    let (old_cached, catalog) = observed.as_ref().unwrap();
    assert!(!old_cached);
    assert!(catalog.contains("id: \"new\""));
    assert!(!catalog.contains("id: \"old\""));
}

#[test]
fn one_kernel_observes_every_space_it_receives_swaps_from() {
    let first = Arc::new(Swappable::new("first"));
    let second = Arc::new(Swappable::new("second"));
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![first.clone(), second.clone()])));
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = events.clone();
    kernel.set_swap_observer(Arc::new(move |event| captured.lock().unwrap().push(event)));
    first.swap(&kernel, doors("old"));
    second.swap(&kernel, doors("new"));
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[0].status.space.as_str(),
        "urn:iki:space:swappable:first"
    );
    assert_eq!(
        events[1].status.space.as_str(),
        "urn:iki:space:swappable:second"
    );
    assert_eq!(events[0].status.swaps, 1);
    assert_eq!(events[1].status.swaps, 1);
}
