//! **A forwarding name is described by its TARGET's contract** (ledger #2513, K3 of the
//! named-requests design; #2065, #2080).
//!
//! Before this, `Meta` of a view showed `alias-view`'s generic five-verb contract with no
//! inputs, the catalog never listed a view, and the manifold never offered one; an engine
//! routing by that empty contract sent `in=hello` to a view as a positional value and
//! answered `IN=HELLO`. Now one helper, applied by the probe every walk shares and by the
//! `Meta` arm, describes a forwarder by its target:
//!
//! 1. `Meta` (JSON) of a bound name carries the target's inputs, the fixed ones LISTED and
//!    marked fixed, its outputs and its `requires`;
//! 2. a plain view's `Meta` carries its target's inputs and outputs (#2080's regression):
//!    `in` is now a declared input an engine names, not a value it misroutes;
//! 3. `urn:kernel:catalog` lists the bound name once;
//! 4. `urn:kernel:actions` offers it only to a capability holding the target's `requires`,
//!    and a template name as a template with its captures as bindings;
//! 5. a view whose target resolves to nothing is described as the forwarder, saying so;
//! 6. the same holds for a view inside a `DynamicSpace`, and an attached body rides
//!    through a view to a target that reads it as a body, uncollected.
#![cfg(feature = "declare")]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::executor::block_on;
use futures::StreamExt;
use ikigai_core::{
    ActionQuery, Alias, AliasTable, ArgRef, ArgSpec, AsyncFnEndpoint, Body, BodyIssue, ByteStream,
    Bytes, Capability, Description, DynamicSpace, Endpoint, EndpointSpace, Exact, Fallback,
    FixedArgument, FnEndpoint, InputSource, Invocation, Iri, Kernel, Limit, MetaRenderer, Registry,
    ReprType, Representation, Request, Result, Space, SpaceEntry, TopologyRule, Verb,
};

const READ: &str = "urn:cap:example:sparql";

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

/// JSON for `application/json`; for the catalog, include the full contract in a Turtle comment.
struct Renderer;

impl MetaRenderer for Renderer {
    fn render(&self, description: &Description, target: &ReprType) -> Result<Representation> {
        if target.media_type == "application/json" {
            return Ok(Representation::new(
                ReprType::new("application/json"),
                serde_json::to_vec(description).unwrap(),
            ));
        }
        Ok(Representation::new(
            ReprType::new("text/turtle"),
            format!(
                "<urn:ikigai:endpoint:{}> a <urn:t:Endpoint> . # {}\n",
                description.id,
                serde_json::to_string(description).unwrap()
            )
            .into_bytes(),
        ))
    }
}

fn upper() -> FnEndpoint {
    FnEndpoint::new("upper", |inv| {
        let text = inv.inline_str("in")?.to_uppercase();
        Ok(Representation::new(ReprType::new("text/plain"), text.into_bytes()).cacheable())
    })
    .with_description(
        Description::new("upper")
            .title("Upper case")
            .verb(Verb::Source)
            .input(ArgSpec::new("in").summary("the text"))
            .output("text/plain"),
    )
}

fn sparql() -> FnEndpoint {
    FnEndpoint::new("sparql", |_| {
        Ok(Representation::new(
            ReprType::new("text/csv"),
            b"n\n3\n".to_vec(),
        ))
    })
    .with_description(
        Description::new("sparql")
            .verb(Verb::Source)
            .append_only()
            .input(ArgSpec::new("graph").summary("the graph"))
            .input(ArgSpec::new("query").summary("the query"))
            .input(
                ArgSpec::new("as")
                    .optional()
                    .one_of(["text/csv", "text/turtle"]),
            )
            .output("text/csv")
            .output("text/turtle")
            .requires(READ),
    )
}

fn compose() -> FnEndpoint {
    FnEndpoint::new("compose", |_| {
        Ok(Representation::new(
            ReprType::new("text/html"),
            b"<p/>".to_vec(),
        ))
    })
    .with_description(
        Description::new("compose")
            .verb(Verb::Source)
            .input(ArgSpec::new("src").class("http://www.w3.org/2001/XMLSchema#anyURI"))
            .open_arguments("each fills a {name} marker")
            .output("text/html"),
    )
}

fn names() -> AliasTable {
    AliasTable::new()
        .exact_at_root("urn:example:shout", "urn:example:upper")
        .exact_at_root("urn:example:nowhere", "urn:example:missing")
        .with_rule(
            TopologyRule::named_request("urn:example:count", "urn:example:sparql")
                .verb(Verb::Source)
                .fixing(FixedArgument::value("graph", "urn:example:graph"))
                .input(ArgSpec::new("as").default_value("text/csv")),
        )
        .unwrap()
        .with_rule(
            TopologyRule::named_template("urn:example:event:{id}", "urn:example:compose")
                .verb(Verb::Source)
                .fixing(FixedArgument::value("src", "urn:example:event.html"))
                .fixing(FixedArgument::capture("id", "id")),
        )
        .unwrap()
}

fn kernel() -> Kernel {
    let doors = EndpointSpace::new()
        .bind(Exact::new("urn:example:upper"), upper())
        .bind(Exact::new("urn:example:sparql"), sparql())
        .bind(Exact::new("urn:example:compose"), compose());
    let views = Alias::new(Arc::new(names()), Arc::new(EndpointSpace::new()));
    // A separate table keeps this as two forwarding endpoints, rather than alias
    // rules composed into one forward by AliasTable.
    let outer = Alias::new(
        Arc::new(AliasTable::new().exact_at_root("urn:example:count-view", "urn:example:count")),
        Arc::new(EndpointSpace::new()),
    );
    let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![
        Arc::new(doors),
        Arc::new(views),
        Arc::new(outer),
    ]));
    Kernel::with_meta_renderer(root, Arc::new(Renderer))
}

/// `Meta as=application/json` of `name`, read back.
fn meta(kernel: &Kernel, name: &str) -> Description {
    let request = Request::new(Verb::Meta, iri(name))
        .with_arg("as", ArgRef::Inline(b"application/json".to_vec()));
    let answer = block_on(kernel.issue(request, &Capability::root())).unwrap();
    serde_json::from_slice(&answer.bytes).unwrap()
}

#[test]
fn meta_json_exposes_forward_target_and_bound_verb_without_parsing_the_summary() {
    let kernel = kernel();
    let request = Request::new(Verb::Meta, iri("urn:example:count"))
        .with_arg("as", ArgRef::Inline(b"application/json".to_vec()));
    let answer = block_on(kernel.issue(request, &Capability::root())).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&answer.bytes).unwrap();
    assert_eq!(json["forward_target"], "urn:example:sparql");
    assert_eq!(json["forward_verb"], "Source");
}

#[test]
fn plain_endpoint_meta_json_omits_forward_fields() {
    let kernel = kernel();
    let request = Request::new(Verb::Meta, iri("urn:example:upper"))
        .with_arg("as", ArgRef::Inline(b"application/json".to_vec()));
    let answer = block_on(kernel.issue(request, &Capability::root())).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&answer.bytes).unwrap();
    assert!(json.get("forward_target").is_none());
    assert!(json.get("forward_verb").is_none());
}

#[test]
fn a_forward_chain_describes_its_immediate_hop_and_own_verb_binding() {
    let kernel = kernel();
    let view = meta(&kernel, "urn:example:count-view");
    assert_eq!(view.forward_target, Some(iri("urn:example:count")));
    assert_eq!(view.forward_verb, None, "the outer view binds no verb");
    assert_eq!(
        kernel.describe(&iri("urn:example:count-view")).unwrap(),
        view
    );
}

#[test]
fn forward_fields_round_trip_and_older_json_defaults_to_no_forward() {
    let description = meta(&kernel(), "urn:example:count");
    let mut json = serde_json::to_value(&description).unwrap();
    assert_eq!(
        serde_json::from_value::<Description>(json.clone()).unwrap(),
        description
    );
    json.as_object_mut().unwrap().remove("forward_target");
    json.as_object_mut().unwrap().remove("forward_verb");
    let old: Description = serde_json::from_value(json).unwrap();
    assert_eq!(old.forward_target, None);
    assert_eq!(old.forward_verb, None);
    assert_ne!(
        description, old,
        "forward metadata participates in equality"
    );
    let mut other_verb = description.clone();
    other_verb.forward_verb = Some(Verb::Sink);
    assert_ne!(description, other_verb);
}

fn input<'a>(description: &'a Description, verb: Verb, name: &str) -> Option<&'a ArgSpec> {
    description
        .actions
        .iter()
        .find(|a| a.verb == verb)
        .and_then(|a| a.inputs.iter().find(|i| i.name == name))
}

// 1 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn meta_of_a_bound_name_is_its_targets_contract_with_the_fixed_inputs_marked() {
    let kernel = kernel();
    let count = meta(&kernel, "urn:example:count");
    assert_eq!(count.id, "urn:example:count");
    assert_eq!(count.forward_target, Some(iri("urn:example:sparql")));
    assert_eq!(count.forward_verb, Some(Verb::Source));
    assert_eq!(count.verbs, [Verb::Source, Verb::Exists, Verb::Meta]);
    let graph = input(&count, Verb::Source, "graph").expect("a fixed input is LISTED");
    assert_eq!(graph.fixed.as_deref(), Some("urn:example:graph"));
    assert!(!graph.required);
    let query = input(&count, Verb::Source, "query").expect("an unfixed input passes through");
    assert!(query.required && query.fixed.is_none());
    // The binding's declared `as` replaces the target's: the name's default face.
    let face = input(&count, Verb::Source, "as").unwrap();
    assert_eq!(face.default.as_deref(), Some("text/csv"));
    let source = count
        .actions
        .iter()
        .find(|a| a.verb == Verb::Source)
        .unwrap();
    assert_eq!(source.outputs, ["text/csv", "text/turtle"]);
    assert_eq!(source.requires, [READ], "the target's requires, projected");
    let exists = count
        .actions
        .iter()
        .find(|a| a.verb == Verb::Exists)
        .unwrap();
    assert_eq!(
        exists.requires,
        [READ],
        "an undeclared Exists needs what Source needs"
    );
    // `Kernel::describe` is the same walk, through the shared probe.
    assert_eq!(kernel.describe(&iri("urn:example:count")).unwrap(), count);
}

// 2 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn a_plain_views_meta_carries_its_targets_inputs_and_outputs() {
    let kernel = kernel();
    let shout = meta(&kernel, "urn:example:shout");
    assert_eq!(shout.id, "urn:example:shout");
    assert_eq!(shout.forward_target, Some(iri("urn:example:upper")));
    assert_eq!(shout.forward_verb, None);
    assert_eq!(shout.title, "Upper case");
    assert_eq!(shout.outputs, ["text/plain"]);
    let input = input(&shout, Verb::Source, "in").expect("the target's `in`");
    // Required and declared: an engine routes `in=hello` to it by name.
    assert!(input.required && input.source == InputSource::Argument);
    // And the view answers as its target does.
    let request = Request::new(Verb::Source, iri("urn:example:shout"))
        .with_arg("in", ArgRef::Inline(b"hello".to_vec()));
    let answer = block_on(kernel.issue(request, &Capability::root())).unwrap();
    assert_eq!(answer.bytes, b"HELLO");
}

// 3 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn the_catalog_lists_the_bound_name_once() {
    let kernel = kernel();
    let catalog = block_on(kernel.issue(
        Request::new(Verb::Source, iri("urn:kernel:catalog")),
        &Capability::root(),
    ))
    .unwrap();
    let body = String::from_utf8(catalog.bytes).unwrap();
    for name in [
        "urn:example:count",
        "urn:example:shout",
        "urn:example:event:{id}",
    ] {
        let line = format!("<urn:ikigai:endpoint:{name}> ");
        assert_eq!(body.matches(&line).count(), 1, "{name} once in\n{body}");
    }
    assert_eq!(
        body.matches("<urn:ikigai:endpoint:sparql> ").count(),
        1,
        "{body}"
    );
}

// 4 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn the_manifold_offers_a_bound_name_only_to_a_capability_holding_its_targets_requires() {
    let kernel = kernel();
    let offered = |capability: &Capability| -> Vec<String> {
        kernel
            .select_actions(&ActionQuery {
                capability: Some(capability),
                ..Default::default()
            })
            .into_iter()
            .map(|m| format!("{} {:?}", m.endpoint, m.verb))
            .collect()
    };
    let reader = offered(&Capability::scoped([READ]));
    assert!(
        reader.contains(&"urn:example:count Source".to_string()),
        "{reader:?}"
    );
    let stranger = offered(&Capability::scoped(["urn:cap:example:other"]));
    assert!(
        !stranger.iter().any(|m| m.starts_with("urn:example:count ")),
        "{stranger:?}"
    );
    // A template name is offered as a template, its capture a binding.
    assert!(
        stranger.contains(&"urn:example:event:{id} Source".to_string()),
        "{stranger:?}"
    );
    let event = kernel.describe(&iri("urn:example:event:42")).unwrap();
    let id = input(&event, Verb::Source, "id").unwrap();
    assert_eq!(id.source, InputSource::Binding);
    assert_eq!(
        input(&event, Verb::Source, "src").unwrap().fixed.as_deref(),
        Some("urn:example:event.html")
    );
}

// 5 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn a_view_onto_nothing_is_described_as_the_forwarder_saying_so() {
    let kernel = kernel();
    let nowhere = meta(&kernel, "urn:example:nowhere");
    assert_eq!(nowhere.id, "alias-view");
    assert_eq!(nowhere.forward_target, Some(iri("urn:example:missing")));
    assert_eq!(nowhere.forward_verb, None);
    let catalog = block_on(kernel.issue(
        Request::new(Verb::Source, iri("urn:kernel:catalog")),
        &Capability::root(),
    ))
    .unwrap();
    let body = String::from_utf8(catalog.bytes).unwrap();
    assert!(body.contains("<urn:ikigai:endpoint:alias-view>"), "{body}");
    let actions = kernel.select_actions(&ActionQuery::default());
    assert!(
        actions.iter().any(|m| m.endpoint == "urn:example:nowhere"),
        "{actions:?}"
    );
    assert!(
        nowhere
            .summary
            .contains("<urn:example:missing> resolves to nothing"),
        "{}",
        nowhere.summary
    );
}

// 6 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn a_view_in_a_dynamic_space_is_described_by_its_target_too() {
    let dynamic = Arc::new(DynamicSpace::new(
        "names",
        iri("urn:example:decl:names"),
        Registry::new(),
    ));
    let doors = EndpointSpace::new().bind(Exact::new("urn:example:upper"), upper());
    let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![Arc::new(doors), dynamic.clone()]));
    let kernel = Kernel::with_meta_renderer(root, Arc::new(Renderer));
    let views = Alias::new(
        Arc::new(AliasTable::new().exact_at_root("urn:example:shout", "urn:example:upper")),
        Arc::new(EndpointSpace::new()),
    );
    block_on(dynamic.install(&kernel, &views.topology().to_turtle())).unwrap();
    let shout = meta(&kernel, "urn:example:shout");
    assert!(input(&shout, Verb::Source, "in").is_some(), "{shout:?}");
}

type Log = Arc<Mutex<Vec<String>>>;

/// A one-shot body of five chunks, logging `p{i}` as each is produced.
fn counting(log: &Log) -> Body {
    let log = Arc::clone(log);
    Body::once(futures::stream::iter(0..5).map(move |i| {
        log.lock().unwrap().push(format!("p{i}"));
        Ok(Bytes::from(format!("{i}")))
    }))
}

struct Producer(Log);

#[async_trait]
impl Endpoint for Producer {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        let body = self.invoke_body(inv).await?;
        body.collect_within(inv.memory_budget().unwrap()).await
    }

    async fn invoke_body(&self, _inv: &Invocation<'_>) -> Result<Representation<Body>> {
        Ok(Representation::from_body(
            ReprType::new("text/plain"),
            counting(&self.0),
        ))
    }
}

#[test]
fn an_attached_body_rides_through_a_view_to_a_target_that_reads_it_as_a_body() {
    let log: Log = Log::default();
    let stage_log = Arc::clone(&log);
    let join = AsyncFnEndpoint::new("join", move |inv| {
        let log = Arc::clone(&stage_log);
        Box::pin(async move {
            let mut stream: ByteStream = inv.content_body("content").await?.into_stream();
            let mut out = Vec::new();
            let mut n = 0;
            while let Some(chunk) = stream.next().await {
                log.lock().unwrap().push(format!("c{n}"));
                n += 1;
                out.extend_from_slice(&chunk?);
            }
            Ok(Representation::new(ReprType::new("text/plain"), out))
        })
    })
    .with_description(
        Description::new("join")
            .verb(Verb::Source)
            .input(ArgSpec::new("content").reads_body())
            .output("text/plain"),
    );
    let doors = EndpointSpace::new()
        .bind(Exact::new("urn:example:count"), Producer(Arc::clone(&log)))
        .bind(Exact::new("urn:example:join"), join);
    let views = Alias::new(
        Arc::new(AliasTable::new().exact_at_root("urn:example:joined", "urn:example:join")),
        Arc::new(EndpointSpace::new()),
    );
    let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![Arc::new(doors), Arc::new(views)]));
    let kernel = Kernel::new(root);
    let root = Capability::root();
    let upstream =
        block_on(kernel.issue_body(Request::new(Verb::Source, iri("urn:example:count")), &root))
            .unwrap();
    let issue = BodyIssue::new().attach("content", upstream.bytes);
    let answer = block_on(kernel.issue_with(
        Request::new(Verb::Source, iri("urn:example:joined")),
        &root,
        issue,
    ))
    .unwrap();
    assert_eq!(answer.bytes, b"01234");
    let log = log.lock().unwrap();
    let at = |entry: &str| log.iter().position(|e| e == entry).unwrap();
    assert!(
        at("c0") < at("p4"),
        "the target read its first chunk before the producer ended: nothing was collected at \
         the view ({log:?})"
    );
}

#[test]
fn forwarder_reports_the_target_source_history_contract() {
    let k = kernel();
    for name in [
        "urn:example:sparql",
        "urn:example:count",
        "urn:example:count-view",
    ] {
        let d = meta(&k, name);
        assert!(
            d.action_specs()
                .iter()
                .any(|a| a.verb == Verb::Source && a.append_only),
            "{name}"
        );
        assert!(d
            .action_specs()
            .iter()
            .all(|a| a.verb == Verb::Source || !a.append_only));
    }
    assert!(!meta(&k, "urn:example:shout").action_specs()[0].append_only);
}

#[test]
fn absent_and_limited_targets_keep_view_and_named_request_on_both_faces() {
    let aliases = Alias::new(
        Arc::new(
            AliasTable::new()
                .exact_at_root("urn:test:view", "urn:test:missing")
                .with_rule(
                    TopologyRule::named_request("urn:test:named", "urn:limited:target")
                        .verb(Verb::Source),
                )
                .unwrap(),
        ),
        Arc::new(Limit::new("urn:limited:")),
    );
    let kernel = Kernel::with_meta_renderer(Arc::new(aliases), Arc::new(Renderer));
    for name in ["urn:test:view", "urn:test:named"] {
        let description = meta(&kernel, name);
        assert!(
            description.summary.contains("resolves to nothing"),
            "{description:?}"
        );
        let actions = block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:kernel:actions")),
            &Capability::root(),
        ))
        .unwrap();
        let actions = String::from_utf8(actions.bytes).unwrap();
        assert!(actions.contains(name), "{actions}");
    }
    let catalog = block_on(kernel.issue(
        Request::new(Verb::Source, iri("urn:kernel:catalog")),
        &Capability::root(),
    ))
    .unwrap();
    let catalog = String::from_utf8(catalog.bytes).unwrap();
    assert!(
        catalog.contains("<urn:ikigai:endpoint:alias-view>"),
        "{catalog}"
    );
    assert_eq!(
        catalog
            .matches("<urn:ikigai:endpoint:alias-view> a ")
            .count(),
        2,
        "{catalog}"
    );
}

/// A named request over a target shared by scope set (ledger #5016): the forwarder is
/// keyed per capability, so its projected description drops the level, while reads
/// through it under two principals with equal scopes still evaluate the target once.
#[test]
fn a_named_request_over_a_shared_target_omits_sharing_and_still_shares_the_target() {
    use std::sync::atomic::{AtomicU32, Ordering};
    const SHARED_READ: &str = "urn:cap:example:ledger:read";
    let runs = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&runs);
    let target = FnEndpoint::new("shared", move |inv| {
        let run = counted.fetch_add(1, Ordering::SeqCst) + 1;
        let who = inv.capability.principal().unwrap_or("nobody");
        Ok(Representation::new(
            ReprType::new("text/plain"),
            format!("{who} #{run}").into_bytes(),
        )
        .cacheable())
    })
    .with_description(
        Description::new("shared").verb(Verb::Source).action(
            ikigai_core::ActionSpec::new(Verb::Source)
                .requires(SHARED_READ)
                .input(ArgSpec::new("graph"))
                .shared_by_scope_set(),
        ),
    );
    let doors = EndpointSpace::new().bind(Exact::new("urn:example:shared"), target);
    let names = AliasTable::new()
        .with_rule(
            TopologyRule::named_request("urn:example:shared-count", "urn:example:shared")
                .verb(Verb::Source)
                .fixing(FixedArgument::value("graph", "urn:example:graph")),
        )
        .unwrap();
    let views = Alias::new(Arc::new(names), Arc::new(EndpointSpace::new()));
    let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![Arc::new(doors), Arc::new(views)]));
    let kernel = Kernel::with_meta_renderer(root, Arc::new(Renderer));

    // The target says the level; the forwarder, on Source and on the Exists projected from
    // it, does not.
    let target_json = serde_json::to_value(meta(&kernel, "urn:example:shared")).unwrap();
    assert!(target_json
        .to_string()
        .contains("\"sharing\":\"scope-set\""));
    let projected = meta(&kernel, "urn:example:shared-count");
    assert_eq!(projected.forward_target, Some(iri("urn:example:shared")));
    let actions = projected.action_specs();
    assert!(actions.iter().any(|a| a.verb == Verb::Source));
    assert!(actions.iter().all(|a| a.sharing.is_none()), "{actions:?}");
    let json = serde_json::to_value(&projected).unwrap().to_string();
    assert!(!json.contains("sharing"), "{json}");

    let person = |who: &str| {
        Capability::scoped([SHARED_READ])
            .with_principal(who)
            .unwrap()
    };
    let through = |cap: &Capability| {
        block_on(kernel.issue(
            Request::new(Verb::Source, iri("urn:example:shared-count")),
            cap,
        ))
        .unwrap()
        .bytes
    };
    let alice_cap = person("urn:example:person:alice");
    let bob_cap = person("urn:example:person:bob");
    let view = Request::new(Verb::Source, iri("urn:example:shared-count"));
    let alice = through(&alice_cap);
    assert!(kernel.is_cached(&view, &alice_cap));
    assert!(!kernel.is_cached(&view, &bob_cap));
    let bob = through(&bob_cap);
    assert!(kernel.is_cached(&view, &bob_cap));
    let corridor = ikigai_core::Scope::empty()
        .with_named(iri("urn:example:corridor"), Arc::new(EndpointSpace::new()));
    assert!(!kernel.is_cached_in(&view, &alice_cap, &corridor));
    block_on(kernel.issue_in(view.clone(), &alice_cap, corridor.clone())).unwrap();
    let before = kernel.cache_counts();
    assert!(kernel.is_cached_in(&view, &alice_cap, &corridor));
    assert!(!kernel.is_cached_in(&view, &bob_cap, &corridor));
    assert_eq!(kernel.cache_counts(), before);
    assert_eq!(alice, b"nobody #1");
    assert_eq!(bob, alice);
    assert_eq!(
        runs.load(Ordering::SeqCst),
        2,
        "the target evaluated once per chain"
    );
}

/// A chain of views longer than the kernel follows, and a cycle of two: each name is
/// still bound, so each keeps a row on both faces, described as [`Kernel::describe`] does.
#[test]
fn a_chain_past_the_forward_bound_and_a_cycle_keep_their_rows_on_both_faces() {
    // Ten views in a row onto one door, and two that forward to each other. One overlay
    // each: a single table composes its own rules, and refuses a chain past its own bound.
    let mut views: Vec<(String, String)> = (0..9)
        .map(|hop| {
            (
                format!("urn:test:hop:{hop}"),
                format!("urn:test:hop:{}", hop + 1),
            )
        })
        .collect();
    views.push(("urn:test:hop:9".into(), "urn:example:shout".into()));
    views.push(("urn:test:ring:a".into(), "urn:test:ring:b".into()));
    views.push(("urn:test:ring:b".into(), "urn:test:ring:a".into()));
    let door = EndpointSpace::new().bind(
        Exact::new("urn:example:shout"),
        FnEndpoint::new("shout", |_| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(
            Description::new("shout")
                .summary("The door at the end.")
                .verb(Verb::Source),
        ),
    );
    let root = views
        .iter()
        .fold(Arc::new(door) as Arc<dyn Space>, |inner, (from, to)| {
            let table = AliasTable::new().exact_at_root(from.as_str(), to.as_str());
            Arc::new(Alias::new(Arc::new(table), inner))
        });
    let kernel = Kernel::with_meta_renderer(Arc::clone(&root), Arc::new(Renderer));
    let read = |name: &str| {
        let answer =
            block_on(kernel.issue(Request::new(Verb::Source, iri(name)), &Capability::root()))
                .unwrap();
        String::from_utf8(answer.bytes).unwrap()
    };
    let (actions, catalog) = (read("urn:kernel:actions"), read("urn:kernel:catalog"));

    for (name, _) in &views {
        let described = kernel.describe(&iri(name)).unwrap();
        assert_eq!(meta(&kernel, name), described, "{name}");
        let contract = serde_json::to_string(&described).unwrap();
        assert!(
            catalog.lines().any(|line| line.ends_with(&contract)),
            "{name}"
        );
        // Eight forwards reach the door from the third view on; the first two views and
        // the cycle stop at a forwarder that speaks for itself, and says so.
        let reaches = described.summary.contains("The door at the end.");
        assert_eq!(
            reaches,
            !["urn:test:hop:0", "urn:test:hop:1"].contains(&name.as_str())
                && !name.contains("ring"),
            "{name}: {}",
            described.summary
        );
        assert_eq!(
            described.summary.ends_with(
                "The chain is longer than 8 forwards or contains a cycle, so this is the \
                 forwarder's own contract."
            ),
            !reaches,
            "{name}: {}",
            described.summary
        );
        let listed = ikigai_core::describe_entry(&*root, &SpaceEntry::new(name, "alias-view"));
        assert_eq!(listed.map(|row| row.description), Some(described), "{name}");
        assert!(
            actions.lines().any(|line| line == name.as_str()),
            "{name}: {actions}"
        );
        assert!(
            catalog.contains(&format!("<urn:ikigai:endpoint:{name}>")),
            "{name}: {catalog}"
        );
    }
    assert!(kernel.select_actions_walk(&ActionQuery::default()).complete);
}

#[test]
fn a_template_view_keeps_its_row_when_the_target_refuses_the_test_name() {
    use ikigai_core::{Bindings, Grammar, UriTemplate};
    struct Digits(UriTemplate);
    impl Grammar for Digits {
        fn match_iri(&self, iri: &Iri) -> Option<Bindings> {
            let bindings = self.0.match_iri(iri)?;
            let id = bindings.get("id")?;
            (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())).then_some(bindings)
        }
        fn pattern(&self) -> String {
            self.0.pattern()
        }
    }
    // List only the view, so a separate miss on the backing door cannot make
    // the walk incomplete on the view's behalf.
    struct Backing(EndpointSpace);
    impl Space for Backing {
        fn resolve(
            &self,
            request: &Request,
            scope: &ikigai_core::Scope,
        ) -> ikigai_core::Resolution {
            self.0.resolve(request, scope)
        }
        fn entries(&self) -> Option<Vec<SpaceEntry>> {
            Some(vec![])
        }
    }
    let pattern = "urn:view:{id}";
    let target = "urn:digits:{id}";
    let doors = EndpointSpace::new().bind(Digits(UriTemplate::parse(target).unwrap()), upper());
    let table = AliasTable::new()
        .with_rule(TopologyRule::named_template(pattern, target).verb(Verb::Source))
        .unwrap();
    let root = Alias::new(Arc::new(table), Arc::new(Backing(doors)));
    let row = ikigai_core::describe_entry(&root, &SpaceEntry::new(pattern, "alias-view")).unwrap();
    let kernel = Kernel::with_meta_renderer(Arc::new(root), Arc::new(Renderer));
    assert_eq!(meta(&kernel, "urn:view:42").title, "Upper case");
    assert_eq!(row.description.id, "alias-view");
    assert!(!kernel.select_actions_walk(&ActionQuery::default()).complete);
    assert!(
        row.description.summary.ends_with(
            "The test name <urn:digits:probe> could not be used to read the target's contract, \
             so this is the forwarder's own contract."
        ),
        "{}",
        row.description.summary
    );
    // A caller can also ask for the literal name "probe".
    let concrete = meta(&kernel, "urn:view:probe");
    assert!(concrete.summary.contains("resolves to nothing here"));
    assert_eq!(kernel.describe(&iri("urn:view:probe")), Some(concrete));
    let catalog = block_on(kernel.issue(
        Request::new(Verb::Source, iri("urn:kernel:catalog")),
        &Capability::root(),
    ))
    .unwrap();
    assert!(String::from_utf8(catalog.bytes)
        .unwrap()
        .contains(&serde_json::to_string(&row.description).unwrap()));
}

#[test]
fn meta_of_a_view_describes_a_hidden_target_just_like_a_missing_one() {
    let view = "urn:view:private";
    let target = "urn:test:private";
    let read = |doors: EndpointSpace, bound: bool| {
        let root = Alias::new(
            Arc::new(AliasTable::new().exact_at_root(view, target)),
            Arc::new(doors),
        );
        let kernel = Kernel::with_meta_renderer(Arc::new(root), Arc::new(Renderer));
        if bound {
            assert_eq!(meta(&kernel, target).id, "private");
        }
        let caller = Capability::scoped(["urn:cap:other"]);
        let ask = |name| {
            block_on(
                kernel.issue(
                    Request::new(Verb::Meta, iri(name))
                        .with_arg("as", ArgRef::Inline(b"application/json".to_vec())),
                    &caller,
                ),
            )
        };
        assert_eq!(
            ask(target).unwrap_err(),
            ikigai_core::Error::Unresolved(iri(target))
        );
        serde_json::from_slice::<Description>(&ask(view).unwrap().bytes).unwrap()
    };
    let private = upper().with_description(
        Description::new("private")
            .verb(Verb::Source)
            .requires(READ)
            .existence_sensitive(),
    );
    let hidden = read(EndpointSpace::new().bind(Exact::new(target), private), true);
    assert_eq!(hidden, read(EndpointSpace::new(), false));
    assert!(hidden
        .summary
        .contains("<urn:test:private> resolves to nothing here"));
}

#[test]
fn a_template_view_with_a_fixed_missing_target_leaves_the_walk_complete() {
    let pattern = "urn:view:{id}";
    let rule = TopologyRule::named_template(pattern, "urn:missing:probe")
        .verb(Verb::Source)
        .fixing(FixedArgument::capture("id", "id"));
    let table = AliasTable::new().with_rule(rule).unwrap();
    let root = Alias::new(Arc::new(table), Arc::new(EndpointSpace::new()));
    let kernel = Kernel::new(Arc::new(root));
    let description = kernel.describe_pattern(pattern).unwrap();
    assert!(description
        .summary
        .contains("<urn:missing:probe> resolves to nothing here"));
    assert!(kernel.select_actions_walk(&ActionQuery::default()).complete);
}

#[test]
fn a_template_view_onto_a_prefix_view_leaves_the_walk_incomplete_on_a_miss() {
    // Two tables, so the prefix rule is a view of its own and not a hop of the first chain.
    let inner = AliasTable::new().prefix_at_root("urn:family:", "urn:missing:");
    let outer = AliasTable::new()
        .with_rule(
            TopologyRule::named_template("urn:view:{id}", "urn:family:{id}").verb(Verb::Source),
        )
        .unwrap();
    let root = Alias::new(
        Arc::new(outer),
        Arc::new(Alias::new(Arc::new(inner), Arc::new(EndpointSpace::new()))),
    );
    let kernel = Kernel::new(Arc::new(root));
    let description = kernel.describe_pattern("urn:view:{id}").unwrap();
    assert!(
        description
            .summary
            .contains("The test name <urn:missing:probe>"),
        "{}",
        description.summary
    );
    assert!(!kernel.select_actions_walk(&ActionQuery::default()).complete);
}
