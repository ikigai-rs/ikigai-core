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
    // Root narrows to exactly the list (a principal on it is dropped when the `Narrow`
    // is built; see `a_principal_on_the_list_is_never_granted`).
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

// Second round ───────────────────────────────────────────────────────────────────────

const G1: &str = "urn:cap:grant:one";
const G2: &str = "urn:cap:grant:two";

/// What an endpoint runs under: its capability and the host grant it acts under.
fn who_grant() -> FnEndpoint {
    FnEndpoint::new("who", |inv| {
        Ok(text(format!(
            "cap {} | grant {}",
            line(inv.capability),
            inv.grant().map(line).unwrap_or_default()
        ))
        .cacheable())
    })
}

/// Asks `target` with the verb named by its `verb` argument (`source` or `meta`), and
/// answers what came back.
fn asker(target: &'static str) -> AsyncFnEndpoint {
    AsyncFnEndpoint::new("asker", move |inv| {
        Box::pin(async move {
            let verb = match inv.optional_arg("verb")? {
                Some(b"meta") => Verb::Meta,
                _ => Verb::Source,
            };
            let answer = inv.issue(Request::new(verb, iri(target))).await?;
            Ok(Representation::new(
                ReprType::new("text/plain"),
                answer.bytes,
            ))
        })
    })
}

/// A Meta renderer that prints the description, delegations included.
struct Dbg;
impl MetaRenderer for Dbg {
    fn render(&self, d: &Description, _t: &ReprType) -> Result<Representation> {
        Ok(Representation::new(
            ReprType::new("text/plain"),
            format!("{d:?}").into_bytes(),
        ))
    }
}

/// `Mount("urn:m:", Level(inner))`, with a `Narrow([G1])` outside the level or inside it,
/// and a host grant of G1 and G2 over `urn:m:`.
fn level_kernel(outside: bool) -> Kernel {
    let inner: Arc<dyn Space> = Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:m:who"), who_grant())
            .bind(Exact::new("urn:m:ask"), asker("urn:m:who")),
    );
    let inner: Arc<dyn Space> = if outside {
        inner
    } else {
        Arc::new(Narrow::new([G1], inner))
    };
    let level: Arc<dyn Space> = Arc::new(Mount::new(
        "urn:m:",
        Arc::new(Level::new(iri("urn:example:level:m"), inner)),
    ));
    let root: Arc<dyn Space> = if outside {
        Arc::new(Narrow::new([G1], level))
    } else {
        level
    };
    Kernel::with_meta_renderer(root, Arc::new(Dbg))
        .with_grants(&Capability::root(), [("urn:m:", [G1, G2])])
}

fn ask(kernel: &Kernel, target: &str, verb: &str, caller: &Capability) -> String {
    let request = source(target).with_arg("verb", ArgRef::Inline(verb.as_bytes().to_vec()));
    String::from_utf8(block_on(kernel.issue(request, caller)).unwrap().bytes).unwrap()
}

/// Point 1, dispatch: a `Narrow` outside a `Level` and one inside it narrow the host grant
/// of an endpoint asked directly and of a sibling asked by an endpoint in the level, whose
/// request is found in the level's own space.
#[test]
fn a_grant_is_narrowed_in_a_level_asked_directly_and_by_a_sibling() {
    let caller = Capability::scoped([G1, A]);
    for outside in [true, false] {
        let kernel = level_kernel(outside);
        assert_eq!(
            get(&kernel, "urn:m:who", &caller).unwrap(),
            format!("cap {G1} | grant {G1}"),
            "directly, narrow outside the level: {outside}"
        );
        assert_eq!(
            ask(&kernel, "urn:m:ask", "source", &caller),
            format!("cap {G1} | grant {G1}"),
            "by a sibling, narrow outside the level: {outside}"
        );
    }
}

/// Point 1, `Meta`: the delegation a `Meta` states is the narrowed grant, asked directly
/// and by a sibling, with the `Narrow` outside and inside the level.
#[test]
fn metas_delegation_is_narrowed_in_a_level_asked_directly_and_by_a_sibling() {
    let caller = Capability::scoped([G1, A]);
    for outside in [true, false] {
        let kernel = level_kernel(outside);
        let direct = String::from_utf8(
            block_on(kernel.issue(Request::new(Verb::Meta, iri("urn:m:who")), &caller))
                .unwrap()
                .bytes,
        )
        .unwrap();
        let sibling = ask(&kernel, "urn:m:ask", "meta", &caller);
        for (how, meta) in [("directly", direct), ("by a sibling", sibling)] {
            assert!(meta.contains("delegations: [Delegation"), "{how}: {meta}");
            assert!(meta.contains(G1), "{how}, outside {outside}: {meta}");
            assert!(!meta.contains(G2), "{how}, outside {outside}: {meta}");
        }
    }
}

/// Point 1 and 3, the leaf key: an answer a sibling computed under the narrowed grant is
/// kept under that grant, so the same instance reached by the same name with the grant as
/// configured (here through a host corridor with no `Narrow`) is not served it.
#[test]
fn the_leaf_key_carries_the_narrowed_grant_in_a_level() {
    for outside in [true, false] {
        let who: Arc<dyn Endpoint> = Arc::new(who_grant());
        let inner: Arc<dyn Space> = Arc::new(
            EndpointSpace::new()
                .bind_arc(Exact::new("urn:m:who"), Arc::clone(&who))
                .bind(Exact::new("urn:m:ask"), asker("urn:m:who")),
        );
        let inner: Arc<dyn Space> = if outside {
            inner
        } else {
            Arc::new(Narrow::new([G1], inner))
        };
        let level: Arc<dyn Space> = Arc::new(Mount::new(
            "urn:m:",
            Arc::new(Level::new(iri("urn:example:level:m"), inner)),
        ));
        let root: Arc<dyn Space> = if outside {
            Arc::new(Narrow::new([G1], level))
        } else {
            level
        };
        let kernel = Kernel::new(root)
            .with_grants(&Capability::root(), [("urn:m:", [G1, G2])])
            .with_leaf_key(true);
        // The caller holds exactly what the narrowing keeps: only the grant differs.
        let caller = Capability::scoped([G1]);
        // Two chains (the root's, then one with an empty corridor), so the sibling's second
        // run is not served the first's chain key but stored under the leaf key.
        let corridor =
            Scope::empty().with_named(iri("urn:example:ctx:empty"), Arc::new(EndpointSpace::new()));
        for scope in [Scope::empty(), corridor] {
            let request = source("urn:m:ask").with_arg("verb", ArgRef::Inline(b"source".to_vec()));
            let answer = block_on(kernel.issue_in(request, &caller, scope)).unwrap();
            assert_eq!(
                String::from_utf8(answer.bytes).unwrap(),
                format!("cap {G1} | grant {G1}"),
                "outside {outside}"
            );
        }
        assert_eq!(kernel.cache_counts().leaf_stores, 1, "outside {outside}");
        let plain = Scope::empty().with_named(
            iri("urn:example:ctx:plain"),
            Arc::new(EndpointSpace::new().bind_arc(Exact::new("urn:m:who"), Arc::clone(&who))),
        );
        let answer = block_on(kernel.issue_in(source("urn:m:who"), &caller, plain)).unwrap();
        assert_eq!(
            String::from_utf8(answer.bytes).unwrap(),
            format!("cap {G1} | grant {G1} {G2}"),
            "outside {outside}"
        );
    }
}

/// Point 3, the leaf key without a level: the same instance at the same name, once under
/// a `Narrow` (in a host corridor) and once at the root without one.
#[test]
fn the_leaf_key_keeps_a_narrowed_grant_apart_from_the_configured_one() {
    let who: Arc<dyn Endpoint> = Arc::new(who_grant());
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind_arc(Exact::new("urn:g:who"), Arc::clone(&who)),
    ))
    .with_grants(&Capability::root(), [("urn:g:", [G1, G2])])
    .with_leaf_key(true);
    let caller = Capability::scoped([G1]);
    // Two chains, so the second is not served the first's chain key: the first sighting
    // takes the chain's key, the second stores under the leaf key.
    let narrowed = |name: &str| {
        Scope::empty().with_named(
            iri(name),
            Arc::new(Narrow::new(
                [G1],
                Arc::new(EndpointSpace::new().bind_arc(Exact::new("urn:g:who"), Arc::clone(&who))),
            )),
        )
    };
    for name in ["urn:example:ctx:one", "urn:example:ctx:two"] {
        let answer =
            block_on(kernel.issue_in(source("urn:g:who"), &caller, narrowed(name))).unwrap();
        assert_eq!(
            String::from_utf8(answer.bytes).unwrap(),
            format!("cap {G1} | grant {G1}")
        );
    }
    assert_eq!(
        kernel.cache_counts().leaf_stores,
        1,
        "kept under the leaf key"
    );
    assert_eq!(
        get(&kernel, "urn:g:who", &caller).unwrap(),
        format!("cap {G1} | grant {G1} {G2}")
    );
}

/// Point 3, `Meta`'s delegation without a level: a narrowed door states the narrowed grant.
#[test]
fn metas_delegation_states_the_narrowed_grant() {
    let kernel = Kernel::with_meta_renderer(
        Arc::new(Narrow::new([G1], space("urn:g:who", who_grant()))),
        Arc::new(Dbg),
    )
    .with_grants(&Capability::root(), [("urn:g:", [G1, G2])]);
    let meta = String::from_utf8(
        block_on(kernel.issue(
            Request::new(Verb::Meta, iri("urn:g:who")),
            &Capability::root(),
        ))
        .unwrap()
        .bytes,
    )
    .unwrap();
    assert!(meta.contains("delegations: [Delegation"), "{meta}");
    assert!(meta.contains(G1) && !meta.contains(G2), "{meta}");
}

/// Point 3, `forward_target`: a view's `Meta` projects its target only as far as the
/// target's own `Meta` would show itself, judged under the target's narrowing.
#[test]
fn a_views_meta_does_not_project_a_target_its_narrowing_hides() {
    let kernel = |narrow: &'static [&'static str]| {
        let hidden = FnEndpoint::new("hidden", |_| Ok(text("ran".into()))).with_description(
            Description::new("hidden")
                .summary("The hidden door.")
                .verb(Verb::Source)
                .requires(A)
                .existence_sensitive(),
        );
        let views = Alias::new(
            Arc::new(AliasTable::new().exact_at_root("urn:v:hidden", "urn:n:hidden")),
            Arc::new(EndpointSpace::new()),
        );
        Kernel::with_meta_renderer(
            Arc::new(Fallback::new(vec![
                Arc::new(views),
                Arc::new(Narrow::new(
                    narrow.iter().copied(),
                    space("urn:n:hidden", hidden),
                )),
            ])),
            Arc::new(Dbg),
        )
    };
    let caller = Capability::scoped([A, B]);
    let meta = |kernel: &Kernel| {
        String::from_utf8(
            block_on(kernel.issue(Request::new(Verb::Meta, iri("urn:v:hidden")), &caller))
                .unwrap()
                .bytes,
        )
        .unwrap()
    };
    let shown = meta(&kernel(&[A]));
    assert!(shown.contains("The hidden door."), "{shown}");
    let hidden = meta(&kernel(&[B]));
    assert!(!hidden.contains("The hidden door."), "{hidden}");
    assert!(hidden.contains("resolves to nothing here"), "{hidden}");
}

/// `urn:kernel:validate` with `action=`, answered or refused.
fn validate_action(kernel: &Kernel, action: &str, caller: &Capability) -> Result<String> {
    let request = source("urn:kernel:validate")
        .with_arg("action", ArgRef::Inline(action.as_bytes().to_vec()));
    block_on(kernel.issue(request, caller)).map(|r| String::from_utf8(r.bytes).unwrap())
}

/// Two doors carrying the same id and contract, `urn:n:door` first, each narrowed to its
/// own list.
fn two_doors(first: &'static [&'static str], second: &'static [&'static str]) -> Kernel {
    Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(Narrow::new(
            first.iter().copied(),
            space("urn:n:door", door_requiring_a()),
        )),
        Arc::new(Narrow::new(
            second.iter().copied(),
            space("urn:o:door", door_requiring_a()),
        )),
    ])))
}

fn contract_of_door() -> String {
    door_requiring_a().describe().action_specs()[0].contract_iri("door")
}

/// Point 2 and 3: `validate action=` judges a door by the capability its narrowing leaves,
/// in all three spellings.
#[test]
fn validate_action_judges_a_door_under_its_narrowing() {
    let caller = Capability::scoped([A, B]);
    for (narrow, lacking) in [(&[B][..], true), (&[A][..], false)] {
        let kernel = Kernel::new(Arc::new(Narrow::new(
            narrow.iter().copied(),
            space("urn:n:door", door_requiring_a()),
        )));
        for action in [
            "urn:ikigai:match:source:urn:n:door".to_string(),
            contract_of_door(),
            "urn:ikigai:endpoint:door:action:source".to_string(),
        ] {
            let answer = validate_action(&kernel, &action, &caller).unwrap();
            assert_eq!(
                answer.contains(&format!("does not grant `{A}`")),
                lacking,
                "{action} under {narrow:?}: {answer}"
            );
        }
    }
}

/// Point 2: doors that share a contract or an id but narrow differently are refused as
/// ambiguous, naming both match IRIs, in either order; narrowing alike changes nothing.
#[test]
fn validate_action_refuses_doors_that_narrow_differently_as_ambiguous() {
    let caller = Capability::scoped([A, B]);
    for (first, second) in [(&[A][..], &[B][..]), (&[B][..], &[A][..])] {
        let kernel = two_doors(first, second);
        for action in [
            contract_of_door(),
            "urn:ikigai:endpoint:door:action:source".to_string(),
        ] {
            let err = validate_action(&kernel, &action, &caller).unwrap_err();
            let message = err.to_string();
            assert!(message.contains("is ambiguous"), "{message}");
            assert!(message.contains("run under different scopes"), "{message}");
            assert!(
                message.contains("urn:ikigai:match:source:urn:n:door")
                    && message.contains("urn:ikigai:match:source:urn:o:door"),
                "{message}"
            );
        }
        // A match IRI names one door: it is judged alone.
        let one = validate_action(&kernel, "urn:ikigai:match:source:urn:n:door", &caller).unwrap();
        assert_eq!(one.contains("does not grant"), first == [B], "{one}");
    }
    let kernel = two_doors(&[A], &[A, C]);
    for action in [
        contract_of_door(),
        "urn:ikigai:endpoint:door:action:source".to_string(),
    ] {
        let answer = validate_action(&kernel, &action, &caller).unwrap();
        assert!(!answer.contains("does not grant"), "{action}: {answer}");
    }
}

/// Point 5: a principal on the list is not granted, to a root caller or a scoped one; the
/// caller's own principal stays.
#[test]
fn a_principal_on_the_list_is_never_granted() {
    const BOB: &str = "urn:cap:principal:urn:example:person:bob";
    let narrow = Narrow::new([A, BOB], space("urn:n:who", who(counter())));
    assert_eq!(
        narrow.scopes().collect::<Vec<_>>(),
        [A],
        "stripped when built"
    );
    let kernel = Kernel::new(Arc::new(narrow));
    assert_eq!(get(&kernel, "urn:n:who", &Capability::root()).unwrap(), A);
    // A scoped caller that is not bob does not become bob.
    let scoped = Capability::scoped([A, B]);
    assert_eq!(get(&kernel, "urn:n:who", &scoped).unwrap(), A);
    let alice = Capability::scoped([A, B]).with_principal(ALICE).unwrap();
    assert_eq!(
        get(&kernel, "urn:n:who", &alice).unwrap(),
        format!("urn:cap:principal:{ALICE} {A}")
    );
}

/// Point 6: an empty list refuses a door that requires a scope, runs one that requires
/// none, and keeps a held exclusion.
#[test]
fn an_empty_list_still_runs_a_door_that_requires_nothing() {
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(Narrow::new(
            Vec::<String>::new(),
            space("urn:n:who", who(counter())),
        )),
        Arc::new(Narrow::new(
            Vec::<String>::new(),
            space("urn:n:door", gated("door", A)),
        )),
    ])));
    let caller = Capability::scoped([A, DENY]);
    assert_eq!(get(&kernel, "urn:n:who", &caller).unwrap(), DENY);
    assert!(matches!(
        get(&kernel, "urn:n:door", &caller),
        Err(Error::Denied(_))
    ));
}

// 8, more ways: Confine both ways round, Rewrite, named and crossing corridors ─────────

/// A confined endpoint under a `Narrow` runs narrowed, and so does what it asks in its
/// corridor; a corridor holding a `Narrow` narrows what is found in it.
#[test]
fn confine_both_ways_round_runs_narrowed() {
    let corridor = |narrowed: bool| -> Arc<dyn Space> {
        let plain = space("urn:doc:who", who(counter()));
        if narrowed {
            Arc::new(Narrow::new([A], plain))
        } else {
            plain
        }
    };
    let confined = |narrowed: bool| {
        Confine::new(
            iri("urn:example:confine:doc"),
            corridor(narrowed),
            Arc::new(AsyncFnEndpoint::new("asker", |inv| {
                Box::pin(async move { inv.source(&iri("urn:doc:who")).await })
            })),
        )
    };
    let caller = Capability::scoped([A, B]);
    // The `Narrow` around the confining endpoint's door.
    let outside = Kernel::new(Arc::new(Narrow::new(
        [A],
        space("urn:c:ask", confined(false)),
    )));
    assert_eq!(get(&outside, "urn:c:ask", &caller).unwrap(), A);
    // The `Narrow` inside the confinement's corridor.
    let inside = Kernel::new(space("urn:c:ask", confined(true)));
    assert_eq!(get(&inside, "urn:c:ask", &caller).unwrap(), A);
}

/// A `Rewrite` inside a `Narrow` and a `Narrow` inside a `Rewrite` both run narrowed.
#[test]
fn a_rewrite_either_side_of_the_narrow_runs_narrowed() {
    let rule = |target: &Iri| {
        target
            .as_str()
            .strip_prefix("urn:r:")
            .map(|rest| iri(&format!("urn:n:{rest}")))
    };
    let caller = Capability::scoped([A, B]);
    let outer = Kernel::new(Arc::new(Narrow::new(
        [A],
        Arc::new(Rewrite::new(space("urn:n:who", who(counter())), rule)),
    )));
    assert_eq!(get(&outer, "urn:r:who", &caller).unwrap(), A);
    let inner = Kernel::new(Arc::new(Rewrite::new(
        Arc::new(Narrow::new([A], space("urn:n:who", who(counter())))),
        rule,
    )));
    assert_eq!(get(&inner, "urn:r:who", &caller).unwrap(), A);
}

/// A named corridor and a crossing corridor that hold a `Narrow` narrow what they answer,
/// and keep it apart in the cache from the root's unnarrowed answer.
#[test]
fn a_named_and_a_crossing_corridor_holding_a_narrow_run_narrowed() {
    let kernel = Kernel::new(space("urn:n:who", who(counter())));
    let caller = Capability::scoped([A, B]);
    let narrowed =
        || -> Arc<dyn Space> { Arc::new(Narrow::new([A], space("urn:n:who", who(counter())))) };
    let named = Scope::empty().with_named(iri("urn:example:ctx:named"), narrowed());
    let crossing = Scope::empty().with_crossing(iri("urn:example:ctx:crossing"), narrowed());
    for scope in [named, crossing] {
        let answer = block_on(kernel.issue_in(source("urn:n:who"), &caller, scope)).unwrap();
        assert_eq!(String::from_utf8(answer.bytes).unwrap(), A);
    }
    assert_eq!(
        get(&kernel, "urn:n:who", &caller).unwrap(),
        format!("{A} {B}")
    );
}

/// Point 3: `validate action=` hides a door its narrowing hides, by every spelling, as the
/// name bound nowhere; the same door narrowed to what it requires is there.
#[test]
fn validate_action_hides_a_door_its_narrowing_hides() {
    let caller = Capability::scoped([A, B]);
    let hidden = || {
        FnEndpoint::new("hidden", |_| Ok(text("ran".into()))).with_description(
            Description::new("hidden")
                .verb(Verb::Source)
                .requires(A)
                .existence_sensitive(),
        )
    };
    let contract = hidden().describe().action_specs()[0].contract_iri("hidden");
    for (narrow, there) in [(&[B][..], false), (&[A][..], true)] {
        let kernel = Kernel::new(Arc::new(Narrow::new(
            narrow.iter().copied(),
            space("urn:n:hidden", hidden()),
        )));
        for action in [
            "urn:ikigai:match:source:urn:n:hidden".to_string(),
            contract.clone(),
            "urn:ikigai:endpoint:hidden:action:source".to_string(),
        ] {
            let answer = validate_action(&kernel, &action, &caller);
            assert_eq!(
                answer.is_ok(),
                there,
                "{action} under {narrow:?}: {answer:?}"
            );
        }
    }
}

// Third round ────────────────────────────────────────────────────────────────────────

const G3: &str = "urn:cap:grant:three";

/// One `Level` instance behind two doors: `urn:a:` under `Narrow(a_list)` (or bare when
/// `None`) and `urn:b:` under `Narrow(b_list)` (or bare). In the level, `urn:a:ask` and
/// `urn:b:ask` both ask the sibling `urn:m:who`, which is found in the level's own space
/// and acts under a host grant of G1, G2 and G3, given at the bare door `urn:m:` onto the
/// same level.
fn two_doors_one_level(
    a_list: Option<&'static [&'static str]>,
    b_list: Option<&'static [&'static str]>,
    leaf_key: bool,
) -> Kernel {
    let level: Arc<dyn Space> = Arc::new(Level::new(
        iri("urn:example:level:shared"),
        Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:m:who"), who_grant())
                .bind(Exact::new("urn:a:ask"), asker("urn:m:who"))
                .bind(Exact::new("urn:b:ask"), asker("urn:m:who")),
        ),
    ));
    let door = |prefix: &str, list: Option<&'static [&'static str]>| -> Arc<dyn Space> {
        let inner: Arc<dyn Space> = match list {
            Some(list) => Arc::new(Narrow::new(list.iter().copied(), Arc::clone(&level))),
            None => Arc::clone(&level),
        };
        Arc::new(Mount::new(prefix, inner))
    };
    let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![
        door("urn:a:", a_list),
        door("urn:b:", b_list),
        // The door the grant is enumerated under: the sibling's instance, at its name.
        door("urn:m:", None),
    ]));
    Kernel::with_meta_renderer(root, Arc::new(Dbg))
        .with_grants(&Capability::root(), [("urn:m:", [G1, G2, G3])])
        .with_leaf_key(leaf_key)
}

/// What the sibling `urn:m:who` says when `urn:<door>:ask` asks it: for `source`, the
/// grant it acted under; for `meta`, the scopes of its stated delegation.
fn sibling_grant(kernel: &Kernel, door: &str, verb: &str, caller: &Capability) -> String {
    let answer = ask(kernel, &format!("urn:{door}:ask"), verb, caller);
    if verb == "source" {
        return answer;
    }
    assert!(answer.contains("delegations: [Delegation"), "{answer}");
    [G1, G2, G3]
        .into_iter()
        .filter(|g| answer.contains(g))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Point 1: the narrowing a level was found under is part of its scope's identity. One
/// level at two doors with different lists, and one level narrowed at one door and bare at
/// the other: the caller's capability comes out the same (it holds only G1), the sibling's
/// answer may be cached, and each door still gets the grant its own narrowing leaves, in
/// both orders, for dispatch and `Meta`'s delegations, with the leaf key on and off.
#[test]
fn a_level_at_two_doors_narrowed_differently_keeps_apart_cached_answers() {
    const ONE: &[&str] = &[G1];
    const TWO: &[&str] = &[G1, G2];
    let caller = Capability::scoped([G1]);
    type Case = (
        Option<&'static [&'static str]>,
        Option<&'static [&'static str]>,
        &'static [&'static str],
        &'static [&'static str],
    );
    let cases: [Case; 2] = [
        (Some(ONE), Some(TWO), &[G1], &[G1, G2]),
        (Some(ONE), None, &[G1], &[G1, G2, G3]),
    ];
    for (a_list, b_list, a_grant, b_grant) in cases {
        for leaf_key in [false, true] {
            for verb in ["source", "meta"] {
                for order in [["a", "b"], ["b", "a"]] {
                    let kernel = two_doors_one_level(a_list, b_list, leaf_key);
                    for door in order {
                        let grant = if door == "a" { a_grant } else { b_grant };
                        let expected = if verb == "source" {
                            let mut sorted = grant.to_vec();
                            sorted.sort_unstable();
                            format!("cap {G1} | grant {}", sorted.join(" "))
                        } else {
                            grant.join(" ")
                        };
                        assert_eq!(
                            sibling_grant(&kernel, door, verb, &caller),
                            expected,
                            "door {door}, order {order:?}, {verb}, leaf key {leaf_key}, \
                             lists {a_list:?} / {b_list:?}"
                        );
                    }
                }
            }
        }
    }
}

/// Point 2, three steps: `Narrow([G1])` around a `Level` holding `front` and a second
/// `Level` that holds `mid` and `board`. `front` asks `mid`, found in the outer level's
/// space; `mid` asks `board`, found in the inner level's own space; `board` acts under a
/// host grant of G1 and G2. The inner level lies inside the `Narrow` too, though the hit
/// that found it (`mid`) was found in the outer level's space and never passed the
/// `Narrow` itself: `board` acts under G1 alone.
#[test]
fn three_steps_through_two_levels_stay_narrowed() {
    let inner: Arc<dyn Space> = Arc::new(Level::new(
        iri("urn:example:level:inner"),
        Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:t:mid"), asker("urn:t:board"))
                .bind(Exact::new("urn:t:board"), who_grant()),
        ),
    ));
    let outer: Arc<dyn Space> = Arc::new(Level::new(
        iri("urn:example:level:outer"),
        Arc::new(Fallback::new(vec![
            space("urn:t:front", asker("urn:t:mid")),
            inner,
        ])),
    ));
    let root: Arc<dyn Space> = Arc::new(Mount::new("urn:t:", Arc::new(Narrow::new([G1], outer))));
    for leaf_key in [false, true] {
        let kernel = Kernel::new(Arc::clone(&root))
            .with_grants(&Capability::root(), [("urn:t:board", [G1, G2])])
            .with_leaf_key(leaf_key);
        for caller in [Capability::root(), Capability::scoped([G1, G2])] {
            assert_eq!(
                get(&kernel, "urn:t:front", &caller).unwrap(),
                format!("cap {G1} | grant {G1}"),
                "leaf key {leaf_key}, caller {}",
                line(&caller)
            );
        }
    }
}

/// Point 4: a swapped space holding a `Level`, under a `Narrow`, with a host grant that is
/// really given. A grant is never given to a door reached through a `Swappable` (its hits
/// are wrapped per resolution, so the grant table finds no one instance there), so the
/// grant is given at a bare door `urn:m:` onto the same level, where `urn:m:who` acts under
/// G1 and G2. Through the swap and the `Narrow` at `urn:s:`, `urn:s:ask` asks its sibling
/// `urn:m:who`, found in the level's own space as the very instance the grant was given to:
/// it acts under G1 alone, before and after a swap that puts the same level back, and the
/// bare door's answer stays whole.
#[test]
fn a_swapped_level_with_a_given_grant_stays_narrowed() {
    let level: Arc<dyn Space> = Arc::new(Level::new(
        iri("urn:example:level:swapped"),
        Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:m:who"), who_grant())
                .bind(Exact::new("urn:s:ask"), asker("urn:m:who")),
        ),
    ));
    let swap = Arc::new(Swappable::new("levels").with_initial(Arc::clone(&level)));
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(Mount::new(
            "urn:s:",
            Arc::new(Narrow::new([G1], swap.clone())),
        )),
        Arc::new(Mount::new("urn:m:", Arc::clone(&level))),
    ])))
    .with_grants(&Capability::root(), [("urn:m:", [G1, G2])]);
    let caller = Capability::scoped([G1, A]);
    for when in ["before the swap", "after the same level is swapped back in"] {
        assert_eq!(
            ask(&kernel, "urn:s:ask", "source", &caller),
            format!("cap {G1} | grant {G1}"),
            "{when}"
        );
        assert_eq!(
            get(&kernel, "urn:m:who", &caller).unwrap(),
            format!("cap {G1} {A} | grant {G1} {G2}"),
            "{when}"
        );
        swap.swap(&kernel, Arc::clone(&level));
    }
}

/// Point 4: a listener in the same arrangement. The sibling's answer, computed under the
/// narrowed capability and the narrowed grant, is kept under the narrowed capability, so a
/// listener with that capability hears its cut and one with the caller's whole grant does
/// not.
#[test]
fn a_listener_hears_a_siblings_narrowed_answer_in_a_level() {
    let thread = "urn:example:thread:level";
    let who = FnEndpoint::new("who", move |inv| {
        Ok(text(format!(
            "cap {} | grant {}",
            line(inv.capability),
            inv.grant().map(line).unwrap_or_default()
        ))
        .cacheable()
        .depends_on(thread))
    });
    let kernel = Kernel::new(Arc::new(Mount::new(
        "urn:m:",
        Arc::new(Narrow::new(
            [G1, CAP_LISTEN],
            Arc::new(Level::new(
                iri("urn:example:level:heard"),
                Arc::new(
                    EndpointSpace::new()
                        .bind(Exact::new("urn:m:who"), who)
                        .bind(Exact::new("urn:m:ask"), asker("urn:m:who")),
                ),
            )),
        )),
    )))
    .with_grants(&Capability::root(), [("urn:m:", [G1, G2])]);
    let caller = Capability::scoped([G1, A, CAP_LISTEN]);
    let narrowed = caller.attenuate([G1, CAP_LISTEN]);
    let whole = kernel
        .listen(ListenSpec::new().exact(thread), &caller)
        .unwrap();
    let heard = kernel
        .listen(ListenSpec::new().exact(thread), &narrowed)
        .unwrap();
    assert_eq!(
        ask(&kernel, "urn:m:ask", "source", &caller),
        format!("cap {G1} {CAP_LISTEN} | grant {G1}")
    );
    kernel.cut(thread);
    assert_eq!(heard.drain().events.len(), 1);
    assert!(whole.drain().events.is_empty());
}
