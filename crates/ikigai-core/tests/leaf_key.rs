//! **The leaf key** (ledger #4844, `Kernel::with_leaf_key`,
//! `docs/design/leaf-cache-across-arrangements.md`): a `Source` answer whose run issued no
//! sub-request is keyed by its endpoint instance instead of the chain, behind a switch
//! that is off by default. Leafness is the REQUEST's, observed on the run, never declared.
//!
//! The falsifiers the design names, each written against the switch:
//!
//! - the pinned-clock endpoint under two pinned corridors and a live scope: never shared;
//! - capability-specific answers: never shared;
//! - a write to the leaf's own resource cuts it and its readers;
//! - a rebinding to a different endpoint never reaches the old value;
//! - a reload gets a new identity;
//! - a cut or a reload racing a computation never publishes stale data;
//! - composites are still cut on a route change while the leaf value survives.
//!
//! And the two the per-request rule adds: an endpoint is a leaf for the argument that issued
//! no sub-request and a composite for the one that did; and the same request identity
//! resolving to different endpoints in two scopes never crosses. The review of PR 433
//! added four: reading the grant is chain context; an instance built per resolution, or
//! per request, is never worse off than with the switch off; one request counts once;
//! a session's leaf is the session's. Plus the switch's two promises: on, one instance
//! reached from several chains is computed once from its second sighting; off, nothing of
//! it is visible.
//!
//! ⚠ A first sighting takes the chain's key, as with the switch off (`LeafIdentities::seen`):
//! most tests below call [`first_sight`] first, so what they count is the leaf key's.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use futures::executor::block_on;
use ikigai_core::{
    ActionSpec, ArgRef, AsyncFnEndpoint, CacheCounts, Capability, Clock, Description, Endpoint,
    EndpointSpace, Exact, FixedClock, FnEndpoint, Invocation, Iri, Kernel, OriginValidator,
    Provenance, ReprType, Representation, Request, Resolution, Scope, Space, Threaded, Time,
    TraceEvent, Tracer, UriTemplate, Verb, LEAF_NOTE,
};

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn text(body: impl Into<Vec<u8>>) -> Representation {
    Representation::new(ReprType::new("text/plain"), body.into())
}

fn source(target: &str) -> Request {
    Request::new(Verb::Source, iri(target))
}

fn read(kernel: &Kernel, target: &str) -> String {
    let answer = block_on(kernel.issue(source(target), &Capability::root())).unwrap();
    String::from_utf8(answer.bytes).unwrap()
}

fn read_in(kernel: &Kernel, target: &str, scope: Scope) -> String {
    let answer = block_on(kernel.issue_in(source(target), &Capability::root(), scope)).unwrap();
    String::from_utf8(answer.bytes).unwrap()
}

fn readout(kernel: &Kernel, name: &str, args: &[(&str, &str)]) -> String {
    let mut request = source(&format!("urn:kernel:{name}"));
    for (key, value) in args {
        request = request.with_arg(*key, ArgRef::Inline(value.as_bytes().to_vec()));
    }
    String::from_utf8(
        block_on(kernel.issue(request, &Capability::root()))
            .unwrap()
            .bytes,
    )
    .unwrap()
}

/// A named corridor that binds nothing: it changes the chain, and so the chain's key,
/// and nothing a request resolves to.
fn elsewhere(name: &str) -> Scope {
    Scope::empty().with_named(iri(name), Arc::new(EndpointSpace::new()))
}

/// The first sighting of whatever `target` resolves to in the root, read in a corridor of
/// its own: it registers the instance and stores under that corridor's chain key, so the
/// test's own reads see a RETURNING instance, the one the leaf key is for.
fn first_sight(kernel: &Kernel, target: &str) {
    read_in(kernel, target, elsewhere("urn:ctx:first-sight"));
}

/// Every lookup the cache counted: one per request that looked.
fn looked(counts: &CacheCounts) -> u64 {
    counts.hits
        + counts.leaf_hits
        + counts.miss_never
        + counts.miss_expired
        + counts.miss_cut
        + counts.miss_evicted
        + counts.miss_unusable
}

/// A cacheable leaf counting its runs, answering `body`.
fn counted(name: &str, body: &'static str, runs: &Arc<AtomicUsize>) -> FnEndpoint {
    let runs = Arc::clone(runs);
    FnEndpoint::new(name, move |_| {
        runs.fetch_add(1, Ordering::SeqCst);
        Ok(text(body).cacheable())
    })
}

/// A composite over `urn:leaf` counting its runs: what a reader of a leaf looks like.
fn reader(runs: &Arc<AtomicUsize>) -> AsyncFnEndpoint {
    let runs = Arc::clone(runs);
    AsyncFnEndpoint::new("reader", move |inv| {
        runs.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let leaf = inv.source(&iri("urn:leaf")).await?;
            Ok(text(format!("read {}", String::from_utf8_lossy(&leaf.bytes))).cacheable())
        })
    })
}

struct Collect(Mutex<Vec<TraceEvent>>);

impl Tracer for Collect {
    fn record(&self, event: TraceEvent) {
        self.0.lock().unwrap().push(event);
    }
}

// ---------------------------------------------------------------------------------------
// The switch.

#[test]
fn on_one_instance_reached_from_several_chains_is_computed_once_from_its_second_sighting() {
    let runs = Arc::new(AtomicUsize::new(0));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:leaf"), counted("leaf", "v", &runs)),
    ))
    .with_leaf_key(true);

    // The first sighting is chain-keyed, as off.
    first_sight(&kernel, "urn:leaf");
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(kernel.cache_counts().leaf_stores, 0);

    assert_eq!(read(&kernel, "urn:leaf"), "v");
    assert_eq!(read_in(&kernel, "urn:leaf", elsewhere("urn:ctx:a")), "v");
    assert_eq!(read_in(&kernel, "urn:leaf", elsewhere("urn:ctx:b")), "v");
    assert_eq!(
        runs.load(Ordering::SeqCst),
        2,
        "three chains, one computation"
    );
    let counts = kernel.cache_counts();
    assert_eq!((counts.leaf_stores, counts.leaf_hits), (1, 2));
    assert_eq!(
        kernel.cache_len(),
        2,
        "the first sighting's entry and one leaf entry, not one per chain"
    );
}

#[test]
fn off_nothing_of_it_is_visible() {
    // The same workload on a default kernel and on one with the switch set off: every
    // answer, count, readout and trace note is the same, and none of the leaf key shows.
    let run = |explicit_off: bool| {
        let runs = Arc::new(AtomicUsize::new(0));
        let tracer = Arc::new(Collect(Mutex::new(Vec::new())));
        let mut kernel = Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:leaf"), counted("leaf", "v", &runs)),
        ))
        .with_clock(Arc::new(FixedClock::at(5)));
        if explicit_off {
            kernel = kernel.with_leaf_key(false);
        }
        kernel.set_tracer(Arc::clone(&tracer) as Arc<dyn Tracer>);
        let answers = [
            read(&kernel, "urn:leaf"),
            read(&kernel, "urn:leaf"),
            read_in(&kernel, "urn:leaf", elsewhere("urn:ctx:a")),
        ];
        let notes: Vec<Vec<(String, String)>> = tracer
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|event| event.notes.clone())
            .collect();
        (
            answers,
            runs.load(Ordering::SeqCst),
            kernel.cache_counts(),
            kernel.cache_len(),
            readout(&kernel, "cache", &[]),
            readout(&kernel, "cache", &[("as", "text/turtle")]),
            notes,
        )
    };
    let off = run(true);
    assert_eq!(off, run(false));
    // Off, the chain partitions as it always did: two chains, two computations.
    assert_eq!(off.1, 2);
    assert_eq!((off.2.leaf_hits, off.2.leaf_stores), (0, 0));
    assert!(!off.4.contains("  leaf  hits"), "{}", off.4);
    assert!(!off.4.contains("leaf leaf #"), "{}", off.4);
    assert!(!off.5.contains("ik:leaf"), "{}", off.5);
    assert!(!off.6.iter().flatten().any(|(key, _)| key == LEAF_NOTE));
}

// ---------------------------------------------------------------------------------------
// Falsifiers.

/// The pinned-clock endpoint of `Invocation::clock_pinned`'s doctest: it issues nothing.
fn stamp(runs: &Arc<AtomicUsize>) -> FnEndpoint {
    let runs = Arc::clone(runs);
    FnEndpoint::new("stamp", move |inv| {
        runs.fetch_add(1, Ordering::SeqCst);
        let text = |t: u64| text(t.to_string());
        Ok(match inv.pinned_now() {
            Some(then) if inv.clock_pinned() => text(then.as_millis()).cacheable(),
            _ => text(inv.now().map_or(0, |t| t.as_millis())),
        })
    })
}

fn as_of(name: &str, at: u64) -> Scope {
    Scope::empty().with_named_at(
        iri(name),
        Arc::new(EndpointSpace::new()),
        Arc::new(FixedClock::at(at)),
    )
}

#[test]
fn a_pinned_answer_is_never_shared_across_corridors_or_with_the_live_scope() {
    let runs = Arc::new(AtomicUsize::new(0));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:stamp"), stamp(&runs)),
    ))
    .with_clock(Arc::new(FixedClock::at(2_000)))
    .with_leaf_key(true);
    // Live there: computed, never stored.
    first_sight(&kernel, "urn:stamp");
    runs.store(0, Ordering::SeqCst);

    assert_eq!(
        read_in(&kernel, "urn:stamp", as_of("urn:ctx:time:then", 1_000)),
        "1000"
    );
    assert_eq!(
        read_in(&kernel, "urn:stamp", as_of("urn:ctx:time:then", 3_000)),
        "3000"
    );
    // Another corridor at the same instant: the same text, but never the same entry.
    assert_eq!(
        read_in(&kernel, "urn:stamp", as_of("urn:ctx:time:other", 1_000)),
        "1000"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 3);
    // The live scope never sees a pinned answer, and is never stored.
    assert_eq!(read(&kernel, "urn:stamp"), "2000");
    assert_eq!(read(&kernel, "urn:stamp"), "2000");
    assert_eq!(runs.load(Ordering::SeqCst), 5);
    // The same corridor again shares, wherever else the chain differs: the innermost
    // temporal corridor is the one part of the chain the key keeps.
    let wider = as_of("urn:ctx:time:then", 1_000)
        .with_named(iri("urn:ctx:unrelated"), Arc::new(EndpointSpace::new()));
    assert_eq!(read_in(&kernel, "urn:stamp", wider), "1000");
    assert_eq!(
        runs.load(Ordering::SeqCst),
        5,
        "same corridor, same instant: a leaf hit"
    );
    // An inner corridor replaces the outer one's clock, and so the key.
    let inner = as_of("urn:ctx:time:then", 1_000).with_named_at(
        iri("urn:ctx:time:inner"),
        Arc::new(EndpointSpace::new()),
        Arc::new(FixedClock::at(1_000)),
    );
    assert_eq!(read_in(&kernel, "urn:stamp", inner), "1000");
    assert_eq!(runs.load(Ordering::SeqCst), 6);
}

#[test]
fn a_capability_specific_answer_is_never_shared() {
    let runs = Arc::new(AtomicUsize::new(0));
    let counted_runs = Arc::clone(&runs);
    let whoami = FnEndpoint::new("whoami", move |inv| {
        counted_runs.fetch_add(1, Ordering::SeqCst);
        let scopes = inv
            .capability
            .scopes()
            .map(|s| s.iter().cloned().collect::<Vec<_>>().join(","))
            .unwrap_or_else(|| "root".to_string());
        Ok(text(scopes).cacheable())
    });
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:whoami"), whoami),
    ))
    .with_leaf_key(true);
    let ask = |cap: &Capability| {
        String::from_utf8(
            block_on(kernel.issue(source("urn:whoami"), cap))
                .unwrap()
                .bytes,
        )
        .unwrap()
    };
    let a = Capability::scoped(["urn:cap:test:a"]);
    let b = Capability::scoped(["urn:cap:test:b"]);
    first_sight(&kernel, "urn:whoami");
    runs.store(0, Ordering::SeqCst);
    assert_eq!(ask(&a), "urn:cap:test:a");
    assert_eq!(ask(&b), "urn:cap:test:b");
    assert_eq!(ask(&Capability::root()), "root");
    assert_eq!(ask(&a), "urn:cap:test:a");
    assert_eq!(runs.load(Ordering::SeqCst), 3);
}

/// `urn:leaf` both reads (issuing nothing) and writes (a sink that sets the value).
fn writable_leaf(value: &Arc<Mutex<String>>, runs: &Arc<AtomicUsize>) -> FnEndpoint {
    let (value, runs) = (Arc::clone(value), Arc::clone(runs));
    FnEndpoint::new("cell", move |inv| match inv.request.verb {
        Verb::Sink => {
            let ArgRef::Inline(bytes) = inv.request.args.get("content").unwrap() else {
                panic!("content inline")
            };
            *value.lock().unwrap() = String::from_utf8(bytes.clone()).unwrap();
            Ok(text(""))
        }
        _ => {
            runs.fetch_add(1, Ordering::SeqCst);
            Ok(text(value.lock().unwrap().clone()).cacheable())
        }
    })
    .with_description(
        Description::new("cell")
            .action(ActionSpec::new(Verb::Source))
            .action(ActionSpec::new(Verb::Sink)),
    )
}

#[test]
fn a_write_to_the_leaf_cuts_it_and_its_readers() {
    let value = Arc::new(Mutex::new("one".to_string()));
    let (leaf_runs, reader_runs) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:leaf"), writable_leaf(&value, &leaf_runs))
            .bind(Exact::new("urn:reader"), reader(&reader_runs)),
    ))
    .with_leaf_key(true);
    first_sight(&kernel, "urn:leaf");
    leaf_runs.store(0, Ordering::SeqCst);

    assert_eq!(read(&kernel, "urn:reader"), "read one");
    assert_eq!(
        read_in(&kernel, "urn:reader", elsewhere("urn:ctx:a")),
        "read one"
    );
    assert_eq!(leaf_runs.load(Ordering::SeqCst), 1);
    assert_eq!(reader_runs.load(Ordering::SeqCst), 2);

    let write = Request::new(Verb::Sink, iri("urn:leaf"))
        .with_arg("content", ArgRef::Inline(b"two".to_vec()));
    block_on(kernel.issue(write, &Capability::root())).unwrap();

    assert_eq!(read(&kernel, "urn:reader"), "read two");
    assert_eq!(
        read_in(&kernel, "urn:reader", elsewhere("urn:ctx:a")),
        "read two"
    );
    assert_eq!(read(&kernel, "urn:leaf"), "two");
    assert_eq!(
        leaf_runs.load(Ordering::SeqCst),
        2,
        "the write cut the leaf once"
    );
    assert_eq!(reader_runs.load(Ordering::SeqCst), 4, "and both readers");
}

/// A space whose bindings a test swaps, behind a `Threaded` that hangs every answer from
/// `urn:route` (the `Threaded` doctest's shape).
#[derive(Default)]
struct Mount(Mutex<EndpointSpace>);

impl Space for Mount {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        self.0.lock().unwrap().resolve(request, scope)
    }
}

const ROUTE: &str = "urn:route";

#[test]
fn a_rebinding_to_another_endpoint_never_reaches_the_old_value() {
    let (a_runs, b_runs) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let mount = Arc::new(Mount::default());
    *mount.0.lock().unwrap() =
        EndpointSpace::new().bind(Exact::new("urn:leaf"), counted("leaf", "old", &a_runs));
    let kernel = Kernel::new(Arc::new(Threaded::new(mount.clone(), ROUTE))).with_leaf_key(true);
    first_sight(&kernel, "urn:leaf");
    a_runs.store(0, Ordering::SeqCst);

    assert_eq!(read(&kernel, "urn:leaf"), "old");
    assert_eq!(read(&kernel, "urn:leaf"), "old");
    assert_eq!(a_runs.load(Ordering::SeqCst), 1);

    *mount.0.lock().unwrap() =
        EndpointSpace::new().bind(Exact::new("urn:leaf"), counted("leaf", "new", &b_runs));
    kernel.cut(ROUTE);
    first_sight(&kernel, "urn:leaf");
    b_runs.store(0, Ordering::SeqCst);
    assert_eq!(read(&kernel, "urn:leaf"), "new");
    assert_eq!(read_in(&kernel, "urn:leaf", elsewhere("urn:ctx:a")), "new");
    assert_eq!(b_runs.load(Ordering::SeqCst), 1);

    // Even uncut, the old instance's LEAF entry is never what the new one's key names: the
    // identity is the instance, so a host that forgot the cut still reads the new value
    // here, where the old value sits under the leaf key. (Under a chain's key, a first
    // sighting's or one the switch never touched, a forgotten cut serves the old value,
    // as it does with the switch off.)
    let c_runs = Arc::new(AtomicUsize::new(0));
    *mount.0.lock().unwrap() =
        EndpointSpace::new().bind(Exact::new("urn:leaf"), counted("leaf", "newer", &c_runs));
    assert_eq!(read(&kernel, "urn:leaf"), "newer");
    assert_eq!(a_runs.load(Ordering::SeqCst), 1);
}

#[test]
fn a_reload_gets_a_new_identity() {
    let value = Arc::new(Mutex::new("v1".to_string()));
    let runs = Arc::new(AtomicUsize::new(0));
    let leaf: Arc<dyn Endpoint> = Arc::new(writable_leaf(&value, &runs));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind_arc(Exact::new("urn:leaf"), Arc::clone(&leaf)),
    ))
    .with_leaf_key(true);
    first_sight(&kernel, "urn:leaf");
    runs.store(0, Ordering::SeqCst);

    assert_eq!(read(&kernel, "urn:leaf"), "v1");
    let before = readout(&kernel, "cache", &[]);
    assert!(before.contains("leaf cell #"), "{before}");
    // The instance changed in place, without a write through the kernel.
    *value.lock().unwrap() = "v2".to_string();
    assert_eq!(
        read(&kernel, "urn:leaf"),
        "v1",
        "nothing said it changed yet"
    );
    kernel.endpoint_reloaded(&leaf);
    assert_eq!(read(&kernel, "urn:leaf"), "v2");
    assert_eq!(read(&kernel, "urn:leaf"), "v2");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    let after = readout(&kernel, "cache", &[]);
    assert!(after.contains(".1\n"), "the generation rotated: {after}");
}

// A reload reaches every answer the instance computed, whatever key stored it (ledger #4844,
// third review): the first sighting's chain entry, and a composite over the instance.
#[test]
fn a_reload_after_first_sighting_in_the_same_scope_is_seen() {
    let value = Arc::new(Mutex::new("v1".to_string()));
    let runs = Arc::new(AtomicUsize::new(0));
    let leaf: Arc<dyn Endpoint> = Arc::new(writable_leaf(&value, &runs));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind_arc(Exact::new("urn:leaf"), Arc::clone(&leaf)),
    ))
    .with_leaf_key(true);
    assert_eq!(read(&kernel, "urn:leaf"), "v1"); // the first sighting: the root's chain key
    assert_eq!(read_in(&kernel, "urn:leaf", elsewhere("urn:ctx:x")), "v1"); // a leaf entry
    *value.lock().unwrap() = "v2".to_string();
    kernel.endpoint_reloaded(&leaf);
    assert_eq!(
        read(&kernel, "urn:leaf"),
        "v2",
        "the first sighting's chain entry survived the reload"
    );
    assert_eq!(read_in(&kernel, "urn:leaf", elsewhere("urn:ctx:x")), "v2");
}

#[test]
fn a_reload_reaches_a_composite_over_the_instance() {
    let value = Arc::new(Mutex::new("v1".to_string()));
    let (leaf_runs, reader_runs) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let leaf: Arc<dyn Endpoint> = Arc::new(writable_leaf(&value, &leaf_runs));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind_arc(Exact::new("urn:leaf"), Arc::clone(&leaf))
            .bind(Exact::new("urn:reader"), reader(&reader_runs)),
    ))
    .with_leaf_key(true);
    first_sight(&kernel, "urn:leaf");
    assert_eq!(read(&kernel, "urn:reader"), "read v1");
    assert_eq!(read(&kernel, "urn:reader"), "read v1");
    assert_eq!(reader_runs.load(Ordering::SeqCst), 1);
    *value.lock().unwrap() = "v2".to_string();
    kernel.endpoint_reloaded(&leaf);
    assert_eq!(
        read(&kernel, "urn:reader"),
        "read v2",
        "the composite hung from the instance"
    );
    assert_eq!(reader_runs.load(Ordering::SeqCst), 2);
}

// Off, a reload does nothing, and nothing names an instance: a host cuts a thread as today.
#[test]
fn off_a_reload_does_nothing_and_no_answer_hangs_from_an_instance() {
    let value = Arc::new(Mutex::new("v1".to_string()));
    let runs = Arc::new(AtomicUsize::new(0));
    let leaf: Arc<dyn Endpoint> = Arc::new(writable_leaf(&value, &runs));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind_arc(Exact::new("urn:leaf"), Arc::clone(&leaf)),
    ));
    for _ in 0..2 {
        let answer = block_on(kernel.issue(source("urn:leaf"), &Capability::root())).unwrap();
        assert!(
            !answer
                .threads()
                .iter()
                .any(|thread| thread.as_str().starts_with("urn:ikigai:leaf:")),
            "{:?}",
            answer.threads()
        );
    }
    *value.lock().unwrap() = "v2".to_string();
    kernel.endpoint_reloaded(&leaf);
    assert_eq!(
        read(&kernel, "urn:leaf"),
        "v1",
        "off, a reload is not a cut"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn an_endpoint_is_a_leaf_only_for_the_argument_that_issued_nothing() {
    // `urn:branch:{arg}` answers `plain` by itself, and `composite` by reading
    // `urn:other`: one endpoint instance, a leaf for one argument and not for the other.
    let runs = Arc::new(AtomicUsize::new(0));
    let counted_runs = Arc::clone(&runs);
    let branch = AsyncFnEndpoint::new("branch", move |inv| {
        counted_runs.fetch_add(1, Ordering::SeqCst);
        let arg = inv.bindings.get("arg").unwrap().to_string();
        Box::pin(async move {
            if arg == "composite" {
                let other = inv.source(&iri("urn:other")).await?;
                Ok(text(other.bytes).cacheable())
            } else {
                Ok(text(arg).cacheable())
            }
        })
    });
    let tracer = Arc::new(Collect(Mutex::new(Vec::new())));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(UriTemplate::parse("urn:branch:{arg}").unwrap(), branch)
            .bind(
                Exact::new("urn:other"),
                FnEndpoint::new("other", |_| Ok(text("x").cacheable())),
            ),
    ))
    .with_leaf_key(true);
    first_sight(&kernel, "urn:branch:plain");
    first_sight(&kernel, "urn:other");
    runs.store(0, Ordering::SeqCst);
    kernel.set_tracer(Arc::clone(&tracer) as Arc<dyn Tracer>);

    for scope in [
        Scope::empty(),
        elsewhere("urn:ctx:a"),
        elsewhere("urn:ctx:b"),
    ] {
        assert_eq!(read_in(&kernel, "urn:branch:plain", scope.clone()), "plain");
        assert_eq!(read_in(&kernel, "urn:branch:composite", scope), "x");
    }
    // `plain` once, shared by three chains; `composite` once per chain.
    assert_eq!(runs.load(Ordering::SeqCst), 4);
    // Two leaf entries, `plain` and `urn:other` (which the composites read): each stored
    // once and hit twice.
    let counts = kernel.cache_counts();
    assert_eq!((counts.leaf_stores, counts.leaf_hits), (2, 4));
    // Each chain's `composite` hangs from its own entry; a second round is all hits.
    for scope in [
        Scope::empty(),
        elsewhere("urn:ctx:a"),
        elsewhere("urn:ctx:b"),
    ] {
        read_in(&kernel, "urn:branch:composite", scope);
    }
    assert_eq!(runs.load(Ordering::SeqCst), 4);
    // Only the leaf run is noted as one.
    let events = tracer.0.lock().unwrap();
    let leafy = |target: &str| {
        events
            .iter()
            .filter(|event| event.target == target)
            .any(|event| event.notes.iter().any(|(key, _)| key == LEAF_NOTE))
    };
    assert!(leafy("urn:branch:plain"));
    assert!(!leafy("urn:branch:composite"));
}

#[test]
fn one_request_resolving_to_two_endpoints_in_two_scopes_never_crosses() {
    // The root binds `urn:x` to one endpoint, a corridor binds it to another: the same
    // request identity, two instances, two leaf entries, never one served for the other.
    let (root_runs, corridor_runs) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:x"), counted("x", "root", &root_runs)),
    ))
    .with_leaf_key(true);
    let corridor = Scope::empty().with_named(
        iri("urn:ctx:override"),
        Arc::new(EndpointSpace::new().bind(
            Exact::new("urn:x"),
            counted("x", "corridor", &corridor_runs),
        )),
    );
    first_sight(&kernel, "urn:x");
    read_in(
        &kernel,
        "urn:x",
        corridor.clone().stack(&elsewhere("urn:ctx:first-sight")),
    );
    root_runs.store(0, Ordering::SeqCst);
    corridor_runs.store(0, Ordering::SeqCst);
    for _ in 0..2 {
        assert_eq!(read(&kernel, "urn:x"), "root");
        assert_eq!(read_in(&kernel, "urn:x", corridor.clone()), "corridor");
        // A chain that does not bind it reaches the root's instance, and shares with it.
        assert_eq!(read_in(&kernel, "urn:x", elsewhere("urn:ctx:a")), "root");
    }
    assert_eq!(root_runs.load(Ordering::SeqCst), 1);
    assert_eq!(corridor_runs.load(Ordering::SeqCst), 1);
    assert_eq!(kernel.cache_counts().leaf_stores, 2);
}

#[test]
fn a_cut_racing_the_computation_never_publishes_stale_data() {
    // The leaf's value changes WHILE it computes, and the change is cut then: the answer
    // it hands back is stale on arrival, so it is not stored, and the next read recomputes.
    let value = Arc::new(Mutex::new("old".to_string()));
    let runs = Arc::new(AtomicUsize::new(0));
    let kernel_cell: Arc<OnceLock<std::sync::Weak<Kernel>>> = Arc::new(OnceLock::new());
    let (v, r, k) = (
        Arc::clone(&value),
        Arc::clone(&runs),
        Arc::clone(&kernel_cell),
    );
    let racing = FnEndpoint::new("racing", move |_| {
        let n = r.fetch_add(1, Ordering::SeqCst);
        let seen = v.lock().unwrap().clone();
        // The first run is the first sighting's; the race is on the second.
        if n == 1 {
            *v.lock().unwrap() = "new".to_string();
            if let Some(kernel) = k.get().and_then(std::sync::Weak::upgrade) {
                kernel.cut("urn:leaf");
            }
        }
        Ok(text(seen).cacheable())
    });
    let kernel = Arc::new(
        Kernel::new(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:leaf"), racing),
        ))
        .with_leaf_key(true),
    );
    kernel_cell.set(Arc::downgrade(&kernel)).ok().unwrap();
    first_sight(&kernel, "urn:leaf");

    assert_eq!(
        read(&kernel, "urn:leaf"),
        "old",
        "the racing read answers what it saw"
    );
    assert_eq!(kernel.cache_counts().leaf_stores, 0, "and is not stored");
    assert_eq!(read(&kernel, "urn:leaf"), "new");
    assert_eq!(read(&kernel, "urn:leaf"), "new");
    assert_eq!(runs.load(Ordering::SeqCst), 3);
}

/// The kernel and the instance a test endpoint reloads itself through.
type Reloader = (std::sync::Weak<Kernel>, Arc<dyn Endpoint>);

#[test]
fn a_reload_racing_the_computation_is_not_stored() {
    let runs = Arc::new(AtomicUsize::new(0));
    let me: Arc<OnceLock<Reloader>> = Arc::new(OnceLock::new());
    let (r, m) = (Arc::clone(&runs), Arc::clone(&me));
    let reloading: Arc<dyn Endpoint> = Arc::new(FnEndpoint::new("reloading", move |_| {
        // The first run is the first sighting's; the reload races the second.
        if r.fetch_add(1, Ordering::SeqCst) == 1 {
            let (kernel, endpoint) = m.get().unwrap();
            kernel.upgrade().unwrap().endpoint_reloaded(endpoint);
        }
        Ok(text("v").cacheable())
    }));
    let kernel = Arc::new(
        Kernel::new(Arc::new(
            EndpointSpace::new().bind_arc(Exact::new("urn:leaf"), Arc::clone(&reloading)),
        ))
        .with_leaf_key(true),
    );
    me.set((Arc::downgrade(&kernel), reloading)).ok().unwrap();
    first_sight(&kernel, "urn:leaf");

    read(&kernel, "urn:leaf");
    assert_eq!(kernel.cache_counts().leaf_stores, 0);
    read(&kernel, "urn:leaf");
    read(&kernel, "urn:leaf");
    assert_eq!(runs.load(Ordering::SeqCst), 3);
}

#[test]
fn a_route_cut_recomputes_the_composite_and_keeps_the_leaf() {
    let (leaf_runs, reader_runs) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let mount = Arc::new(Mount::default());
    *mount.0.lock().unwrap() =
        EndpointSpace::new().bind(Exact::new("urn:leaf"), counted("leaf", "v", &leaf_runs));
    let kernel = Kernel::new(Arc::new(ikigai_core::Fallback::new(vec![
        Arc::new(Threaded::new(mount.clone(), ROUTE)),
        Arc::new(EndpointSpace::new().bind(Exact::new("urn:reader"), reader(&reader_runs))),
    ])))
    .with_leaf_key(true);
    first_sight(&kernel, "urn:leaf");
    leaf_runs.store(0, Ordering::SeqCst);

    assert_eq!(read(&kernel, "urn:reader"), "read v");
    assert_eq!(read(&kernel, "urn:reader"), "read v");
    assert_eq!(
        (
            leaf_runs.load(Ordering::SeqCst),
            reader_runs.load(Ordering::SeqCst)
        ),
        (1, 1)
    );

    // The arrangement changed (a swap that kept this door): the route is cut.
    kernel.cut(ROUTE);
    assert_eq!(read(&kernel, "urn:reader"), "read v");
    assert_eq!(
        reader_runs.load(Ordering::SeqCst),
        2,
        "the composite hung from the route"
    );
    assert_eq!(
        leaf_runs.load(Ordering::SeqCst),
        1,
        "the leaf's answer survived it"
    );
    // The delivery still carries the route: a direct read hangs from it too.
    let direct = block_on(kernel.issue(source("urn:leaf"), &Capability::root())).unwrap();
    assert!(direct
        .threads()
        .iter()
        .any(|thread| thread.as_str() == ROUTE));

    // The same workload with the switch off recomputes the leaf too.
    let off_leaf_runs = Arc::new(AtomicUsize::new(0));
    let off_mount = Arc::new(Mount::default());
    *off_mount.0.lock().unwrap() =
        EndpointSpace::new().bind(Exact::new("urn:leaf"), counted("leaf", "v", &off_leaf_runs));
    let off_reader_runs = Arc::new(AtomicUsize::new(0));
    let off = Kernel::new(Arc::new(ikigai_core::Fallback::new(vec![
        Arc::new(Threaded::new(off_mount.clone(), ROUTE)),
        Arc::new(EndpointSpace::new().bind(Exact::new("urn:reader"), reader(&off_reader_runs))),
    ])));
    read(&off, "urn:reader");
    off.cut(ROUTE);
    read(&off, "urn:reader");
    assert_eq!(off_leaf_runs.load(Ordering::SeqCst), 2);
}

// ---------------------------------------------------------------------------------------
// Readouts.

#[test]
fn the_readouts_mark_leaf_entries_and_count_leaf_hits_apart() {
    let runs = Arc::new(AtomicUsize::new(0));
    let tracer = Arc::new(Collect(Mutex::new(Vec::new())));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:leaf"), counted("leaf", "v", &runs))
            .bind(
                Exact::new("urn:reader"),
                reader(&Arc::new(AtomicUsize::new(0))),
            ),
    ))
    .with_leaf_key(true);
    first_sight(&kernel, "urn:leaf");
    kernel.set_tracer(Arc::clone(&tracer) as Arc<dyn Tracer>);

    read(&kernel, "urn:leaf");
    read_in(&kernel, "urn:leaf", elsewhere("urn:ctx:a"));
    // The reader issues a sub-request: chain-keyed, and its sub-request is a leaf hit.
    read(&kernel, "urn:reader");
    read(&kernel, "urn:reader");
    let counts = kernel.cache_counts();
    assert_eq!(
        (counts.hits, counts.leaf_hits, counts.leaf_stores),
        (1, 2, 1)
    );

    let text_face = readout(&kernel, "cache", &[]);
    assert!(
        text_face.contains("  leaf  hits 2, stores 1\n"),
        "{text_face}"
    );
    assert!(text_face.contains("leaf leaf #"), "{text_face}");
    let turtle = readout(&kernel, "cache", &[("as", "text/turtle")]);
    assert!(turtle.contains("ik:leafEndpoint \"leaf\""), "{turtle}");
    assert!(turtle.contains("ik:leafGeneration \"0\""), "{turtle}");
    // An `ik:chain` for the first sighting's entry and the reader's, none for the leaf one.
    assert_eq!(turtle.matches("ik:chain <").count(), 2, "{turtle}");

    let events = tracer.0.lock().unwrap();
    let leaf_hit = events
        .iter()
        .find(|event| event.target == "urn:leaf" && event.cache_hit)
        .expect("a leaf hit event");
    assert!(
        leaf_hit
            .notes
            .iter()
            .any(|(key, value)| key == LEAF_NOTE && value.starts_with("leaf #")),
        "{:?}",
        leaf_hit.notes
    );
    let reader_hit = events
        .iter()
        .find(|event| event.target == "urn:reader" && event.cache_hit)
        .expect("a chain-keyed hit event");
    assert!(!reader_hit.notes.iter().any(|(key, _)| key == LEAF_NOTE));
}

#[test]
fn ineligible_requests_take_the_chain_key() {
    // A `Meta` or a reference-carrying request never takes the leaf key.
    let runs = Arc::new(AtomicUsize::new(0));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:leaf"), counted("leaf", "v", &runs))
            .bind(
                Exact::new("urn:ref"),
                FnEndpoint::new("ref", |_| Ok(text("r").cacheable())),
            ),
    ))
    .with_leaf_key(true);
    let with_ref = source("urn:leaf").with_arg("in", ArgRef::Reference(iri("urn:ref")));
    block_on(kernel.issue(with_ref.clone(), &Capability::root())).unwrap();
    block_on(kernel.issue_in(with_ref, &Capability::root(), elsewhere("urn:ctx:a"))).unwrap();
    assert_eq!(
        runs.load(Ordering::SeqCst),
        2,
        "a reference keeps the chain's key"
    );
    assert_eq!(kernel.cache_counts().leaf_stores, 0);
    // Meta is answered by the kernel (here, refused: no renderer), never a leaf.
    let _ = block_on(kernel.issue(
        Request::new(Verb::Meta, iri("urn:leaf")),
        &Capability::root(),
    ));
    assert_eq!(kernel.cache_counts().leaf_stores, 0);
}

#[test]
fn a_missed_route_is_attached_to_each_delivery_not_stored() {
    // The leaf is found past a threaded space that MISSED it: that space's thread is a
    // route dependency (a swap there could shadow the leaf), so the composite hangs from
    // it while the leaf's own entry does not.
    let (leaf_runs, reader_runs) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let kernel = Kernel::new(Arc::new(ikigai_core::Fallback::new(vec![
        Arc::new(Threaded::new(Arc::new(Mount::default()), "urn:missed")),
        Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:leaf"), counted("leaf", "v", &leaf_runs))
                .bind(Exact::new("urn:reader"), reader(&reader_runs)),
        ),
    ])))
    .with_leaf_key(true);
    first_sight(&kernel, "urn:leaf");
    leaf_runs.store(0, Ordering::SeqCst);

    assert_eq!(read(&kernel, "urn:reader"), "read v");
    let direct = block_on(kernel.issue(source("urn:leaf"), &Capability::root())).unwrap();
    assert!(direct
        .threads()
        .iter()
        .any(|thread| thread.as_str() == "urn:missed"));
    kernel.cut("urn:missed");
    assert_eq!(read(&kernel, "urn:reader"), "read v");
    assert_eq!(
        reader_runs.load(Ordering::SeqCst),
        2,
        "the composite hung from the miss"
    );
    assert_eq!(
        leaf_runs.load(Ordering::SeqCst),
        1,
        "the leaf's answer did not"
    );
}

/// An endpoint that issues nothing and answers a replayable stream: not a leaf answer.
struct Streaming(Arc<AtomicUsize>);

struct Held(ikigai_core::Bytes);

impl ikigai_core::Replay for Held {
    fn open(&self) -> ikigai_core::ByteStream {
        Box::pin(futures::stream::iter([Ok(self.0.clone())]))
    }

    // A known length, so the cache policy admits it.
    fn len_hint(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }
}

#[async_trait::async_trait]
impl Endpoint for Streaming {
    async fn invoke(
        &self,
        inv: &ikigai_core::Invocation<'_>,
    ) -> ikigai_core::Result<Representation> {
        let _ = inv;
        unreachable!("the kernel asks for the body face")
    }

    async fn invoke_body(
        &self,
        _inv: &ikigai_core::Invocation<'_>,
    ) -> ikigai_core::Result<Representation<ikigai_core::Body>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let held = Held(ikigai_core::Bytes::from_static(b"s"));
        Ok(
            Representation::from_body(ReprType::new("text/plain"), ikigai_core::Body::replay(held))
                .cacheable(),
        )
    }

    fn name(&self) -> &str {
        "streaming"
    }

    fn describe(&self) -> Description {
        Description::new("streaming")
    }
}

#[test]
fn a_stream_takes_the_chain_key() {
    let runs = Arc::new(AtomicUsize::new(0));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:stream"), Streaming(Arc::clone(&runs))),
    ))
    .with_leaf_key(true);
    assert_eq!(read(&kernel, "urn:stream"), "s");
    assert_eq!(read(&kernel, "urn:stream"), "s");
    assert_eq!(read_in(&kernel, "urn:stream", elsewhere("urn:ctx:a")), "s");
    assert_eq!(
        runs.load(Ordering::SeqCst),
        2,
        "stored per chain, as with the switch off"
    );
    let counts = kernel.cache_counts();
    assert_eq!(
        (counts.leaf_stores, counts.leaf_hits, counts.hits),
        (0, 0, 1)
    );
}

// ---------------------------------------------------------------------------------------
// From the review of PR 433.

/// A who-am-I endpoint that answers from `Invocation::grant`, bound at the root and, the
/// SAME instance, inside a confinement a parent makes; confined, it has no grant.
fn grant_kernel(on: bool) -> Kernel {
    let who: Arc<dyn Endpoint> = Arc::new(FnEndpoint::new("who", |inv| {
        let said = if inv.grant().is_some() {
            "granted"
        } else {
            "none"
        };
        Ok(text(said).cacheable())
    }));
    let inner = Arc::clone(&who);
    let parent = AsyncFnEndpoint::new("parent", move |inv| {
        let who = Arc::clone(&inner);
        Box::pin(async move {
            let space = Arc::new(EndpointSpace::new().bind_arc(Exact::new("urn:who:x"), who));
            let confined = inv.confine(iri("urn:ctx:confined"), space);
            let got = confined.source(&iri("urn:who:x")).await?;
            // Uncacheable: it re-runs, and so re-asks, on every read.
            Ok(text(got.bytes))
        })
    });
    Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind_arc(Exact::new("urn:who:x"), who)
            .bind(Exact::new("urn:parent"), parent),
    ))
    .with_grants(&Capability::root(), [("urn:who:", ["urn:cap:anything"])])
    .with_leaf_key(on)
}

#[test]
fn a_confined_read_is_never_served_the_roots_grant() {
    for on in [false, true] {
        let kernel = grant_kernel(on);
        first_sight(&kernel, "urn:who:x");
        assert_eq!(read(&kernel, "urn:who:x"), "granted");
        assert_eq!(
            read(&kernel, "urn:parent"),
            "none",
            "switch {on}: a confined read was served the root's grant"
        );
        // The root's answer is still the root's.
        assert_eq!(read(&kernel, "urn:who:x"), "granted");
    }
}

// ---------------------------------------------------------------------------------------
// Context reads, recorded (ledger #4855, docs/design/context-reads.md).

#[test]
fn a_leaf_that_reads_nothing_is_shared_across_corridors_and_live() {
    let runs = Arc::new(AtomicUsize::new(0));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:plain"), counted("plain", "v", &runs)),
    ))
    .with_clock(Arc::new(FixedClock::at(2_000)))
    .with_leaf_key(true);
    first_sight(&kernel, "urn:plain");
    runs.store(0, Ordering::SeqCst);
    assert_eq!(
        read_in(&kernel, "urn:plain", as_of("urn:ctx:time:a", 1_000)),
        "v"
    );
    assert_eq!(
        read_in(&kernel, "urn:plain", as_of("urn:ctx:time:b", 3_000)),
        "v"
    );
    assert_eq!(read(&kernel, "urn:plain"), "v");
    assert_eq!(runs.load(Ordering::SeqCst), 1, "one evaluation");
}

#[test]
fn a_pinned_clock_leaf_is_served_only_under_its_own_corridor() {
    let runs = Arc::new(AtomicUsize::new(0));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:stamp"), stamp(&runs)),
    ))
    .with_clock(Arc::new(FixedClock::at(2_000)))
    .with_leaf_key(true);
    first_sight(&kernel, "urn:stamp");
    runs.store(0, Ordering::SeqCst);
    for _ in 0..2 {
        assert_eq!(
            read_in(&kernel, "urn:stamp", as_of("urn:ctx:time:a", 1_000)),
            "1000"
        );
    }
    assert_eq!(runs.load(Ordering::SeqCst), 1, "served again under A");
    assert_eq!(
        read_in(&kernel, "urn:stamp", as_of("urn:ctx:time:b", 3_000)),
        "3000"
    );
    assert_eq!(
        read_in(&kernel, "urn:stamp", as_of("urn:ctx:time:a", 3_000)),
        "3000"
    );
    assert_eq!(read(&kernel, "urn:stamp"), "2000");
    assert_eq!(
        runs.load(Ordering::SeqCst),
        4,
        "never under B, a moved A, or live"
    );
    // And A still hits.
    assert_eq!(
        read_in(&kernel, "urn:stamp", as_of("urn:ctx:time:a", 1_000)),
        "1000"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 4);
    // Readouts: the marker is a row of its own, the entries say what they vary on.
    let cache = readout(&kernel, "cache", &[]);
    assert!(cache.contains("marker clock"), "{cache}");
    assert!(cache.contains("varies clock"), "{cache}");
    let graph = readout(&kernel, "cache", &[("as", "text/turtle")]);
    assert!(graph.contains("ik:variesOnClock true"), "{graph}");
    assert!(graph.contains("ik:leafMarker true"), "{graph}");
    assert!(
        !graph.contains("ik:variesOnGrant"),
        "it never read its grant: {graph}"
    );
    // The marker's own block names the set it marks.
    let marker = graph
        .split("\n\n")
        .find(|block| block.contains("ik:leafMarker true"))
        .expect("a marker block");
    assert!(marker.contains("ik:variesOnClock true"), "{marker}");
}

/// Reads its corridor through ONE setter only, so each setter of `Temporal` is tested on
/// its own: a missing one would share an answer across corridors that read the clock.
fn one_setter(kernel_runs: &Arc<AtomicUsize>, read: fn(&Invocation<'_>) -> String) -> Kernel {
    let runs = Arc::clone(kernel_runs);
    Kernel::new(Arc::new(EndpointSpace::new().bind(
        Exact::new("urn:clock"),
        FnEndpoint::new("clock", move |inv| {
            runs.fetch_add(1, Ordering::SeqCst);
            Ok(text(read(inv)).cacheable())
        }),
    )))
    .with_clock(Arc::new(FixedClock::at(2_000)))
    .with_leaf_key(true)
}

#[test]
fn a_leaf_that_reads_only_clock_pinned_varies_across_corridors() {
    let runs = Arc::new(AtomicUsize::new(0));
    let kernel = one_setter(&runs, |inv| {
        if inv.clock_pinned() { "pinned" } else { "live" }.to_string()
    });
    first_sight(&kernel, "urn:clock");
    runs.store(0, Ordering::SeqCst);
    for _ in 0..2 {
        assert_eq!(
            read_in(&kernel, "urn:clock", as_of("urn:ctx:time:a", 1_000)),
            "pinned"
        );
    }
    assert_eq!(runs.load(Ordering::SeqCst), 1, "served again under A");
    // Another corridor, same answer text: computed again, never A's entry.
    assert_eq!(
        read_in(&kernel, "urn:clock", as_of("urn:ctx:time:b", 1_000)),
        "pinned"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 2, "never A's entry under B");
    assert_eq!(read(&kernel, "urn:clock"), "live");
    assert_eq!(runs.load(Ordering::SeqCst), 3, "never a pinned entry live");
    let cache = readout(&kernel, "cache", &[]);
    assert!(cache.contains("marker clock"), "{cache}");
}

#[test]
fn a_leaf_that_reads_only_now_in_a_fixed_corridor_varies_across_corridors() {
    let runs = Arc::new(AtomicUsize::new(0));
    let kernel = one_setter(&runs, |inv| {
        inv.now().map_or(0, |t| t.as_millis()).to_string()
    });
    first_sight(&kernel, "urn:clock");
    runs.store(0, Ordering::SeqCst);
    for _ in 0..2 {
        assert_eq!(
            read_in(&kernel, "urn:clock", as_of("urn:ctx:time:a", 1_000)),
            "1000"
        );
    }
    assert_eq!(runs.load(Ordering::SeqCst), 1, "served again under A");
    // The same instant in another corridor, and another instant in A: never A's entry.
    assert_eq!(
        read_in(&kernel, "urn:clock", as_of("urn:ctx:time:b", 1_000)),
        "1000"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 2, "never A's entry under B");
    assert_eq!(
        read_in(&kernel, "urn:clock", as_of("urn:ctx:time:a", 3_000)),
        "3000"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 3, "never A at 1000 at 3000");
    let cache = readout(&kernel, "cache", &[]);
    assert!(cache.contains("marker clock"), "{cache}");
}

/// Reads its grant and counts its runs.
fn grant_reader(runs: &Arc<AtomicUsize>) -> Arc<dyn Endpoint> {
    let runs = Arc::clone(runs);
    Arc::new(FnEndpoint::new("who", move |inv| {
        runs.fetch_add(1, Ordering::SeqCst);
        let said = if inv.grant().is_some() {
            "granted"
        } else {
            "none"
        };
        Ok(text(said).cacheable())
    }))
}

#[test]
fn a_grant_reading_leaf_is_shared_between_equal_grants_and_never_after_a_confinement() {
    let runs = Arc::new(AtomicUsize::new(0));
    let who = grant_reader(&runs);
    let inner = Arc::clone(&who);
    let parent = AsyncFnEndpoint::new("parent", move |inv| {
        let who = Arc::clone(&inner);
        Box::pin(async move {
            let space = Arc::new(EndpointSpace::new().bind_arc(Exact::new("urn:who:x"), who));
            let confined = inv.confine(iri("urn:ctx:confined"), space);
            let got = confined.source(&iri("urn:who:x")).await?;
            Ok(text(got.bytes))
        })
    });
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind_arc(Exact::new("urn:who:x"), who)
            .bind(Exact::new("urn:parent"), parent),
    ))
    .with_grants(&Capability::root(), [("urn:who:", ["urn:cap:anything"])])
    .with_leaf_key(true);
    first_sight(&kernel, "urn:who:x");
    runs.store(0, Ordering::SeqCst);
    // Two chains, one grant: one evaluation, and now a leaf.
    assert_eq!(read(&kernel, "urn:who:x"), "granted");
    assert_eq!(
        read_in(&kernel, "urn:who:x", elsewhere("urn:ctx:other")),
        "granted"
    );
    assert_eq!(
        read_in(&kernel, "urn:who:x", elsewhere("urn:ctx:another")),
        "granted"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert!(kernel.cache_counts().leaf_stores >= 1);
    // A confined read has no grant: never served the root's answer.
    assert_eq!(read(&kernel, "urn:parent"), "none");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    assert_eq!(read(&kernel, "urn:who:x"), "granted");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    // The cache's Turtle face: the entries vary on the grant, and the marker names it.
    let graph = readout(&kernel, "cache", &[("as", "text/turtle")]);
    assert!(graph.contains("ik:variesOnGrant true"), "{graph}");
    assert!(
        !graph.contains("ik:variesOnClock"),
        "it never read the clock: {graph}"
    );
    let marker = graph
        .split("\n\n")
        .find(|block| block.contains("ik:leafMarker true"))
        .expect("a marker block");
    assert!(marker.contains("ik:variesOnGrant true"), "{marker}");
}

#[test]
fn an_endpoint_whose_read_set_changes_is_never_served_another_sets_answer() {
    // Run 1 reads the time, run 2 reads nothing, run 3 reads the grant too; the answer says
    // which run made it and under what.
    let n = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&n);
    let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
        Exact::new("urn:shifty"),
        FnEndpoint::new("shifty", move |inv| {
            let run = counter.fetch_add(1, Ordering::SeqCst) + 1;
            let at = match run {
                1 | 4 => inv.pinned_now().map_or(0, |t| t.as_millis()),
                3 => {
                    let _ = inv.grant();
                    inv.pinned_now().map_or(0, |t| t.as_millis())
                }
                _ => 0,
            };
            Ok(text(format!("run{run}@{at}")).cacheable())
        }),
    )))
    .with_clock(Arc::new(FixedClock::at(2_000)))
    .with_leaf_key(true);
    first_sight(&kernel, "urn:shifty");
    n.store(0, Ordering::SeqCst);
    assert_eq!(
        read_in(&kernel, "urn:shifty", as_of("urn:ctx:time:a", 1_000)),
        "run1@1000"
    );
    // B, set empty this run (the marker holds {clock}): stored for B's values only.
    assert_eq!(
        read_in(&kernel, "urn:shifty", as_of("urn:ctx:time:b", 5_000)),
        "run2@0"
    );
    // A is still served what ran under A, not what ran under B.
    assert_eq!(
        read_in(&kernel, "urn:shifty", as_of("urn:ctx:time:a", 1_000)),
        "run1@1000"
    );
    // A new set (clock+grant): the marker grows; the old answers are never served again.
    assert_eq!(
        read_in(&kernel, "urn:shifty", as_of("urn:ctx:time:c", 7_000)),
        "run3@7000"
    );
    assert_eq!(
        read_in(&kernel, "urn:shifty", as_of("urn:ctx:time:a", 1_000)),
        "run4@1000"
    );
    assert_eq!(
        read_in(&kernel, "urn:shifty", as_of("urn:ctx:time:c", 7_000)),
        "run3@7000"
    );
}

#[test]
fn every_public_invocation_method_is_in_the_classification() {
    let source = include_str!("../src/endpoint.rs");
    let note = include_str!("../../../docs/design/leaf-cache-across-arrangements.md");
    let table: String = note
        .lines()
        .skip_while(|l| !l.starts_with("| Read | Class | Why |"))
        .take_while(|l| l.starts_with('|'))
        .collect();
    let mut inside = false;
    let mut missing = Vec::new();
    let mut seen = 0;
    for line in source.lines() {
        if line.starts_with("impl") {
            inside = line.contains("Invocation<") && !line.contains(" for ");
        } else if line == "}" {
            inside = false;
        } else if inside {
            if let Some(rest) = line
                .strip_prefix("    pub fn ")
                .or_else(|| line.strip_prefix("    pub async fn "))
            {
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                seen += 1;
                if !table.contains(&format!("`{name}`")) {
                    missing.push(name);
                }
            }
        }
    }
    assert!(seen > 30, "the scan found {seen} methods");
    assert!(missing.is_empty(), "not in the classification: {missing:?}");
}

#[test]
fn the_recorded_reads_set_the_bits_and_the_trace_names_them() {
    let runs = Arc::new(AtomicUsize::new(0));
    let events = Arc::new(Collect(Mutex::new(Vec::new())));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:stamp"), stamp(&runs)),
    ))
    .with_clock(Arc::new(FixedClock::at(2_000)))
    .with_leaf_key(true);
    kernel.set_tracer(events.clone() as Arc<dyn Tracer>);
    first_sight(&kernel, "urn:stamp");
    read_in(&kernel, "urn:stamp", as_of("urn:ctx:time:a", 1_000));
    read_in(&kernel, "urn:stamp", as_of("urn:ctx:time:a", 1_000));
    let seen = events.0.lock().unwrap();
    let varies: Vec<_> = seen
        .iter()
        .filter_map(|e| {
            e.notes
                .iter()
                .find(|(k, _)| k == ikigai_core::LEAF_VARIES_NOTE)
        })
        .collect();
    assert!(
        varies.len() >= 2,
        "stored and hit both name the set: {varies:?}"
    );
    assert!(varies.iter().all(|(_, v)| v == "clock"));
}

#[test]
fn off_the_context_reads_change_nothing() {
    let runs = Arc::new(AtomicUsize::new(0));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:stamp"), stamp(&runs)),
    ))
    .with_clock(Arc::new(FixedClock::at(2_000)));
    first_sight(&kernel, "urn:stamp");
    assert_eq!(
        read_in(&kernel, "urn:stamp", as_of("urn:ctx:time:a", 1_000)),
        "1000"
    );
    assert_eq!(
        read_in(&kernel, "urn:stamp", as_of("urn:ctx:time:b", 3_000)),
        "3000"
    );
    let cache = readout(&kernel, "cache", &[]);
    assert!(
        !cache.contains("marker") && !cache.contains("varies"),
        "{cache}"
    );
    assert_eq!(kernel.cache_counts().leaf_stores, 0);
}

/// An opaque wrapper, as an access log puts around every endpoint it resolves.
struct Wrap(Arc<dyn Endpoint>);

#[async_trait::async_trait]
impl Endpoint for Wrap {
    async fn invoke(&self, inv: &Invocation<'_>) -> ikigai_core::Result<Representation> {
        self.0.invoke(inv).await
    }
    fn name(&self) -> &str {
        self.0.name()
    }
}

/// A space that wraps each resolution in a FRESH [`Wrap`].
struct Fresh(Arc<dyn Space>);

impl Space for Fresh {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        self.0
            .resolve(request, scope)
            .map_endpoint(|e| Arc::new(Wrap(e)) as Arc<dyn Endpoint>)
    }
}

#[test]
fn a_wrapper_built_per_resolution_does_no_worse_than_off() {
    // Bare, and behind a `Threaded` (a route hop over the fresh wrapper).
    let measure = |on: bool, threaded: bool| {
        let runs = Arc::new(AtomicUsize::new(0));
        let doors: Arc<dyn Space> = Arc::new(Fresh(Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:leaf"), counted("leaf", "v", &runs)),
        )));
        let root: Arc<dyn Space> = if threaded {
            Arc::new(Threaded::new(doors, ROUTE))
        } else {
            doors
        };
        let kernel = Kernel::new(root).with_leaf_key(on);
        for _ in 0..5 {
            assert_eq!(read(&kernel, "urn:leaf"), "v");
            read_in(&kernel, "urn:leaf", elsewhere("urn:ctx:a"));
        }
        let counts = kernel.cache_counts();
        (
            runs.load(Ordering::SeqCst),
            kernel.cache_len(),
            counts.hits,
            counts.leaf_stores,
        )
    };
    for threaded in [false, true] {
        let off = measure(false, threaded);
        assert_eq!(off.0, 2);
        assert_eq!(measure(true, threaded), off, "threaded {threaded}");
    }
}

#[test]
fn an_instance_built_per_request_does_no_worse_than_off() {
    // A corridor with a stable NAME and a fresh instance behind it on every request: the
    // chain's key, keyed by names, hits; an instance key never would.
    let measure = |on: bool| {
        let runs = Arc::new(AtomicUsize::new(0));
        let kernel = Kernel::new(Arc::new(EndpointSpace::new())).with_leaf_key(on);
        for _ in 0..5 {
            let corridor = Scope::empty().with_named(
                iri("urn:ctx:per-request"),
                Arc::new(
                    EndpointSpace::new().bind(Exact::new("urn:leaf"), counted("leaf", "v", &runs)),
                ),
            );
            assert_eq!(read_in(&kernel, "urn:leaf", corridor), "v");
        }
        (runs.load(Ordering::SeqCst), kernel.cache_len())
    };
    assert_eq!(measure(false), (1, 1));
    assert_eq!(measure(true), measure(false));
}

/// A clock a test moves.
struct Tick(Arc<AtomicU64>);

impl Clock for Tick {
    fn now(&self) -> Time {
        Time::from_millis(self.0.load(Ordering::SeqCst))
    }
}

/// `urn:x` answers by itself until `reach` is set, then by reading `urn:dep`: a leaf entry
/// first, a chain-keyed one after.
fn turncoat(reach: &Arc<AtomicBool>, leaf_answer: fn() -> Representation) -> EndpointSpace {
    let flag = Arc::clone(reach);
    EndpointSpace::new()
        .bind(
            Exact::new("urn:x"),
            AsyncFnEndpoint::new("x", move |inv| {
                let reach = flag.load(Ordering::SeqCst);
                Box::pin(async move {
                    if reach {
                        let dep = inv.source(&iri("urn:dep")).await?;
                        Ok(text(dep.bytes).cacheable())
                    } else {
                        Ok(leaf_answer())
                    }
                })
            }),
        )
        .bind(
            Exact::new("urn:dep"),
            FnEndpoint::new("dep", |_| Ok(text("v").cacheable())),
        )
}

#[test]
fn one_request_counts_once_past_an_expired_leaf_entry_with_a_validator() {
    let clock = Arc::new(AtomicU64::new(1_000));
    let reach = Arc::new(AtomicBool::new(false));
    let kernel = Kernel::new(Arc::new(turncoat(&reach, || {
        text("v")
            .cacheable_until(Time::from_millis(2_000))
            .validated_by(OriginValidator {
                etag: Some("\"1\"".into()),
                last_modified: None,
            })
    })))
    .with_clock(Arc::new(Tick(Arc::clone(&clock))))
    .with_leaf_key(true);
    first_sight(&kernel, "urn:x");
    read(&kernel, "urn:x"); // a leaf entry, until 2000, with a validator
    assert_eq!(kernel.cache_counts().leaf_stores, 1);
    clock.store(3_000, Ordering::SeqCst); // it expires, and stays resident
    reach.store(true, Ordering::SeqCst);
    read(&kernel, "urn:x"); // reaches out: the chain's key
                            // The expired leaf entry was removed on that miss: a leaf entry is never revalidated.
    assert!(
        !readout(&kernel, "cache", &[]).contains("leaf x #"),
        "the stale leaf entry stayed"
    );
    let before = kernel.cache_counts();
    read(&kernel, "urn:x");
    let after = kernel.cache_counts();
    assert_eq!(
        looked(&after) - looked(&before),
        1,
        "one request, one count"
    );
    assert_eq!(after.hits - before.hits, 1);
}

#[test]
fn one_request_counts_once_past_an_unusable_leaf_entry() {
    // A live leaf entry computed under another upstream is unusable here.
    let reach = Arc::new(AtomicBool::new(false));
    let kernel =
        Kernel::new(Arc::new(turncoat(&reach, || text("v").cacheable()))).with_leaf_key(true);
    let upstream = |name: &str| {
        Provenance::new(
            ikigai_core::Expiry::Never,
            [ikigai_core::Thread::new(name)].into_iter().collect(),
        )
    };
    let piped = |name: &str| {
        block_on(kernel.issue_with_incoming(source("urn:x"), &Capability::root(), upstream(name)))
            .unwrap()
    };
    first_sight(&kernel, "urn:x");
    piped("urn:up:a"); // a leaf entry under upstream a
    assert_eq!(kernel.cache_counts().leaf_stores, 1);
    reach.store(true, Ordering::SeqCst);
    let before = kernel.cache_counts();
    piped("urn:up:b"); // unusable leaf, chain miss, computed: one miss, as unusable
    let after = kernel.cache_counts();
    // This request, and the sub-request to `urn:dep` its run issued.
    assert_eq!(looked(&after) - looked(&before), 2);
    assert_eq!(after.miss_unusable - before.miss_unusable, 1);
    let before = after;
    piped("urn:up:b"); // unusable leaf, chain hit: one hit
    let after = kernel.cache_counts();
    assert_eq!(
        looked(&after) - looked(&before),
        1,
        "one request, one count"
    );
    assert_eq!(after.hits - before.hits, 1);
}

#[test]
fn a_session_leaf_is_the_sessions() {
    // `Threaded::session` promises that nothing is shared across sessions and that ending
    // the session drops what it served. The same instance is bound at the root too.
    let runs = Arc::new(AtomicUsize::new(0));
    let greeting: Arc<dyn Endpoint> = Arc::new(counted("greeting", "hello", &runs));
    let doors = Arc::new(
        EndpointSpace::new().bind_arc(Exact::new("urn:example:greeting"), Arc::clone(&greeting)),
    );
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind_arc(Exact::new("urn:example:greeting"), greeting),
    ))
    .with_leaf_key(true);
    let session: Arc<dyn Space> = Arc::new(Threaded::session("s-42", doors).unwrap());
    let in_session = |name: &str| {
        Scope::empty()
            .with(Arc::clone(&session))
            .with_named(iri(name), Arc::new(EndpointSpace::new()))
    };
    let target = "urn:example:greeting";
    read_in(&kernel, target, in_session("urn:ctx:first-sight"));
    read_in(&kernel, target, in_session("urn:ctx:a")); // a leaf entry, in the session
    read_in(&kernel, target, in_session("urn:ctx:b")); // shared within it
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    assert_eq!(kernel.cache_counts().leaf_hits, 1);

    // Not served outside the session, to the same instance.
    read(&kernel, target);
    assert_eq!(
        runs.load(Ordering::SeqCst),
        3,
        "a session leaf served outside it"
    );

    // Ending the session drops what it served.
    kernel.cut("urn:iki:space:session:s-42");
    read_in(&kernel, target, in_session("urn:ctx:b"));
    assert_eq!(
        runs.load(Ordering::SeqCst),
        4,
        "session data outlived the session cut"
    );
    // And the root's own leaf entry did not hang from the session.
    read(&kernel, target);
    assert_eq!(runs.load(Ordering::SeqCst), 4);
}

#[test]
fn a_leaf_that_fell_through_a_session_is_the_sessions() {
    // The session binds nothing here: the root's instance answers, past the session's miss.
    // Its answer still fell through the session, so it is that session's (the
    // `Threaded::session` doc: answers that fell through it, in its cache partition).
    let runs = Arc::new(AtomicUsize::new(0));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:leaf"), counted("leaf", "v", &runs)),
    ))
    .with_leaf_key(true);
    let session: Arc<dyn Space> =
        Arc::new(Threaded::session("s-7", Arc::new(EndpointSpace::new())).unwrap());
    let in_session = |name: &str| {
        Scope::empty()
            .with(Arc::clone(&session))
            .with_named(iri(name), Arc::new(EndpointSpace::new()))
    };
    read_in(&kernel, "urn:leaf", in_session("urn:ctx:first-sight"));
    read_in(&kernel, "urn:leaf", in_session("urn:ctx:a")); // a leaf entry, in the session
    read_in(&kernel, "urn:leaf", in_session("urn:ctx:b"));
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    assert_eq!(kernel.cache_counts().leaf_hits, 1);
    read(&kernel, "urn:leaf");
    assert_eq!(runs.load(Ordering::SeqCst), 3, "served outside the session");
    kernel.cut("urn:iki:space:session:s-7");
    read(&kernel, "urn:leaf");
    assert_eq!(
        runs.load(Ordering::SeqCst),
        3,
        "the session's end cut the root's entry"
    );
    read_in(&kernel, "urn:leaf", in_session("urn:ctx:b"));
    assert_eq!(
        runs.load(Ordering::SeqCst),
        4,
        "it outlived the session cut"
    );
}
