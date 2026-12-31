//! **Shared answers by scope set** (ledger #5016; `docs/design/shared-answers-by-scope.md`
//! in the `ikigai-gonk` repository): an action declared `Sharing::ScopeSet`
//! (`shared_by_scope_set`) is keyed by its caller's WHOLE remaining scope set, without the
//! principal, and invoked under that capability, so nothing below it can read who asked.
//! The claim every test serves: no caller receives bytes computed under a grant wider than
//! their own, and equality of the whole key is the only guard on a hit.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::executor::block_on;
use ikigai_core::{
    ActionSpec, ArgRef, ArgSpec, AsyncFnEndpoint, Capability, Clock, Description, EndpointSpace,
    Error, Exact, FnEndpoint, Iri, Kernel, ListenSpec, ReprType, Representation, Request, Sharing,
    Time, Verb, CAP_LISTEN,
};

const ALICE: &str = "urn:example:person:alice";
const BOB: &str = "urn:example:person:bob";
const READ_A: &str = "urn:cap:ledger:read:a";
const READ_B: &str = "urn:cap:ledger:read:b";

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn source(target: &str) -> Request {
    Request::new(Verb::Source, iri(target))
}

fn sink(target: &str) -> Request {
    Request::new(Verb::Sink, iri(target))
}

fn text(body: &str) -> Representation {
    Representation::new(ReprType::new("text/plain"), body.as_bytes().to_vec()).cacheable()
}

fn person(who: &str, scopes: &[&str]) -> Capability {
    Capability::scoped(scopes.iter().copied())
        .with_principal(who)
        .unwrap()
}

struct Fixed;
impl Clock for Fixed {
    fn now(&self) -> Time {
        Time::from_millis(1_000)
    }
}

struct Counters {
    reads_a: Arc<AtomicU32>,
    reads_b: Arc<AtomicU32>,
    plain: Arc<AtomicU32>,
    refused: Arc<AtomicU32>,
    refused_plain: Arc<AtomicU32>,
}

/// A declared read per ledger, a declared composite over a child that names the principal,
/// an undeclared read that names it, and a declared and an undeclared read that fail.
fn kernel() -> (Kernel, Counters) {
    let counters = Counters {
        reads_a: Arc::default(),
        reads_b: Arc::default(),
        plain: Arc::default(),
        refused: Arc::default(),
        refused_plain: Arc::default(),
    };
    let declared = |id: &str, scope: &str| {
        Description::new(id)
            .verb(Verb::Source)
            .verb(Verb::Sink)
            .action(
                ActionSpec::new(Verb::Source)
                    .requires(scope)
                    .shared_by_scope_set(),
            )
    };
    let ledger = |runs: Arc<AtomicU32>, body: &'static str, id: &str, scope: &str| {
        FnEndpoint::new(id.to_string(), move |inv| match inv.request.verb {
            Verb::Sink => Ok(text("ok")),
            _ => {
                // Each evaluation answers different bytes, so byte-equal answers were served
                // from one entry.
                let run = runs.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(text(&format!("{body} #{run}")))
            }
        })
        .with_description(declared(id, scope))
    };
    let whoami =
        |inv: &ikigai_core::Invocation<'_>| text(inv.capability.principal().unwrap_or("nobody"));
    let plain = Arc::clone(&counters.plain);
    let composite = AsyncFnEndpoint::new("composite", |inv| {
        Box::pin(async move {
            let child = inv.source(&iri("urn:t:whoami")).await?;
            Ok(text(&String::from_utf8_lossy(&child.bytes)))
        })
    })
    .with_description(
        Description::new("composite")
            .verb(Verb::Source)
            .action(ActionSpec::new(Verb::Source).shared_by_scope_set()),
    );
    let refusing = |runs: Arc<AtomicU32>, shared: bool, id: &'static str| {
        let spec = ActionSpec::new(Verb::Source);
        let spec = if shared {
            spec.shared_by_scope_set()
        } else {
            spec
        };
        AsyncFnEndpoint::new(id, move |inv| {
            let runs = Arc::clone(&runs);
            Box::pin(async move {
                runs.fetch_add(1, Ordering::SeqCst);
                inv.failure_expires_in(Duration::from_secs(60));
                Err(Error::Endpoint("upstream is down".into()))
            })
        })
        .with_description(Description::new(id).verb(Verb::Source).action(spec))
    };
    let space = EndpointSpace::new()
        .bind(
            Exact::new("urn:t:ledger:a"),
            ledger(
                Arc::clone(&counters.reads_a),
                "ledger a",
                "ledger-a",
                READ_A,
            ),
        )
        .bind(
            Exact::new("urn:t:ledger:b"),
            ledger(
                Arc::clone(&counters.reads_b),
                "ledger b",
                "ledger-b",
                READ_B,
            ),
        )
        .bind(
            Exact::new("urn:t:whoami"),
            FnEndpoint::new("whoami", move |inv| Ok(whoami(inv))),
        )
        .bind(Exact::new("urn:t:composite"), composite)
        .bind(
            Exact::new("urn:t:plain"),
            FnEndpoint::new("plain", move |inv| {
                plain.fetch_add(1, Ordering::SeqCst);
                Ok(text(inv.capability.principal().unwrap_or("nobody")))
            }),
        )
        .bind(
            Exact::new("urn:t:refuse"),
            refusing(Arc::clone(&counters.refused), true, "refuse"),
        )
        .bind(
            Exact::new("urn:t:refuse-plain"),
            refusing(Arc::clone(&counters.refused_plain), false, "refuse-plain"),
        );
    (
        Kernel::new(Arc::new(space)).with_clock(Arc::new(Fixed)),
        counters,
    )
}

fn read(kernel: &Kernel, target: &str, who: &Capability) -> Result<Vec<u8>, Error> {
    block_on(kernel.issue(source(target), who)).map(|r| r.bytes.to_vec())
}

#[test]
fn probe_finds_shared_entry_for_equal_scope_sets() {
    let (kernel, counters) = kernel();
    let alice = person(ALICE, &[READ_A]);
    let bob = person(BOB, &[READ_A]);
    read(&kernel, "urn:t:ledger:a", &alice).unwrap();
    for caller in [&alice, &bob, &Capability::scoped([READ_A])] {
        assert!(kernel.is_cached(&source("urn:t:ledger:a"), caller));
    }
    assert_eq!(counters.reads_a.load(Ordering::SeqCst), 1);
}

#[test]
fn two_principals_with_equal_scopes_share_one_evaluation() {
    let (kernel, counters) = kernel();
    let alice = person(ALICE, &[READ_A]);
    let bob = person(BOB, &[READ_A]);
    let first = read(&kernel, "urn:t:ledger:a", &alice).unwrap();
    let second = read(&kernel, "urn:t:ledger:a", &bob).unwrap();
    assert_eq!(first, second);
    assert_eq!(counters.reads_a.load(Ordering::SeqCst), 1);
}

// The partition (the scope set without the principal) and the floor coincide by construction:
// the kernel shares a request only when the principal-free capability itself passes the floor
// for it (`FloorMemo::admit`), so every holder of a shared entry's scope set, with any
// principal or none, passes the floor for that request. The two tests below pin each side of
// that; the "per-request rule" tests further down pin the rule itself.

#[test]
fn the_floor_is_judged_on_the_full_capability_before_any_shared_entry_is_looked_up() {
    let (kernel, counters) = kernel();
    read(&kernel, "urn:t:ledger:a", &person(ALICE, &[READ_A])).unwrap();
    assert_eq!(counters.reads_a.load(Ordering::SeqCst), 1);
    // The entry for the same target sits warm under Alice's partition; Bob lacks READ_A.
    let without = person(BOB, &[READ_B]);
    assert!(matches!(
        read(&kernel, "urn:t:ledger:a", &without),
        Err(Error::Denied(_))
    ));
    assert_eq!(
        counters.reads_a.load(Ordering::SeqCst),
        1,
        "a refused caller never reaches the endpoint"
    );
}

#[test]
fn a_caller_with_no_principal_and_the_same_scopes_is_served_the_warm_entry() {
    let (kernel, counters) = kernel();
    let warmed = read(&kernel, "urn:t:ledger:a", &person(ALICE, &[READ_A])).unwrap();
    let nobody = Capability::scoped([READ_A]);
    assert_eq!(nobody.principal(), None);
    let served = read(&kernel, "urn:t:ledger:a", &nobody).unwrap();
    assert_eq!(served, warmed);
    assert_eq!(counters.reads_a.load(Ordering::SeqCst), 1);
}

#[test]
fn different_scope_sets_never_share_in_either_order() {
    // Two declared reads over the same endpoint family would be too weak a test: use one
    // endpoint whose floor both pass, so only the extra scope differs.
    for narrow_first in [true, false] {
        let (kernel, counters) = kernel();
        let narrow = person(ALICE, &[READ_A]);
        let wide = person(BOB, &[READ_A, READ_B]);
        let order = if narrow_first {
            [&narrow, &wide]
        } else {
            [&wide, &narrow]
        };
        for caller in order {
            read(&kernel, "urn:t:ledger:a", caller).unwrap();
        }
        assert_eq!(
            counters.reads_a.load(Ordering::SeqCst),
            2,
            "a wider grant's answer is never served to a narrower one, nor the reverse"
        );
        // A third principal holding exactly the first's scopes is a hit on the first's entry.
        let third = person("urn:example:person:carol", &[READ_A]);
        assert_eq!(
            read(&kernel, "urn:t:ledger:a", &third).unwrap(),
            read(&kernel, "urn:t:ledger:a", &narrow).unwrap(),
            "the third principal is served the narrow set's bytes"
        );
        assert_eq!(counters.reads_a.load(Ordering::SeqCst), 2);
    }
}

#[test]
fn a_declared_composite_over_a_child_that_names_the_principal_never_leaks_it() {
    let (kernel, _) = kernel();
    let alice = person(ALICE, &[READ_A]);
    let bob = person(BOB, &[READ_A]);
    let first = read(&kernel, "urn:t:composite", &alice).unwrap();
    let second = read(&kernel, "urn:t:composite", &bob).unwrap();
    assert_eq!(first, b"nobody");
    assert_eq!(second, b"nobody");
    // The same child read directly keeps the principal.
    assert_eq!(
        read(&kernel, "urn:t:whoami", &alice).unwrap(),
        ALICE.as_bytes()
    );
    assert_eq!(read(&kernel, "urn:t:whoami", &bob).unwrap(), BOB.as_bytes());
}

#[test]
fn an_undeclared_endpoint_keeps_the_principal_in_its_key() {
    let (kernel, counters) = kernel();
    let alice = person(ALICE, &[READ_A]);
    let bob = person(BOB, &[READ_A]);
    assert_eq!(
        read(&kernel, "urn:t:plain", &alice).unwrap(),
        ALICE.as_bytes()
    );
    assert_eq!(read(&kernel, "urn:t:plain", &bob).unwrap(), BOB.as_bytes());
    assert_eq!(counters.plain.load(Ordering::SeqCst), 2);
    read(&kernel, "urn:t:plain", &alice).unwrap();
    assert_eq!(
        counters.plain.load(Ordering::SeqCst),
        2,
        "the same principal still hits"
    );
}

#[test]
fn listeners_under_two_principals_hear_the_shared_entry_and_only_their_own_scope_set() {
    let (kernel, _) = kernel();
    let scopes = [READ_A, CAP_LISTEN];
    let alice = person(ALICE, &scopes);
    let bob = person(BOB, &scopes);
    let other = person("urn:example:person:carol", &[READ_B, CAP_LISTEN]);
    let spec = || ListenSpec::new().prefix("urn:t:");
    let heard_alice = kernel.listen(spec(), &alice).unwrap();
    let heard_bob = kernel.listen(spec(), &bob).unwrap();
    let heard_other = kernel.listen(spec(), &other).unwrap();

    // Alice's read computed the shared entry; Bob's was served from it.
    read(&kernel, "urn:t:ledger:a", &alice).unwrap();
    read(&kernel, "urn:t:ledger:a", &bob).unwrap();
    let root = Capability::root();
    block_on(kernel.issue(sink("urn:t:ledger:a"), &root)).unwrap();
    for listener in [&heard_alice, &heard_bob] {
        let batch = listener.drain();
        assert_eq!(batch.events.len(), 1, "{batch:?}");
        assert_eq!(batch.events[0].thread.as_str(), "urn:t:ledger:a");
        assert_eq!(batch.events[0].invalidated, ["urn:t:ledger:a"]);
    }
    assert!(
        heard_other.drain().is_empty(),
        "carol's scope set holds no entry of it"
    );

    // An entry only carol's scope set holds is not heard by the other two.
    read(&kernel, "urn:t:ledger:b", &other).unwrap();
    block_on(kernel.issue(sink("urn:t:ledger:b"), &root)).unwrap();
    assert!(heard_alice.drain().is_empty());
    assert!(heard_bob.drain().is_empty());
    assert_eq!(heard_other.drain().events.len(), 1);
}

#[test]
fn a_refusal_from_a_declared_endpoint_is_not_served_to_another_principal() {
    let (kernel, counters) = kernel();
    let alice = person(ALICE, &[READ_A]);
    let bob = person(BOB, &[READ_A]);
    // The control: an undeclared failure with a stated expiry IS cached for its principal.
    assert!(read(&kernel, "urn:t:refuse-plain", &alice).is_err());
    assert!(read(&kernel, "urn:t:refuse-plain", &alice).is_err());
    assert_eq!(counters.refused_plain.load(Ordering::SeqCst), 1);
    // Declared: never stored under the principal-free key, so every ask runs it.
    assert!(read(&kernel, "urn:t:refuse", &alice).is_err());
    assert!(read(&kernel, "urn:t:refuse", &bob).is_err());
    assert_eq!(counters.refused.load(Ordering::SeqCst), 2);
}

#[test]
fn the_kernel_lists_the_endpoints_that_declare() {
    let (kernel, _) = kernel();
    let mut declared: Vec<String> = kernel
        .shared_actions()
        .expect("an EndpointSpace enumerates")
        .into_iter()
        .map(|(pattern, _, verb, level)| {
            assert_eq!(verb, Verb::Source);
            assert_eq!(level, Sharing::ScopeSet);
            pattern
        })
        .collect();
    declared.sort();
    assert_eq!(
        declared,
        [
            "urn:t:composite",
            "urn:t:ledger:a",
            "urn:t:ledger:b",
            "urn:t:refuse"
        ]
    );
}

#[test]
fn a_shared_source_whose_floor_names_a_principal_scope_is_refused_naming_the_endpoint() {
    for principal in [
        "urn:cap:principal:*",
        "urn:cap:principal:urn:example:person:alice",
    ] {
        let malformed = Description::new("ledger-shared").action(
            ActionSpec::new(Verb::Source)
                .requires(READ_A)
                .requires(principal)
                .shared_by_scope_set(),
        );
        let err = malformed.validate().unwrap_err().to_string();
        assert!(err.contains("ledger-shared"), "{err}");
        assert!(err.contains(principal), "{err}");
        assert!(err.contains("whatever their principal"), "{err}");
    }
    // The same description without the principal scope is accepted.
    let fine = Description::new("ledger-shared").action(
        ActionSpec::new(Verb::Source)
            .requires(READ_A)
            .shared_by_scope_set(),
    );
    fine.validate().unwrap();
    // A principal floor with no sharing declared is not this rule's business.
    Description::new("ledger-own")
        .action(
            ActionSpec::new(Verb::Source)
                .requires("urn:cap:principal:*")
                .requires(READ_A),
        )
        .validate()
        .unwrap();
}

#[derive(Default)]
struct Collector(std::sync::Mutex<Vec<ikigai_core::TraceEvent>>);

impl ikigai_core::Tracer for Collector {
    fn record(&self, event: ikigai_core::TraceEvent) {
        self.0.lock().unwrap().push(event);
    }
}

#[test]
fn trace_events_of_a_shared_read_carry_the_callers_own_principal() {
    // A declared read that records the principal its invocation sees, and asks a child.
    let seen: Arc<std::sync::Mutex<Vec<Option<String>>>> = Arc::default();
    let spy = {
        let seen = Arc::clone(&seen);
        AsyncFnEndpoint::new("spy", move |inv| {
            let seen = Arc::clone(&seen);
            Box::pin(async move {
                seen.lock()
                    .unwrap()
                    .push(inv.capability.principal().map(str::to_string));
                let child = inv.source(&iri("urn:t:child")).await?;
                Ok(text(&String::from_utf8_lossy(&child.bytes)))
            })
        })
        .with_description(
            Description::new("spy")
                .verb(Verb::Source)
                .action(ActionSpec::new(Verb::Source).shared_by_scope_set()),
        )
    };
    let space = EndpointSpace::new()
        .bind(Exact::new("urn:t:spy"), spy)
        .bind(
            Exact::new("urn:t:child"),
            FnEndpoint::new("child", |_| Ok(text("child"))),
        );
    let kernel = Kernel::new(Arc::new(space)).with_clock(Arc::new(Fixed));
    let traced = |who: &Capability| {
        let tracer = Arc::new(Collector::default());
        block_on(kernel.issue_traced(
            source("urn:t:spy"),
            who,
            Arc::clone(&tracer) as Arc<dyn ikigai_core::Tracer>,
        ))
        .unwrap();
        let events = tracer.0.lock().unwrap().clone();
        events
    };
    let names = |event: &ikigai_core::TraceEvent| {
        event
            .capability
            .clone()
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.starts_with("urn:cap:principal:"))
            .collect::<Vec<_>>()
    };
    let principal_scope = |who: &str| vec![format!("urn:cap:principal:{who}")];

    let alice = traced(&person(ALICE, &[READ_A]));
    let top = alice.iter().find(|e| e.target == "urn:t:spy").unwrap();
    assert!(!top.cache_hit);
    assert_eq!(names(top), principal_scope(ALICE), "{top:?}");
    // The sub-request the declaring endpoint issued runs under the principal-free capability.
    let child = alice.iter().find(|e| e.target == "urn:t:child").unwrap();
    assert!(names(child).is_empty(), "{child:?}");
    assert_eq!(child.capability.as_deref(), Some(&[READ_A.to_string()][..]));

    let bob = traced(&person(BOB, &[READ_A]));
    assert_eq!(bob.len(), 1, "{bob:?}");
    assert!(bob[0].cache_hit, "bob is served alice's entry");
    assert_eq!(names(&bob[0]), principal_scope(BOB), "{:?}", bob[0]);

    // The endpoint's own invocation saw no principal, and ran once.
    assert_eq!(*seen.lock().unwrap(), [None]);
}

/// A root that resolves but cannot enumerate (`entries` is the default `None`).
struct Opaque;
impl ikigai_core::Space for Opaque {
    fn resolve(&self, _: &Request, _: &ikigai_core::Scope) -> ikigai_core::Resolution {
        ikigai_core::Resolution::Miss
    }
}

#[test]
fn the_list_of_shared_actions_is_none_when_the_root_cannot_enumerate() {
    assert!(Kernel::new(Arc::new(Opaque)).shared_actions().is_none());
    // An enumerable root with nothing declared answers an empty list, not `None`.
    let plain = EndpointSpace::new().bind(
        Exact::new("urn:t:plain"),
        FnEndpoint::new("plain", |_| Ok(text("plain"))),
    );
    assert_eq!(
        Kernel::new(Arc::new(plain)).shared_actions(),
        Some(Vec::new())
    );
}

/// A partial walk answers no list: a member that cannot enumerate beside one that can, or
/// a door whose contract could not be had, may be the one that shares.
#[test]
fn the_list_of_shared_actions_is_none_when_the_walk_is_partial() {
    use ikigai_core::{DescribeOutcome, Fallback, Space, Unresolved, UnresolvedReason};

    struct Slow;
    #[async_trait::async_trait]
    impl ikigai_core::Endpoint for Slow {
        async fn invoke(
            &self,
            _: &ikigai_core::Invocation<'_>,
        ) -> ikigai_core::Result<Representation> {
            Ok(text("slow"))
        }
        fn name(&self) -> &str {
            "slow"
        }
        fn describe_outcome(&self) -> DescribeOutcome {
            DescribeOutcome::Unresolved(Unresolved::new(UnresolvedReason::Timeout))
        }
    }

    let beside = |other: Arc<dyn Space>| {
        let shared = FnEndpoint::new("shared", |_| Ok(text("shared"))).with_description(
            Description::new("shared")
                .verb(Verb::Source)
                .action(ActionSpec::new(Verb::Source).shared_by_scope_set()),
        );
        let listed = EndpointSpace::new().bind(Exact::new("urn:t:shared"), shared);
        Kernel::new(Arc::new(Fallback::new(vec![Arc::new(listed), other]))).shared_actions()
    };
    assert_eq!(
        beside(Arc::new(EndpointSpace::new())).map(|l| l.len()),
        Some(1)
    );
    assert_eq!(beside(Arc::new(Opaque)), None);
    let slow = EndpointSpace::new().bind(Exact::new("urn:t:slow"), Slow);
    assert_eq!(beside(Arc::new(slow)), None);
}

#[test]
fn a_declared_level_changes_the_contract_iri_and_is_said_in_the_json_description() {
    let plain = ActionSpec::new(Verb::Source).requires(READ_A);
    let shared = plain.clone().shared_by_scope_set();
    assert_ne!(
        plain.contract_iri("ledger-a"),
        shared.contract_iri("ledger-a")
    );
    assert_eq!(
        serde_json::to_value(&shared).unwrap()["sharing"],
        serde_json::json!("scope-set")
    );
    assert!(serde_json::to_value(&plain)
        .unwrap()
        .get("sharing")
        .is_none());
    // Read back from JSON, the level is the same one.
    let back: ActionSpec = serde_json::from_value(serde_json::to_value(&shared).unwrap()).unwrap();
    assert_eq!(back.sharing, Some(Sharing::ScopeSet));
    // On a verb the kernel does not honor it on, the contract IRI is unchanged.
    let sink = ActionSpec::new(Verb::Sink);
    assert_eq!(
        sink.contract_iri("ledger-a"),
        sink.clone().shared_by_scope_set().contract_iri("ledger-a")
    );
}

#[test]
fn exists_on_a_declaring_endpoint_stays_per_caller() {
    // The level is honored on `Source` only: an `Exists` on the same endpoint keeps the
    // per-capability key and sees who asked.
    type Seen = Vec<(Verb, Option<String>)>;
    let seen: Arc<std::sync::Mutex<Seen>> = Arc::default();
    let endpoint = {
        let seen = Arc::clone(&seen);
        FnEndpoint::new("both", move |inv| {
            seen.lock().unwrap().push((
                inv.request.verb,
                inv.capability.principal().map(str::to_string),
            ));
            Ok(text("here"))
        })
        .with_description(
            Description::new("both")
                .verb(Verb::Source)
                .verb(Verb::Exists)
                .action(ActionSpec::new(Verb::Source).shared_by_scope_set()),
        )
    };
    let space = EndpointSpace::new().bind(Exact::new("urn:t:both"), endpoint);
    let kernel = Kernel::new(Arc::new(space)).with_clock(Arc::new(Fixed));
    let alice = person(ALICE, &[READ_A]);
    let bob = person(BOB, &[READ_A]);
    let exists = || Request::new(Verb::Exists, iri("urn:t:both"));
    for who in [&alice, &bob, &alice] {
        block_on(kernel.issue(exists(), who)).unwrap();
    }
    for who in [&alice, &bob] {
        read(&kernel, "urn:t:both", who).unwrap();
    }
    assert_eq!(
        *seen.lock().unwrap(),
        [
            // Each principal's Exists ran under its own principal; Alice's second was a hit.
            (Verb::Exists, Some(ALICE.to_string())),
            (Verb::Exists, Some(BOB.to_string())),
            // The Source ran once, without the principal, and Bob shared it.
            (Verb::Source, None),
        ]
    );
}

// ---- The per-request rule (rework 2, point 1) --------------------------------------------
//
// Each endpoint below is bound WITHOUT validating its description, as a host that skips
// `Description::validate` would: the kernel's own rule is what is under test.

/// A kernel with one declared `Source` at `urn:t:rule` whose action is `spec`, answering the
/// principal its invocation sees and the evaluation count.
fn rule_kernel(spec: ActionSpec) -> (Kernel, Arc<AtomicU32>) {
    let runs: Arc<AtomicU32> = Arc::default();
    let counted = Arc::clone(&runs);
    let endpoint = FnEndpoint::new("rule", move |inv| match inv.request.verb {
        Verb::Sink => Ok(text("ok")),
        _ => {
            let run = counted.fetch_add(1, Ordering::SeqCst) + 1;
            let who = inv.capability.principal().unwrap_or("nobody");
            Ok(text(&format!("{who} #{run}")))
        }
    })
    .with_description(
        Description::new("rule")
            .verb(Verb::Source)
            .verb(Verb::Sink)
            .action(spec),
    );
    let space = EndpointSpace::new().bind(Exact::new("urn:t:rule"), endpoint);
    (
        Kernel::new(Arc::new(space)).with_clock(Arc::new(Fixed)),
        runs,
    )
}

fn cut(kernel: &Kernel, target: &str) {
    block_on(kernel.issue(sink(target), &Capability::root())).unwrap();
}

#[test]
fn per_request_rule_an_action_requiring_a_principal_scope_is_never_shared() {
    let (kernel, runs) = rule_kernel(
        ActionSpec::new(Verb::Source)
            .requires(READ_A)
            .requires("urn:cap:principal:*")
            .shared_by_scope_set(),
    );
    assert!(
        kernel
            .describe(&iri("urn:t:rule"))
            .unwrap()
            .validate()
            .is_err(),
        "validate would refuse it; the kernel must not rely on that"
    );
    let scopes = [READ_A, CAP_LISTEN];
    let nobody = Capability::scoped(scopes);
    let heard = kernel
        .listen(ListenSpec::new().prefix("urn:t:"), &nobody)
        .unwrap();
    let alice_cap = person(ALICE, &scopes);
    let bob_cap = person(BOB, &scopes);
    let alice = read(&kernel, "urn:t:rule", &alice_cap).unwrap();
    assert!(kernel.is_cached(&source("urn:t:rule"), &alice_cap));
    assert!(!kernel.is_cached(&source("urn:t:rule"), &bob_cap));
    assert!(!kernel.is_cached(&source("urn:t:rule"), &nobody));
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    let bob = read(&kernel, "urn:t:rule", &bob_cap).unwrap();
    assert!(kernel.is_cached(&source("urn:t:rule"), &bob_cap));
    assert_eq!(alice, format!("{ALICE} #1").as_bytes());
    assert_eq!(bob, format!("{BOB} #2").as_bytes());
    assert_eq!(
        runs.load(Ordering::SeqCst),
        2,
        "two evaluations: not shared"
    );
    assert!(matches!(
        read(&kernel, "urn:t:rule", &nobody),
        Err(Error::Denied(_))
    ));
    cut(&kernel, "urn:t:rule");
    assert!(
        heard.drain().is_empty(),
        "a principal-less listener hears nothing of Alice's entry"
    );
}

#[test]
fn per_request_rule_a_given_input_requiring_a_principal_scope_is_not_shared() {
    let (kernel, runs) = rule_kernel(
        ActionSpec::new(Verb::Source)
            .requires(READ_A)
            .input(ArgSpec::new("x").optional().requires("urn:cap:principal:*"))
            .shared_by_scope_set(),
    );
    let alice = person(ALICE, &[READ_A]);
    let bob = person(BOB, &[READ_A]);
    let giving = || source("urn:t:rule").with_arg("x", ArgRef::Inline(b"1".to_vec()));
    let with_x = |who: &Capability| {
        block_on(kernel.issue(giving(), who))
            .map(|r| r.bytes.to_vec())
            .unwrap()
    };
    assert_eq!(with_x(&alice), format!("{ALICE} #1").as_bytes());
    assert_eq!(with_x(&bob), format!("{BOB} #2").as_bytes());
    assert_eq!(runs.load(Ordering::SeqCst), 2, "giving x: not shared");
    // Omitting x, the floor is READ_A alone, which the principal-free capability passes.
    let first = read(&kernel, "urn:t:rule", &alice).unwrap();
    let second = read(&kernel, "urn:t:rule", &bob).unwrap();
    assert_eq!(first, b"nobody #3");
    assert_eq!(second, first);
    assert_eq!(runs.load(Ordering::SeqCst), 3, "omitting x: shared");
}

#[test]
fn per_request_rule_a_family_spelling_of_the_principal_scope_is_not_shared() {
    let (kernel, runs) = rule_kernel(
        ActionSpec::new(Verb::Source)
            .requires(READ_A)
            .requires("urn:cap:principal*")
            .shared_by_scope_set(),
    );
    let alice = read(&kernel, "urn:t:rule", &person(ALICE, &[READ_A])).unwrap();
    let bob = read(&kernel, "urn:t:rule", &person(BOB, &[READ_A])).unwrap();
    assert_eq!(alice, format!("{ALICE} #1").as_bytes());
    assert_eq!(bob, format!("{BOB} #2").as_bytes());
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[test]
fn per_request_rule_a_well_formed_shared_action_is_shared_and_its_listener_can_read_the_cut() {
    let (kernel, runs) = rule_kernel(
        ActionSpec::new(Verb::Source)
            .requires(READ_A)
            .shared_by_scope_set(),
    );
    let scopes = [READ_A, CAP_LISTEN];
    let nobody = Capability::scoped(scopes);
    let heard = kernel
        .listen(ListenSpec::new().prefix("urn:t:"), &nobody)
        .unwrap();
    let alice = read(&kernel, "urn:t:rule", &person(ALICE, &scopes)).unwrap();
    let bob = read(&kernel, "urn:t:rule", &person(BOB, &scopes)).unwrap();
    assert_eq!(alice, b"nobody #1");
    assert_eq!(bob, alice);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    // The listener reads what it would hear cut: served from the same entry.
    assert_eq!(read(&kernel, "urn:t:rule", &nobody).unwrap(), alice);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    cut(&kernel, "urn:t:rule");
    let batch = heard.drain();
    assert_eq!(batch.events.len(), 1, "{batch:?}");
    assert_eq!(batch.events[0].invalidated, ["urn:t:rule"]);
    // And it can read what was cut.
    assert_eq!(read(&kernel, "urn:t:rule", &nobody).unwrap(), b"nobody #2");
}

#[test]
fn validate_refuses_an_argument_input_that_requires_a_principal_scope_naming_it() {
    let malformed = Description::new("ledger-shared").action(
        ActionSpec::new(Verb::Source)
            .requires(READ_A)
            .input(ArgSpec::new("x").optional().requires("urn:cap:principal:*"))
            .shared_by_scope_set(),
    );
    let err = malformed.validate().unwrap_err().to_string();
    assert!(err.contains("ledger-shared"), "{err}");
    assert!(err.contains("urn:cap:principal:*"), "{err}");
    assert!(err.contains("input `x`"), "{err}");
}

#[test]
fn shared_actions_lists_what_can_share_and_leaves_out_only_an_own_principal_floor() {
    let bound = |spec: ActionSpec, id: &str| {
        FnEndpoint::new(id.to_string(), |_| Ok(text("x")))
            .with_description(Description::new(id).verb(Verb::Source).action(spec))
    };
    let shared = || {
        ActionSpec::new(Verb::Source)
            .requires(READ_A)
            .shared_by_scope_set()
    };
    let space = EndpointSpace::new()
        .bind(Exact::new("urn:t:fine"), bound(shared(), "fine"))
        .bind(
            Exact::new("urn:t:own-principal"),
            bound(shared().requires("urn:cap:principal:*"), "own-principal"),
        )
        .bind(
            Exact::new("urn:t:input-principal"),
            bound(
                shared().input(ArgSpec::new("x").optional().requires("urn:cap:principal:*")),
                "input-principal",
            ),
        );
    let kernel = Kernel::new(Arc::new(space));
    // `validate` refuses both shapes, as the author's early warning.
    for refused in ["urn:t:own-principal", "urn:t:input-principal"] {
        assert!(kernel.describe(&iri(refused)).unwrap().validate().is_err());
    }
    // The list may not understate: the input case shares the requests that omit `x`
    // (`per_request_rule_a_given_input_requiring_a_principal_scope_is_not_shared`), so it
    // is listed. Only an action whose OWN floor names a principal scope is left out: no
    // principal-free capability passes it, so none of its requests is shared.
    let listed: Vec<String> = kernel
        .shared_actions()
        .unwrap()
        .into_iter()
        .map(|(pattern, ..)| pattern)
        .collect();
    assert_eq!(listed, ["urn:t:fine", "urn:t:input-principal"]);
}

#[test]
fn an_action_shared_actions_leaves_out_is_two_evaluations_for_two_people() {
    // The two halves agree: the declaration the list leaves out shares nothing.
    let (kernel, runs) = rule_kernel(
        ActionSpec::new(Verb::Source)
            .requires(READ_A)
            .requires("urn:cap:principal:*")
            .shared_by_scope_set(),
    );
    assert_eq!(kernel.shared_actions().unwrap(), []);
    let alice = read(&kernel, "urn:t:rule", &person(ALICE, &[READ_A])).unwrap();
    let bob = read(&kernel, "urn:t:rule", &person(BOB, &[READ_A])).unwrap();
    assert_eq!(alice, format!("{ALICE} #1").as_bytes());
    assert_eq!(bob, format!("{BOB} #2").as_bytes());
    assert_eq!(
        runs.load(Ordering::SeqCst),
        2,
        "left out of the list: not shared"
    );
}

#[test]
fn probe_matches_the_next_read_for_shared_and_per_principal_partitions() {
    let (kernel, counts) = kernel();
    let alice = person(ALICE, &[READ_A]);
    let bob = person(BOB, &[READ_A]);
    let nobody = Capability::scoped([READ_A]);
    let more = person(BOB, &[READ_A, READ_B]);
    let fewer = person(BOB, &[]);
    read(&kernel, "urn:t:ledger:a", &alice).unwrap();
    for (cap, expected) in [
        (&alice, true),
        (&bob, true),
        (&nobody, true),
        (&more, false),
        (&fewer, false),
    ] {
        let before = counts.reads_a.load(Ordering::SeqCst);
        let cache_counts = kernel.cache_counts();
        let cache_len = kernel.cache_len();
        assert_eq!(kernel.is_cached(&source("urn:t:ledger:a"), cap), expected);
        assert_eq!(counts.reads_a.load(Ordering::SeqCst), before);
        assert_eq!(kernel.cache_counts(), cache_counts);
        assert_eq!(kernel.cache_len(), cache_len);
        let result = read(&kernel, "urn:t:ledger:a", cap);
        if result.is_ok() {
            assert_eq!(counts.reads_a.load(Ordering::SeqCst) == before, expected);
        } else {
            assert!(!expected);
        }
    }
    read(&kernel, "urn:t:plain", &alice).unwrap();
    for cap in [&alice, &bob, &nobody] {
        let before = counts.plain.load(Ordering::SeqCst);
        let cached = kernel.is_cached(&source("urn:t:plain"), cap);
        assert_eq!(cached, cap == &alice);
        assert_eq!(counts.plain.load(Ordering::SeqCst), before);
        read(&kernel, "urn:t:plain", cap).unwrap();
        assert_eq!(counts.plain.load(Ordering::SeqCst) == before, cached);
    }
    cut(&kernel, "urn:t:ledger:a");
    for cap in [&alice, &bob, &nobody, &more, &fewer] {
        assert!(!kernel.is_cached(&source("urn:t:ledger:a"), cap));
    }
}

#[test]
fn probe_judges_given_arguments_and_principal_floor() {
    let (kernel, runs) = rule_kernel(
        ActionSpec::new(Verb::Source)
            .requires(READ_A)
            .input(ArgSpec::new("x").optional().requires("urn:cap:principal:*"))
            .shared_by_scope_set(),
    );
    let alice = person(ALICE, &[READ_A]);
    let bob = person(BOB, &[READ_A]);
    let given = || source("urn:t:rule").with_arg("x", ArgRef::Inline(b"1".to_vec()));
    for req in [given(), source("urn:t:rule")] {
        for cap in [&alice, &bob, &alice] {
            let before = runs.load(Ordering::SeqCst);
            let cached = kernel.is_cached(&req, cap);
            assert_eq!(runs.load(Ordering::SeqCst), before);
            block_on(kernel.issue(req.clone(), cap)).unwrap();
            assert_eq!(runs.load(Ordering::SeqCst) == before, cached);
        }
    }
}

#[test]
fn probe_observes_expiry_without_evicting() {
    use std::sync::atomic::AtomicU64;
    struct Moving(Arc<AtomicU64>);
    impl Clock for Moving {
        fn now(&self) -> Time {
            Time::from_millis(self.0.load(Ordering::SeqCst))
        }
    }
    let now = Arc::new(AtomicU64::new(1000));
    let runs = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&runs);
    let endpoint = FnEndpoint::new("expiry", move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(text("x").cacheable_until(Time::from_millis(2000)))
    })
    .with_description(
        Description::new("expiry")
            .verb(Verb::Source)
            .action(ActionSpec::new(Verb::Source).shared_by_scope_set()),
    );
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:t:expiry"), endpoint),
    ))
    .with_clock(Arc::new(Moving(Arc::clone(&now))));
    let alice = person(ALICE, &[READ_A]);
    let bob = person(BOB, &[READ_A]);
    read(&kernel, "urn:t:expiry", &alice).unwrap();
    assert!(kernel.is_cached(&source("urn:t:expiry"), &bob));
    now.store(2000, Ordering::SeqCst);
    for cap in [&alice, &bob, &Capability::scoped([READ_A])] {
        assert!(!kernel.is_cached(&source("urn:t:expiry"), cap));
    }
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    read(&kernel, "urn:t:expiry", &bob).unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[test]
fn shared_probe_through_alias_and_corridor_preserves_counts() {
    use ikigai_core::{Alias, AliasTable, Scope, Space};
    let runs = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&runs);
    let endpoint = FnEndpoint::new("aliased", move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(text("shared"))
    })
    .with_description(
        Description::new("aliased")
            .verb(Verb::Source)
            .action(ActionSpec::new(Verb::Source).shared_by_scope_set()),
    );
    let table = Arc::new(AliasTable::new().exact("urn:t:alias", "urn:t:target"));
    let root: Arc<dyn Space> = Arc::new(Alias::new(
        Arc::clone(&table),
        Arc::new(EndpointSpace::new().bind(Exact::new("urn:t:target"), endpoint)),
    ));
    let kernel = Kernel::new(root);
    let corridor = Scope::empty().with_named(iri("urn:t:corridor"), Arc::new(EndpointSpace::new()));
    let alice = person(ALICE, &[READ_A]);
    let bob = person(BOB, &[READ_A]);
    block_on(kernel.issue_in(source("urn:t:alias"), &alice, corridor.clone())).unwrap();
    let before = kernel.cache_counts();
    let hops = table.rules()[0].hops();
    for name in ["urn:t:alias", "urn:t:target"] {
        assert!(kernel.is_cached_in(&source(name), &bob, &corridor));
        assert!(!kernel.is_cached(&source(name), &bob));
    }
    assert_eq!(kernel.cache_counts(), before);
    assert_eq!(table.rules()[0].hops(), hops);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    block_on(kernel.issue_in(source("urn:t:alias"), &bob, corridor)).unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn a_served_shared_name_probes_without_resolving() {
    use ikigai_core::{Resolution, Scope, Space};
    struct CountSpace {
        inner: EndpointSpace,
        resolves: Arc<AtomicU32>,
    }
    impl Space for CountSpace {
        fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
            self.resolves.fetch_add(1, Ordering::SeqCst);
            self.inner.resolve(request, scope)
        }
    }
    let resolves = Arc::new(AtomicU32::new(0));
    let runs = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&runs);
    let endpoint = FnEndpoint::new("shared", move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(text("x"))
    })
    .with_description(
        Description::new("shared")
            .verb(Verb::Source)
            .action(ActionSpec::new(Verb::Source).shared_by_scope_set()),
    );
    let kernel = Kernel::new(Arc::new(CountSpace {
        inner: EndpointSpace::new().bind(Exact::new("urn:t:shared"), endpoint),
        resolves: Arc::clone(&resolves),
    }));
    let alice = person(ALICE, &[READ_A]);
    let bob = person(BOB, &[READ_A]);
    read(&kernel, "urn:t:shared", &alice).unwrap();
    let before = resolves.load(Ordering::SeqCst);
    let counts = kernel.cache_counts();
    assert!(kernel.is_cached(&source("urn:t:shared"), &bob));
    assert_eq!(resolves.load(Ordering::SeqCst), before);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(kernel.cache_counts(), counts);
}

#[test]
fn shared_probe_prefills_defaults_before_keying() {
    let (kernel, runs) = rule_kernel(
        ActionSpec::new(Verb::Source)
            .requires(READ_A)
            .input(ArgSpec::new("x").optional().default_value("1"))
            .shared_by_scope_set(),
    );
    let alice = person(ALICE, &[READ_A]);
    let bob = person(BOB, &[READ_A]);
    read(&kernel, "urn:t:rule", &alice).unwrap();
    for req in [
        source("urn:t:rule"),
        source("urn:t:rule").with_arg("x", ArgRef::Inline(b"1".to_vec())),
    ] {
        assert!(kernel.is_cached(&req, &bob));
        block_on(kernel.issue(req, &bob)).unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }
}
