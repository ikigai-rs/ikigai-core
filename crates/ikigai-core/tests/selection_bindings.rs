//! Does a cached answer that depended on a transreptor SELECTION notice when the set of
//! transreptors changes? Written against the public API only, in the shape of
//! `ikigai-core/tests/source_negotiation.rs`, so it can move into core's tests unchanged.
//!
//! The endpoint under test is the "serve what you can" negotiator (ikigai-diagram's shape):
//! `Source` a target, convert it to the `as` asked for when a plan exists, and otherwise hand
//! back the answer as served. Its answer is a function of three things: the target's answer,
//! the steps it ran, and WHICH PLAN the selection found, "none" included.
//!
//! Each test's name says what the kernel does. Through 0.5.19 tests 1 and 3 passed in their
//! opposite form: an answer that selected recorded no dependency for the selection, so a
//! change to the bindings it selected over kept it (ledger #5409). An invocation that selects
//! now hangs its answer from `urn:kernel:bindings`, as every `Meta` answer does.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use futures::executor::block_on;
use ikigai_core::{
    ArgRef, ArgSpec, AsyncFnEndpoint, Capability, Confine, Description, EndpointSpace, Error,
    Exact, Fallback, FnEndpoint, Invocation, Iri, Kernel, ReprType, Representation, Request, Scope,
    Space, Swappable, Verb, BINDINGS_THREAD,
};

const CSV: &str = "text/csv";
const JSON: &str = "application/json";
const TURTLE: &str = "text/turtle";
const THREAD: &str = "urn:test:table:thread";

/// A text/csv resource that hangs from `THREAD`.
fn table() -> FnEndpoint {
    FnEndpoint::new("table", |inv| {
        inv.depends_on(THREAD);
        Ok(Representation::new(ReprType::new(CSV), b"a,b\n1,2\n".to_vec()).cacheable())
    })
}

/// A transreptor `from` → `to` whose output says which transreptor ran.
fn transreptor(name: &'static str, from: &'static str, to: &'static str) -> FnEndpoint {
    FnEndpoint::new(name, move |inv| {
        let _ = inv.inline_str("content")?;
        Ok(Representation::new(ReprType::new(to), format!("by {name}").into_bytes()).cacheable())
    })
    .with_description(
        Description::new(name)
            .verb(Verb::Source)
            .input(ArgSpec::new("content"))
            .input(ArgSpec::new("as"))
            .transreptor([from], [to]),
    )
}

/// Convert when a plan exists; otherwise the answer as served. Cacheable either way.
fn negotiator(runs: Arc<AtomicUsize>) -> AsyncFnEndpoint {
    AsyncFnEndpoint::new("negotiate", move |inv| {
        let runs = runs.clone();
        Box::pin(async move {
            runs.fetch_add(1, Ordering::SeqCst);
            let target = Iri::parse(inv.inline_str("target")?)
                .map_err(|e| Error::Endpoint(format!("bad target: {e}")))?;
            let wanted = inv.inline_str("as")?.trim().to_string();
            let answer = inv.source(&target).await?;
            let served = answer.repr_type.media_type.clone();
            if served == wanted {
                return Ok(answer);
            }
            let Some(plan) = inv.select_transreptor(&served, &wanted) else {
                // No plan: the answer as served, and it says so in its type.
                return Ok(answer.cacheable());
            };
            let converted = inv.transrept(answer.into_body(), &plan).await?;
            let bytes = inv.collect(converted.bytes).await?;
            Ok(Representation::new(converted.repr_type, bytes.to_vec()).cacheable())
        })
    })
}

fn negotiate() -> Request {
    Request::new(Verb::Source, Iri::parse("urn:test:negotiate").unwrap())
        .with_arg("target", ArgRef::Inline(b"urn:test:table".to_vec()))
        .with_arg("as", ArgRef::Inline(JSON.as_bytes().to_vec()))
}

fn fixed(runs: Arc<AtomicUsize>) -> EndpointSpace {
    EndpointSpace::new()
        .bind(Exact::new("urn:test:table"), table())
        .bind(Exact::new("urn:test:negotiate"), negotiator(runs))
}

fn with_csv_json() -> Arc<dyn Space> {
    Arc::new(EndpointSpace::new().bind(
        Exact::new("urn:test:csv-json"),
        transreptor("csv-json", CSV, JSON),
    ))
}

/// THE GAP, CLOSED. The changing space is consulted AFTER the fixed one, so no request of the
/// negotiator's resolution ever reaches it: `urn:test:negotiate` and `urn:test:table` both
/// hit the fixed space first. The selection walks it all the same, finds no plan, and the
/// negotiator caches the csv. A transreptor then arrives by a swap (which cuts the space's
/// own thread and `urn:kernel:bindings`). The answer selected, so it hangs from
/// `urn:kernel:bindings`: the swap drops it, the negotiator runs again, and it converts.
#[test]
fn a_cached_no_plan_answer_is_dropped_by_the_arrival_of_a_transreptor() {
    let runs = Arc::new(AtomicUsize::new(0));
    let late = Arc::new(Swappable::new("late"));
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(fixed(runs.clone())) as Arc<dyn Space>,
        late.clone() as Arc<dyn Space>,
    ])));
    let root = Capability::root();

    assert!(
        kernel.select_transreptor(CSV, JSON).is_none(),
        "no plan yet"
    );
    let before = block_on(kernel.issue(negotiate(), &root)).unwrap();
    assert_eq!(
        before.repr_type.media_type, CSV,
        "no plan: the csv as served"
    );
    assert!(kernel.is_cached(&negotiate(), &root));
    assert!(
        before.threads().contains(&BINDINGS_THREAD.into()),
        "a selection hangs the answer from urn:kernel:bindings"
    );

    late.swap(&kernel, with_csv_json());
    let plan = kernel
        .select_transreptor(CSV, JSON)
        .expect("a plan exists now");
    assert_eq!(plan[0].endpoint, "urn:test:csv-json");

    assert!(
        !kernel.is_cached(&negotiate(), &root),
        "the swap dropped the no-plan answer"
    );
    let fresh = block_on(kernel.issue(negotiate(), &root)).unwrap();
    assert_eq!(
        fresh.repr_type.media_type, JSON,
        "the fresh evaluation converts"
    );
    assert_eq!(fresh.bytes, b"by csv-json");
    assert_eq!(runs.load(Ordering::SeqCst), 2, "the negotiator ran again");

    // The host's documented means works too: `bindings_changed` alone drops it.
    assert!(kernel.is_cached(&negotiate(), &root));
    kernel.bindings_changed();
    assert!(
        !kernel.is_cached(&negotiate(), &root),
        "bindings_changed drops it"
    );
}

/// THE CONTROL. The same arrangement with the changing space consulted FIRST. Now the
/// negotiator's own resolution reaches it and misses, the kernel hangs the answer from the
/// space's thread (ledger #3916), and the swap drops it. Sound here, but by the accident of
/// order: what saved it is a recorded miss on a NAME, not the selection.
#[test]
fn today_the_same_answer_is_dropped_when_the_changing_space_is_consulted_first() {
    let runs = Arc::new(AtomicUsize::new(0));
    let early = Arc::new(Swappable::new("early"));
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![
        early.clone() as Arc<dyn Space>,
        Arc::new(fixed(runs.clone())) as Arc<dyn Space>,
    ])));
    let root = Capability::root();

    let before = block_on(kernel.issue(negotiate(), &root)).unwrap();
    assert_eq!(before.repr_type.media_type, CSV);
    assert!(kernel.is_cached(&negotiate(), &root));

    early.swap(&kernel, with_csv_json());
    assert!(
        !kernel.is_cached(&negotiate(), &root),
        "the swap dropped it"
    );
    let after = block_on(kernel.issue(negotiate(), &root)).unwrap();
    assert_eq!(after.repr_type.media_type, JSON);
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

/// THE SAME GAP WITH A PLAN, CLOSED. First only a two-step route exists (csv → turtle →
/// json). A direct csv → json transreptor then arrives in the space consulted last.
/// Selection prefers the direct step; the swap drops the old route's answer, and the fresh
/// evaluation is converted by the new transreptor.
#[test]
fn a_cached_converted_answer_is_dropped_by_the_arrival_of_a_preferred_plan() {
    let runs = Arc::new(AtomicUsize::new(0));
    let late = Arc::new(Swappable::new("late"));
    let fixed = fixed(runs.clone())
        .bind(
            Exact::new("urn:test:csv-turtle"),
            transreptor("csv-turtle", CSV, TURTLE),
        )
        .bind(
            Exact::new("urn:test:turtle-json"),
            transreptor("turtle-json", TURTLE, JSON),
        );
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(fixed) as Arc<dyn Space>,
        late.clone() as Arc<dyn Space>,
    ])));
    let root = Capability::root();

    let before = block_on(kernel.issue(negotiate(), &root)).unwrap();
    assert_eq!(before.bytes, b"by turtle-json", "the two-step route");

    late.swap(&kernel, with_csv_json());
    let plan = kernel.select_transreptor(CSV, JSON).expect("a plan");
    assert_eq!(plan.len(), 1, "the direct step is preferred now");
    assert_eq!(plan[0].endpoint, "urn:test:csv-json");

    assert!(
        !kernel.is_cached(&negotiate(), &root),
        "the old route's answer is dropped"
    );
    let fresh = block_on(kernel.issue(negotiate(), &root)).unwrap();
    assert_eq!(
        fresh.bytes, b"by csv-json",
        "the fresh evaluation takes the direct step"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

// ---- select_action ------------------------------------------------------------------------

/// An action selectable when a `urn:class:Doc` is present.
fn doc_action(id: &'static str) -> FnEndpoint {
    FnEndpoint::new(id, |_: &Invocation<'_>| {
        Ok(Representation::new(
            ReprType::new("text/plain"),
            b"summary".to_vec(),
        ))
    })
    .with_description(
        Description::new(id)
            .verb(Verb::Source)
            .input(ArgSpec::new("doc").class("urn:class:Doc")),
    )
}

/// Returns the actions its chain offers for a document, the kernel's own argument-free
/// operations left out. Cacheable.
fn offers(runs: Arc<AtomicUsize>) -> FnEndpoint {
    FnEndpoint::new("offers", move |inv| {
        runs.fetch_add(1, Ordering::SeqCst);
        let mut offered: Vec<String> = inv
            .select_action(&["urn:class:Doc"])
            .into_iter()
            .map(|m| m.endpoint)
            .filter(|e| !e.starts_with("urn:kernel:"))
            .collect();
        offered.sort();
        Ok(
            Representation::new(ReprType::new("text/plain"), offered.join(",").into_bytes())
                .cacheable(),
        )
    })
}

/// The no-plan case for `select_action`: the list is cached empty, a matching action is
/// bound in the space consulted last, and the swap drops the list.
#[test]
fn a_cached_action_list_is_dropped_by_the_arrival_of_a_matching_action() {
    let runs = Arc::new(AtomicUsize::new(0));
    let late = Arc::new(Swappable::new("late"));
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(EndpointSpace::new().bind(Exact::new("urn:test:offers"), offers(runs.clone())))
            as Arc<dyn Space>,
        late.clone() as Arc<dyn Space>,
    ])));
    let root = Capability::root();
    let ask = || Request::new(Verb::Source, Iri::parse("urn:test:offers").unwrap());

    let before = block_on(kernel.issue(ask(), &root)).unwrap();
    assert_eq!(before.bytes, b"", "nothing to offer yet");
    assert!(kernel.is_cached(&ask(), &root));

    late.swap(
        &kernel,
        Arc::new(
            EndpointSpace::new().bind(Exact::new("urn:test:summarize"), doc_action("summarize")),
        ),
    );
    assert!(
        !kernel.is_cached(&ask(), &root),
        "the swap dropped the list"
    );
    let fresh = block_on(kernel.issue(ask(), &root)).unwrap();
    assert_eq!(fresh.bytes, b"urn:test:summarize");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

// ---- Where the selection looked: a corridor, a confinement ---------------------------------

/// A selection inside a host-injected corridor: the corridor holds the negotiator, its
/// target and, consulted last, the space that changes. The root holds nothing. The swap
/// inside the corridor drops the answer cached under the corridor.
#[test]
fn a_selection_inside_an_injected_corridor_is_dropped_by_a_change_in_the_corridor() {
    let runs = Arc::new(AtomicUsize::new(0));
    let late = Arc::new(Swappable::new("late"));
    let corridor: Arc<dyn Space> = Arc::new(Fallback::new(vec![
        Arc::new(fixed(runs.clone())) as Arc<dyn Space>,
        late.clone() as Arc<dyn Space>,
    ]));
    let scope = Scope::empty().with_named(Iri::parse("urn:ctx:negotiation").unwrap(), corridor);
    let kernel = Kernel::new(Arc::new(EndpointSpace::new()));
    let root = Capability::root();

    let before = block_on(kernel.issue_in(negotiate(), &root, scope.clone())).unwrap();
    assert_eq!(before.repr_type.media_type, CSV, "no plan in the corridor");
    assert!(kernel.is_cached_in(&negotiate(), &root, &scope));

    late.swap(&kernel, with_csv_json());
    assert!(
        !kernel.is_cached_in(&negotiate(), &root, &scope),
        "the swap in the corridor dropped it"
    );
    let fresh = block_on(kernel.issue_in(negotiate(), &root, scope.clone())).unwrap();
    assert_eq!(fresh.bytes, b"by csv-json");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

/// A selection inside a `confine`: the negotiator runs confined to a box holding its target
/// and, consulted last, the space that changes. The root's transreptors are out of its reach;
/// the swap inside the box drops the answer.
#[test]
fn a_selection_inside_a_confine_is_dropped_by_a_change_in_the_box() {
    let runs = Arc::new(AtomicUsize::new(0));
    let late = Arc::new(Swappable::new("late"));
    let boxed: Arc<dyn Space> = Arc::new(Fallback::new(vec![
        Arc::new(EndpointSpace::new().bind(Exact::new("urn:test:table"), table()))
            as Arc<dyn Space>,
        late.clone() as Arc<dyn Space>,
    ]));
    let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind_arc(
        Exact::new("urn:test:negotiate"),
        Arc::new(Confine::new(
            Iri::parse("urn:ctx:box").unwrap(),
            boxed,
            Arc::new(negotiator(runs.clone())),
        )),
    )));
    let root = Capability::root();

    let before = block_on(kernel.issue(negotiate(), &root)).unwrap();
    assert_eq!(before.repr_type.media_type, CSV, "no plan in the box");
    assert!(kernel.is_cached(&negotiate(), &root));

    late.swap(&kernel, with_csv_json());
    assert!(
        !kernel.is_cached(&negotiate(), &root),
        "the swap in the box dropped it"
    );
    let fresh = block_on(kernel.issue(negotiate(), &root)).unwrap();
    assert_eq!(fresh.bytes, b"by csv-json");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

// ---- A cached miss ------------------------------------------------------------------------

/// Answers `NotFound` when no plan exists, and the converted table otherwise.
fn strict() -> AsyncFnEndpoint {
    AsyncFnEndpoint::new("strict", |inv| {
        Box::pin(async move {
            let answer = inv.source(&Iri::parse("urn:test:table").unwrap()).await?;
            let Some(plan) = inv.select_transreptor(CSV, JSON) else {
                return Err(Error::NotFound(
                    "no plan from text/csv to application/json".into(),
                ));
            };
            let converted = inv.transrept(answer.into_body(), &plan).await?;
            let bytes = inv.collect(converted.bytes).await?;
            Ok(Representation::new(converted.repr_type, bytes.to_vec()).cacheable())
        })
    })
}

/// Sources `urn:test:strict` and caches a fallback over its `NotFound`.
fn with_fallback(runs: Arc<AtomicUsize>) -> AsyncFnEndpoint {
    AsyncFnEndpoint::new("with-fallback", move |inv| {
        let runs = runs.clone();
        Box::pin(async move {
            runs.fetch_add(1, Ordering::SeqCst);
            match inv.source(&Iri::parse("urn:test:strict").unwrap()).await {
                Err(Error::NotFound(_)) => Ok(Representation::new(
                    ReprType::new("text/plain"),
                    b"fallback".to_vec(),
                )
                .cacheable()),
                other => other,
            }
        })
    })
}

/// A miss answered after selecting carries `urn:kernel:bindings` to the composite that
/// catches it, so a fallback cached over "no plan" is dropped when a plan arrives.
#[test]
fn a_fallback_cached_over_a_no_plan_miss_is_dropped_by_the_arrival_of_a_plan() {
    let runs = Arc::new(AtomicUsize::new(0));
    let late = Arc::new(Swappable::new("late"));
    let fixed = EndpointSpace::new()
        .bind(Exact::new("urn:test:table"), table())
        .bind(Exact::new("urn:test:strict"), strict())
        .bind(Exact::new("urn:test:fallback"), with_fallback(runs.clone()));
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(fixed) as Arc<dyn Space>,
        late.clone() as Arc<dyn Space>,
    ])));
    let root = Capability::root();
    let ask = || Request::new(Verb::Source, Iri::parse("urn:test:fallback").unwrap());

    let before = block_on(kernel.issue(ask(), &root)).unwrap();
    assert_eq!(before.bytes, b"fallback");
    assert!(kernel.is_cached(&ask(), &root));

    late.swap(&kernel, with_csv_json());
    assert!(
        !kernel.is_cached(&ask(), &root),
        "the swap dropped the fallback"
    );
    let fresh = block_on(kernel.issue(ask(), &root)).unwrap();
    assert_eq!(fresh.bytes, b"by csv-json");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

// ---- No selection, no new dependency ------------------------------------------------------

/// An answer whose run made no selection does not hang from `urn:kernel:bindings`: a swap of
/// a space its resolution never reached, and `bindings_changed`, leave it cached.
#[test]
fn an_answer_that_made_no_selection_is_not_dropped_by_a_binding_change() {
    let runs = Arc::new(AtomicUsize::new(0));
    let late = Arc::new(Swappable::new("late"));
    let counted = runs.clone();
    let plain = AsyncFnEndpoint::new("plain", move |inv| {
        let runs = counted.clone();
        Box::pin(async move {
            runs.fetch_add(1, Ordering::SeqCst);
            let answer = inv.source(&Iri::parse("urn:test:table").unwrap()).await?;
            Ok(answer.cacheable())
        })
    });
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:test:table"), table())
                .bind(Exact::new("urn:test:plain"), plain),
        ) as Arc<dyn Space>,
        late.clone() as Arc<dyn Space>,
    ])));
    let root = Capability::root();
    let ask = || Request::new(Verb::Source, Iri::parse("urn:test:plain").unwrap());

    let before = block_on(kernel.issue(ask(), &root)).unwrap();
    assert!(!before.threads().contains(&BINDINGS_THREAD.into()));
    assert!(kernel.is_cached(&ask(), &root));

    late.swap(&kernel, with_csv_json());
    kernel.bindings_changed();
    assert!(
        kernel.is_cached(&ask(), &root),
        "no selection: still cached"
    );
    block_on(kernel.issue(ask(), &root)).unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 1, "served from the cache");
}
