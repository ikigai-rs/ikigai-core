//! Pins `Narrow` (ledger #5674): a space whose endpoints run under only the scopes given
//! to it, inside the one request. One test (or group) per numbered point of the item, the
//! case in its "The problem", every way a request reaches an endpoint, and a measurement of
//! a request with and without the wrapper.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Instant;

use futures::executor::block_on;
use ikigai_core::listen::ListenSpec;
use ikigai_core::*;

const A: &str = "urn:cap:test:a";
const B: &str = "urn:cap:test:b";
const C: &str = "urn:cap:test:c";
const READ: &str = "urn:cap:fs:read:.";
const DENY: &str = "urn:cap:fs:read:-/secret";
const ALICE: &str = "urn:example:person:alice";

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn source(target: &str) -> Request {
    Request::new(Verb::Source, iri(target))
}

fn text(body: String) -> Representation {
    Representation::new(ReprType::new("text/plain"), body.into_bytes())
}

/// A capability as one line: `root`, or its scopes sorted and space-separated.
fn line(capability: &Capability) -> String {
    match capability.scopes() {
        None => "root".to_string(),
        Some(scopes) => scopes.iter().cloned().collect::<Vec<_>>().join(" "),
    }
}

/// An endpoint that answers the capability it runs under, cacheably, counting its runs.
fn who(runs: Arc<AtomicU32>) -> FnEndpoint {
    FnEndpoint::new("who", move |inv| {
        runs.fetch_add(1, Ordering::SeqCst);
        Ok(text(line(inv.capability)).cacheable())
    })
}

/// [`who`] declaring that a `Source` requires `scope`.
fn gated(id: &'static str, scope: &'static str) -> FnEndpoint {
    FnEndpoint::new(id, move |inv| Ok(text(line(inv.capability))))
        .with_description(Description::new(id).verb(Verb::Source).requires(scope))
}

fn space(name: &str, endpoint: impl Endpoint + 'static) -> Arc<dyn Space> {
    Arc::new(EndpointSpace::new().bind(Exact::new(name), endpoint))
}

fn get(kernel: &Kernel, target: &str, capability: &Capability) -> Result<String> {
    block_on(kernel.issue(source(target), capability)).map(|r| String::from_utf8(r.bytes).unwrap())
}

fn counter() -> Arc<AtomicU32> {
    Arc::new(AtomicU32::new(0))
}

// The problem ──────────────────────────────────────────────────────────────────────

/// Two sources answer to the same scope. Without a wrapper a caller given it for the
/// first reads the second too; narrowed, it is denied there.
#[test]
fn a_caller_given_a_scope_for_one_source_is_denied_at_the_other() {
    let caller = Capability::scoped([READ]).with_principal(ALICE).unwrap();
    let notes = || {
        Arc::new(Mount::new(
            "urn:notes:",
            space("urn:notes:today", gated("notes", READ)),
        ))
    };
    let office = || {
        Arc::new(Mount::new(
            "urn:office:",
            space("urn:office:salary", gated("office", READ)),
        ))
    };

    // Today's arrangement: every scope counts at every source.
    let open = Kernel::new(Arc::new(Fallback::new(vec![notes(), office()])));
    assert!(get(&open, "urn:notes:today", &caller).is_ok());
    assert!(
        get(&open, "urn:office:salary", &caller).is_ok(),
        "the leak the item describes"
    );

    // Each source narrowed to the scopes meant for it.
    let narrowed = Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(Narrow::new([READ], notes())),
        Arc::new(Narrow::new(Vec::<String>::new(), office())),
    ])));
    assert_eq!(
        get(&narrowed, "urn:notes:today", &caller).unwrap(),
        format!("{READ} urn:cap:principal:{ALICE}")
    );
    let err = get(&narrowed, "urn:office:salary", &caller).unwrap_err();
    let Error::Denied(denial) = &err else {
        panic!("denied, not {err:?}")
    };
    assert_eq!(denial.scopes(), [READ]);
}

// 1. Before the declared floor ───────────────────────────────────────────────────────

/// The kernel refuses a scope the wrapper does not give, before the endpoint runs, with
/// the sentence it uses today for a caller who lacks it.
#[test]
fn the_floor_refuses_a_missing_scope_itself_with_todays_sentence() {
    let runs = counter();
    let endpoint = {
        let runs = Arc::clone(&runs);
        FnEndpoint::new("door", move |_| {
            runs.fetch_add(1, Ordering::SeqCst);
            Ok(text("ran".into()))
        })
        .with_description(Description::new("door").verb(Verb::Source).requires(A))
    };
    let narrowed = Kernel::new(Arc::new(Narrow::new([B], space("urn:n:door", endpoint))));
    let caller = Capability::scoped([A, B]);
    let under_narrow = get(&narrowed, "urn:n:door", &caller).unwrap_err();
    assert_eq!(runs.load(Ordering::SeqCst), 0, "the endpoint never ran");

    // Today's sentence: the same door, no wrapper, a caller who holds only B.
    let plain = Kernel::new(space("urn:n:door", gated("door", A)));
    let today = get(&plain, "urn:n:door", &Capability::scoped([B])).unwrap_err();
    assert_eq!(under_narrow.to_string(), today.to_string());
    assert!(matches!(under_narrow, Error::Denied(_)));
}

// 2. The principal and exclusions stay; nothing is added ─────────────────────────────

#[test]
fn the_callers_principal_and_exclusions_stay_and_no_scope_is_added() {
    let kernel = Kernel::new(Arc::new(Narrow::new(
        [A, C, "urn:cap:principal:urn:example:person:bob"],
        space("urn:n:who", who(counter())),
    )));
    let caller = Capability::scoped([A, B, DENY])
        .with_principal(ALICE)
        .unwrap();
    assert_eq!(
        get(&kernel, "urn:n:who", &caller).unwrap(),
        format!("{DENY} urn:cap:principal:{ALICE} {A}"),
        "A kept, B dropped, C never given, the exclusion and alice kept, bob never given"
    );
    // Root narrows to exactly the list: principals on it are not granted.
    let root = Kernel::new(Arc::new(Narrow::new(
        [A, C],
        space("urn:n:who", who(counter())),
    )));
    assert_eq!(
        get(&root, "urn:n:who", &Capability::root()).unwrap(),
        format!("{A} {C}")
    );
}

// 3. Sub-requests too ────────────────────────────────────────────────────────────────

/// What an endpoint under the wrapper asks for runs under the narrowed capability, also
/// for a name outside it, and inside the one request: the chain's corridor is still
/// consulted and the depth counts on.
#[test]
fn sub_requests_run_narrowed_inside_the_one_request() {
    let asker = AsyncFnEndpoint::new("asker", |inv| {
        Box::pin(async move {
            let inner = inv.source(&iri("urn:out:who")).await?;
            let ctx = inv.source(&iri("urn:ctx:fact")).await?;
            let gated = inv.source(&iri("urn:out:gated")).await;
            Ok(text(format!(
                "{} | {} | {}",
                String::from_utf8(inner.bytes).unwrap(),
                String::from_utf8(ctx.bytes).unwrap(),
                match gated {
                    Err(Error::Denied(d)) => format!("denied {}", d.scopes().join(",")),
                    other => format!("{other:?}"),
                }
            )))
        })
    });
    let outside = EndpointSpace::new()
        .bind(
            Exact::new("urn:out:who"),
            FnEndpoint::new("who", |inv| {
                Ok(text(format!(
                    "{} at depth {}",
                    line(inv.capability),
                    inv.depth()
                )))
            }),
        )
        .bind(Exact::new("urn:out:gated"), gated("gated", B));
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(Narrow::new([A], space("urn:n:asker", asker))),
        Arc::new(outside),
    ])));
    let corridor = Scope::empty().with_named(
        iri("urn:example:ctx"),
        space(
            "urn:ctx:fact",
            FnEndpoint::new("fact", |inv| {
                Ok(text(format!("ctx {}", line(inv.capability))))
            }),
        ),
    );
    let answer =
        block_on(kernel.issue_in(source("urn:n:asker"), &Capability::scoped([A, B]), corridor))
            .unwrap();
    assert_eq!(
        String::from_utf8(answer.bytes).unwrap(),
        format!("{A} at depth 1 | ctx {A} | denied {B}")
    );
}

// 4. Nested wrappers only narrow further ─────────────────────────────────────────────

#[test]
fn a_name_under_two_wrappers_gets_the_scopes_both_allow() {
    let kernel = Kernel::new(Arc::new(Narrow::new(
        [A, B],
        Arc::new(Narrow::new([B, C], space("urn:n:who", who(counter())))),
    )));
    assert_eq!(
        get(&kernel, "urn:n:who", &Capability::scoped([A, B, C])).unwrap(),
        B
    );
    assert_eq!(get(&kernel, "urn:n:who", &Capability::root()).unwrap(), B);
}

// 5. Lists agree; Meta, Exists and every verb follow the same rule ──────────────────

fn door_requiring_a() -> FnEndpoint {
    FnEndpoint::new("door", |_| Ok(text("ran".into()))).with_description(
        Description::new("door")
            .verb(Verb::Source)
            .verb(Verb::Sink)
            .requires(A),
    )
}

fn offered(kernel: &Kernel, caller: &Capability) -> Vec<String> {
    kernel
        .select_actions(&ActionQuery {
            capability: Some(caller),
            ..Default::default()
        })
        .into_iter()
        .filter(|m| m.endpoint.starts_with("urn:n:") || m.endpoint.starts_with("urn:o:"))
        .map(|m| format!("{} {:?}", m.endpoint, m.verb))
        .collect()
}

#[test]
fn the_manifold_offers_an_action_under_the_wrapper_only_as_far_as_its_scopes_allow() {
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(Narrow::new([B], space("urn:n:door", door_requiring_a()))),
        Arc::new(Narrow::new([A], space("urn:o:door", door_requiring_a()))),
    ])));
    let caller = Capability::scoped([A, B]);
    assert_eq!(
        offered(&kernel, &caller),
        ["urn:o:door Source", "urn:o:door Sink"]
    );
    // `urn:kernel:actions` is the same walk.
    let actions = get(&kernel, "urn:kernel:actions", &caller).unwrap();
    assert!(actions.contains("urn:o:door"), "{actions}");
    assert!(!actions.contains("urn:n:door"), "{actions}");
    // And dispatch agrees with what was offered, on every verb.
    assert!(get(&kernel, "urn:o:door", &caller).is_ok());
    for verb in [Verb::Source, Verb::Sink, Verb::Exists, Verb::Delete] {
        let err =
            block_on(kernel.issue(Request::new(verb, iri("urn:n:door")), &caller)).unwrap_err();
        assert!(matches!(err, Error::Denied(_)), "{verb:?}: {err:?}");
    }
    // `urn:kernel:validate` pre-flights it the same way.
    let validate = |endpoint: &str| {
        let request = source("urn:kernel:validate")
            .with_arg("endpoint", ArgRef::Inline(endpoint.as_bytes().to_vec()))
            .with_arg("verb", ArgRef::Inline(b"source".to_vec()));
        String::from_utf8(block_on(kernel.issue(request, &caller)).unwrap().bytes).unwrap()
    };
    assert!(validate("urn:n:door").contains(&format!("does not grant `{A}`")));
    assert!(!validate("urn:o:door").contains("does not grant"));
}

#[test]
fn meta_of_a_door_hidden_by_the_narrowing_answers_as_a_name_bound_nowhere() {
    let hidden = FnEndpoint::new("hidden", |_| Ok(text("ran".into()))).with_description(
        Description::new("hidden")
            .verb(Verb::Source)
            .requires(A)
            .existence_sensitive(),
    );
    let kernel = Kernel::new(Arc::new(Narrow::new([B], space("urn:n:hidden", hidden))));
    let caller = Capability::scoped([A, B]);
    for verb in [Verb::Meta, Verb::Source, Verb::Exists] {
        let err =
            block_on(kernel.issue(Request::new(verb, iri("urn:n:hidden")), &caller)).unwrap_err();
        assert!(matches!(err, Error::Unresolved(_)), "{verb:?}: {err:?}");
    }
}

// 6. Cached answers are kept under the narrowed capability ─────────────────────────

#[test]
fn answers_are_cached_under_the_narrowed_capability() {
    let runs = counter();
    let kernel = Kernel::new(Arc::new(Narrow::new(
        [A, B],
        space("urn:n:who", who(Arc::clone(&runs))),
    )));
    // Two callers whose grants differ outside the list share the one narrowed answer…
    let first = Capability::scoped([A, C]);
    let second = Capability::scoped([A, "urn:cap:test:d"]);
    assert_eq!(get(&kernel, "urn:n:who", &first).unwrap(), A);
    assert!(
        kernel.is_cached(&source("urn:n:who"), &second),
        "the probe keys as serving does"
    );
    assert_eq!(get(&kernel, "urn:n:who", &second).unwrap(), A);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    // …and a caller narrowed to something else never gets it, nor gives it.
    let other = Capability::scoped([B, C]);
    assert!(!kernel.is_cached(&source("urn:n:who"), &other));
    assert_eq!(get(&kernel, "urn:n:who", &other).unwrap(), B);
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    // The answer was computed under the narrowed capability, never the whole grant.
    assert!(kernel.is_cached(&source("urn:n:who"), &first));
    assert_ne!(get(&kernel, "urn:n:who", &first).unwrap(), line(&first));
}

// 7. With no wrapper, nothing changes ───────────────────────────────────────────────

#[test]
fn with_no_wrapper_the_endpoint_runs_under_the_callers_own_capability_and_key() {
    let runs = counter();
    let kernel = Kernel::new(space("urn:n:who", who(Arc::clone(&runs))));
    let caller = Capability::scoped([A, DENY]).with_principal(ALICE).unwrap();
    assert_eq!(get(&kernel, "urn:n:who", &caller).unwrap(), line(&caller));
    assert!(kernel.is_cached(&source("urn:n:who"), &caller));
    // A capability that differs only in its principal is another key, as before.
    assert!(!kernel.is_cached(&source("urn:n:who"), &Capability::scoped([A, DENY])));
    assert_eq!(get(&kernel, "urn:n:who", &caller).unwrap(), line(&caller));
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

/// A request's cost with and without the wrapper: a cache hit (the hot path, where the
/// narrowing is the largest share of the work) and a computed answer. Printed, not
/// asserted against a bound: timing on a shared runner is not a test.
#[test]
fn measure_a_request_with_and_without_the_wrapper() {
    const N: u32 = 2_000;
    let caller = Capability::scoped([A, B, C]).with_principal(ALICE).unwrap();
    let plain = Kernel::new(space("urn:n:who", who(counter())));
    let narrowed = Kernel::new(Arc::new(Narrow::new(
        [A, B],
        space("urn:n:who", who(counter())),
    )));
    let time = |kernel: &Kernel, verb: Verb| {
        let _ = block_on(kernel.issue(Request::new(verb, iri("urn:n:who")), &caller));
        let started = Instant::now();
        for _ in 0..N {
            block_on(kernel.issue(Request::new(verb, iri("urn:n:who")), &caller)).unwrap();
        }
        started.elapsed().as_nanos() / u128::from(N)
    };
    let (plain_hit, narrowed_hit) = (time(&plain, Verb::Source), time(&narrowed, Verb::Source));
    let (plain_run, narrowed_run) = (time(&plain, Verb::Sink), time(&narrowed, Verb::Sink));
    println!(
        "cache hit: {plain_hit} ns without, {narrowed_hit} ns with; \
         computed: {plain_run} ns without, {narrowed_run} ns with"
    );
}

// 8. Every way a request reaches an endpoint ────────────────────────────────────────

/// A view under a wrapper forwards from the root: the target runs narrowed.
#[test]
fn a_view_under_the_wrapper_forwards_under_the_narrowed_capability() {
    let views = Alias::new(
        Arc::new(AliasTable::new().exact_at_root("urn:v:who", "urn:plain:who")),
        Arc::new(EndpointSpace::new()),
    );
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(Narrow::new([A], Arc::new(views))),
        space("urn:plain:who", who(counter())),
    ])));
    let caller = Capability::scoped([A, B]);
    assert_eq!(get(&kernel, "urn:v:who", &caller).unwrap(), A);
    assert_eq!(
        get(&kernel, "urn:plain:who", &caller).unwrap(),
        format!("{A} {B}")
    );
}

/// A forwarding endpoint bound by hand (`Endpoint::forwards`, the engine's shape) under a
/// wrapper: its sub-request runs narrowed.
#[test]
fn a_forwarding_endpoint_under_the_wrapper_forwards_narrowed() {
    let forwarder = AsyncFnEndpoint::new("forwarder", |inv| {
        Box::pin(async move { inv.source(&iri("urn:plain:who")).await })
    });
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(Narrow::new([B], space("urn:f:who", forwarder))),
        space("urn:plain:who", who(counter())),
    ])));
    assert_eq!(
        get(&kernel, "urn:f:who", &Capability::scoped([A, B])).unwrap(),
        B
    );
}

/// The kernel's own alias table rewrites before resolution: the canonical name is found
/// under the wrapper and runs narrowed, whatever name the caller used.
#[test]
fn an_alias_onto_a_narrowed_name_runs_narrowed() {
    let kernel = Kernel::new(Arc::new(Narrow::new(
        [A],
        space("urn:n:who", who(counter())),
    )))
    .with_aliases(Arc::new(
        AliasTable::new().exact("urn:alias:who", "urn:n:who"),
    ));
    let caller = Capability::scoped([A, B]);
    assert_eq!(get(&kernel, "urn:alias:who", &caller).unwrap(), A);
    assert_eq!(get(&kernel, "urn:n:who", &caller).unwrap(), A);
}

/// A swappable space under a wrapper stays narrowed across a swap, and a wrapper swapped
/// in narrows from the swap on.
#[test]
fn a_swappable_space_stays_narrowed_across_a_swap() {
    let swap =
        Arc::new(Swappable::new("narrowed").with_initial(space("urn:n:who", who(counter()))));
    let outer = Arc::new(Swappable::new("outer").with_initial(space("urn:o:who", who(counter()))));
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(Narrow::new([A], swap.clone())),
        outer.clone(),
    ])));
    let caller = Capability::scoped([A, B]);
    assert_eq!(get(&kernel, "urn:n:who", &caller).unwrap(), A);
    swap.swap(&kernel, space("urn:n:who", who(counter())));
    assert_eq!(get(&kernel, "urn:n:who", &caller).unwrap(), A);
    assert_eq!(
        get(&kernel, "urn:o:who", &caller).unwrap(),
        format!("{A} {B}")
    );
    outer.swap(
        &kernel,
        Arc::new(Narrow::new([B], space("urn:o:who", who(counter())))),
    );
    assert_eq!(get(&kernel, "urn:o:who", &caller).unwrap(), B);
}

/// A host grant an endpoint under the wrapper acts under is narrowed too: the wrapper
/// gives the source only its own scopes, whoever's authority it acts with.
#[test]
fn a_granted_sub_request_runs_under_the_narrowed_grant() {
    const G1: &str = "urn:cap:grant:one";
    const G2: &str = "urn:cap:grant:two";
    let dash = AsyncFnEndpoint::new("dash", |inv| {
        Box::pin(async move {
            let granted = inv.issue_granted(source("urn:plain:who")).await?;
            Ok(text(format!(
                "grant {} | {}",
                inv.grant().map(line).unwrap_or_default(),
                String::from_utf8(granted.bytes).unwrap()
            )))
        })
    });
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(Narrow::new([G1], space("urn:dash:board", dash))),
        space("urn:plain:who", who(counter())),
    ])))
    .with_grants(&Capability::root(), [("urn:dash:", [G1, G2])]);
    assert_eq!(
        get(&kernel, "urn:dash:board", &Capability::scoped([A])).unwrap(),
        format!("grant {G1} | {G1}")
    );
}

/// A pinned time rides on: the endpoint reads the chain's instant and runs narrowed.
#[test]
fn a_pinned_time_rides_on_under_the_narrowing() {
    let clocked = FnEndpoint::new("clocked", |inv| {
        Ok(text(format!(
            "{} at {}",
            line(inv.capability),
            inv.now().map(|t| t.as_millis()).unwrap_or_default()
        )))
    });
    let kernel = Kernel::new(Arc::new(Narrow::new([A], space("urn:n:clocked", clocked))));
    let pinned = Scope::empty().with_named_at(
        iri("urn:example:ctx:pinned"),
        Arc::new(EndpointSpace::new()),
        Arc::new(FixedClock::at(42_000)),
    );
    let answer =
        block_on(kernel.issue_in(source("urn:n:clocked"), &Capability::scoped([A, B]), pinned))
            .unwrap();
    assert_eq!(
        String::from_utf8(answer.bytes).unwrap(),
        format!("{A} at 42000")
    );
}

/// A listener hears the cuts of the entries kept under the capability it listens with.
/// The narrowed answer is kept under the narrowed capability, so a host that narrowed a
/// source listens with that one; the caller's whole grant holds no entry to hear.
#[test]
fn a_listener_hears_a_narrowed_answer_under_the_narrowed_capability() {
    let thread = "urn:example:thread:notes";
    let endpoint = FnEndpoint::new("notes", move |inv| {
        Ok(text(line(inv.capability)).cacheable().depends_on(thread))
    });
    let kernel = Kernel::new(Arc::new(Narrow::new(
        [A, CAP_LISTEN],
        space("urn:n:notes", endpoint),
    )));
    let caller = Capability::scoped([A, B, CAP_LISTEN]);
    let narrowed = caller.attenuate([A, CAP_LISTEN]);
    let whole = kernel
        .listen(ListenSpec::new().exact(thread), &caller)
        .unwrap();
    let source_scoped = kernel
        .listen(ListenSpec::new().exact(thread), &narrowed)
        .unwrap();
    assert_eq!(
        get(&kernel, "urn:n:notes", &caller).unwrap(),
        format!("{CAP_LISTEN} {A}")
    );
    kernel.cut(thread);
    assert_eq!(source_scoped.drain().events.len(), 1);
    assert!(
        whole.drain().events.is_empty(),
        "no entry was computed under the whole grant"
    );
}

// The topology says it, and a declaration builds it back ────────────────────────────

#[test]
fn the_topology_names_the_narrowing_and_a_declaration_builds_it_back() {
    let narrow = Narrow::new([B, A], space("urn:n:who", who(counter())))
        .named(iri("urn:example:narrow:notes"));
    let topology = narrow.topology();
    assert_eq!(
        topology.kind,
        SpaceKind::Narrow {
            scopes: vec![A.to_string(), B.to_string()]
        }
    );
    let turtle = topology.to_turtle();
    assert!(turtle.contains("a ik:Narrow"), "{turtle}");
    assert!(
        turtle.contains(&format!("ik:narrowsTo \"{A}\"")),
        "{turtle}"
    );
    let mut registry = Registry::new();
    registry.register(Arc::new(who(counter()))).unwrap();
    let built = build(&topology, &registry).unwrap();
    assert_eq!(built.topology(), topology);
    let kernel = Kernel::new(built);
    assert_eq!(
        get(&kernel, "urn:n:who", &Capability::scoped([A, C])).unwrap(),
        A
    );
}

/// `urn:kernel:explain` judges a narrowed door as dispatch does, and names the member's
/// kind in a word.
#[test]
fn explain_judges_the_floor_under_the_narrowing_and_names_the_kind() {
    const INSPECT: &str = "urn:cap:kernel:inspect";
    let kernel = Kernel::new(Arc::new(Narrow::new(
        [B],
        space("urn:n:door", gated("door", A)),
    )));
    let request =
        source("urn:kernel:explain").with_arg("target", ArgRef::Inline(b"urn:n:door".to_vec()));
    let text = String::from_utf8(
        block_on(kernel.issue(request, &Capability::scoped([A, B, INSPECT])))
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert!(text.contains("narrow"), "{text}");
    assert!(
        text.contains(&format!("denied      yes: the capability lacks {A}")),
        "{text}"
    );
}
