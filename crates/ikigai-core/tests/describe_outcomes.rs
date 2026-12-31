//! Per-entry outcomes, listing gaps, and the aggregate cache bounds they impose.
use async_trait::async_trait;
use ikigai_core::{
    describe_entry_outcome, select_actions_walk, Absence, ActionQuery, Alias, AliasTable, Confine,
    ContractCaching, DescribeOutcome, Endpoint, EntryOutcome, Enumeration, FailureClass, Gap,
    GapReason, Invocation, Level, Mount, Persistence, Swappable, Threaded, Unresolved,
    UnresolvedReason,
};
use std::sync::Arc;
use std::sync::Mutex;

use futures::executor::block_on;
use ikigai_core::{
    describe_entry, Capability, Description, EndpointSpace, Exact, Expiry, Fallback, FnEndpoint,
    Iri, Kernel, Limit, MetaRenderer, ReprType, Representation, Request, Resolution, Resolved,
    Scope, Space, SpaceEntry, UriTemplate, Verb,
};

struct IdRenderer;
impl MetaRenderer for IdRenderer {
    fn render(&self, d: &Description, _: &ReprType) -> ikigai_core::Result<Representation> {
        Ok(Representation::new(
            ReprType::new("text/turtle"),
            d.id.as_bytes().to_vec(),
        ))
    }
}

fn door(id: &'static str, description: Description) -> FnEndpoint {
    FnEndpoint::new(id, move |_| {
        Ok(Representation::new(
            ReprType::new("text/plain"),
            id.as_bytes().to_vec(),
        ))
    })
    .with_description(description)
}

/// A space that resolves one door but cannot enumerate (`entries` is the default `None`),
/// the shape of a rewrite or a remote whose listing is unavailable.
struct Opaque(Arc<FnEndpoint>);
impl Space for Opaque {
    fn resolve(&self, request: &Request, _: &Scope) -> Resolution {
        if request.target.as_str() == "urn:opaque:door" {
            Resolution::Hit(Resolved::new(self.0.clone(), Default::default()))
        } else {
            Resolution::Miss
        }
    }
}

fn read(kernel: &Kernel, target: &str) -> Representation {
    block_on(kernel.issue(
        Request::new(Verb::Source, Iri::parse(target).unwrap()),
        &Capability::root(),
    ))
    .unwrap()
}

fn text(repr: &Representation) -> String {
    String::from_utf8(repr.bytes.clone()).unwrap()
}

#[test]
fn an_opaque_member_leaves_a_gap_beside_an_enumerable_one() {
    let opaque = Arc::new(door(
        "urn:opaque:door",
        Description::new("urn:opaque:door").verb(Verb::Source),
    ));
    let space = Fallback::new(vec![
        Arc::new(EndpointSpace::new().bind(
            Exact::new("urn:listed:door"),
            door(
                "urn:listed:door",
                Description::new("urn:listed:door").verb(Verb::Source),
            ),
        )),
        Arc::new(Opaque(opaque)),
    ]);
    assert_eq!(space.entries().map(|e| e.len()), Some(1));
    let listing = space.enumerate();
    assert_eq!(listing.entries, space.entries().unwrap());
    assert_eq!(listing.gaps, [Gap::new(GapReason::Opaque, None)]);
    let kernel = Kernel::with_meta_renderer(Arc::new(space), Arc::new(IdRenderer));

    // Reachable: the door answers.
    assert_eq!(text(&read(&kernel, "urn:opaque:door")), "urn:opaque:door");

    let catalog = text(&read(&kernel, "urn:kernel:catalog"));
    let actions = text(&read(&kernel, "urn:kernel:actions"));
    assert!(catalog.contains("urn:listed:door") && actions.contains("urn:listed:door"));
    assert!(!catalog.contains("urn:opaque:door"));
    assert!(!actions.contains("urn:opaque:door"));
    let walk = kernel.select_actions_walk(&ActionQuery::default());
    assert!(!walk.complete);
    assert_eq!(walk.caching, ContractCaching::UntilRebind);
}

#[test]
fn an_opaque_root_leaves_an_incomplete_walk_even_with_kernel_operations() {
    let opaque = Arc::new(door(
        "urn:opaque:door",
        Description::new("urn:opaque:door").verb(Verb::Source),
    ));
    let kernel = Kernel::with_meta_renderer(Arc::new(Opaque(opaque)), Arc::new(IdRenderer));
    let actions = text(&read(&kernel, "urn:kernel:actions"));
    assert!(!kernel.select_actions_walk(&ActionQuery::default()).complete);
    assert!(actions.contains("urn:kernel:"));
    assert!(!actions.contains("urn:opaque:door"));
}

#[test]
fn distinct_probe_outcomes_keep_the_legacy_none_projection() {
    let space = Fallback::new(vec![
        Arc::new(Limit::new("urn:limited:")),
        Arc::new(
            EndpointSpace::new()
                .bind(
                    Exact::new("urn:limited:door"),
                    door("urn:limited:door", Description::new("urn:limited:door")),
                )
                // Binds first, so a probe of the template below lands here.
                .bind(
                    UriTemplate::parse("urn:shared:{x}").unwrap(),
                    door("first", Description::new("first")),
                ),
        ),
    ]);
    let cases = [
        // Neither an IRI nor a template.
        SpaceEntry::new("not an iri", "anything"),
        // A parseable IRI bound nowhere: a confirmed miss.
        SpaceEntry::new("urn:nowhere:door", "nowhere"),
        // A name the limiter carved out.
        SpaceEntry::new("urn:limited:door", "urn:limited:door"),
        // A template whose probe misses.
        SpaceEntry::new("urn:missing:{x}", "missing"),
        // A template whose probe lands on a different binding.
        SpaceEntry::new("urn:shared:{y}", "second"),
    ];
    for (entry, expected) in cases.iter().zip([
        EntryOutcome::Absent(Absence::Malformed, Persistence::UntilRebind),
        EntryOutcome::Absent(Absence::Unbound, Persistence::UntilRebind),
        EntryOutcome::Absent(Absence::Limited, Persistence::UntilRebind),
        EntryOutcome::Unresolved(Unresolved::new(UnresolvedReason::Unprobeable)),
        EntryOutcome::Unresolved(Unresolved::new(UnresolvedReason::Unprobeable)),
    ]) {
        assert_eq!(describe_entry_outcome(&space, entry), expected);
        assert_eq!(describe_entry(&space, entry), None, "{}", entry.pattern);
    }
}

/// The in-flight method deliberately advertises a cacheable action. No
/// enumerating consumer may use it in place of the adapter's actual outcome.
struct Peer(Arc<Mutex<DescribeOutcome>>);

#[async_trait]
impl Endpoint for Peer {
    async fn invoke(&self, _: &Invocation<'_>) -> ikigai_core::Result<Representation> {
        unreachable!()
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

#[test]
fn a_timeout_expires_both_faces_and_recovery_needs_no_rebind() {
    let state = Arc::new(Mutex::new(DescribeOutcome::Unresolved(Unresolved::new(
        UnresolvedReason::Timeout,
    ))));
    let peer = EndpointSpace::new()
        .bind(Exact::new("urn:peer:slow"), Peer(state.clone()))
        .bind(
            Exact::new("urn:peer:ready"),
            door("ready", Description::new("ready").verb(Verb::Source)),
        );
    let kernel = Kernel::with_meta_renderer(Arc::new(peer), Arc::new(IdRenderer));
    for target in ["urn:kernel:actions", "urn:kernel:catalog"] {
        let answer = read(&kernel, target);
        assert_eq!(answer.expiry, Expiry::Always);
        let body = text(&answer);
        assert!(body.contains("ready"));
        assert!(!body.contains("stand-in") && !body.contains("urn:peer:slow"));
    }
    *state.lock().unwrap() = DescribeOutcome::Described(
        Description::new("urn:peer:slow")
            .verb(Verb::Source)
            .contract_volatile(),
    );
    for target in ["urn:kernel:actions", "urn:kernel:catalog"] {
        assert!(text(&read(&kernel, target)).contains("urn:peer:slow"));
    }
    *state.lock().unwrap() = DescribeOutcome::Unresolved(Unresolved::new(
        UnresolvedReason::Failed(FailureClass::Transient),
    ));
    for target in ["urn:kernel:actions", "urn:kernel:catalog"] {
        let answer = read(&kernel, target);
        assert_eq!(answer.expiry, Expiry::Always);
        assert!(!text(&answer).contains("urn:peer:slow"));
    }
}

#[test]
fn a_shadowed_success_cannot_replace_a_failed_binding_or_its_alias() {
    let state = Arc::new(Mutex::new(DescribeOutcome::Unresolved(Unresolved::new(
        UnresolvedReason::Timeout,
    ))));
    let first = EndpointSpace::new().bind(
        Exact::new("urn:peer:door"),
        Confine::new(
            Iri::parse("urn:test:scope").unwrap(),
            Arc::new(EndpointSpace::new()),
            Arc::new(Peer(state.clone())),
        ),
    );
    let second = EndpointSpace::new().bind(
        Exact::new("urn:peer:door"),
        door("other", Description::new("other").verb(Verb::Source)),
    );
    let alias = Alias::new(
        Arc::new(AliasTable::new().exact_at_root("urn:test:view", "urn:peer:door")),
        Arc::new(Fallback::new(vec![
            Arc::new(Threaded::new(Arc::new(first), "urn:test:thread")),
            Arc::new(second),
        ])),
    );
    let entries = alias.enumerate().entries;
    assert_eq!(entries.len(), 3);
    for entry in &entries {
        assert_eq!(
            describe_entry_outcome(&alias, entry),
            EntryOutcome::Unresolved(Unresolved::new(UnresolvedReason::Timeout))
        );
    }
    let walk = select_actions_walk(&alias, &ActionQuery::default());
    assert!(!walk.complete && walk.matches.is_empty());
    let bound = ContractCaching::MaxAge(std::time::Duration::from_secs(7));
    *state.lock().unwrap() = DescribeOutcome::Absent(Absence::Unbound, Persistence::For(bound));
    // The peer's doors are not there; the view onto one is bound here, so it keeps its row.
    let (view, doors) = entries.split_last().unwrap();
    for entry in doors {
        assert_eq!(
            describe_entry_outcome(&alias, entry),
            EntryOutcome::Absent(Absence::Unbound, Persistence::For(bound))
        );
    }
    let kept = describe_entry(&alias, view).expect("a bound view keeps its row");
    assert_eq!(kept.description.id, "alias-view");
    assert_eq!(kept.description.contract_caching, bound);
    let walk = select_actions_walk(&alias, &ActionQuery::default());
    assert!(walk.complete);
    assert!(walk.matches.iter().all(|m| m.endpoint == "urn:test:view"));
    assert!(!walk.matches.is_empty());
    assert_eq!(walk.caching, bound);
    for class in FailureClass::ALL {
        let reason = UnresolvedReason::Failed(class);
        *state.lock().unwrap() = DescribeOutcome::Unresolved(Unresolved::new(reason));
        let walk = select_actions_walk(&alias, &ActionQuery::default());
        assert!(!walk.complete && walk.matches.is_empty());
        assert_eq!(
            reason.persistence(),
            if class == FailureClass::Permanent {
                Persistence::UntilRebind
            } else {
                Persistence::ThisWalk
            }
        );
    }
}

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

// An entries-only overlay would turn this fixture into a complete, empty list.
fn assert_forwards_listing(wrap: impl FnOnce(Arc<dyn Space>) -> Arc<dyn Space>) {
    let wrapped = wrap(Arc::new(PartialListing));
    assert_eq!(wrapped.enumerate(), PartialListing.enumerate());
}

#[test]
fn overlays_preserve_a_failed_listing_and_its_origin() {
    assert_forwards_listing(|s| Arc::new(s));
    assert_forwards_listing(|s| Arc::new(Mount::new("urn:test:", s)));
    assert_forwards_listing(|s| Arc::new(Level::new(Iri::parse("urn:test:level").unwrap(), s)));
    assert_forwards_listing(|s| Arc::new(Threaded::new(s, "urn:test:t")));
    assert_forwards_listing(|s| Arc::new(Swappable::new("example").with_initial(s)));
    assert_forwards_listing(|s| Arc::new(Alias::new(Arc::new(AliasTable::new()), s)));
}

#[test]
fn a_failed_listing_is_a_gap_and_never_a_row_or_a_cached_negative() {
    let space = Fallback::new(vec![
        Arc::new(PartialListing),
        Arc::new(Opaque(Arc::new(door("hidden", Description::new("hidden"))))),
        Arc::new(Limit::new("urn:limited:")),
    ]);
    let listing = space.enumerate();
    assert!(listing.entries.is_empty());
    assert_eq!(listing.gaps.len(), 2);
    assert_eq!(listing.gaps[0].persistence(), Persistence::ThisWalk);
    assert_eq!(listing.gaps[1].reason, GapReason::Opaque);
    let kernel = Kernel::with_meta_renderer(Arc::new(space), Arc::new(IdRenderer));
    assert!(!kernel.select_actions_walk(&ActionQuery::default()).complete);
    for target in ["urn:kernel:actions", "urn:kernel:catalog"] {
        let answer = read(&kernel, target);
        assert_eq!(answer.expiry, Expiry::Always);
        assert!(!text(&answer).contains("private peer"));
    }
}

#[test]
fn a_template_failure_without_an_identity_witness_is_unprobeable() {
    let state = Arc::new(Mutex::new(DescribeOutcome::Unresolved(Unresolved::new(
        UnresolvedReason::Timeout,
    ))));
    let space = EndpointSpace::new().bind(
        UriTemplate::parse("urn:test:{id}").unwrap(),
        Peer(state.clone()),
    );
    let entry = SpaceEntry::new("urn:test:{id}", "remote-id");
    // The reason is the walk's, the bound is still the failure's: a mount that lists its
    // peer's ids must not have one timeout kept until the bindings change.
    let mut expected = Unresolved::new(UnresolvedReason::Unprobeable);
    expected.persistence = Persistence::ThisWalk;
    assert_eq!(
        describe_entry_outcome(&space, &entry),
        EntryOutcome::Unresolved(expected)
    );
    let walk = select_actions_walk(&space, &ActionQuery::default());
    assert!(!walk.complete);
    assert_eq!(walk.caching, ContractCaching::Volatile);
    *state.lock().unwrap() = DescribeOutcome::Described(Description::new("remote-id"));
    let row = describe_entry(&space, &entry).unwrap();
    assert_eq!(row.template_vars, Some(vec!["id".to_owned()]));
}

#[test]
fn root_rules_remain_listed_over_an_opaque_space_without_inventing_prefix_rows() {
    let space = Alias::new(
        Arc::new(
            AliasTable::new()
                .exact_at_root("urn:test:view", "urn:opaque:door")
                .prefix_at_root("urn:test:family:", "urn:opaque:"),
        ),
        Arc::new(Opaque(Arc::new(door(
            "hidden",
            Description::new("hidden").verb(Verb::Source),
        )))),
    );
    assert!(space.entries().is_none());
    let listing = space.enumerate();
    assert_eq!(listing.gaps, [Gap::new(GapReason::Opaque, None)]);
    assert_eq!(
        listing.entries,
        [SpaceEntry::new("urn:test:view", "alias-view")]
    );
    let walk = select_actions_walk(&space, &ActionQuery::default());
    assert!(!walk.complete);
    assert!(walk.matches.iter().any(|m| m.endpoint == "urn:test:view"));
}

#[test]
fn an_unresolved_row_neither_collides_with_a_contract_nor_bypasses_its_scope() {
    let peer = Peer(Arc::new(Mutex::new(DescribeOutcome::Unresolved(
        Unresolved::new(UnresolvedReason::Timeout),
    ))));
    let space = EndpointSpace::new()
        .bind(Exact::new("urn:peer:private"), peer)
        .bind(
            Exact::new("urn:peer:restricted"),
            door(
                "stand-in",
                Description::new("stand-in")
                    .verb(Verb::Source)
                    .requires("urn:cap:test:restricted"),
            ),
        );
    let kernel = Kernel::with_meta_renderer(Arc::new(space), Arc::new(IdRenderer));
    let catalog = text(&read(&kernel, "urn:kernel:catalog"));
    assert_eq!(
        catalog.lines().filter(|line| *line == "stand-in").count(),
        1
    );
    assert!(!catalog.contains("urn:ikigai:endpoint:stand-in"));
    let capability = Capability::scoped(["urn:cap:test:other"]);
    let walk = kernel.select_actions_walk(&ActionQuery {
        capability: Some(&capability),
        ..Default::default()
    });
    assert!(!walk.complete);
    assert!(!walk
        .matches
        .iter()
        .any(|m| m.endpoint.starts_with("urn:peer:")));
    let turtle = block_on(
        kernel.issue(
            Request::new(Verb::Source, Iri::parse("urn:kernel:actions").unwrap())
                .with_arg("as", ikigai_core::ArgRef::Inline(b"text/turtle".to_vec())),
            &capability,
        ),
    )
    .unwrap();
    assert_eq!(turtle.expiry, Expiry::Always);
    assert!(!text(&turtle).contains("urn:peer:"));
}

#[test]
fn conformance_helper_detects_entries_only_overlay() {
    struct EntriesOnly(Arc<dyn Space>);
    impl Space for EntriesOnly {
        fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
            self.0.resolve(request, scope)
        }
        fn entries(&self) -> Option<Vec<SpaceEntry>> {
            self.0.entries()
        }
    }
    let failure = std::panic::catch_unwind(|| {
        ikigai_core::assert_enumerate_forwarded(|inner| Arc::new(EntriesOnly(inner)));
    });
    assert!(failure.is_err());
    ikigai_core::assert_enumerate_forwarded(|inner| {
        Arc::new(Threaded::new(inner, "urn:test:thread"))
    });
}
#[test]
fn a_placeholder_not_marked_volatile_makes_the_manifold_cacheable_until_rebind() {
    let build = |placeholder: Description| {
        let space = EndpointSpace::new()
            .bind(
                Exact::new("urn:peer:slow"),
                door("urn:peer:slow", placeholder),
            )
            .bind(
                Exact::new("urn:peer:ready"),
                door(
                    "urn:peer:ready",
                    Description::new("urn:peer:ready").verb(Verb::Source),
                ),
            );
        Kernel::with_meta_renderer(Arc::new(space), Arc::new(IdRenderer))
    };
    let forgot = build(Description::new("urn:peer:slow"));
    let marked = build(Description::new("urn:peer:slow").contract_volatile());
    for target in ["urn:kernel:actions", "urn:kernel:catalog"] {
        assert_eq!(read(&forgot, target).expiry, Expiry::Never, "{target}");
        assert_eq!(read(&marked, target).expiry, Expiry::Always, "{target}");
    }
}

#[test]
fn a_transient_reason_cannot_be_given_a_durable_cache_bound() {
    let mut failure = Unresolved::new(UnresolvedReason::Timeout);
    failure.persistence = Persistence::UntilRebind;
    let peer = Peer(Arc::new(Mutex::new(DescribeOutcome::Unresolved(failure))));
    let space = EndpointSpace::new().bind(Exact::new("urn:peer:slow"), peer);
    assert_eq!(
        select_actions_walk(&space, &ActionQuery::default()).caching,
        ContractCaching::Volatile
    );

    struct BadGap;
    impl Space for BadGap {
        fn resolve(&self, _: &Request, _: &Scope) -> Resolution {
            Resolution::Miss
        }
        fn enumerate(&self) -> Enumeration {
            let mut gap = Gap::new(GapReason::Failed(UnresolvedReason::Timeout), None);
            gap.persistence = Persistence::UntilRebind;
            Enumeration::default().with_gap(gap)
        }
    }
    assert_eq!(
        select_actions_walk(&BadGap, &ActionQuery::default()).caching,
        ContractCaching::Volatile
    );
}

/// A mount: it lists the ids its peer gave, resolves every name to one forwarder that
/// carries the mount's own name, and describes a name by asking the peer.
struct Mounted(Arc<Mutex<DescribeOutcome>>);
impl Space for Mounted {
    fn resolve(&self, request: &Request, _: &Scope) -> Resolution {
        match request.target.as_str().starts_with("urn:remote:") {
            true => Resolution::Hit(ikigai_core::Resolved::new(
                Arc::new(Peer(self.0.clone())),
                Default::default(),
            )),
            false => Resolution::Miss,
        }
    }
    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        Some(vec![SpaceEntry::new("urn:remote:item:{id}", "remote-item")])
    }
}

#[test]
fn a_mounted_template_that_fails_once_is_back_on_both_faces_at_the_next_read() {
    let bound = ContractCaching::MaxAge(std::time::Duration::from_secs(7));
    let failures = [
        // A timeout, and a stand-in under another id from an adapter that still sends one.
        (
            DescribeOutcome::Unresolved(Unresolved::new(UnresolvedReason::Timeout)),
            ContractCaching::Volatile,
        ),
        (
            DescribeOutcome::Described(Description::new("stand-in").contract_volatile()),
            ContractCaching::Volatile,
        ),
        // The peer says "not found" and for how long.
        (
            DescribeOutcome::Absent(Absence::Unbound, Persistence::For(bound)),
            bound,
        ),
    ];
    for (failure, caching) in failures {
        let state = Arc::new(Mutex::new(failure.clone()));
        let kernel =
            Kernel::with_meta_renderer(Arc::new(Mounted(state.clone())), Arc::new(IdRenderer));
        let walk = kernel.select_actions_walk(&ActionQuery::default());
        assert_eq!(walk.caching, caching, "{failure:?}");
        if caching != ContractCaching::Volatile {
            continue;
        }
        for target in ["urn:kernel:actions", "urn:kernel:catalog"] {
            assert_eq!(read(&kernel, target).expiry, Expiry::Always, "{failure:?}");
        }
        *state.lock().unwrap() = DescribeOutcome::Described(
            Description::new("remote-item")
                .verb(Verb::Source)
                .input(ikigai_core::ArgSpec::new("id").binding()),
        );
        assert!(text(&read(&kernel, "urn:kernel:actions")).contains("urn:remote:item:{id}"));
        assert!(text(&read(&kernel, "urn:kernel:catalog")).contains("remote-item"));
    }
}

/// Pins a gap that is older than the outcomes and is not closed by them: an endpoint that
/// SELECTS learns only the matches, so an answer computed while a door timed out hangs from
/// the bindings (ledger #5409) and stands until they change. The two faces above do not have
/// it. Whoever carries the walk's bound through `Invocation::select_action` flips this.
#[test]
fn an_answer_that_selected_over_a_timeout_still_stands_until_a_rebind() {
    const CLASS: &str = "urn:test:Class";
    let state = Arc::new(Mutex::new(DescribeOutcome::Unresolved(Unresolved::new(
        UnresolvedReason::Timeout,
    ))));
    let menu = FnEndpoint::new("menu", |inv| {
        let offered = inv.select_action(&[CLASS]).len();
        Ok(Representation::new(
            ReprType::new("text/plain"),
            offered.to_string().into_bytes(),
        )
        .cacheable())
    });
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:peer:door"), Peer(state.clone()))
            .bind(Exact::new("urn:test:menu"), menu),
    ));
    assert_eq!(text(&read(&kernel, "urn:test:menu")), "0");
    *state.lock().unwrap() = DescribeOutcome::Described(
        Description::new("peer")
            .verb(Verb::Source)
            .input(ikigai_core::ArgSpec::new("about").class(CLASS)),
    );
    assert_eq!(text(&read(&kernel, "urn:test:menu")), "0", "the gap");
    kernel.bindings_changed();
    assert_eq!(text(&read(&kernel, "urn:test:menu")), "1");
}

/// A listed template that refuses the probe name may still answer other names, so the walk
/// cannot say what it offers; an exact name IS the name asked, so a miss settles it. The same
/// holds when the refusal comes from a peer, which also says how long its answer holds.
#[test]
fn a_template_that_refuses_the_probe_leaves_the_walk_incomplete_and_a_missed_name_does_not() {
    struct Listed(&'static str);
    impl Space for Listed {
        fn resolve(&self, _: &Request, _: &Scope) -> Resolution {
            Resolution::Miss
        }
        fn entries(&self) -> Option<Vec<SpaceEntry>> {
            Some(vec![SpaceEntry::new(self.0, "door")])
        }
    }
    let walk = |space: &dyn Space| {
        let entry = space.entries().unwrap().remove(0);
        let walk = select_actions_walk(space, &ActionQuery::default());
        assert!(walk.matches.is_empty());
        (
            describe_entry_outcome(space, &entry),
            walk.complete,
            walk.caching,
        )
    };
    assert_eq!(
        walk(&Listed("urn:test:{id}")),
        (
            EntryOutcome::Unresolved(Unresolved::new(UnresolvedReason::Unprobeable)),
            false,
            ContractCaching::UntilRebind
        )
    );
    assert_eq!(
        walk(&Listed("urn:test:name")),
        (
            EntryOutcome::Absent(Absence::Unbound, Persistence::UntilRebind),
            true,
            ContractCaching::UntilRebind
        )
    );

    let bound = ContractCaching::MaxAge(std::time::Duration::from_secs(7));
    let missing = || {
        Peer(Arc::new(Mutex::new(DescribeOutcome::Absent(
            Absence::Unbound,
            Persistence::For(bound),
        ))))
    };
    let mut refused = Unresolved::new(UnresolvedReason::Unprobeable);
    refused.persistence = Persistence::For(bound);
    let template = UriTemplate::parse("urn:peer:{id}").unwrap();
    assert_eq!(
        walk(&EndpointSpace::new().bind(template, missing())),
        (EntryOutcome::Unresolved(refused), false, bound)
    );
    assert_eq!(
        walk(&EndpointSpace::new().bind(Exact::new("urn:peer:name"), missing())),
        (
            EntryOutcome::Absent(Absence::Unbound, Persistence::For(bound)),
            true,
            bound
        )
    );
}

/// A view, and a view onto that view, keep their rows while a peer says the name at the end
/// is not there: described as a view onto a name missing HERE is, for as long as the peer
/// said, and by the peer's contract at the first read after that.
#[test]
fn a_view_onto_a_name_its_peer_says_is_missing_keeps_its_row_for_the_peers_time() {
    struct Hands(Arc<Mutex<u64>>);
    impl ikigai_core::Clock for Hands {
        fn now(&self) -> ikigai_core::Time {
            ikigai_core::Time::from_millis(*self.0.lock().unwrap())
        }
    }
    let view = |from: &str, to: &str, inner: Arc<dyn Space>| -> Arc<dyn Space> {
        Arc::new(Alias::new(
            Arc::new(AliasTable::new().exact_at_root(from, to)),
            inner,
        ))
    };
    let views = |inner: Arc<dyn Space>| {
        let inner = view("urn:test:view", "urn:peer:door", inner);
        view("urn:test:outer", "urn:test:view", inner)
    };
    let bound = ContractCaching::MaxAge(std::time::Duration::from_secs(7));
    let state = Arc::new(Mutex::new(DescribeOutcome::Absent(
        Absence::Unbound,
        Persistence::For(bound),
    )));
    let space = views(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:peer:door"), Peer(state.clone())),
    ));
    let bare = views(Arc::new(EndpointSpace::new()));

    for name in ["urn:test:view", "urn:test:outer"] {
        let entry = SpaceEntry::new(name, "alias-view");
        let missing_there = describe_entry(&*space, &entry).unwrap().description;
        assert_eq!(missing_there.contract_caching, bound, "{name}");
        assert!(missing_there.summary.contains("resolves to nothing here"));
        // Equality leaves the cache bound out: the two differ in nothing else.
        let missing_here = describe_entry(&*bare, &entry).unwrap().description;
        assert_eq!(missing_there, missing_here, "{name}");
    }

    let now = Arc::new(Mutex::new(1_000));
    let kernel = Kernel::with_meta_renderer(space, Arc::new(IdRenderer))
        .with_clock(Arc::new(Hands(now.clone())));
    let faces = || {
        ["urn:kernel:catalog", "urn:kernel:actions"].map(|target| {
            let answer = read(&kernel, target);
            (answer.expiry, text(&answer))
        })
    };
    let until = Expiry::At(ikigai_core::Time::from_millis(8_000));
    let [catalog, actions] = faces();
    assert_eq!((catalog.0, actions.0), (until, until));
    assert!(catalog.1.contains("alias-view"), "{}", catalog.1);
    for name in ["urn:test:view", "urn:test:outer"] {
        assert!(actions.1.lines().any(|line| line == name), "{}", actions.1);
    }
    assert!(!actions.1.contains("urn:peer:door"));

    // The peer adds the door. Its "not found" stands until the time it gave, no longer.
    *state.lock().unwrap() =
        DescribeOutcome::Described(Description::new("remote-door").verb(Verb::Source));
    *now.lock().unwrap() = 7_999;
    assert_eq!(faces(), [catalog, actions]);
    *now.lock().unwrap() = 8_000;
    let [catalog, actions] = faces();
    assert!(!catalog.1.contains("alias-view") && catalog.1.contains("remote-door"));
    assert!(actions.1.lines().any(|line| line == "urn:peer:door"));
}
