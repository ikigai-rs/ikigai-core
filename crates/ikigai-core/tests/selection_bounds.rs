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
    Absence, ArgSpec, Capability, Clock, ContractCaching, DescribeOutcome, Description, Endpoint,
    EndpointSpace, Error, Exact, Expiry, FnEndpoint, Invocation, Iri, Kernel, Persistence,
    ReprType, Representation, Request, Time, TraceEvent, Tracer, TransreptionPolicy, Unresolved,
    UnresolvedReason, Verb, UNCACHED_NOTE,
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
