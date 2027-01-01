//! **Contexts that cross a mount** (ledger #5659, build item 16 of the contexts design): a
//! host marks a corridor as one that crosses when it injects it ([`Scope::with_crossing`]).
//! An endpoint reads the NAMES of the marked corridors, in stacking order, and never a space
//! or an unmarked name ([`Invocation::crossing_contexts`]). An answer computed in a marked
//! context depends on that context's definition, whether or not the context bound the name:
//! a cut of the context's name drops it. And a chain with no marked corridor keys exactly as
//! it did before marking existed, byte for byte.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, Capability, EndpointSpace, Exact, FixedClock, FnEndpoint, Invocation, Iri,
    Kernel, ReprType, Representation, Request, Scope, Verb,
};

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn source(target: &str) -> Request {
    Request::new(Verb::Source, iri(target))
}

fn text(bytes: &[u8]) -> Representation {
    Representation::new(ReprType::new("text/plain"), bytes.to_vec()).cacheable()
}

/// A corridor binding `urn:ctx:door` to `label`, so a test can tell which context answered.
fn corridor(label: &'static str) -> Arc<EndpointSpace> {
    Arc::new(EndpointSpace::new().bind(
        Exact::new("urn:ctx:door"),
        FnEndpoint::new("ctx-door", move |_: &Invocation<'_>| {
            Ok(text(label.as_bytes()))
        }),
    ))
}

/// A root whose `urn:probe` answers the crossing names it sees, one per line, and counts
/// its runs.
fn probe_kernel(runs: Arc<AtomicU32>) -> Kernel {
    Kernel::new(Arc::new(EndpointSpace::new().bind(
        Exact::new("urn:probe"),
        FnEndpoint::new("probe", move |inv: &Invocation<'_>| {
            runs.fetch_add(1, Ordering::SeqCst);
            let names: Vec<String> = inv
                .crossing_contexts()
                .iter()
                .map(|name| name.as_str().to_owned())
                .collect();
            Ok(text(names.join("\n").as_bytes()))
        }),
    )))
}

fn body(kernel: &Kernel, request: Request, scope: Scope) -> String {
    let repr = block_on(kernel.issue_in(request, &Capability::root(), scope)).unwrap();
    String::from_utf8(repr.bytes.to_vec()).unwrap()
}

#[test]
fn an_endpoint_sees_the_marked_names_in_stacking_order_and_no_unmarked_one() {
    let kernel = probe_kernel(Arc::new(AtomicU32::new(0)));
    let outer = Scope::empty()
        .with_crossing(iri("urn:ctx:tenant:7"), corridor("tenant"))
        .with_named(iri("urn:ctx:unmarked:a"), corridor("a"));
    let inner = Scope::empty()
        .with(corridor("anonymous"))
        .with_crossing(iri("urn:ctx:locale:en"), corridor("locale"))
        .with_named_at(
            iri("urn:ctx:time:then"),
            corridor("time"),
            Arc::new(FixedClock::at(1_000)),
        )
        .with_crossing(iri("urn:ctx:role:reader"), corridor("role"));
    let stacked = outer.stack(&inner);
    assert_eq!(
        body(&kernel, source("urn:probe"), stacked.clone()),
        "urn:ctx:tenant:7\nurn:ctx:locale:en\nurn:ctx:role:reader",
    );
    // The scope says the same, and nothing of the unmarked, anonymous or temporal corridors.
    let names: Vec<&str> = stacked.crossing().map(Iri::as_str).collect();
    assert_eq!(
        names,
        [
            "urn:ctx:tenant:7",
            "urn:ctx:locale:en",
            "urn:ctx:role:reader"
        ]
    );
    // A confinement keeps the host's marked corridors, and its own corridor is never marked.
    let confined = stacked.confined(iri("urn:ctx:trapdoor"), corridor("trapdoor"));
    let names: Vec<&str> = confined.crossing().map(Iri::as_str).collect();
    assert_eq!(
        names,
        [
            "urn:ctx:tenant:7",
            "urn:ctx:locale:en",
            "urn:ctx:role:reader"
        ]
    );
    // Unmarked corridors only, and the empty chain: none.
    let unmarked = Scope::empty().with_named(iri("urn:ctx:unmarked:b"), corridor("b"));
    assert_eq!(body(&kernel, source("urn:probe"), unmarked), "");
    assert_eq!(body(&kernel, source("urn:probe"), Scope::empty()), "");
}

#[test]
fn a_sub_request_sees_the_marked_names_of_the_chain_it_runs_in() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_inner = Arc::clone(&seen);
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(
                Exact::new("urn:outer"),
                AsyncFnEndpoint::new("outer", |inv| {
                    Box::pin(async move { inv.source(&iri("urn:inner")).await })
                }),
            )
            .bind(
                Exact::new("urn:inner"),
                FnEndpoint::new("inner", move |inv: &Invocation<'_>| {
                    *seen_inner.lock().unwrap() = inv.crossing_contexts();
                    Ok(text(b"inner"))
                }),
            ),
    ));
    let scope = Scope::empty().with_crossing(iri("urn:ctx:tenant:7"), corridor("tenant"));
    assert_eq!(body(&kernel, source("urn:outer"), scope), "inner");
    assert_eq!(*seen.lock().unwrap(), vec![iri("urn:ctx:tenant:7")]);
}

/// The test the item names: an answer the root gave, through a marked context that did not
/// bind the name, is cut when the context's definition is. With the leaf key off and on.
#[test]
fn an_answer_that_fell_through_the_context_is_cut_when_the_definition_is() {
    for leaf in [false, true] {
        let runs = Arc::new(AtomicU32::new(0));
        let kernel = probe_kernel(Arc::clone(&runs)).with_leaf_key(leaf);
        let cap = Capability::root();
        let scope = Scope::empty().with_crossing(iri("urn:ctx:tenant:7"), corridor("tenant"));
        let read = || source("urn:probe");
        // Twice, so a leaf-key kernel has seen the instance before.
        for _ in 0..3 {
            assert_eq!(body(&kernel, read(), scope.clone()), "urn:ctx:tenant:7");
        }
        assert!(kernel.is_cached_in(&read(), &cap, &scope), "leaf {leaf}");
        let before = runs.load(Ordering::SeqCst);

        // Another context's definition changes: the answer stays.
        kernel.cut("urn:ctx:tenant:8");
        assert!(kernel.is_cached_in(&read(), &cap, &scope), "leaf {leaf}");

        // This context's definition changes: the answer goes, and the next read recomputes.
        kernel.cut("urn:ctx:tenant:7");
        assert!(!kernel.is_cached_in(&read(), &cap, &scope), "leaf {leaf}");
        assert_eq!(body(&kernel, read(), scope.clone()), "urn:ctx:tenant:7");
        assert_eq!(runs.load(Ordering::SeqCst), before + 1, "leaf {leaf}");
    }
}

#[test]
fn an_answer_the_context_bound_is_cut_when_its_definition_is() {
    let kernel = Kernel::new(Arc::new(EndpointSpace::new()));
    let cap = Capability::root();
    let scope = Scope::empty().with_crossing(iri("urn:ctx:tenant:7"), corridor("tenant"));
    assert_eq!(
        body(&kernel, source("urn:ctx:door"), scope.clone()),
        "tenant"
    );
    assert!(kernel.is_cached_in(&source("urn:ctx:door"), &cap, &scope));
    kernel.cut("urn:ctx:tenant:7");
    assert!(!kernel.is_cached_in(&source("urn:ctx:door"), &cap, &scope));
}

/// Unmarked, a corridor is what it was: an answer the root gave through it does not hang
/// from the corridor's name.
#[test]
fn an_unmarked_corridor_adds_no_dependency() {
    let kernel = probe_kernel(Arc::new(AtomicU32::new(0)));
    let cap = Capability::root();
    let scope = Scope::empty().with_named(iri("urn:ctx:tenant:7"), corridor("tenant"));
    body(&kernel, source("urn:probe"), scope.clone());
    kernel.cut("urn:ctx:tenant:7");
    assert!(kernel.is_cached_in(&source("urn:probe"), &cap, &scope));
}

/// Marking is part of the chain's identity: the same corridor marked and unmarked is two
/// cache entries, so an endpoint that reads the names is never served the other's answer.
#[test]
fn a_marked_chain_is_never_served_the_unmarked_chains_answer() {
    let kernel = probe_kernel(Arc::new(AtomicU32::new(0)));
    let unmarked = Scope::empty().with_named(iri("urn:ctx:tenant:7"), corridor("tenant"));
    let marked = Scope::empty().with_crossing(iri("urn:ctx:tenant:7"), corridor("tenant"));
    assert_ne!(unmarked.fingerprint(), marked.fingerprint());
    assert_eq!(body(&kernel, source("urn:probe"), unmarked), "");
    assert_eq!(
        body(&kernel, source("urn:probe"), marked),
        "urn:ctx:tenant:7"
    );
    assert_eq!(kernel.cache_len(), 2);
}

/// An empty set of contexts leaves today's cache keys byte for byte as they are: each
/// fingerprint below was computed by `ikigai-core` at 2469829, before marking existed.
#[test]
fn an_empty_set_of_contexts_leaves_the_cache_keys_as_they_were() {
    let space = || Arc::new(EndpointSpace::new());
    let pinned: [(&str, Scope, u64); 6] = [
        ("empty", Scope::empty(), 0),
        (
            "named",
            Scope::empty().with_named(iri("urn:ctx:a"), space()),
            PINNED_NAMED,
        ),
        (
            "two named",
            Scope::empty()
                .with_named(iri("urn:ctx:a"), space())
                .with_named(iri("urn:ctx:b"), space()),
            PINNED_TWO,
        ),
        (
            "severed",
            Scope::empty().with_named(iri("urn:ctx:a"), space()).sever(),
            PINNED_SEVERED,
        ),
        (
            "temporal",
            Scope::empty().with_named_at(
                iri("urn:ctx:time:then"),
                space(),
                Arc::new(FixedClock::at(1_000)),
            ),
            PINNED_TEMPORAL,
        ),
        (
            "confined",
            Scope::empty()
                .with_named(iri("urn:ctx:a"), space())
                .confined(iri("urn:ctx:trapdoor"), space()),
            PINNED_CONFINED,
        ),
    ];
    for (label, scope, expected) in pinned {
        assert_eq!(scope.crossing().count(), 0, "{label}");
        assert_eq!(
            scope.fingerprint(),
            expected,
            "{label}: {:#018x}",
            scope.fingerprint()
        );
    }
}

const PINNED_NAMED: u64 = 0xca2a4635cdbc989c;
const PINNED_TWO: u64 = 0xba0c8b39d1592cab;
const PINNED_SEVERED: u64 = 0x051502bca9ca3b87;
const PINNED_TEMPORAL: u64 = 0x9a5ec7cd77a75d5c;
const PINNED_CONFINED: u64 = 0xf58b076c5e42c6be;

/// A corridor that names itself is marked under its own name, and a different name is
/// refused, exactly as [`Scope::with_named`] refuses one.
#[test]
#[should_panic(expected = "a self-named space is injected under its own identity")]
fn a_self_named_space_marked_under_another_name_is_refused() {
    let space = Arc::new(EndpointSpace::new().named(iri("urn:ctx:own")));
    let _ = Scope::empty().with_crossing(iri("urn:ctx:other"), space);
}
