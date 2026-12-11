//! **The pinned clock and the grant as kernel resources** (ledger #4856,
//! `docs/design/context-reads.md`, "The facts as resources").
//!
//! `urn:kernel:clock` answers the innermost temporal corridor of the chain it is asked
//! in; `urn:kernel:grant` answers the grant of the endpoint that ISSUED the request. Both
//! are what the `Invocation` accessors return, served as sub-requests.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use futures::executor::block_on;
use ikigai_core::{
    ArgRef, AsyncFnEndpoint, Capability, Clock, Endpoint, EndpointSpace, Exact, FixedClock, Iri,
    Kernel, ReprType, Representation, Request, Scope, Time, Verb,
};

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn source(target: &str) -> Request {
    Request::new(Verb::Source, iri(target))
}

fn text(body: impl Into<Vec<u8>>) -> Representation {
    Representation::new(ReprType::new("text/plain"), body.into())
}

fn body(answer: Representation) -> String {
    String::from_utf8(answer.bytes).unwrap()
}

fn as_of(name: &str, at: u64) -> Scope {
    Scope::empty().with_named_at(
        iri(name),
        Arc::new(EndpointSpace::new()),
        Arc::new(FixedClock::at(at)),
    )
}

/// A clock that moves: each reading one millisecond after the last.
struct Ticking(AtomicU64);

impl Clock for Ticking {
    fn now(&self) -> Time {
        Time::from_millis(self.0.fetch_add(1, Ordering::SeqCst))
    }
}

fn ticking(name: &str, from: u64) -> Scope {
    Scope::empty().with_named_at(
        iri(name),
        Arc::new(EndpointSpace::new()),
        Arc::new(Ticking(AtomicU64::new(from))),
    )
}

fn empty_kernel() -> Kernel {
    Kernel::new(Arc::new(EndpointSpace::new()))
}

// ---------------------------------------------------------------------------------------
// urn:kernel:clock

#[test]
fn a_fixed_corridor_answers_its_instant_and_is_cached_under_its_chain() {
    let kernel = empty_kernel();
    let cap = Capability::root();
    let then = as_of("urn:ctx:time:then", 1_000);
    let got =
        body(block_on(kernel.issue_in(source("urn:kernel:clock"), &cap, then.clone())).unwrap());
    assert!(got.contains("kind       fixed"), "{got}");
    assert!(got.contains("corridor   urn:ctx:time:then"), "{got}");
    assert!(got.contains("instant    1000 ms"), "{got}");
    assert!(kernel.is_cached_in(&source("urn:kernel:clock"), &cap, &then));
    // Another corridor is another chain: neither its answer nor its key is A's.
    let other = as_of("urn:ctx:time:other", 2_000);
    assert!(!kernel.is_cached_in(&source("urn:kernel:clock"), &cap, &other));
    let got = body(block_on(kernel.issue_in(source("urn:kernel:clock"), &cap, other)).unwrap());
    assert!(
        got.contains("urn:ctx:time:other") && got.contains("2000 ms"),
        "{got}"
    );
    // And the live chain never sees a pinned answer.
    assert!(!kernel.is_cached(&source("urn:kernel:clock"), &cap));
}

#[test]
fn a_ticking_corridor_and_the_live_chain_are_never_cached() {
    let kernel = empty_kernel().with_clock(Arc::new(FixedClock::at(5_000)));
    let cap = Capability::root();
    let moving = ticking("urn:ctx:time:moving", 7_000);
    let got =
        body(block_on(kernel.issue_in(source("urn:kernel:clock"), &cap, moving.clone())).unwrap());
    assert!(got.contains("kind       ticking"), "{got}");
    assert!(got.contains("urn:ctx:time:moving"), "{got}");
    assert!(!kernel.is_cached_in(&source("urn:kernel:clock"), &cap, &moving));

    let got = body(block_on(kernel.issue(source("urn:kernel:clock"), &cap)).unwrap());
    assert!(got.contains("kind       live"), "{got}");
    assert!(!got.contains("instant"), "live has no instant: {got}");
    assert!(!kernel.is_cached(&source("urn:kernel:clock"), &cap));
}

#[test]
fn nested_corridors_answer_the_innermost() {
    let kernel = empty_kernel();
    let nested = as_of("urn:ctx:time:then", 1_000).stack(&as_of("urn:ctx:time:later", 3_000));
    let got = body(
        block_on(kernel.issue_in(source("urn:kernel:clock"), &Capability::root(), nested)).unwrap(),
    );
    assert!(
        got.contains("urn:ctx:time:later") && got.contains("3000 ms"),
        "{got}"
    );
    assert!(!got.contains("urn:ctx:time:then"), "{got}");
}

#[test]
fn the_clock_turtle_face_states_one_clock_reading() {
    let kernel = empty_kernel();
    let request =
        source("urn:kernel:clock").with_arg("as", ArgRef::Inline(b"text/turtle".to_vec()));
    let got = body(
        block_on(kernel.issue_in(
            request,
            &Capability::root(),
            as_of("urn:ctx:time:then", 1_000),
        ))
        .unwrap(),
    );
    assert!(
        got.contains("<urn:kernel:clock> a ik:ClockReading"),
        "{got}"
    );
    assert!(got.contains("ik:clockKind \"fixed\""), "{got}");
    assert!(got.contains("ik:corridor <urn:ctx:time:then>"), "{got}");
    assert!(
        got.contains("ik:pinnedMillis \"1000\"^^xsd:nonNegativeInteger"),
        "{got}"
    );
}

// ---------------------------------------------------------------------------------------
// urn:kernel:grant

const SCOPE_A: &str = "urn:cap:fs:read:/srv/a";
const SCOPE_B: &str = "urn:cap:fs:read:/srv/b";

/// An endpoint that reads its grant both ways, the accessor and the resource, and
/// answers `{accessor prefix or "-"}|{the resource's text face}`. `args` go on the
/// sub-request unchanged, so a test can try to name someone else's grant.
fn reader(args: &'static [(&'static str, &'static str)]) -> AsyncFnEndpoint {
    AsyncFnEndpoint::new("grant-reader", move |inv| {
        Box::pin(async move {
            let accessor = inv
                .grant()
                .and_then(|grant| grant.scopes())
                .map(|held| held.iter().cloned().collect::<Vec<_>>().join(","))
                .unwrap_or_else(|| "-".to_string());
            let mut request = source("urn:kernel:grant");
            for (key, value) in args {
                request = request.with_arg(*key, ArgRef::Inline(value.as_bytes().to_vec()));
            }
            let resource = String::from_utf8(inv.issue(request).await?.bytes).unwrap();
            Ok(text(format!("{accessor}|{resource}")))
        })
    })
}

fn two_granted() -> Kernel {
    Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:a:reader"), reader(&[]))
            .bind(Exact::new("urn:b:reader"), reader(&[])),
    ))
    .with_grants(
        &Capability::root(),
        [("urn:a:", [SCOPE_A]), ("urn:b:", [SCOPE_B])],
    )
}

fn read(kernel: &Kernel, target: &str, cap: &Capability) -> String {
    body(block_on(kernel.issue(source(target), cap)).unwrap())
}

#[test]
fn an_endpoint_reads_its_own_grant_and_the_accessor_agrees() {
    let kernel = two_granted();
    let got = read(&kernel, "urn:a:reader", &Capability::root());
    let (accessor, resource) = got.split_once('|').unwrap();
    assert_eq!(accessor, SCOPE_A);
    assert!(resource.contains("prefix     urn:a:"), "{resource}");
    assert!(
        resource.contains(&format!("scope      {SCOPE_A}")),
        "{resource}"
    );
}

#[test]
fn two_issuers_with_different_grants_never_share_an_answer() {
    // The cache-collision test: the same request (`urn:kernel:grant`), the same
    // capability, the same (empty) chain, two issuers with different grants. A key that
    // ignored the grant would serve B the answer A stored.
    let kernel = two_granted();
    let cap = Capability::root().attenuate(["urn:cap:caller"]);
    let a = read(&kernel, "urn:a:reader", &cap);
    assert!(
        a.contains("urn:a:") && a.contains(SCOPE_A) && !a.contains(SCOPE_B),
        "{a}"
    );
    let b = read(&kernel, "urn:b:reader", &cap);
    assert!(
        b.contains("urn:b:") && b.contains(SCOPE_B) && !b.contains(SCOPE_A),
        "{b}"
    );
    // Each grant's answer IS cached, under its own key: A again is a hit, and A's.
    let hits = kernel.cache_counts().hits;
    let a_again = read(&kernel, "urn:a:reader", &cap);
    assert_eq!(a_again, a);
    assert_eq!(
        kernel.cache_counts().hits,
        hits + 1,
        "A's answer is served from A's entry"
    );
    let b_again = read(&kernel, "urn:b:reader", &cap);
    assert_eq!(b_again, b);
    assert_eq!(kernel.cache_counts().hits, hits + 2);
    // And a top-level read under that capability is neither.
    let top = body(block_on(kernel.issue(source("urn:kernel:grant"), &cap)).unwrap());
    assert!(top.contains("no grant"), "{top}");
}

#[test]
fn a_top_level_request_reads_no_grant() {
    let kernel = two_granted();
    let got =
        body(block_on(kernel.issue(source("urn:kernel:grant"), &Capability::root())).unwrap());
    assert!(got.starts_with("grant\n  no grant"), "{got}");
    assert!(kernel.is_cached(&source("urn:kernel:grant"), &Capability::root()));
    let turtle = body(
        block_on(kernel.issue(
            source("urn:kernel:grant").with_arg("as", ArgRef::Inline(b"text/turtle".to_vec())),
            &Capability::root(),
        ))
        .unwrap(),
    );
    assert!(
        turtle.contains("<urn:kernel:grant> a ik:GrantReading ;\n    ik:granted false ."),
        "{turtle}"
    );
}

#[test]
fn an_endpoint_no_grant_covers_reads_no_grant() {
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:a:reader"), reader(&[]))
            .bind(Exact::new("urn:c:reader"), reader(&[])),
    ))
    .with_grants(&Capability::root(), [("urn:a:", [SCOPE_A])]);
    // A reads first and stores its answer; C, same capability and chain, is not served it.
    assert!(read(&kernel, "urn:a:reader", &Capability::root()).contains(SCOPE_A));
    let c = read(&kernel, "urn:c:reader", &Capability::root());
    assert!(c.starts_with("-|grant\n  no grant"), "{c}");
}

#[test]
fn a_confined_endpoint_reads_no_grant() {
    // The same endpoint instance the host granted at `urn:a:reader`, answered this time by
    // a confinement: the confinement rule gives it no grant, accessor and resource alike.
    let granted: Arc<dyn Endpoint> = Arc::new(reader(&[]));
    let inner = Arc::clone(&granted);
    let outer = AsyncFnEndpoint::new("outer", move |inv| {
        let inner = Arc::clone(&inner);
        Box::pin(async move {
            let corridor =
                Arc::new(EndpointSpace::new().bind_arc(Exact::new("urn:a:reader"), inner));
            inv.confine(iri("urn:ctx:jail"), corridor)
                .source(&iri("urn:a:reader"))
                .await
        })
    });
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind_arc(Exact::new("urn:a:reader"), granted)
            .bind(Exact::new("urn:a:outer"), outer),
    ))
    .with_grants(&Capability::root(), [("urn:a:", [SCOPE_A])]);
    // Directly: its grant.
    assert!(read(&kernel, "urn:a:reader", &Capability::root()).starts_with(SCOPE_A));
    // Through the confinement (the outer endpoint holds a grant of its own, and the
    // confined reader still gets none: the resource names the reader's, not its caller's).
    let confined = read(&kernel, "urn:a:outer", &Capability::root());
    assert!(confined.starts_with("-|grant\n  no grant"), "{confined}");
}

#[test]
fn no_argument_or_request_field_changes_whose_grant_is_answered() {
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(
                Exact::new("urn:b:reader"),
                reader(&[
                    ("endpoint", "urn:a:reader"),
                    ("target", "urn:a:reader"),
                    ("prefix", "urn:a:"),
                    ("grant", "urn:a:"),
                    ("issuer", "urn:a:reader"),
                ]),
            )
            .bind(Exact::new("urn:a:reader"), reader(&[])),
    ))
    .with_grants(
        &Capability::root(),
        [("urn:a:", [SCOPE_A]), ("urn:b:", [SCOPE_B])],
    );
    // A stores its answer first, so a key that the arguments could steer would find it.
    assert!(read(&kernel, "urn:a:reader", &Capability::root()).contains(SCOPE_A));
    let b = read(&kernel, "urn:b:reader", &Capability::root());
    assert!(
        b.contains("prefix     urn:b:") && b.contains(SCOPE_B),
        "{b}"
    );
    assert!(!b.contains(SCOPE_A), "{b}");
    // A top-level request naming an endpoint gets no grant either.
    let named =
        source("urn:kernel:grant").with_arg("endpoint", ArgRef::Inline(b"urn:a:reader".to_vec()));
    let got = body(block_on(kernel.issue(named, &Capability::root())).unwrap());
    assert!(got.contains("no grant"), "{got}");
}

// ---------------------------------------------------------------------------------------
// Description

#[test]
fn both_appear_in_the_catalog_and_answer_meta() {
    let kernel = empty_kernel();
    let names: Vec<String> = kernel
        .entries()
        .unwrap()
        .into_iter()
        .map(|entry| entry.pattern)
        .collect();
    for op in ["urn:kernel:clock", "urn:kernel:grant"] {
        assert!(names.iter().any(|name| name == op), "{op} not in {names:?}");
        let description = kernel
            .describe(&iri(op))
            .unwrap_or_else(|| panic!("{op} is described"));
        assert!(description.verbs.contains(&Verb::Source), "{op}");
        assert!(description.verbs.contains(&Verb::Meta), "{op}");
        assert!(
            description
                .action_specs()
                .iter()
                .all(|spec| spec.requires.is_empty()),
            "{op} enforces no capability, so it declares none"
        );
    }
}

// ---------------------------------------------------------------------------------------
// With the leaf key on

/// A leaf-shaped endpoint (no arguments) that reads the corridor both ways: the accessor
/// and the resource. Its answer is cacheable.
fn stamp() -> AsyncFnEndpoint {
    AsyncFnEndpoint::new("stamp", |inv| {
        Box::pin(async move {
            let accessor = inv
                .pinned_now()
                .map_or("-".to_string(), |t| t.as_millis().to_string());
            let resource =
                String::from_utf8(inv.source(&iri("urn:kernel:clock")).await?.bytes).unwrap();
            Ok(text(format!("{accessor}|{resource}")).cacheable())
        })
    })
}

#[test]
fn with_the_leaf_key_a_reader_of_the_clock_is_stored_under_the_chains_key() {
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:stamp"), stamp()),
    ))
    .with_leaf_key(true);
    let cap = Capability::root();
    let read_in =
        |scope: Scope| body(block_on(kernel.issue_in(source("urn:stamp"), &cap, scope)).unwrap());
    // Seen twice, in two corridors, so a leaf would be eligible from here on.
    let a = as_of("urn:ctx:time:a", 1_000);
    let b = as_of("urn:ctx:time:b", 2_000);
    let got_a = read_in(a.clone());
    assert!(
        got_a.starts_with("1000|") && got_a.contains("instant    1000 ms"),
        "{got_a}"
    );
    let got_b = read_in(b.clone());
    assert!(
        got_b.starts_with("2000|") && got_b.contains("instant    2000 ms"),
        "{got_b}"
    );
    // It issued a sub-request: a composite, keyed by each chain, never a leaf.
    assert!(kernel.is_cached_in(&source("urn:stamp"), &cap, &a));
    assert!(kernel.is_cached_in(&source("urn:stamp"), &cap, &b));
    assert_eq!(kernel.cache_counts().leaf_stores, 0);
    // Accessor and resource agree, and each chain is served its own answer.
    assert_eq!(read_in(a.clone()), got_a);
    assert_eq!(read_in(b), got_b);
    let c = as_of("urn:ctx:time:a", 3_000);
    let got_c = read_in(c);
    assert!(
        got_c.starts_with("3000|") && got_c.contains("instant    3000 ms"),
        "{got_c}"
    );
    assert_eq!(kernel.cache_counts().leaf_stores, 0);
    // Live: neither stored nor served a pinned answer.
    let live = body(block_on(kernel.issue(source("urn:stamp"), &cap)).unwrap());
    assert!(
        live.starts_with("-|") && live.contains("kind       live"),
        "{live}"
    );
    assert!(!kernel.is_cached(&source("urn:stamp"), &cap));
}

#[test]
fn with_the_leaf_key_a_reader_of_its_grant_never_crosses_grants() {
    let kernel = two_granted().with_leaf_key(true);
    let cap = Capability::root();
    for _ in 0..2 {
        let a = read(&kernel, "urn:a:reader", &cap);
        assert!(
            a.starts_with(SCOPE_A) && a.contains("prefix     urn:a:"),
            "{a}"
        );
        let b = read(&kernel, "urn:b:reader", &cap);
        assert!(
            b.starts_with(SCOPE_B) && b.contains("prefix     urn:b:"),
            "{b}"
        );
    }
    assert_eq!(kernel.cache_counts().leaf_stores, 0);
}
