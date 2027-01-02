//! The three faces of a host's published practices (ledger #4562): the Turtle and JSON-LD
//! faces are the same graph, the note's example graph, with no blank node, and conform to
//! the published shapes; the text face states each result as a word; and a statement whose
//! check has no result is refused by every face.

use std::collections::HashSet;
use std::time::Duration;

use ikigai_core::ReprType;
use ikigai_vocab::practices::{
    render, to_json_ld, to_text, to_turtle, CheckMethod, CheckResult, Claim, PracticeArea,
    PracticeCheck, PracticeError, PracticeSet, PracticeStatement,
};
use ikigai_vocab::SHAPES;
use oxrdf::{NamedOrBlankNode, Term, Triple};

const EXAMPLE: &str = include_str!("fixtures/practices-example.ttl");

const DAY: u64 = 86_400;

/// The note's example (tests/fixtures/practices-example.ttl), built as a host would.
fn example() -> PracticeSet {
    PracticeSet::new("example", 2)
        .effective("2026-11-27")
        .statement(
            PracticeStatement::new(
                "log-retention",
                PracticeArea::Retention,
                "ikigai-log segments",
                Claim::KeptFor(Duration::from_secs(30 * DAY)),
            )
            .config_key("log.retention")
            .check(
                PracticeCheck::new(CheckMethod::Scan)
                    .command("segment age scan")
                    .interval(Duration::from_secs(DAY))
                    .result(CheckResult::Pass)
                    .summary("no segment older than 31 days")
                    .date("2026-11-27")
                    .revision("e9fa2b5"),
            ),
        )
        .statement(
            PracticeStatement::new(
                "observation-noncollection",
                PracticeArea::NonCollection,
                "which party read, visited or browsed what",
                Claim::NeverRecorded,
            )
            .check(
                PracticeCheck::new(CheckMethod::Test)
                    .result(CheckResult::Fail)
                    .summary("the log writes a principal column for every read")
                    .date("2026-11-27"),
            ),
        )
        .statement(
            PracticeStatement::new(
                "ledger-attribution",
                PracticeArea::Attribution,
                "the author of each ledger write, claim and close",
                Claim::KeptFor(Duration::from_secs(365 * DAY)),
            )
            .config_key("ledger.retention")
            .check(
                PracticeCheck::new(CheckMethod::Review)
                    .result(CheckResult::Blocked)
                    .summary("no review has run yet"),
            ),
        )
}

fn turtle_triples(ttl: &str) -> HashSet<Triple> {
    oxttl::TurtleParser::new()
        .for_slice(ttl.as_bytes())
        .map(|t| t.expect("the Turtle face parses"))
        .collect()
}

fn json_ld_triples(json: &str) -> HashSet<Triple> {
    oxjsonld::JsonLdParser::new()
        .for_slice(json.as_bytes())
        .map(|q| {
            let q = q.expect("the JSON-LD face parses");
            assert!(q.graph_name.is_default_graph(), "one default graph: {q}");
            Triple::from(q)
        })
        .collect()
}

fn n_triples(triples: &HashSet<Triple>) -> String {
    let mut lines: Vec<String> = triples.iter().map(|t| format!("{t} .\n")).collect();
    lines.sort();
    lines.concat()
}

fn no_blank_node(triples: &HashSet<Triple>) {
    for t in triples {
        assert!(
            !matches!(t.subject, NamedOrBlankNode::BlankNode(_))
                && !matches!(t.object, Term::BlankNode(_)),
            "a blank node in {t}"
        );
    }
}

fn conforms(data: &str) {
    let report = ikigai_shacl::validate_report(data, SHAPES).expect("validation runs");
    assert!(report.conforms, "{report:#?}");
}

#[test]
fn the_turtle_face_is_the_notes_example() {
    let ttl = to_turtle(&example()).unwrap();
    assert_eq!(turtle_triples(&ttl), turtle_triples(EXAMPLE), "{ttl}");
    assert!(
        ttl.contains("ik:practiceSignature <urn:iki:practice:host:example:version:2:signature>"),
        "the Turtle face links its signature: {ttl}"
    );
    conforms(&ttl);
}

#[test]
fn the_json_ld_face_is_the_same_graph() {
    let set = example();
    let json = to_json_ld(&set).unwrap();
    let triples = json_ld_triples(&json);
    assert_eq!(triples, turtle_triples(&to_turtle(&set).unwrap()), "{json}");
    conforms(&n_triples(&triples));
    // Its short names are the published context's.
    assert!(json.contains("\"practiceStatement\""), "{json}");
    assert!(json.contains("\"PracticeSet\""), "{json}");
}

#[test]
fn neither_graph_face_holds_a_blank_node() {
    let set = example();
    let ttl = to_turtle(&set).unwrap();
    let json = to_json_ld(&set).unwrap();
    assert!(!ttl.contains("_:") && !ttl.contains('['), "{ttl}");
    no_blank_node(&turtle_triples(&ttl));
    no_blank_node(&json_ld_triples(&json));
}

#[test]
fn the_text_face_is_one_line_per_statement_in_words() {
    let text = to_text(&example()).unwrap();
    let expected = "\
Practices of host example, version 2, effective 2026-11-27.
Retention, ikigai-log segments: kept at most 30 days, then deleted (configuration key log.retention). Check: Pass, by scan (segment age scan, rerun every 1 day), 2026-11-27, revision e9fa2b5: no segment older than 31 days.
Non-collection (reads, visits and browsing), which party read, visited or browsed what: never recorded per party; only aggregate counts are kept. Check: Fail, by test, 2026-11-27: the log writes a principal column for every read.
Attribution (writes, claims and closes), the author of each ledger write, claim and close: kept at most 365 days, then deleted (configuration key ledger.retention). Check: Blocked, by review: no review has run yet.
";
    assert_eq!(text, expected);
}

#[test]
fn results_are_words_with_no_escape_or_markup() {
    let text = to_text(&example()).unwrap();
    let statements: Vec<&str> = text.lines().skip(1).collect();
    assert_eq!(statements.len(), 3);
    for (line, word) in statements.iter().zip(["Pass", "Fail", "Blocked"]) {
        assert!(
            line.contains(&format!(" Check: {word}, ")),
            "the result is the word {word}: {line}"
        );
    }
    assert!(!text.contains("ik:"), "no vocabulary codes: {text}");
    assert!(
        !text.chars().any(|c| c.is_control() && c != '\n'),
        "no control character or terminal escape: {text:?}"
    );
    for markup in ["<", ">", "**", "`", "#", "|"] {
        assert!(!text.contains(markup), "no markup {markup:?}: {text}");
    }
}

#[test]
fn host_text_with_a_terminal_escape_or_line_break_is_refused() {
    for bad in ["\u{1b}[31mred\u{1b}[0m", "two\nlines", ""] {
        let mut set = example();
        set.statements[0].subject = bad.to_string();
        let err = to_text(&set).unwrap_err();
        assert!(
            matches!(
                err,
                PracticeError::BadText {
                    field: "subject",
                    ..
                }
            ),
            "{err}"
        );
        assert_eq!(to_turtle(&set).unwrap_err(), err);
        assert_eq!(to_json_ld(&set).unwrap_err(), err);
    }
}

#[test]
fn a_statement_with_no_result_is_refused_by_every_face() {
    let mut set = example();
    set.statements[0].check.as_mut().unwrap().result = None;
    let expected = PracticeError::NoResult("log-retention".into());
    assert_eq!(to_turtle(&set).unwrap_err(), expected);
    assert_eq!(to_json_ld(&set).unwrap_err(), expected);
    assert_eq!(to_text(&set).unwrap_err(), expected);
    assert_eq!(
        expected.to_string(),
        "refused: the check of statement `log-retention` has no result; \
         a check that has not run is Blocked, with why"
    );
}

#[test]
fn a_statement_with_no_check_is_refused_by_every_face() {
    let mut set = example();
    set.statements[1].check = None;
    let expected = PracticeError::NoCheck("observation-noncollection".into());
    assert_eq!(to_turtle(&set).unwrap_err(), expected);
    assert_eq!(to_json_ld(&set).unwrap_err(), expected);
    assert_eq!(to_text(&set).unwrap_err(), expected);
}

#[test]
fn a_blocked_check_needs_why_and_a_pass_needs_a_date() {
    let mut set = example();
    set.statements[2].check.as_mut().unwrap().summary = None;
    assert_eq!(
        to_text(&set).unwrap_err().to_string(),
        "refused: the Blocked check of statement `ledger-attribution` has no summary of why"
    );

    let mut set = example();
    set.statements[0].check.as_mut().unwrap().date = None;
    assert_eq!(
        to_turtle(&set).unwrap_err().to_string(),
        "refused: the Pass check of statement `log-retention` has no date"
    );
}

#[test]
fn a_blocked_check_that_ran_keeps_its_last_date() {
    let mut set = example();
    let check = set.statements[0].check.as_mut().unwrap();
    check.result = Some(CheckResult::Blocked);
    check.summary = Some("due on 2026-11-28 and not rerun".into());
    let text = to_text(&set).unwrap();
    assert!(
        text.contains("Check: Blocked, by scan (segment age scan, rerun every 1 day), last run 2026-11-27, revision e9fa2b5: due on 2026-11-28 and not rerun."),
        "{text}"
    );
    conforms(&to_turtle(&set).unwrap());
}

#[test]
fn every_claim_renders_in_both_graph_faces_and_in_words() {
    let check = || {
        PracticeCheck::new(CheckMethod::Probe)
            .result(CheckResult::Pass)
            .summary("probed.")
            .date("2026-11-27")
            .evidence("https://ci.example.org/runs/1")
    };
    let set = PracticeSet::new("example", 1)
        .statement(
            PracticeStatement::new(
                "quic-rotation",
                PracticeArea::Keys,
                "the QUIC certificate",
                Claim::RotatesWithin(Duration::from_secs(90 * DAY)),
            )
            .check(check()),
        )
        .statement(
            PracticeStatement::new(
                "secret-store",
                PracticeArea::Keys,
                "the ikigai-secret store",
                Claim::StoreKind("an OS keychain".into()),
            )
            .check(check()),
        )
        .statement(
            PracticeStatement::new(
                "revocation",
                PracticeArea::Revocation,
                "a revoked capability",
                Claim::HonoredWithin(Duration::from_secs(300)),
            )
            .check(check()),
        )
        .statement(
            PracticeStatement::new(
                "disclosure",
                PracticeArea::Disclosure,
                "a disclosure request",
                Claim::DisclosureProcess(
                    "by mail to the operator, answered within 30 days.".into(),
                ),
            )
            .check(check()),
        );
    let ttl = to_turtle(&set).unwrap();
    for needle in [
        "ik:rotatesWithin \"P90D\"^^xsd:duration",
        "ik:storeKind \"an OS keychain\"",
        "ik:honoredWithin \"PT5M\"^^xsd:duration",
        "ik:evidence <https://ci.example.org/runs/1>",
    ] {
        assert!(ttl.contains(needle), "{needle} in {ttl}");
    }
    assert!(
        !ttl.contains("prov:wasRevisionOf"),
        "version 1 revises nothing: {ttl}"
    );
    conforms(&ttl);
    let triples = json_ld_triples(&to_json_ld(&set).unwrap());
    assert_eq!(triples, turtle_triples(&ttl));
    let text = to_text(&set).unwrap();
    for needle in [
        "Keys, the QUIC certificate: replaced at least every 90 days.",
        "Keys, the ikigai-secret store: held in an OS keychain.",
        "Revocation, a revoked capability: no longer honored 5 minutes after revocation, at most.",
        "Disclosure, a disclosure request: disclosed on request: by mail to the operator, answered within 30 days.",
        "Check: Pass, by probe, 2026-11-27: probed. Evidence: https://ci.example.org/runs/1.",
    ] {
        assert!(text.contains(needle), "{needle} in {text}");
    }
}

#[test]
fn malformed_sets_are_refused() {
    assert_eq!(
        to_text(&PracticeSet::new("example", 2)).unwrap_err(),
        PracticeError::Empty
    );

    let mut set = example();
    set.statements[1].id = "log-retention".into();
    assert_eq!(
        to_turtle(&set).unwrap_err(),
        PracticeError::DuplicateStatement("log-retention".into())
    );

    let set = example().effective("27 November 2026");
    assert!(matches!(
        to_turtle(&set).unwrap_err(),
        PracticeError::BadDate { .. }
    ));

    let set = example().revision_of(Some(2));
    assert!(matches!(
        to_turtle(&set).unwrap_err(),
        PracticeError::BadRevision { .. }
    ));

    let mut set = example();
    set.statements[0].check.as_mut().unwrap().evidence = vec!["not an iri".into()];
    assert!(matches!(
        to_turtle(&set).unwrap_err(),
        PracticeError::BadEvidence(_)
    ));

    let mut set = example();
    set.statements[0].claim = Claim::KeptFor(Duration::from_millis(1500));
    assert!(matches!(
        to_turtle(&set).unwrap_err(),
        PracticeError::BadDuration { .. }
    ));
}

#[test]
fn a_name_holding_a_colon_stays_one_segment() {
    let mut set = example();
    set.host = "a:version:9".into();
    set.statements[0].id = "log:check".into();
    let ttl = to_turtle(&set).unwrap();
    assert!(
        ttl.contains(
            "<urn:iki:practice:host:a%3Aversion%3A9:version:2:statement:id:log%3Acheck:check>"
        ),
        "{ttl}"
    );
    conforms(&ttl);
}

#[test]
fn render_serves_each_face_and_refuses_others() {
    let set = example();
    for (asked, served) in [
        ("text/turtle", "text/turtle"),
        ("*/*", "text/turtle"),
        ("application/ld+json", "application/ld+json"),
        ("text/plain", "text/plain"),
    ] {
        let repr = render(&set, &ReprType::new(asked)).unwrap();
        assert_eq!(repr.repr_type.media_type, served);
    }
    let err = render(&set, &ReprType::new("text/html")).unwrap_err();
    assert_eq!(
        err.to_string(),
        "refused: practices are not rendered as `text/html`; they are rendered as \
         text/turtle, application/ld+json and text/plain"
    );
}

#[test]
fn kept_until_is_rendered_in_all_faces() {
    let mut set = example();
    set.statements[0].subject = "ledger items".into();
    set.statements[0].config_key = None;
    set.statements[0].claim = Claim::KeptUntil("a person deletes the item".into());
    let ttl = to_turtle(&set).unwrap();
    assert!(
        ttl.contains("ik:keptUntil \"a person deletes the item\""),
        "{ttl}"
    );
    conforms(&ttl);
    let json = to_json_ld(&set).unwrap();
    assert!(json.contains("\"keptUntil\""), "{json}");
    assert_eq!(json_ld_triples(&json), turtle_triples(&ttl));
    let text = to_text(&set).unwrap();
    assert!(
        text.contains(
            "Retention, ledger items: kept with no time limit, until a person deletes the item."
        ),
        "{text}"
    );
}

#[test]
fn empty_kept_until_names_the_statement_in_every_face() {
    for bad in ["", "  ", "bad\ntext"] {
        let mut set = example();
        set.statements[0].claim = Claim::KeptUntil(bad.into());
        let err = to_text(&set).unwrap_err();
        assert!(
            err.to_string().contains("statement \"log-retention\""),
            "{err}"
        );
        assert_eq!(to_turtle(&set).unwrap_err(), err);
        assert_eq!(to_json_ld(&set).unwrap_err(), err);
    }
}
