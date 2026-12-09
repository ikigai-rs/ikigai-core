//! **An application as one document** — pins the worked example of
//! `docs/design/application-document.md` (ledger #4776). Design only: this reads the
//! example out of the note and checks what core can check today, that it is valid Turtle,
//! that its arrangement subgraph is read by `Topology::from_turtle` and built against a
//! registry, that the endpoints the arrangement names are the needs a loader would derive,
//! and that the program's stated id is the content id of its text.
#![cfg(feature = "declare")]

use std::collections::BTreeSet;
use std::sync::Arc;

use ikigai_core::{
    build, ContentId, Endpoint, FnEndpoint, Registry, ReprType, Representation, Topology,
};
use oxrdf::{NamedOrBlankNode, Term};
use oxttl::TurtleParser;

const NOTE: &str = include_str!("../../../docs/design/application-document.md");
const APP: &str = "https://ikigai-rs.dev/ns/app#";

fn example() -> &'static str {
    let start = NOTE
        .find("```turtle application\n")
        .expect("the example block")
        + 22;
    let end = start + NOTE[start..].find("\n```").expect("its end");
    &NOTE[start..end]
}

fn endpoint(name: &'static str) -> Arc<dyn Endpoint> {
    Arc::new(FnEndpoint::new(name, |_| {
        Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
    }))
}

#[test]
fn the_worked_example_is_a_document_core_can_read() {
    let triples: Vec<_> = TurtleParser::new()
        .for_slice(example())
        .collect::<Result<_, _>>()
        .expect("the example is valid Turtle");

    // No blank nodes anywhere (decision 2).
    for t in &triples {
        assert!(!matches!(t.subject, NamedOrBlankNode::BlankNode(_)), "{t}");
        assert!(!matches!(t.object, Term::BlankNode(_)), "{t}");
    }

    // The arrangement is the subgraph of `urn:ikigai:space:` nodes; hand it to the reader.
    let arrangement: String = triples
        .iter()
        .filter(|t| matches!(&t.subject, NamedOrBlankNode::NamedNode(n) if n.as_str().starts_with("urn:ikigai:space:")))
        .map(|t| format!("{t} .\n"))
        .collect();
    let topology = Topology::from_turtle(&arrangement).expect("from_turtle reads the arrangement");

    // `app:arrangement` names that subgraph's root.
    let root = triples
        .iter()
        .find(|t| t.predicate.as_str() == format!("{APP}arrangement"))
        .map(|t| t.object.to_string())
        .expect("app:arrangement");
    assert_eq!(root, "<urn:ikigai:space:_:1>");

    // Build it against a registry holding exactly the endpoints it names.
    let mut registry = Registry::new();
    for name in ["ttt-board", "ttt-move"] {
        registry.register(endpoint(name)).unwrap();
    }
    build(&topology, &registry).expect("builds against the registry");
    assert!(
        build(&topology, &Registry::new()).is_err(),
        "a host without them cannot load it"
    );

    // The derived endpoint needs are the names the doors state.
    let derived: BTreeSet<String> = triples
        .iter()
        .filter(|t| t.predicate.as_str() == "https://ikigai-rs.dev/ns#endpointName")
        .map(|t| match &t.object {
            Term::Literal(l) => l.value().to_owned(),
            other => panic!("{other}"),
        })
        .collect();
    assert_eq!(
        derived,
        ["ttt-board", "ttt-move"]
            .map(String::from)
            .into_iter()
            .collect()
    );

    // The program's stated id is the content id of its text.
    let literal = |predicate: &str| -> Vec<String> {
        triples
            .iter()
            .filter(|t| t.predicate.as_str() == format!("{APP}{predicate}"))
            .filter_map(|t| match &t.object {
                Term::Literal(l) => Some(l.value().to_owned()),
                _ => None,
            })
            .collect()
    };
    let id = literal("contentId");
    let source = literal("source");
    assert_eq!(id.len(), 1);
    let program = source.iter().find(|s| s.starts_with("(define")).unwrap();
    assert_eq!(id[0], ContentId::of(program.as_bytes()).to_string());
}
