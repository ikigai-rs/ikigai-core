//! **Monotone facts and coordination** (ledger #4211, `docs/design/action-consistency.md`).
//! An action may declare, beside `resend`, the registered fact sets it keeps monotone and
//! the registered decisions it takes part in, each with the authority that decides it.
//!
//! One test per claim: an action that declares neither keeps its exact contract IRI; the
//! declarations round-trip through the JSON contract; each moves the digest; validation
//! refuses an unregistered identifier, a duplicate, a blank part and a declaration on a
//! read; `urn:kernel:actions` says them on the match row; and its capability filter still
//! hides a declaring action, declarations and all, from a caller who may not invoke it.

use std::sync::Arc;

use futures::executor::block_on;
use ikigai_core::consistency::{Authority, Coordination, Monotone};
use ikigai_core::{
    ActionSpec, ArgRef, ArgSpec, Capability, Description, EndpointSpace, Exact, FnEndpoint, Iri,
    Kernel, ReprType, Representation, Request, Verb,
};

fn claim() -> Coordination {
    Coordination::new("claim-epoch", Authority::StoreTransaction)
}

/// The `resend/undeclared` contract of `contract_cases.json`, as main computed it before
/// this change (`contract_vectors.json`): the declarations move nothing they are absent
/// from.
#[test]
fn an_action_that_declares_neither_keeps_its_exact_iri() {
    let append = ActionSpec::new(Verb::Sink)
        .input(ArgSpec::new("content").summary("the entry"))
        .input(
            ArgSpec::new("key")
                .summary("the idempotency key")
                .optional(),
        )
        .output("text/plain");
    assert_eq!(
        append.contract_iri("ledgerAppend"),
        "urn:ikigai:contract:ledgerAppend:sink:b3:c7b7437a3f856b28af93228be624fd2eb9fce57196337b1c07b9775359ee3ce7"
    );
    // An old JSON contract, and one with empty arrays, read as declaring nothing.
    let empty: ActionSpec = serde_json::from_value(serde_json::json!({
        "verb": "Sink",
        "inputs": [
            {"name": "content", "summary": "the entry", "required": true},
            {"name": "key", "summary": "the idempotency key", "required": false}
        ],
        "outputs": ["text/plain"],
        "monotone": [],
        "coordination": []
    }))
    .unwrap();
    assert!(empty.monotone.is_empty() && empty.coordination.is_empty());
    assert_eq!(
        empty.contract_iri("ledgerAppend"),
        append.contract_iri("ledgerAppend")
    );
    let json = serde_json::to_value(&append).unwrap();
    assert!(json.get("monotone").is_none() && json.get("coordination").is_none());
}

#[test]
fn the_declarations_round_trip_through_the_json_contract() {
    let take = ActionSpec::new(Verb::Delete)
        .monotone(Monotone::new("source-event-ids").part("imported events"))
        .coordination(Coordination::new("tuple-attempt", Authority::LayerHost).part("take"));
    let json = serde_json::to_value(&take).unwrap();
    assert_eq!(
        json["monotone"],
        serde_json::json!([{"fact_set": "source-event-ids", "part": "imported events"}])
    );
    assert_eq!(
        json["coordination"],
        serde_json::json!([{"decision": "tuple-attempt", "authority": "layer-host", "part": "take"}])
    );
    let back: ActionSpec = serde_json::from_value(json).unwrap();
    assert_eq!(back, take);
    assert_eq!(back.contract_iri("layer"), take.contract_iri("layer"));
    // An authority outside the vocabulary is refused, not guessed at.
    assert!(serde_json::from_value::<ActionSpec>(serde_json::json!({
        "verb": "Sink",
        "coordination": [{"decision": "claim-epoch", "authority": "cluster"}]
    }))
    .is_err());
}

#[test]
fn each_declaration_moves_the_digest() {
    let plain = ActionSpec::new(Verb::Sink);
    let iris = [
        plain.clone(),
        plain.clone().coordination(claim()),
        plain.clone().coordination(Coordination::new(
            "claim-epoch",
            Authority::EndpointInstance,
        )),
        plain.clone().coordination(claim().part("holder")),
        plain.clone().monotone(Monotone::new("source-event-ids")),
        plain
            .clone()
            .monotone(Monotone::new("source-event-ids"))
            .coordination(claim()),
    ]
    .map(|a| a.contract_iri("ledger"));
    let distinct: std::collections::BTreeSet<_> = iris.iter().collect();
    assert_eq!(distinct.len(), iris.len(), "{iris:?}");
}

#[test]
fn validation_refuses_what_the_registry_does_not_name() {
    let ok = Description::new("ledger").action(
        ActionSpec::new(Verb::Sink)
            .monotone(Monotone::new("source-event-ids"))
            .coordination(claim()),
    );
    assert!(ok.validate().is_ok());
    let refused = |action: ActionSpec, needle: &str| {
        let err = Description::new("ledger")
            .action(action)
            .validate()
            .unwrap_err()
            .to_string();
        assert!(err.contains(needle), "{err}");
    };
    refused(
        ActionSpec::new(Verb::Sink).monotone(Monotone::new("latest")),
        "`latest` is not registered",
    );
    refused(
        ActionSpec::new(Verb::Sink).coordination(Coordination::new("lock", Authority::LayerHost)),
        "`lock` is not registered",
    );
    refused(
        ActionSpec::new(Verb::Sink)
            .coordination(claim())
            .coordination(Coordination::new("claim-epoch", Authority::LayerHost)),
        "declared twice",
    );
    refused(
        ActionSpec::new(Verb::Sink).monotone(Monotone::new("source-event-ids").part(" ")),
        "blank",
    );
    refused(
        ActionSpec::new(Verb::Source).coordination(claim()),
        "makes no transition",
    );
}

fn manifold(kernel: &Kernel, capability: &Capability) -> String {
    let request = Request::new(Verb::Source, Iri::parse("urn:kernel:actions").unwrap())
        .with_arg("as", ArgRef::Inline(b"text/turtle".to_vec()));
    String::from_utf8(block_on(kernel.issue(request, capability)).unwrap().bytes).unwrap()
}

/// A ledger whose claim needs `urn:cap:ledger:claim` and is coordinated, beside a read
/// anyone may make that declares nothing.
fn kernel() -> (Kernel, ActionSpec) {
    let claim_action = ActionSpec::new(Verb::Sink)
        .requires("urn:cap:ledger:claim")
        .coordination(claim().part("holder and epoch"));
    let description = Description::new("ledger")
        .action(claim_action.clone())
        .action(ActionSpec::new(Verb::Source));
    let endpoint = FnEndpoint::new("ledger", |_| {
        Ok(Representation::new(
            ReprType::new("text/plain"),
            b"ok".to_vec(),
        ))
    })
    .with_description(description);
    let space = EndpointSpace::new().bind(Exact::new("urn:ledger:main"), endpoint);
    (Kernel::new(Arc::new(space)), claim_action)
}

#[test]
fn the_action_manifold_says_the_declarations_on_the_match_row() {
    let (kernel, claim_action) = kernel();
    let turtle = manifold(&kernel, &Capability::root());
    let contract = claim_action.contract_iri("ledger");
    let node = format!("{contract}:coordination:claim-epoch");
    let row_start = turtle
        .find("<urn:ikigai:match:sink:urn:ledger:main>")
        .unwrap_or_else(|| panic!("{turtle}"));
    let row = &turtle[row_start..row_start + turtle[row_start..].find(" .\n").unwrap()];
    assert!(
        row.contains(&format!("ik:coordination <{node}>")),
        "{turtle}"
    );
    assert!(turtle.contains(&format!(
        "<{node}> a ik:CoordinationPoint ;\n    ik:coordinationDecision \"claim-epoch\" ;\n    ik:coordinationAuthority ik:StoreTransaction ;\n    ik:effectPart \"holder and epoch\" ."
    )));
    let read_start = turtle
        .find("<urn:ikigai:match:source:urn:ledger:main>")
        .unwrap();
    let read = &turtle[read_start..read_start + turtle[read_start..].find(" .\n").unwrap()];
    assert!(
        !read.contains("coordination") && !read.contains("monotone"),
        "{read}"
    );
}

#[test]
fn the_capability_filter_still_hides_a_declaring_action() {
    let (kernel, _) = kernel();
    let reader = Capability::scoped(["urn:cap:ledger:read"]);
    let turtle = manifold(&kernel, &reader);
    assert!(
        turtle.contains("<urn:ikigai:match:source:urn:ledger:main>"),
        "{turtle}"
    );
    assert!(!turtle.contains("match:sink"), "{turtle}");
    for hidden in ["coordination", "CoordinationPoint", "claim-epoch", "holder"] {
        assert!(!turtle.contains(hidden), "{hidden} in {turtle}");
    }
    // The holder of the scope sees it.
    let claimer = Capability::scoped(["urn:cap:ledger:claim"]);
    assert!(manifold(&kernel, &claimer).contains("ik:coordinationDecision \"claim-epoch\""));
}
