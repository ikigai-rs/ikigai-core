#[test]
fn vocabulary_defines_source_append_only_contract() {
    let vocabulary = include_str!("../src/vocabulary.ttl");
    assert!(vocabulary.contains("ik:sourceAppendOnly a rdf:Property"));
}

use futures::executor::block_on;
use ikigai_core::{
    ActionSpec, ArgRef, Capability, Description, EndpointSpace, Exact, FnEndpoint, Iri, Kernel,
    ReprType, Representation, Request, Verb,
};
use ikigai_vocab::{to_text, to_turtle, TurtleRenderer};
use std::sync::Arc;

fn endpoint(d: Description) -> FnEndpoint {
    FnEndpoint::new("events", |_| {
        Ok(Representation::new(ReprType::new("text/plain"), vec![]))
    })
    .with_description(d)
}
fn kernel(d: Description) -> Kernel {
    Kernel::with_meta_renderer(
        Arc::new(EndpointSpace::new().bind(Exact::new("urn:events"), endpoint(d))),
        Arc::new(TurtleRenderer),
    )
}
fn request(face: &str) -> Request {
    Request::new(Verb::Meta, Iri::parse("urn:events").unwrap())
        .with_arg("as", ArgRef::Inline(face.as_bytes().to_vec()))
}
fn issue(k: &Kernel, r: Request) -> Vec<u8> {
    block_on(k.issue(r, &Capability::root())).unwrap().bytes
}
#[test]
fn source_contract_survives_meta_faces_and_catalog() {
    let d = Description::new("events").action(ActionSpec::new(Verb::Source).append_only());
    let k = kernel(d.clone());
    let json = issue(&k, request("application/json"));
    let parsed: Description = serde_json::from_slice(&json).unwrap();
    assert!(parsed.action_specs()[0].append_only);
    let turtle = issue(&k, request("text/turtle"));
    let triples: Vec<_> = oxttl::TurtleParser::new()
        .for_slice(&turtle)
        .collect::<Result<_, _>>()
        .unwrap();
    let action = d.action_specs()[0].contract_iri("events");
    assert!(triples
        .iter()
        .any(|t| t.subject.to_string() == format!("<{action}>")
            && t.predicate.as_str().ends_with("#sourceAppendOnly")
            && t.object == oxrdf::Literal::from(true).into()));
    let catalog = issue(
        &k,
        Request::new(Verb::Source, Iri::parse("urn:kernel:catalog").unwrap()),
    );
    assert!(String::from_utf8(catalog)
        .unwrap()
        .contains("ik:sourceAppendOnly true"));
    assert!(String::from_utf8(issue(&k, request("text/plain")))
        .unwrap()
        .contains("source history: append-only"));
}
#[test]
fn flat_and_explicit_forms_and_unestablished_are_consistent() {
    let flat = Description::new("events").verb(Verb::Source).append_only();
    let explicit = Description::new("events").action(ActionSpec::new(Verb::Source).append_only());
    assert_eq!(flat.action_specs(), explicit.action_specs());
    let plain = Description::new("events").verb(Verb::Source);
    let false_json = serde_json::json!({"id":"events", "title":"", "summary":"", "verbs":["Source"], "inputs":[], "outputs":[], "append_only":false});
    let parsed: Description = serde_json::from_value(false_json).unwrap();
    assert!(!parsed.action_specs()[0].append_only);
    assert_eq!(
        serde_json::to_vec(&plain).unwrap(),
        serde_json::to_vec(&parsed).unwrap()
    );
    assert_eq!(to_turtle(&plain), to_turtle(&parsed));
    assert_eq!(to_text(&plain), to_text(&parsed));
    assert_ne!(
        plain.action_specs()[0].contract_iri("events"),
        flat.action_specs()[0].contract_iri("events")
    );
    // Both actions use v2 already: adding the flag must still change the identity.
    let v2 = ActionSpec::new(Verb::Source).existence_sensitive();
    assert_ne!(
        v2.contract_iri("events"),
        v2.clone().append_only().contract_iri("events")
    );
    let override_false = flat.action(ActionSpec::new(Verb::Source));
    assert!(!override_false.action_specs()[0].append_only);
}
#[test]
fn caller_arguments_do_not_assert_the_contract() {
    let k = kernel(Description::new("events").verb(Verb::Source));
    let original = issue(&k, request("application/json"));
    let attempted = issue(
        &k,
        request("application/json").with_arg("append_only", ArgRef::Inline(b"true".to_vec())),
    );
    assert_eq!(original, attempted);
}

#[test]
fn context_corridor_cannot_assert_a_different_sources_contract() {
    use ikigai_core::Scope;
    let k = kernel(Description::new("events").verb(Verb::Source));
    let corridor = EndpointSpace::new().bind(
        Exact::new("urn:context:append_only"),
        endpoint(Description::new("context").verb(Verb::Source).append_only()),
    );
    let scope = Scope::empty().with(Arc::new(corridor));
    let scoped =
        block_on(k.issue_in(request("application/json"), &Capability::root(), scope)).unwrap();
    assert_eq!(issue(&k, request("application/json")), scoped.bytes);
}

#[test]
fn undeclared_meta_matches_055_bytes() {
    let d = Description::new("events")
        .title("Events")
        .verb(Verb::Source)
        .output("text/turtle");
    let k = kernel(d);
    for (face, expected) in [
        (
            "application/json",
            &include_bytes!("fixtures/append_only/0.5.5.json")[..],
        ),
        (
            "text/turtle",
            &include_bytes!("fixtures/append_only/0.5.5.ttl")[..],
        ),
        (
            "text/plain",
            &include_bytes!("fixtures/append_only/0.5.5.txt")[..],
        ),
    ] {
        assert_eq!(issue(&k, request(face)), expected, "{face}");
    }
}
