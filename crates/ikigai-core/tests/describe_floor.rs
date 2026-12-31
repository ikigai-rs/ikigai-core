//! **The floor, `Meta` and `Kernel::describe` on a door with no description** (ledger
//! #5554, step 5 of `docs/design/describe-outcomes.md`).
//!
//! A door whose contract could not be obtained answers `Endpoint::describe_outcome`
//! with `Unresolved` or `Absent`, and may still hand `describe()` a stand-in that
//! declares nothing and is NOT marked volatile. Before this item three paths read the
//! stand-in: the capability floor remembered it as "requires nothing" until the bindings
//! changed, `Meta` rendered it as the contract, and `Kernel::describe` returned it.
//!
//! The decision (the owner, 2026-12-31): a door on a mount
//! (`Endpoint::checks_arguments_remotely`) is let through, because the peer checks the
//! caller itself; any other door is refused with the classified error, and nothing runs.
//! Nothing is remembered either way.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::executor::block_on;
use ikigai_core::{
    Absence, Alias, AliasTable, Capability, Confine, DescribeOutcome, Description, Endpoint,
    EndpointSpace, Error, Exact, FailureClass, Fallback, Invocation, Iri, Kernel, Limit,
    MetaRenderer, Persistence, ReprType, Representation, Request, Result, Space, Unresolved,
    UnresolvedReason, Verb,
};

const DOOR: &str = "urn:peer:door";
const MISSING: &str = "urn:peer:missing";
const READ: &str = "urn:cap:peer:read";

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn timeout() -> DescribeOutcome {
    DescribeOutcome::Unresolved(Unresolved::new(UnresolvedReason::Timeout))
}

fn permanent() -> DescribeOutcome {
    DescribeOutcome::Unresolved(Unresolved::new(UnresolvedReason::Failed(
        FailureClass::Permanent,
    )))
}

fn absent() -> DescribeOutcome {
    DescribeOutcome::Absent(Absence::Unbound, Persistence::ThisWalk)
}

/// The door's real contract: `Source`, gated on `READ`.
fn real() -> Description {
    Description::new("peer-door")
        .verb(Verb::Source)
        .requires(READ)
}

/// A door whose `describe_outcome` answers the scripted outcomes first, then its real
/// contract. Its `describe()` is the stand-in a careless adapter answers: no verb, no
/// requirement, and NOT marked volatile.
struct Door {
    script: Mutex<VecDeque<DescribeOutcome>>,
    contract: Description,
    remote: bool,
    entered: AtomicU32,
}

impl Door {
    fn new(remote: bool, script: Vec<DescribeOutcome>) -> Arc<Self> {
        Self::with(remote, script, real())
    }

    fn with(remote: bool, script: Vec<DescribeOutcome>, contract: Description) -> Arc<Self> {
        Arc::new(Door {
            script: Mutex::new(script.into()),
            contract,
            remote,
            entered: AtomicU32::new(0),
        })
    }

    fn entered(&self) -> u32 {
        self.entered.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Endpoint for Door {
    async fn invoke(&self, _: &Invocation<'_>) -> Result<Representation> {
        self.entered.fetch_add(1, Ordering::SeqCst);
        Ok(Representation::new(
            ReprType::new("text/plain"),
            b"from the peer".to_vec(),
        ))
    }
    fn describe(&self) -> Description {
        Description::new("stand-in")
    }
    fn describe_outcome(&self) -> DescribeOutcome {
        self.script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| DescribeOutcome::Described(self.contract.clone()))
    }
    fn checks_arguments_remotely(&self) -> bool {
        self.remote
    }
}

/// A `Door` shared by the test and the space.
struct Shared(Arc<Door>);

#[async_trait]
impl Endpoint for Shared {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        self.0.invoke(inv).await
    }
    fn describe(&self) -> Description {
        self.0.describe()
    }
    fn describe_outcome(&self) -> DescribeOutcome {
        self.0.describe_outcome()
    }
    fn checks_arguments_remotely(&self) -> bool {
        self.0.checks_arguments_remotely()
    }
}

/// Renders a description as its id, so a stand-in shows up as `stand-in`.
struct IdRenderer;

impl MetaRenderer for IdRenderer {
    fn render(&self, description: &Description, _: &ReprType) -> Result<Representation> {
        Ok(Representation::new(
            ReprType::new("text/plain"),
            description.id.as_bytes().to_vec(),
        ))
    }
}

fn kernel_over(space: impl Space + 'static) -> Kernel {
    Kernel::with_meta_renderer(Arc::new(space), Arc::new(IdRenderer))
}

fn kernel_of(door: &Arc<Door>) -> Kernel {
    kernel_over(EndpointSpace::new().bind(Exact::new(DOOR), Shared(Arc::clone(door))))
}

fn source(kernel: &Kernel, target: &str, capability: &Capability) -> Result<Vec<u8>> {
    block_on(kernel.issue(Request::new(Verb::Source, iri(target)), capability)).map(|r| r.bytes)
}

fn meta(kernel: &Kernel, target: &str, capability: &Capability) -> Result<String> {
    block_on(kernel.issue(Request::new(Verb::Meta, iri(target)), capability))
        .map(|r| String::from_utf8(r.bytes).unwrap())
}

fn nobody() -> Capability {
    Capability::scoped(Vec::<String>::new())
}

fn reader() -> Capability {
    Capability::scoped([READ.to_string()])
}

// ─── The floor ───────────────────────────────────────────────────────────────────

/// A door that times out once, with a stand-in NOT marked volatile: the floor does not
/// remember "requires nothing", and the real requirement holds on the next request.
#[test]
fn a_timed_out_door_is_not_remembered_and_its_requirement_holds_next_time() {
    // On a mount, so the first request goes through to the peer's own check.
    let door = Door::new(true, vec![timeout()]);
    let kernel = kernel_of(&door);
    assert_eq!(source(&kernel, DOOR, &nobody()).unwrap(), b"from the peer");
    assert_eq!(door.entered(), 1);
    let error = source(&kernel, DOOR, &nobody()).unwrap_err();
    assert!(matches!(error, Error::Denied(_)), "got {error:?}");
    assert_eq!(door.entered(), 1, "the real floor refused before dispatch");
    assert_eq!(source(&kernel, DOOR, &reader()).unwrap(), b"from the peer");

    // And on a local door: refused once, then floored on its real contract.
    let door = Door::new(false, vec![timeout()]);
    let kernel = kernel_of(&door);
    let error = source(&kernel, DOOR, &nobody()).unwrap_err();
    assert!(matches!(error, Error::Timeout(_)), "got {error:?}");
    let error = source(&kernel, DOOR, &nobody()).unwrap_err();
    assert!(matches!(error, Error::Denied(_)), "got {error:?}");
    assert_eq!(door.entered(), 0);
}

/// The decision for a door on a mount: let through, every time it is unresolved, and the
/// peer's answer is the answer. A wrapper (`Confine`) keeps it a mounted door.
#[test]
fn a_mounted_door_with_no_description_is_let_through_to_its_peer() {
    let door = Door::new(true, vec![timeout(), timeout(), permanent()]);
    let kernel = kernel_of(&door);
    for _ in 0..3 {
        assert_eq!(source(&kernel, DOOR, &nobody()).unwrap(), b"from the peer");
    }
    assert_eq!(door.entered(), 3, "each request reached the peer");

    let door = Door::new(true, vec![timeout()]);
    let confined = Confine::new(
        iri("urn:test:corridor"),
        Arc::new(EndpointSpace::new()),
        Arc::new(Shared(Arc::clone(&door))),
    );
    assert!(confined.checks_arguments_remotely());
    let kernel = kernel_over(EndpointSpace::new().bind(Exact::new(DOOR), confined));
    assert_eq!(source(&kernel, DOOR, &nobody()).unwrap(), b"from the peer");
    assert_eq!(door.entered(), 1);
}

/// The decision for any other door: refused with the classified error, and nothing runs.
/// A wrapper (`Confine`) keeps it a local door.
#[test]
fn a_local_door_with_no_description_is_refused_with_the_classified_error() {
    let door = Door::new(false, vec![timeout(), permanent()]);
    let kernel = kernel_of(&door);
    let error = source(&kernel, DOOR, &reader()).unwrap_err();
    assert_eq!(
        error,
        Error::Timeout(format!(
            "the contract of {DOOR} could not be obtained in time, so nothing was run"
        ))
    );
    let error = source(&kernel, DOOR, &reader()).unwrap_err();
    assert_eq!(error.class(), FailureClass::Permanent, "got {error:?}");
    assert_eq!(door.entered(), 0, "nothing ran");
    assert_eq!(source(&kernel, DOOR, &reader()).unwrap(), b"from the peer");

    let door = Door::new(false, vec![timeout()]);
    let confined = Confine::new(
        iri("urn:test:corridor"),
        Arc::new(EndpointSpace::new()),
        Arc::new(Shared(Arc::clone(&door))),
    );
    assert!(!confined.checks_arguments_remotely());
    let kernel = kernel_over(EndpointSpace::new().bind(Exact::new(DOOR), confined));
    let error = source(&kernel, DOOR, &reader()).unwrap_err();
    assert!(matches!(error, Error::Timeout(_)), "got {error:?}");
    assert_eq!(door.entered(), 0);
}

/// An absent local door answers as a name bound nowhere; a mounted one goes to its peer.
#[test]
fn an_absent_door_answers_as_unbound_unless_it_is_mounted() {
    let door = Door::new(false, vec![absent()]);
    let kernel = kernel_of(&door);
    let hidden = source(&kernel, DOOR, &reader()).unwrap_err();
    let missing = source(&kernel, MISSING, &reader()).unwrap_err();
    assert_eq!(hidden, Error::Unresolved(iri(DOOR)));
    assert!(matches!(missing, Error::Unresolved(_)));
    assert_eq!(door.entered(), 0);
    // `ThisWalk`: not kept, so the next request reads the real contract.
    assert_eq!(source(&kernel, DOOR, &reader()).unwrap(), b"from the peer");

    let door = Door::new(true, vec![absent()]);
    let kernel = kernel_of(&door);
    assert_eq!(source(&kernel, DOOR, &nobody()).unwrap(), b"from the peer");
}

/// A healthy door is still described once and floored from the memo afterwards.
#[test]
fn a_healthy_door_is_described_once() {
    struct Counting(AtomicU32);
    #[async_trait]
    impl Endpoint for Counting {
        async fn invoke(&self, _: &Invocation<'_>) -> Result<Representation> {
            Ok(Representation::new(
                ReprType::new("text/plain"),
                b"ok".to_vec(),
            ))
        }
        fn describe(&self) -> Description {
            self.0.fetch_add(1, Ordering::SeqCst);
            real()
        }
    }
    let counting = Arc::new(Counting(AtomicU32::new(0)));
    let kernel = kernel_over(EndpointSpace::new().bind_arc(Exact::new(DOOR), counting.clone()));
    for _ in 0..4 {
        let error = source(&kernel, DOOR, &nobody()).unwrap_err();
        assert!(matches!(error, Error::Denied(_)), "got {error:?}");
    }
    assert_eq!(counting.0.load(Ordering::SeqCst), 1);
}

// ─── Meta ────────────────────────────────────────────────────────────────────────

/// `Meta` of an unresolved door answers the classified error, mounted or not, and is
/// not cached: the next `Meta` renders the real contract, never the stand-in.
#[test]
fn meta_on_an_unresolved_door_answers_the_classified_error_uncached() {
    for remote in [false, true] {
        let door = Door::new(remote, vec![timeout(), permanent()]);
        let kernel = kernel_of(&door);
        let error = meta(&kernel, DOOR, &reader()).unwrap_err();
        assert!(matches!(error, Error::Timeout(_)), "{remote}: {error:?}");
        assert!(!error.to_string().contains("stand-in"));
        let error = meta(&kernel, DOOR, &reader()).unwrap_err();
        assert_eq!(
            error.class(),
            FailureClass::Permanent,
            "{remote}: {error:?}"
        );
        assert_eq!(meta(&kernel, DOOR, &reader()).unwrap(), "peer-door");
    }
}

/// `Meta` of an absent door answers as an unbound name does.
#[test]
fn meta_on_an_absent_door_answers_as_an_unbound_name() {
    for remote in [false, true] {
        let door = Door::new(remote, vec![absent()]);
        let kernel = kernel_of(&door);
        assert_eq!(
            meta(&kernel, DOOR, &reader()).unwrap_err(),
            Error::Unresolved(iri(DOOR))
        );
        assert_eq!(
            meta(&kernel, MISSING, &reader()).unwrap_err(),
            Error::Unresolved(iri(MISSING))
        );
    }
}

/// A door hidden from the caller answers as it does today, whatever its description
/// did: a limiter's door is a miss before anything is described, and an
/// existence-sensitive door the floor remembered hides from a caller it refuses.
#[test]
fn meta_on_a_hidden_door_answers_as_today() {
    let door = Door::new(false, vec![timeout()]);
    let space = Fallback::new(vec![
        Arc::new(Limit::new("urn:peer:")) as Arc<dyn Space>,
        Arc::new(EndpointSpace::new().bind(Exact::new(DOOR), Shared(Arc::clone(&door)))),
    ]);
    let kernel = kernel_over(space);
    assert_eq!(
        meta(&kernel, DOOR, &reader()).unwrap_err(),
        Error::Unresolved(iri(DOOR))
    );

    let door = Door::with(false, vec![], real().existence_sensitive());
    let kernel = kernel_of(&door);
    assert_eq!(meta(&kernel, DOOR, &reader()).unwrap(), "peer-door");
    // The remembered healthy floor stays valid, so a later outcome is not consulted.
    door.script.lock().unwrap().push_back(timeout());
    assert_eq!(
        meta(&kernel, DOOR, &nobody()).unwrap_err(),
        Error::Unresolved(iri(DOOR))
    );
}

/// For a door that is existence-sensitive, a denied caller and an allowed one get the
/// same error while its contract cannot be obtained: the kernel cannot tell them apart.
#[test]
fn a_denied_and_an_allowed_caller_get_the_same_error_for_a_sensitive_door() {
    let sensitive = real().existence_sensitive();
    for verb in [Verb::Source, Verb::Meta] {
        let door = Door::with(false, vec![timeout(), timeout()], sensitive.clone());
        let kernel = kernel_of(&door);
        let ask = |capability: &Capability| {
            block_on(kernel.issue(Request::new(verb, iri(DOOR)), capability)).unwrap_err()
        };
        let denied = ask(&nobody());
        let allowed = ask(&reader());
        assert_eq!(denied, allowed, "{verb:?}");
        assert!(matches!(denied, Error::Timeout(_)), "{verb:?}: {denied:?}");
        assert_eq!(door.entered(), 0);
    }
}

// ─── Views ───────────────────────────────────────────────────────────────────────

fn view_kernel(door: &Arc<Door>) -> Kernel {
    let doors = EndpointSpace::new().bind(Exact::new(DOOR), Shared(Arc::clone(door)));
    let views = Alias::new(
        Arc::new(AliasTable::new().exact_at_root("urn:view:door", DOOR)),
        Arc::new(EndpointSpace::new()),
    );
    kernel_over(Fallback::new(vec![
        Arc::new(doors) as Arc<dyn Space>,
        Arc::new(views),
    ]))
}

/// `Meta` of a view onto an unresolved target answers the error; onto an absent target,
/// the view keeps its own contract.
#[test]
fn meta_of_a_view_follows_its_targets_outcome() {
    let door = Door::new(true, vec![timeout()]);
    let kernel = view_kernel(&door);
    let error = meta(&kernel, "urn:view:door", &Capability::root()).unwrap_err();
    assert!(matches!(error, Error::Timeout(_)), "got {error:?}");

    let door = Door::new(true, vec![absent()]);
    let kernel = view_kernel(&door);
    let view = meta(&kernel, "urn:view:door", &Capability::root()).unwrap();
    assert_eq!(view, "alias-view");
}

// ─── Kernel::describe ────────────────────────────────────────────────────────────

/// `Kernel::describe` answers `None` for a door with no description, never the stand-in,
/// and `Kernel::describe_outcome` says why.
#[test]
fn kernel_describe_answers_none_and_its_sibling_says_why() {
    let door = Door::new(true, vec![timeout(), timeout(), absent()]);
    let kernel = kernel_of(&door);
    assert_eq!(kernel.describe(&iri(DOOR)), None);
    assert_eq!(kernel.describe_outcome(&iri(DOOR)), timeout());
    assert!(matches!(
        kernel.describe_outcome(&iri(DOOR)),
        DescribeOutcome::Absent(Absence::Unbound, Persistence::ThisWalk)
    ));
    assert_eq!(kernel.describe(&iri(DOOR)).unwrap().id, "peer-door");
    assert!(matches!(
        kernel.describe_outcome(&iri(MISSING)),
        DescribeOutcome::Absent(Absence::Unbound, _)
    ));

    // A view onto a door whose contract could not be obtained cannot say either.
    let door = Door::new(true, vec![timeout()]);
    let kernel = view_kernel(&door);
    assert_eq!(kernel.describe(&iri("urn:view:door")), None);
}

/// An unresolved door never gets a cache share: a mounted door let through while its
/// contract is unknown runs under the caller's own capability, principal included, even
/// though its real contract shares `Source` by scope set. Once described, it shares.
#[test]
fn an_unresolved_door_gets_no_cache_share() {
    use ikigai_core::ActionSpec;

    struct Seeing {
        door: Arc<Door>,
        seen: Mutex<Vec<Option<String>>>,
    }
    #[async_trait]
    impl Endpoint for Seeing {
        async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
            self.seen
                .lock()
                .unwrap()
                .push(inv.capability.principal().map(str::to_string));
            Ok(Representation::new(
                ReprType::new("text/plain"),
                b"shared".to_vec(),
            ))
        }
        fn describe(&self) -> Description {
            self.door.describe()
        }
        fn describe_outcome(&self) -> DescribeOutcome {
            self.door.describe_outcome()
        }
        fn checks_arguments_remotely(&self) -> bool {
            true
        }
    }

    let contract = Description::new("peer-door")
        .verb(Verb::Source)
        .action(ActionSpec::new(Verb::Source).shared_by_scope_set());
    let seeing = Arc::new(Seeing {
        door: Door::with(true, vec![timeout()], contract),
        seen: Mutex::new(Vec::new()),
    });
    let kernel = kernel_over(EndpointSpace::new().bind_arc(Exact::new(DOOR), seeing.clone()));
    let alice = Capability::scoped([READ])
        .with_principal("urn:principal:alice")
        .unwrap();
    source(&kernel, DOOR, &alice).unwrap();
    source(&kernel, DOOR, &alice).unwrap();
    assert_eq!(
        *seeing.seen.lock().unwrap(),
        [Some("urn:principal:alice".to_string()), None],
        "unresolved: the caller's own capability; described: the shared one"
    );
}
