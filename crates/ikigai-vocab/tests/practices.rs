//! A host's published practices (docs/design/host-practices.md, ledger #4561):
//! every term the note names is declared, and the published shapes refuse a blank
//! node and a statement whose check has no result.

use ikigai_vocab::{practice_iri, CONTEXT, PRACTICE_PREFIX, PRACTICE_REQUEST, SHAPES, VOCABULARY};

const EXAMPLE: &str = include_str!("fixtures/practices-example.ttl");

fn report(data: &str) -> ikigai_shacl::Report {
    ikigai_shacl::validate_report(data, SHAPES).expect("validation runs")
}

fn refused_with(data: &str, focus: &str, message: &str) {
    let report = report(data);
    assert!(!report.conforms, "must be refused: {data}");
    assert!(
        report.violations.iter().any(|v| v.focus_node == focus
            && v.message
                .as_ref()
                .is_some_and(|m| m.lexical().contains(message))),
        "expected a violation on {focus} saying {message:?}: {report:#?}"
    );
}

#[test]
fn every_term_the_note_names_is_declared() {
    let terms = [
        "PracticeSet a rdfs:Class",
        "PracticeStatement a rdfs:Class",
        "PracticeCheck a rdfs:Class",
        "practice a rdf:Property",
        "practiceStatement a rdf:Property",
        "practiceCheck a rdf:Property",
        "practiceSignature a rdf:Property",
        "practiceArea a rdf:Property",
        "practiceSubject a rdf:Property",
        "keptFor a rdf:Property",
        "keptUntil a rdf:Property",
        "neverRecorded a rdf:Property",
        "rotatesWithin a rdf:Property",
        "honoredWithin a rdf:Property",
        "storeKind a rdf:Property",
        "disclosureProcess a rdf:Property",
        "practiceConfigKey a rdf:Property",
        "practiceEffective a rdf:Property",
        "checkMethod a rdf:Property",
        "checkResult a rdf:Property",
        "checkSummary a rdf:Property",
        "checkCommand a rdf:Property",
        "checkInterval a rdf:Property",
        "checkDate a rdf:Property",
        "checkRevision a rdf:Property",
        "PracticeArea a skos:ConceptScheme",
        "RetentionArea a skos:Concept",
        "NonCollectionArea a skos:Concept",
        "AttributionArea a skos:Concept",
        "KeyArea a skos:Concept",
        "RevocationArea a skos:Concept",
        "DisclosureArea a skos:Concept",
        "CheckMethod a skos:ConceptScheme",
        "TestMethod a skos:Concept",
        "ScanMethod a skos:Concept",
        "ProbeMethod a skos:Concept",
        "ReviewMethod a skos:Concept",
        "CheckResult a skos:ConceptScheme",
        "PassResult a skos:Concept",
        "FailResult a skos:Concept",
        "BlockedResult a skos:Concept",
    ];
    for term in terms {
        assert!(
            VOCABULARY.contains(&format!("\nik:{term}")),
            "vocabulary.ttl declares ik:{term}"
        );
        // The context maps classes and properties; concepts are named by IRI, as
        // ik:LayerKinds' are.
        if term.contains("skos:") {
            continue;
        }
        let name = term.split(' ').next().unwrap();
        assert!(
            CONTEXT.contains(&format!("\"{name}\"")),
            "context.jsonld maps {name}"
        );
    }
}

#[test]
fn the_reserved_names_are_the_notes() {
    assert_eq!(PRACTICE_REQUEST, "urn:host:practice");
    assert_eq!(PRACTICE_PREFIX, "urn:iki:practice:host:");
    assert_eq!(practice_iri("example"), "urn:iki:practice:host:example");
    // A host name is one segment: a colon cannot reach into the family's own keys.
    assert_eq!(
        practice_iri("a:version:9"),
        "urn:iki:practice:host:a%3Aversion%3A9"
    );
}

#[test]
fn the_notes_example_conforms() {
    let report = report(EXAMPLE);
    assert!(report.conforms, "{report:#?}");
}

#[test]
fn a_blank_practice_set_is_refused() {
    let data = EXAMPLE.replace(
        "<urn:iki:practice:host:example:version:2> a ik:PracticeSet",
        "[] a ik:PracticeSet",
    );
    let report = report(&data);
    assert!(!report.conforms, "{report:#?}");
}

#[test]
fn a_blank_statement_is_refused() {
    let data = EXAMPLE.replace(
        "<urn:iki:practice:host:example:version:2:statement:id:log-retention>",
        "_:retention",
    );
    let report = report(&data);
    assert!(!report.conforms, "{report:#?}");
}

#[test]
fn a_blank_check_is_refused_even_untyped() {
    let data = EXAMPLE
        .replace(
            "<urn:iki:practice:host:example:version:2:statement:id:log-retention:check> a ik:PracticeCheck ;",
            "_:check",
        )
        .replace(
            "ik:practiceCheck <urn:iki:practice:host:example:version:2:statement:id:log-retention:check>",
            "ik:practiceCheck _:check",
        );
    let report = report(&data);
    assert!(!report.conforms, "{report:#?}");
}

#[test]
fn a_statement_whose_check_has_no_result_is_refused() {
    let data = EXAMPLE.replace("    ik:checkResult ik:PassResult ;\n", "");
    refused_with(
        &data,
        "urn:iki:practice:host:example:version:2:statement:id:log-retention",
        "exactly one check with a result",
    );
}

#[test]
fn a_statement_without_a_check_is_refused() {
    let data = EXAMPLE.replace(
        "    ik:practiceCheck <urn:iki:practice:host:example:version:2:statement:id:log-retention:check> .",
        "    ik:practiceConfigKey \"log.retention\" .",
    );
    refused_with(
        &data,
        "urn:iki:practice:host:example:version:2:statement:id:log-retention",
        "exactly one check with a result",
    );
}

#[test]
fn a_result_outside_the_scheme_is_refused() {
    let data = EXAMPLE.replace("ik:checkResult ik:PassResult", "ik:checkResult ik:Passish");
    let report = report(&data);
    assert!(!report.conforms, "{report:#?}");
}

#[test]
fn a_pass_without_a_date_is_refused() {
    let data = EXAMPLE.replace(
        "    ik:checkDate \"2026-11-27\"^^xsd:date ;\n    ik:checkRevision",
        "    ik:checkRevision",
    );
    assert_ne!(data, EXAMPLE, "the fixture's Pass carries a date");
    // rudof reports its own text for an sh:or, not the shape's sh:message, so this
    // names the component instead.
    let report = report(&data);
    assert!(!report.conforms, "{report:#?}");
    assert!(
        report.violations.iter().any(|v| v.focus_node
            == "urn:iki:practice:host:example:version:2:statement:id:log-retention:check"
            && v.component == "http://www.w3.org/ns/shacl#OrConstraintComponent"),
        "{report:#?}"
    );
}

#[test]
fn a_blocked_check_needs_no_date() {
    let data = EXAMPLE
        .replace(
            "ik:checkResult ik:PassResult",
            "ik:checkResult ik:BlockedResult",
        )
        .replace(
            "    ik:checkDate \"2026-11-27\"^^xsd:date ;\n    ik:checkRevision",
            "    ik:checkRevision",
        );
    let report = report(&data);
    assert!(report.conforms, "{report:#?}");
}

const ONE_CLAIM: &str = "a practice statement has exactly one claim";
const LOG_RETENTION: &str = "urn:iki:practice:host:example:version:2:statement:id:log-retention";

#[test]
fn a_statement_with_both_retention_claims_is_refused() {
    let data = EXAMPLE.replace(
        "ik:keptFor \"P30D\"^^xsd:duration ;",
        "ik:keptFor \"P30D\"^^xsd:duration ; ik:keptUntil \"a person deletes the item\" ;",
    );
    assert_ne!(data, EXAMPLE);
    refused_with(&data, LOG_RETENTION, ONE_CLAIM);
}

#[test]
fn a_statement_needs_exactly_one_claim_even_when_values_match() {
    let no_claim = EXAMPLE.replace("    ik:keptFor \"P30D\"^^xsd:duration ;\n", "");
    refused_with(&no_claim, LOG_RETENTION, ONE_CLAIM);
    let duplicate_value = EXAMPLE.replace(
        "ik:keptFor \"P30D\"^^xsd:duration ;",
        "ik:keptUntil \"same\" ; ik:storeKind \"same\" ;",
    );
    assert!(!report(&duplicate_value).conforms);
}

#[test]
fn kept_until_requires_a_nonempty_string_in_the_graph() {
    for value in ["\"\"", "42"] {
        let data = EXAMPLE.replace(
            "ik:keptFor \"P30D\"^^xsd:duration",
            &format!("ik:keptUntil {value}"),
        );
        assert!(!report(&data).conforms, "{data}");
    }
}
