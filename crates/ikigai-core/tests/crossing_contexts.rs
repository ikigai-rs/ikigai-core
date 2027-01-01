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
    ArgRef, ArgSpec, AsyncFnEndpoint, Capability, Description, EndpointSpace, Error, Exact,
    FixedClock, FnEndpoint, Invocation, Iri, Kernel, MetaRenderer, ReprType, Representation,
    Request, Scope, TraceEvent, Tracer, Verb, SCOPE_NOTE,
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

/// A space whose `urn:probe` answers the crossing names it sees, one per line.
fn probe_space() -> Arc<EndpointSpace> {
    Arc::new(EndpointSpace::new().bind(
        Exact::new("urn:probe"),
        FnEndpoint::new("probe", |inv: &Invocation<'_>| {
            let names: Vec<String> = inv
                .crossing_contexts()
                .iter()
                .map(|name| name.as_str().to_owned())
                .collect();
            Ok(text(names.join("\n").as_bytes()))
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

// ── Second round (ledger #5659): Meta and the chain's kernel operations ─────────────────

/// Renders a description as its id, in Turtle only when `turtle_only` (so any other type is
/// transrepted).
struct IdRenderer {
    turtle_only: bool,
}

impl MetaRenderer for IdRenderer {
    fn render(
        &self,
        description: &Description,
        target: &ReprType,
    ) -> ikigai_core::Result<Representation> {
        if self.turtle_only && target.media_type != "text/turtle" {
            return Err(Error::Endpoint("only Turtle is rendered directly".into()));
        }
        Ok(Representation::new(
            target.clone(),
            description.id.as_bytes().to_vec(),
        ))
    }
}

/// A `text/turtle → text/plain` transreptor that wraps what it is given.
fn to_plain() -> FnEndpoint {
    FnEndpoint::new("to-plain", |inv: &Invocation<'_>| {
        let content = inv.inline_str("content").unwrap_or("");
        Ok(Representation::new(
            ReprType::new("text/plain"),
            format!("plain({content})").into_bytes(),
        )
        .cacheable())
    })
    .with_description(
        Description::new("to-plain")
            .verb(Verb::Source)
            .input(ArgSpec::new("content"))
            .input(ArgSpec::new("as"))
            .transreptor(["text/turtle"], ["text/plain"]),
    )
}

/// One DEFINITION of the context `urn:ctx:tenant:7`: `urn:ctx:door` described as `id`, taking
/// the input `input`.
fn definition(id: &'static str, input: &'static str) -> Scope {
    let door = FnEndpoint::new(id, move |_: &Invocation<'_>| Ok(text(id.as_bytes())))
        .with_description(
            Description::new(id)
                .verb(Verb::Source)
                .input(ArgSpec::new(input)),
        );
    Scope::empty().with_crossing(
        iri("urn:ctx:tenant:7"),
        Arc::new(EndpointSpace::new().bind(Exact::new("urn:ctx:door"), door)),
    )
}

/// A kernel with a Meta renderer, a transreptor and a composite that reads `urn:ctx:door`'s
/// Meta.
fn meta_kernel(turtle_only: bool) -> Kernel {
    Kernel::with_meta_renderer(
        Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:to-plain"), to_plain())
                .bind(
                    Exact::new("urn:composite"),
                    AsyncFnEndpoint::new("composite", |inv| {
                        Box::pin(async move {
                            let meta = inv
                                .issue(Request::new(Verb::Meta, iri("urn:ctx:door")))
                                .await?;
                            Ok(text(&meta.bytes))
                        })
                    }),
                ),
        ),
        Arc::new(IdRenderer { turtle_only }),
    )
}

/// The redefinition the review reproduced: read through the context, cut its name, inject
/// another definition under the same name. Every answer computed in the chain is the new
/// definition's.
#[test]
fn meta_answers_the_new_definition_rendered_transrepted_and_through_a_composite() {
    let cap = Capability::root();
    let cases: [(&str, bool, Request); 3] = [
        (
            "rendered",
            false,
            Request::new(Verb::Meta, iri("urn:ctx:door")),
        ),
        (
            "transrepted",
            true,
            Request::new(Verb::Meta, iri("urn:ctx:door"))
                .with_arg("as", ArgRef::Inline(b"text/plain".to_vec())),
        ),
        ("composite", false, source("urn:composite")),
    ];
    for (label, turtle_only, request) in cases {
        let kernel = meta_kernel(turtle_only);
        let old = definition("old", "x");
        let first = body(&kernel, request.clone(), old.clone());
        assert!(first.contains("old"), "{label}: {first}");
        assert!(kernel.is_cached_in(&request, &cap, &old), "{label}");

        kernel.cut("urn:ctx:tenant:7");
        assert!(!kernel.is_cached_in(&request, &cap, &old), "{label}");
        let new = definition("new", "x");
        let second = body(&kernel, request.clone(), new);
        assert!(second.contains("new"), "{label}: {second}");
        assert!(!second.contains("old"), "{label}: {second}");
    }
}

/// The four kernel operations whose subject is the chain hang from the marked context's
/// thread; `validate` answers the new definition.
#[test]
fn the_chains_kernel_operations_are_cut_when_the_definition_is() {
    let cap = Capability::root();
    let kernel = Kernel::new(Arc::new(EndpointSpace::new()));
    let validate = || {
        source("urn:kernel:validate")
            .with_arg("endpoint", ArgRef::Inline(b"urn:ctx:door".to_vec()))
            .with_arg("verb", ArgRef::Inline(b"source".to_vec()))
            .with_arg("args", ArgRef::Inline(b"x=1".to_vec()))
    };
    let explain = || {
        source("urn:kernel:explain").with_arg("target", ArgRef::Inline(b"urn:ctx:door".to_vec()))
    };
    let pinned = |scope: Scope| {
        scope.with_named_at(
            iri("urn:ctx:time:then"),
            Arc::new(EndpointSpace::new()),
            Arc::new(FixedClock::at(1_000)),
        )
    };
    let cases: [(&str, Request); 4] = [
        ("validate", validate()),
        ("explain", explain()),
        ("topology", source("urn:kernel:topology")),
        ("clock", source("urn:kernel:clock")),
    ];
    for (label, request) in cases {
        let old = pinned(definition("old", "x"));
        let first = body(&kernel, request.clone(), old.clone());
        assert!(
            kernel.is_cached_in(&request, &cap, &old),
            "{label}: {first}"
        );
        // Another context's definition changes: the answer stays.
        kernel.cut("urn:ctx:tenant:8");
        assert!(kernel.is_cached_in(&request, &cap, &old), "{label}");
        kernel.cut("urn:ctx:tenant:7");
        assert!(!kernel.is_cached_in(&request, &cap, &old), "{label}");
        if label == "validate" {
            assert!(first.contains("sh:conforms true"), "{first}");
            // The new definition takes `y`, required: `x=1` no longer conforms, as a fresh
            // kernel says.
            let new = pinned(definition("new", "y"));
            let second = body(&kernel, request.clone(), new.clone());
            let fresh = body(
                &Kernel::new(Arc::new(EndpointSpace::new())),
                request.clone(),
                new,
            );
            assert!(fresh.contains("sh:conforms false"), "{fresh}");
            assert_eq!(second, fresh);
        }
    }
}

// ── Second round: the consulted-prefix shadow ────────────────────────────────────────

/// Two chains that differ only in an outer marked corridor give two answers: the shadow
/// never counts them as shareable.
#[test]
fn the_prefix_shadow_never_shares_across_different_marked_names() {
    let kernel = probe_kernel(Arc::new(AtomicU32::new(0))).with_prefix_shadow(true);
    // The probe answers from the INNER corridor, consulted first: the consulted prefix is that
    // corridor alone, which both chains share, and the marked names are all that differ.
    let inner = Scope::empty().with_named(iri("urn:ctx:inner"), probe_space());
    let a = Scope::empty()
        .with_crossing(iri("urn:ctx:tenant:7"), corridor("a"))
        .stack(&inner);
    let b = Scope::empty()
        .with_crossing(iri("urn:ctx:tenant:8"), corridor("b"))
        .stack(&inner);
    assert_eq!(body(&kernel, source("urn:probe"), a), "urn:ctx:tenant:7");
    assert_eq!(body(&kernel, source("urn:probe"), b), "urn:ctx:tenant:8");
    let counts = kernel.prefix_shadow_counts().unwrap();
    assert_eq!(counts.kept, 2, "{counts:?}");
    assert_eq!(counts.shared, 0, "{counts:?}");
}

// ── Second round: five mutations the first round's tests let pass ──────────────────────

/// With the leaf key on, an endpoint that answers its names is served, under each chain, the
/// names of that chain: never another chain's, however many rounds.
#[test]
fn with_the_leaf_key_each_chain_is_served_its_own_names() {
    let kernel = probe_kernel(Arc::new(AtomicU32::new(0))).with_leaf_key(true);
    let chains = [
        ("", Scope::empty()),
        (
            "",
            Scope::empty().with_named(iri("urn:ctx:unmarked"), corridor("u")),
        ),
        (
            "urn:ctx:tenant:7",
            Scope::empty().with_crossing(iri("urn:ctx:tenant:7"), corridor("a")),
        ),
        (
            "urn:ctx:tenant:8",
            Scope::empty().with_crossing(iri("urn:ctx:tenant:8"), corridor("b")),
        ),
    ];
    for round in 0..3 {
        for (expected, scope) in &chains {
            assert_eq!(
                body(&kernel, source("urn:probe"), scope.clone()),
                *expected,
                "round {round}, chain {scope}"
            );
        }
    }
}

/// The mark's position is part of the identity, not only that there is one.
#[test]
fn which_corridor_is_marked_is_part_of_the_key() {
    let kernel = probe_kernel(Arc::new(AtomicU32::new(0)));
    let first = Scope::empty()
        .with_crossing(iri("urn:ctx:a"), corridor("a"))
        .with_named(iri("urn:ctx:b"), corridor("b"));
    let second = Scope::empty()
        .with_named(iri("urn:ctx:a"), corridor("a"))
        .with_crossing(iri("urn:ctx:b"), corridor("b"));
    assert_ne!(first.fingerprint(), second.fingerprint());
    assert_eq!(body(&kernel, source("urn:probe"), first), "urn:ctx:a");
    assert_eq!(body(&kernel, source("urn:probe"), second), "urn:ctx:b");
    assert_eq!(kernel.cache_len(), 2);
}

/// Stacking an inner chain that carries a confinement onto an outer chain that has none
/// puts the confined corridor BEHIND the outer chain's: each mark stays on its own name.
#[test]
fn stacking_past_a_confined_inner_chain_keeps_the_marks_on_their_names() {
    let kernel = probe_kernel(Arc::new(AtomicU32::new(0)));
    let outer = Scope::empty()
        .with_named(iri("urn:ctx:plain:outer"), corridor("po"))
        .with_crossing(iri("urn:ctx:tenant:7"), corridor("t"));
    let inner = Scope::empty()
        .with_named(iri("urn:ctx:plain:inner"), corridor("pi"))
        .confined(iri("urn:ctx:probe"), probe_space())
        .with_named(iri("urn:ctx:plain:after"), corridor("pa"))
        .with_crossing(iri("urn:ctx:locale:en"), corridor("l"));
    let stacked = outer.stack(&inner);
    let names: Vec<&str> = stacked.crossing().map(Iri::as_str).collect();
    assert_eq!(names, ["urn:ctx:tenant:7", "urn:ctx:locale:en"]);
    assert_eq!(
        stacked.to_string(),
        "+urn:ctx:locale:en urn:ctx:plain:after urn:ctx:plain:inner +urn:ctx:tenant:7 \
         urn:ctx:plain:outer urn:ctx:probe severed",
    );
    // The probe, in the confined corridor, sees the same, and no unmarked name.
    assert_eq!(
        body(&kernel, source("urn:probe"), stacked),
        "urn:ctx:tenant:7\nurn:ctx:locale:en"
    );
}

/// A cut of the SECOND marked context drops the answer too.
#[test]
fn a_cut_of_any_marked_context_drops_the_answer() {
    for cut in ["urn:ctx:tenant:7", "urn:ctx:locale:en"] {
        let kernel = probe_kernel(Arc::new(AtomicU32::new(0)));
        let cap = Capability::root();
        let scope = Scope::empty()
            .with_crossing(iri("urn:ctx:tenant:7"), corridor("t"))
            .with_crossing(iri("urn:ctx:locale:en"), corridor("l"));
        body(&kernel, source("urn:probe"), scope.clone());
        assert!(
            kernel.is_cached_in(&source("urn:probe"), &cap, &scope),
            "{cut}"
        );
        kernel.cut(cut);
        assert!(
            !kernel.is_cached_in(&source("urn:probe"), &cap, &scope),
            "{cut}"
        );
    }
}

/// Severing keeps the marks: a severed chain still sends its contexts.
#[test]
fn a_severed_chain_keeps_its_marked_names() {
    let kernel = probe_kernel(Arc::new(AtomicU32::new(0)));
    let scope = Scope::empty()
        .with_crossing(iri("urn:ctx:tenant:7"), corridor("t"))
        .sever();
    let names: Vec<&str> = scope.crossing().map(Iri::as_str).collect();
    assert_eq!(names, ["urn:ctx:tenant:7"]);
    assert_eq!(scope.to_string(), "+urn:ctx:tenant:7 severed");
    // The probe is in the root, which a severed chain does not reach: confine the probe
    // into the chain instead, behind the marked corridor.
    let scope = scope.confined(iri("urn:ctx:probe"), probe_space());
    assert_eq!(
        body(&kernel, source("urn:probe"), scope),
        "urn:ctx:tenant:7"
    );
}

// ── Second round: an operator tells a marked chain from an unmarked one ─────────────────

#[test]
fn the_trace_scope_note_and_explain_show_the_mark() {
    let marked = Scope::empty().with_crossing(iri("urn:ctx:tenant:7"), corridor("t"));
    let unmarked = Scope::empty().with_named(iri("urn:ctx:tenant:7"), corridor("t"));
    assert_eq!(marked.to_string(), "+urn:ctx:tenant:7 root");
    assert_eq!(unmarked.to_string(), "urn:ctx:tenant:7 root");

    let kernel = Kernel::new(Arc::new(EndpointSpace::new()));
    let explain = |scope: Scope| {
        body(
            &kernel,
            source("urn:kernel:explain")
                .with_arg("target", ArgRef::Inline(b"urn:ctx:door".to_vec()))
                .with_arg("as", ArgRef::Inline(b"text/plain".to_vec())),
            scope,
        )
    };
    let shown = explain(marked.clone());
    assert!(shown.contains("+urn:ctx:tenant:7 root"), "{shown}");
    let shown = explain(unmarked);
    assert!(!shown.contains("+urn:ctx:tenant:7"), "{shown}");
    assert!(shown.contains("urn:ctx:tenant:7 root"), "{shown}");

    // The trace's scope note.
    #[derive(Default)]
    struct Collect(Mutex<Vec<TraceEvent>>);
    impl Tracer for Collect {
        fn record(&self, event: TraceEvent) {
            self.0.lock().unwrap().push(event);
        }
    }
    let tracer = Arc::new(Collect::default());
    kernel.set_tracer(tracer.clone());
    body(&kernel, source("urn:ctx:door"), marked);
    let events = tracer.0.lock().unwrap();
    let note = events
        .iter()
        .flat_map(|event| event.notes.iter())
        .find(|(key, _)| key == SCOPE_NOTE)
        .map(|(_, value)| value.as_str());
    assert_eq!(note, Some("+urn:ctx:tenant:7 root"));
}

/// The same when the OUTER chain was confined already: the inner confinement replaces it, its
/// mark with it, so the marks stay on the names they were given to.
#[test]
fn stacking_a_confined_chain_on_a_confined_one_keeps_the_marks_on_their_names() {
    let outer = Scope::empty()
        .with_named(iri("urn:ctx:plain"), corridor("plain"))
        .confined(iri("urn:ctx:old"), corridor("old"));
    let inner = Scope::empty()
        .with_crossing(iri("urn:ctx:marked"), corridor("marked"))
        .confined(iri("urn:ctx:new"), corridor("new"));
    let stacked = outer.stack(&inner);
    let names: Vec<&str> = stacked.crossing().map(Iri::as_str).collect();
    assert_eq!(names, ["urn:ctx:marked"]);
}
