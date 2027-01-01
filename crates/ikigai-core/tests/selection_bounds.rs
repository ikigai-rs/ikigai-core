//! An answer that selected over a passing or bounded failure does not outlive it (ledger
//! #5548): `Invocation::select_action` and `select_transreptor*` meet the bound of what the
//! walk failed to read into the expiry of the answer, and a failure answered after selecting
//! carries that bound to the composite that catches it.
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::executor::block_on;
use ikigai_core::{
    Absence, ArgRef, ArgSpec, Capability, Clock, ContractCaching, DescribeOutcome, Description,
    Endpoint, EndpointSpace, Enumeration, Error, Exact, Expiry, Fallback, FnEndpoint, Gap,
    GapReason, Invocation, Iri, Issuer, Kernel, MetaRenderer, Persistence, ReprType,
    Representation, Request, Resolution, Resolved, Scope, Space, SpaceEntry, Time, TraceEvent,
    Tracer, TransreptionPolicy, Unresolved, UnresolvedReason, Verb, UNCACHED_NOTE,
};

const CLASS: &str = "urn:test:Class";

/// A door whose description the test sets: a peer's answer, a timeout, a "not found".
struct Peer(Arc<Mutex<DescribeOutcome>>);

#[async_trait]
impl Endpoint for Peer {
    async fn invoke(&self, _: &Invocation<'_>) -> ikigai_core::Result<Representation> {
        unreachable!("the tests only select over it")
    }

    fn name(&self) -> &str {
        "peer"
    }

    fn describe(&self) -> Description {
        Description::new("stand-in").verb(Verb::Source)
    }

    fn describe_outcome(&self) -> DescribeOutcome {
        self.0.lock().unwrap().clone()
    }
}

struct Hands(Arc<Mutex<u64>>);
impl Clock for Hands {
    fn now(&self) -> Time {
        Time::from_millis(*self.0.lock().unwrap())
    }
}

#[derive(Default)]
struct Collect(Mutex<Vec<TraceEvent>>);
impl Tracer for Collect {
    fn record(&self, event: TraceEvent) {
        self.0.lock().unwrap().push(event);
    }
}

fn timeout() -> DescribeOutcome {
    DescribeOutcome::Unresolved(Unresolved::new(UnresolvedReason::Timeout))
}

fn action() -> Description {
    Description::new("peer")
        .verb(Verb::Source)
        .input(ArgSpec::new("about").class(CLASS))
}

fn transreption(id: &str, from: &str, to: &str) -> Description {
    Description::new(id)
        .verb(Verb::Source)
        .input(ArgSpec::new("content"))
        .input(ArgSpec::new("as"))
        .transreptor([from], [to])
}

fn plain(bytes: impl Into<Vec<u8>>) -> Representation {
    Representation::new(ReprType::new("text/plain"), bytes.into()).cacheable()
}

fn source(target: &str) -> Request {
    Request::new(Verb::Source, Iri::parse(target).unwrap())
}

fn read(kernel: &Kernel, target: &str) -> Representation {
    block_on(kernel.issue(source(target), &Capability::root())).unwrap()
}

fn text(kernel: &Kernel, target: &str) -> String {
    String::from_utf8(read(kernel, target).bytes).unwrap()
}

fn uncached_note(kernel: &Kernel, target: &str) -> Option<String> {
    let collect = Arc::new(Collect::default());
    block_on(kernel.issue_traced(source(target), &Capability::root(), collect.clone())).unwrap();
    let events = collect.0.lock().unwrap();
    let event = events.iter().rev().find(|e| e.target == target).unwrap();
    event
        .notes
        .iter()
        .find(|(k, _)| k == UNCACHED_NOTE)
        .map(|(_, v)| v.clone())
}

/// Counts its runs and answers how many actions fit [`CLASS`].
/// Sources its target and answers its bytes, or `fallback` for a `NotFound`.
struct Over(&'static str);

#[async_trait]
impl Endpoint for Over {
    async fn invoke(&self, inv: &Invocation<'_>) -> ikigai_core::Result<Representation> {
        match inv.source(&Iri::parse(self.0).unwrap()).await {
            Ok(answer) => Ok(plain(answer.bytes)),
            Err(Error::NotFound(_)) => Ok(plain("fallback")),
            Err(other) => Err(other),
        }
    }

    fn name(&self) -> &str {
        "over"
    }
}

fn menu(runs: Arc<AtomicU32>) -> FnEndpoint {
    FnEndpoint::new("menu", move |inv| {
        runs.fetch_add(1, Ordering::SeqCst);
        Ok(plain(inv.select_action(&[CLASS]).len().to_string()))
    })
}

#[test]
fn a_selection_over_a_timeout_is_uncached_and_the_note_says_why() {
    let state = Arc::new(Mutex::new(timeout()));
    let runs = Arc::new(AtomicU32::new(0));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:peer:door"), Peer(state.clone()))
            .bind(Exact::new("urn:test:menu"), menu(runs.clone())),
    ));
    let answer = read(&kernel, "urn:test:menu");
    assert_eq!(answer.bytes, b"0");
    assert_eq!(answer.expiry, Expiry::Always);
    assert!(!kernel.is_cached(&source("urn:test:menu"), &Capability::root()));
    assert_eq!(
        uncached_note(&kernel, "urn:test:menu").as_deref(),
        Some("failed urn:kernel:bindings")
    );
    *state.lock().unwrap() = DescribeOutcome::Described(action());
    assert_eq!(text(&kernel, "urn:test:menu"), "1");
    // Recovered: the answer holds until a rebind again.
    let before = runs.load(Ordering::SeqCst);
    assert_eq!(read(&kernel, "urn:test:menu").expiry, Expiry::Never);
    assert_eq!(runs.load(Ordering::SeqCst), before, "served from the cache");
}

/// "No plan", chosen because the only transreptor timed out, is not kept.
#[test]
fn no_plan_over_a_timed_out_transreptor_is_recomputed_when_it_recovers() {
    let state = Arc::new(Mutex::new(timeout()));
    let planner = FnEndpoint::new("planner", |inv| {
        let plan = inv.select_transreptor("text/a", "text/b");
        Ok(plain(
            plan.map(|p| p[0].endpoint.clone())
                .unwrap_or_else(|| "none".into()),
        ))
    });
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:peer:a-b"), Peer(state.clone()))
            .bind(Exact::new("urn:test:plan"), planner),
    ));
    assert_eq!(text(&kernel, "urn:test:plan"), "none");
    *state.lock().unwrap() =
        DescribeOutcome::Described(transreption("urn:peer:a-b", "text/a", "text/b"));
    assert_eq!(text(&kernel, "urn:test:plan"), "urn:peer:a-b");
}

/// A two-hop plan chosen because the direct hop's description timed out is not kept, under
/// `select_transreptor` and `select_transreptor_with` alike.
#[test]
fn a_longer_plan_chosen_over_a_timed_out_hop_is_recomputed_when_it_recovers() {
    fn hop(id: &'static str, from: &str, to: &str) -> FnEndpoint {
        FnEndpoint::new(id, |_| Ok(plain(""))).with_description(transreption(id, from, to))
    }
    let state = Arc::new(Mutex::new(timeout()));
    let steps = |plan: Option<Vec<ikigai_core::TransreptionStep>>| {
        plain(
            plan.unwrap_or_default()
                .iter()
                .map(|step| step.endpoint.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        )
    };
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:peer:a-b"), Peer(state.clone()))
            .bind(
                Exact::new("urn:t:a-ttl"),
                hop("urn:t:a-ttl", "text/a", "text/turtle"),
            )
            .bind(
                Exact::new("urn:t:ttl-b"),
                hop("urn:t:ttl-b", "text/turtle", "text/b"),
            )
            .bind(
                Exact::new("urn:test:plan"),
                FnEndpoint::new("plan", move |inv| {
                    Ok(steps(inv.select_transreptor("text/a", "text/b")))
                }),
            )
            .bind(
                Exact::new("urn:test:plan-with"),
                FnEndpoint::new("plan-with", move |inv| {
                    Ok(steps(inv.select_transreptor_with(
                        "text/a",
                        "text/b",
                        &TransreptionPolicy::lossless(),
                    )))
                }),
            ),
    ));
    for target in ["urn:test:plan", "urn:test:plan-with"] {
        assert_eq!(text(&kernel, target), "urn:t:a-ttl urn:t:ttl-b", "{target}");
    }
    *state.lock().unwrap() =
        DescribeOutcome::Described(transreption("urn:peer:a-b", "text/a", "text/b"));
    for target in ["urn:test:plan", "urn:test:plan-with"] {
        assert_eq!(text(&kernel, target), "urn:peer:a-b", "{target}");
    }
}

/// A peer's "not found" that holds for 7 seconds: the answer chosen over it is served until
/// then, on the kernel's clock, and recomputed after.
#[test]
fn a_peers_bounded_not_found_holds_the_answer_for_its_time() {
    let bound = ContractCaching::MaxAge(Duration::from_secs(7));
    let state = Arc::new(Mutex::new(DescribeOutcome::Absent(
        Absence::Unbound,
        Persistence::For(bound),
    )));
    let runs = Arc::new(AtomicU32::new(0));
    let now = Arc::new(Mutex::new(1_000));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:peer:door"), Peer(state.clone()))
            .bind(Exact::new("urn:test:menu"), menu(runs.clone())),
    ))
    .with_clock(Arc::new(Hands(now.clone())));
    let answer = read(&kernel, "urn:test:menu");
    assert_eq!(answer.bytes, b"0");
    assert_eq!(answer.expiry, Expiry::At(Time::from_millis(8_000)));
    *state.lock().unwrap() = DescribeOutcome::Described(action());
    *now.lock().unwrap() = 7_999;
    assert_eq!(
        text(&kernel, "urn:test:menu"),
        "0",
        "served until the bound"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    *now.lock().unwrap() = 8_000;
    assert_eq!(text(&kernel, "urn:test:menu"), "1", "recomputed after it");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

/// A composite over the selecting endpoint meets its expiry like any sub-answer's, so it is
/// recomputed too; and a `NotFound` the selecting endpoint answers carries the bound to the
/// composite that catches it.
#[test]
fn a_composite_over_a_selection_is_recomputed_too() {
    let state = Arc::new(Mutex::new(timeout()));
    let finder = FnEndpoint::new("finder", |inv| {
        let found = inv.select_action(&[CLASS]);
        match found.first() {
            Some(m) => Ok(plain(m.endpoint.clone())),
            None => Err(Error::NotFound("no action fits".into())),
        }
    });
    let runs = Arc::new(AtomicU32::new(0));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:peer:door"), Peer(state.clone()))
            .bind(Exact::new("urn:test:menu"), menu(runs))
            .bind(Exact::new("urn:test:finder"), finder)
            .bind(Exact::new("urn:test:over-menu"), Over("urn:test:menu"))
            .bind(Exact::new("urn:test:over-finder"), Over("urn:test:finder")),
    ));
    let over_menu = read(&kernel, "urn:test:over-menu");
    let over_finder = read(&kernel, "urn:test:over-finder");
    assert_eq!(
        (over_menu.bytes.as_slice(), over_finder.bytes.as_slice()),
        (&b"0"[..], &b"fallback"[..])
    );
    assert_eq!(
        (over_menu.expiry, over_finder.expiry),
        (Expiry::Always, Expiry::Always)
    );
    *state.lock().unwrap() = DescribeOutcome::Described(action());
    assert_eq!(text(&kernel, "urn:test:over-menu"), "1");
    assert_eq!(text(&kernel, "urn:test:over-finder"), "urn:peer:door");
}

/// The bounded `NotFound` case: the fallback is kept exactly as long as the peer said.
#[test]
fn a_caught_not_found_after_a_bounded_selection_carries_the_bound() {
    let state = Arc::new(Mutex::new(DescribeOutcome::Absent(
        Absence::Unbound,
        Persistence::For(ContractCaching::MaxAge(Duration::from_secs(7))),
    )));
    let now = Arc::new(Mutex::new(1_000));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:peer:door"), Peer(state.clone()))
            .bind(
                Exact::new("urn:test:finder"),
                FnEndpoint::new("finder", |inv| match inv.select_action(&[CLASS]).first() {
                    Some(m) => Ok(plain(m.endpoint.clone())),
                    None => Err(Error::NotFound("no action fits".into())),
                }),
            )
            .bind(Exact::new("urn:test:over"), Over("urn:test:finder")),
    ))
    .with_clock(Arc::new(Hands(now.clone())));
    let answer = read(&kernel, "urn:test:over");
    assert_eq!(answer.bytes, b"fallback");
    assert_eq!(answer.expiry, Expiry::At(Time::from_millis(8_000)));
    *state.lock().unwrap() = DescribeOutcome::Described(action());
    *now.lock().unwrap() = 7_999;
    assert_eq!(text(&kernel, "urn:test:over"), "fallback");
    *now.lock().unwrap() = 8_000;
    assert_eq!(text(&kernel, "urn:test:over"), "urn:peer:door");
}

/// Healthy doors, one of them with a volatile contract: the selection holds until a rebind,
/// as before. Only what FAILED bounds it.
#[test]
fn a_selection_over_healthy_doors_stays_cacheable_until_a_rebind() {
    let runs = Arc::new(AtomicU32::new(0));
    let door = |id: &'static str, volatile: bool| {
        let description = Description::new(id)
            .verb(Verb::Source)
            .input(ArgSpec::new("about").class(CLASS));
        FnEndpoint::new(id, |_| Ok(plain(""))).with_description(if volatile {
            description.contract_volatile()
        } else {
            description
        })
    };
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:test:steady"), door("steady", false))
            .bind(Exact::new("urn:test:volatile"), door("volatile", true))
            .bind(Exact::new("urn:test:menu"), menu(runs.clone())),
    ));
    let answer = read(&kernel, "urn:test:menu");
    assert_eq!(answer.bytes, b"2");
    assert_eq!(answer.expiry, Expiry::Never);
    assert!(kernel.is_cached(&source("urn:test:menu"), &Capability::root()));
    assert_eq!(text(&kernel, "urn:test:menu"), "2");
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    kernel.bindings_changed();
    assert_eq!(text(&kernel, "urn:test:menu"), "2");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

/// An endpoint that never selects is not bounded by a door it never asked about.
#[test]
fn an_endpoint_that_never_selects_is_unchanged() {
    let runs = Arc::new(AtomicU32::new(0));
    let counted = runs.clone();
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(
                Exact::new("urn:peer:door"),
                Peer(Arc::new(Mutex::new(timeout()))),
            )
            .bind(
                Exact::new("urn:test:plain"),
                FnEndpoint::new("plain", move |_| {
                    counted.fetch_add(1, Ordering::SeqCst);
                    Ok(plain("same"))
                }),
            ),
    ));
    let answer = read(&kernel, "urn:test:plain");
    assert_eq!(answer.expiry, Expiry::Never);
    assert_eq!(text(&kernel, "urn:test:plain"), "same");
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

/// An issuer written before the bounded methods existed compiles and reports no bound.
#[test]
fn the_default_bounded_methods_report_no_bound() {
    struct Old;
    #[async_trait]
    impl ikigai_core::Issuer for Old {
        async fn issue(&self, _: Request, _: &Capability) -> ikigai_core::Result<Representation> {
            Err(Error::NotFound("nothing".into()))
        }
    }
    let scope = ikigai_core::Scope::empty();
    assert_eq!(
        ikigai_core::Issuer::select_action_in_bounded(&Old, &[CLASS], &scope),
        (Vec::new(), Persistence::UntilRebind)
    );
    assert_eq!(
        ikigai_core::Issuer::select_transreptor_in_bounded(&Old, "text/a", "text/b", &scope),
        (None, Persistence::UntilRebind)
    );
}

// ---- Second round (ledger #5548): a Meta with no plan, template doors, and four faults. ----

const RDF: &str = "application/rdf+xml";

fn bounded_absence() -> DescribeOutcome {
    DescribeOutcome::Absent(
        Absence::Unbound,
        Persistence::For(ContractCaching::MaxAge(Duration::from_secs(7))),
    )
}

/// A Turtle to RDF/XML converter whose description the test sets.
struct Converter(Arc<Mutex<DescribeOutcome>>);

#[async_trait]
impl Endpoint for Converter {
    async fn invoke(&self, _: &Invocation<'_>) -> ikigai_core::Result<Representation> {
        Ok(Representation::new(ReprType::new(RDF), b"rdf".to_vec()).cacheable())
    }

    fn name(&self) -> &str {
        "converter"
    }

    fn describe(&self) -> Description {
        Description::new("stand-in").verb(Verb::Source)
    }

    fn describe_outcome(&self) -> DescribeOutcome {
        self.0.lock().unwrap().clone()
    }
}

fn converter() -> DescribeOutcome {
    DescribeOutcome::Described(transreption("urn:peer:ttl-rdf", "text/turtle", RDF))
}

/// Renders Turtle only, so every other face goes through a transreption plan.
struct TurtleOnly;
impl MetaRenderer for TurtleOnly {
    fn render(&self, d: &Description, target: &ReprType) -> ikigai_core::Result<Representation> {
        if target.media_type == "text/turtle" {
            return Ok(Representation::new(
                ReprType::new("text/turtle"),
                format!("<{}> a <urn:test:Door> .", d.id).into_bytes(),
            ));
        }
        Err(Error::NotFound(target.media_type.clone()))
    }
}

fn meta_rdf(target: &str) -> Request {
    Request::new(Verb::Meta, Iri::parse(target).unwrap())
        .with_arg("as", ArgRef::Inline(RDF.as_bytes().to_vec()))
}

/// Answers the RDF/XML face of `urn:test:thing` as its own bytes.
fn over_meta() -> ikigai_core::AsyncFnEndpoint {
    ikigai_core::AsyncFnEndpoint::new("over-meta", |inv| {
        Box::pin(async move {
            let face = inv.issue(meta_rdf("urn:test:thing")).await?;
            Ok(plain(face.repr_type.media_type.clone()))
        })
    })
}

fn meta_kernel(state: &Arc<Mutex<DescribeOutcome>>) -> Kernel {
    let space = EndpointSpace::new()
        .bind(Exact::new("urn:peer:ttl-rdf"), Converter(state.clone()))
        .bind(
            Exact::new("urn:test:thing"),
            FnEndpoint::new("thing", |_| Ok(plain("thing")))
                .with_description(Description::new("thing").verb(Verb::Source)),
        )
        .bind(Exact::new("urn:test:over-meta"), over_meta());
    Kernel::with_meta_renderer(Arc::new(space), Arc::new(TurtleOnly))
}

fn meta_face(kernel: &Kernel) -> (String, Expiry) {
    let face = block_on(kernel.issue(meta_rdf("urn:test:thing"), &Capability::root())).unwrap();
    (face.repr_type.media_type, face.expiry)
}

/// A Meta that found no plan because its converter's description failed for 7 seconds
/// answers the canonical Turtle for 7 seconds, not until a rebind; and so does a
/// composite over it.
#[test]
fn a_meta_with_no_plan_over_a_bounded_failure_holds_for_the_bound() {
    let state = Arc::new(Mutex::new(bounded_absence()));
    let now = Arc::new(Mutex::new(1_000));
    let kernel = meta_kernel(&state).with_clock(Arc::new(Hands(now.clone())));
    let deadline = Expiry::At(Time::from_millis(8_000));
    assert_eq!(meta_face(&kernel), ("text/turtle".into(), deadline));
    let over = read(&kernel, "urn:test:over-meta");
    assert_eq!(
        (over.bytes.as_slice(), over.expiry),
        (&b"text/turtle"[..], deadline)
    );
    *state.lock().unwrap() = converter();
    *now.lock().unwrap() = 7_999;
    assert_eq!(
        meta_face(&kernel).0,
        "text/turtle",
        "served until the bound"
    );
    assert_eq!(text(&kernel, "urn:test:over-meta"), "text/turtle");
    *now.lock().unwrap() = 8_000;
    assert_eq!(meta_face(&kernel).0, RDF, "recomputed after it");
    assert_eq!(text(&kernel, "urn:test:over-meta"), RDF);
}

/// The same with a timeout: the Turtle is not kept, and the next read after the converter
/// recovers answers RDF/XML, directly and through a composite.
#[test]
fn a_meta_with_no_plan_over_a_timeout_is_not_kept() {
    let state = Arc::new(Mutex::new(timeout()));
    let kernel = meta_kernel(&state);
    assert_eq!(meta_face(&kernel), ("text/turtle".into(), Expiry::Always));
    assert_eq!(read(&kernel, "urn:test:over-meta").expiry, Expiry::Always);
    *state.lock().unwrap() = converter();
    assert_eq!(meta_face(&kernel).0, RDF);
    assert_eq!(text(&kernel, "urn:test:over-meta"), RDF);
}

/// A mount that lists `n` template doors, each a transreptor behind a peer the test sets,
/// and counts how often one is described.
struct Templates {
    n: usize,
    state: Arc<Mutex<DescribeOutcome>>,
    described: Arc<AtomicU32>,
}

struct Counted(Arc<Mutex<DescribeOutcome>>, Arc<AtomicU32>);

#[async_trait]
impl Endpoint for Counted {
    async fn invoke(&self, _: &Invocation<'_>) -> ikigai_core::Result<Representation> {
        Ok(plain("templated"))
    }
    fn name(&self) -> &str {
        "templated"
    }
    fn describe(&self) -> Description {
        self.1.fetch_add(1, Ordering::SeqCst);
        Description::new("stand-in").verb(Verb::Source)
    }
    fn describe_outcome(&self) -> DescribeOutcome {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0.lock().unwrap().clone()
    }
}

impl Space for Templates {
    fn resolve(&self, request: &Request, _: &Scope) -> Resolution {
        match request.target.as_str().starts_with("urn:tpl:") {
            true => Resolution::Hit(Resolved::new(
                Arc::new(Counted(self.state.clone(), self.described.clone())),
                Default::default(),
            )),
            false => Resolution::Miss,
        }
    }
    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        Some(
            (0..self.n)
                .map(|i| SpaceEntry::new(format!("urn:tpl:{i}:{{id}}"), "templated"))
                .collect(),
        )
    }
}

fn planner() -> FnEndpoint {
    FnEndpoint::new("planner", |inv| {
        Ok(plain(
            inv.select_transreptor("text/a", "text/b")
                .map(|p| p[0].endpoint.clone())
                .unwrap_or_else(|| "none".into()),
        ))
    })
}

fn template_kernel(state: DescribeOutcome, exact: bool) -> (Kernel, Arc<AtomicU32>) {
    let described = Arc::new(AtomicU32::new(0));
    let mut space = EndpointSpace::new().bind(Exact::new("urn:test:plan"), planner());
    if exact {
        space = space.bind(
            Exact::new("urn:t:a-b"),
            FnEndpoint::new("a-b", |_| Ok(plain(""))).with_description(transreption(
                "urn:t:a-b",
                "text/a",
                "text/b",
            )),
        );
    }
    let templates = Templates {
        n: 3,
        state: Arc::new(Mutex::new(state)),
        described: described.clone(),
    };
    let root: Vec<Arc<dyn Space>> = vec![Arc::new(space), Arc::new(templates)];
    (Kernel::new(Arc::new(Fallback::new(root))), described)
}

/// Transreptor selection never describes a template door: it could never be a step.
#[test]
fn transreptor_selection_describes_no_template_door() {
    let (kernel, described) = template_kernel(timeout(), true);
    assert_eq!(text(&kernel, "urn:test:plan"), "urn:t:a-b");
    assert_eq!(described.load(Ordering::SeqCst), 0);
}

/// A template door that times out does not bound a plan it could never be part of.
#[test]
fn a_failing_template_does_not_bound_a_plan() {
    let (kernel, _) = template_kernel(timeout(), true);
    let answer = read(&kernel, "urn:test:plan");
    assert_eq!(answer.bytes, b"urn:t:a-b");
    assert_eq!(answer.expiry, Expiry::Never);
}

/// A template transreptor that describes itself well is still never a step.
#[test]
fn a_template_transreptor_stays_out_of_plans() {
    let (kernel, _) = template_kernel(
        DescribeOutcome::Described(transreption("urn:tpl:0:{id}", "text/a", "text/b")),
        false,
    );
    assert_eq!(text(&kernel, "urn:test:plan"), "none");
}

/// A space that could not list its doors (a `Gap`) bounds the answer as a timed-out
/// description does.
#[test]
fn a_failed_listing_bounds_the_answer() {
    struct PartialListing;
    impl Space for PartialListing {
        fn resolve(&self, _: &Request, _: &Scope) -> Resolution {
            Resolution::Miss
        }
        fn entries(&self) -> Option<Vec<SpaceEntry>> {
            Some(Vec::new())
        }
        fn enumerate(&self) -> Enumeration {
            Enumeration::default().with_gap(Gap::new(
                GapReason::Failed(UnresolvedReason::Timeout),
                Some("private peer".into()),
            ))
        }
    }
    let runs = Arc::new(AtomicU32::new(0));
    let menu_space = EndpointSpace::new().bind(Exact::new("urn:test:menu"), menu(runs));
    let root: Vec<Arc<dyn Space>> = vec![Arc::new(menu_space), Arc::new(PartialListing)];
    let kernel = Kernel::new(Arc::new(Fallback::new(root)));
    assert_eq!(read(&kernel, "urn:test:menu").expiry, Expiry::Always);
    assert_eq!(
        uncached_note(&kernel, "urn:test:menu").as_deref(),
        Some("failed urn:kernel:bindings")
    );
}

/// The kernel reports the bound in a non-empty scope as well as in the empty one.
#[test]
fn select_action_in_bounded_reports_the_bound_in_a_non_empty_scope() {
    let peer = Peer(Arc::new(Mutex::new(timeout())));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:peer:door"), peer),
    ));
    let corridor: Arc<dyn Space> = Arc::new(EndpointSpace::new());
    let scope = Scope::empty().with_named(Iri::parse("urn:ctx:corridor").unwrap(), corridor);
    assert!(!scope.is_empty());
    assert_eq!(
        Issuer::select_action_in_bounded(&kernel, &[CLASS], &scope),
        (Vec::new(), Persistence::ThisWalk)
    );
    assert_eq!(
        Issuer::select_action_in_bounded(&kernel, &[CLASS], &Scope::empty()),
        (Vec::new(), Persistence::ThisWalk)
    );
}

/// A lossy plan, taken with consent, reports the bound of what its walk failed to read.
#[test]
fn a_lossy_plan_reports_its_bound() {
    let state = Arc::new(Mutex::new(timeout()));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:peer:a-b"), Peer(state))
            .bind(
                Exact::new("urn:t:lossy"),
                FnEndpoint::new("lossy", |_| Ok(plain("")))
                    .with_description(transreption("urn:t:lossy", "text/a", "text/b").lossy()),
            )
            .bind(
                Exact::new("urn:test:plan"),
                FnEndpoint::new("plan", |inv| {
                    let plan = inv.select_transreptor_with(
                        "text/a",
                        "text/b",
                        &TransreptionPolicy::allow_lossy(),
                    );
                    Ok(plain(
                        plan.map(|p| p[0].endpoint.clone()).unwrap_or_default(),
                    ))
                }),
            ),
    ));
    let answer = read(&kernel, "urn:test:plan");
    assert_eq!(answer.bytes, b"urn:t:lossy");
    assert_eq!(answer.expiry, Expiry::Always);
}
