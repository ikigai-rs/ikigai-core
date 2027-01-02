//! A host's published practices, rendered to their three faces
//! (docs/design/host-practices.md, ledger #4562).
//!
//! A host builds a [`PracticeSet`] from its effective configuration and its last check
//! results, and serves what [`to_turtle`], [`to_json_ld`] and [`to_text`] return at
//! [`crate::PRACTICE_REQUEST`]. Every version, statement and check is named by the IRI
//! builders of this crate ([`crate::practice_version_iri`] and the rest), so no face holds a
//! blank node. The Turtle face links the version's signature resource with
//! `ik:practiceSignature`; this module signs nothing: a host serves that IRI as the answer of
//! `urn:sign:sign` over the exact bytes [`to_turtle`] returned.
//!
//! Every face refuses the same sets, with the same [`PracticeError`]: a statement with no
//! check, or a check with no result, is never rendered (a check that has not run is
//! [`CheckResult::Blocked`], with why). The `text/plain` face is one header line, then one
//! line per statement in words, each ending with its check's result as a word (Pass, Fail
//! or Blocked); it holds no color, terminal escape or markup, and any text a host supplies
//! that holds a control character is refused rather than written.
//!
//! ```
//! use std::time::Duration;
//! use ikigai_vocab::practices::{
//!     CheckMethod, CheckResult, Claim, PracticeArea, PracticeCheck, PracticeSet,
//!     PracticeStatement,
//! };
//!
//! let set = PracticeSet::new("example", 2).effective("2026-11-27").statement(
//!     PracticeStatement::new(
//!         "log-retention",
//!         PracticeArea::Retention,
//!         "ikigai-log segments",
//!         Claim::KeptFor(Duration::from_secs(30 * 86_400)),
//!     )
//!     .check(
//!         PracticeCheck::new(CheckMethod::Scan)
//!             .result(CheckResult::Pass)
//!             .summary("no segment older than 31 days")
//!             .date("2026-11-27"),
//!     ),
//! );
//! let text = ikigai_vocab::practices::to_text(&set).unwrap();
//! assert_eq!(
//!     text.lines().nth(1).unwrap(),
//!     "Retention, ikigai-log segments: kept at most 30 days, then deleted. \
//!      Check: Pass, by scan, 2026-11-27: no segment older than 31 days."
//! );
//! ```

use std::collections::HashSet;
use std::fmt;
use std::time::Duration;

use ikigai_core::{ReprType, Representation};

use crate::{
    lit, practice_check_iri, practice_iri, practice_signature_iri, practice_statement_iri,
    practice_version_iri, CONTEXT,
};

const PROV: &str = "http://www.w3.org/ns/prov#";

/// What a statement is about, the scheme `ik:PracticeArea`. Observation and attribution are
/// two areas, so a host states each as its own statement (decision 1 of the note).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PracticeArea {
    /// `ik:RetentionArea`: how long something is kept.
    Retention,
    /// `ik:NonCollectionArea`: what reads, visits and browsing record (observation).
    NonCollection,
    /// `ik:AttributionArea`: what writes, claims and closes record about their author (acts).
    Attribution,
    /// `ik:KeyArea`: how keys are held and rotated.
    Keys,
    /// `ik:RevocationArea`: how fast revocation takes effect.
    Revocation,
    /// `ik:DisclosureArea`: how a host discloses on request.
    Disclosure,
}

impl PracticeArea {
    /// The concept's compact IRI.
    pub fn term(self) -> &'static str {
        match self {
            Self::Retention => "ik:RetentionArea",
            Self::NonCollection => "ik:NonCollectionArea",
            Self::Attribution => "ik:AttributionArea",
            Self::Keys => "ik:KeyArea",
            Self::Revocation => "ik:RevocationArea",
            Self::Disclosure => "ik:DisclosureArea",
        }
    }

    /// The area in words, as the `text/plain` face begins a line with it.
    pub fn word(self) -> &'static str {
        match self {
            Self::Retention => "Retention",
            Self::NonCollection => "Non-collection (reads, visits and browsing)",
            Self::Attribution => "Attribution (writes, claims and closes)",
            Self::Keys => "Keys",
            Self::Revocation => "Revocation",
            Self::Disclosure => "Disclosure",
        }
    }
}

/// How a check confirms a statement, the scheme `ik:CheckMethod`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckMethod {
    /// `ik:TestMethod`.
    Test,
    /// `ik:ScanMethod`.
    Scan,
    /// `ik:ProbeMethod`.
    Probe,
    /// `ik:ReviewMethod`.
    Review,
}

impl CheckMethod {
    /// The concept's compact IRI.
    pub fn term(self) -> &'static str {
        match self {
            Self::Test => "ik:TestMethod",
            Self::Scan => "ik:ScanMethod",
            Self::Probe => "ik:ProbeMethod",
            Self::Review => "ik:ReviewMethod",
        }
    }

    /// The method in words.
    pub fn word(self) -> &'static str {
        match self {
            Self::Test => "test",
            Self::Scan => "scan",
            Self::Probe => "probe",
            Self::Review => "review",
        }
    }
}

/// A check's last result, the scheme `ik:CheckResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckResult {
    /// `ik:PassResult`: needs a summary and a date.
    Pass,
    /// `ik:FailResult`: needs a summary and a date; served as Fail, never hidden.
    Fail,
    /// `ik:BlockedResult`: not run, or due and not rerun. Needs a summary saying why; a date,
    /// when given, is the last time it ran.
    Blocked,
}

impl CheckResult {
    /// The concept's compact IRI.
    pub fn term(self) -> &'static str {
        match self {
            Self::Pass => "ik:PassResult",
            Self::Fail => "ik:FailResult",
            Self::Blocked => "ik:BlockedResult",
        }
    }

    /// The result as the word the `text/plain` face writes.
    pub fn word(self) -> &'static str {
        match self {
            Self::Pass => "Pass",
            Self::Fail => "Fail",
            Self::Blocked => "Blocked",
        }
    }
}

/// The practice a statement makes, as data. Durations are whole seconds, written as an
/// `xsd:duration` in the largest whole unit (`P30D`, `PT2H`, `PT5M`, `PT45S`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    /// `ik:keptFor`: the longest it is kept before it is deleted.
    KeptFor(Duration),
    /// `ik:keptUntil`: what ends keeping when there is no time limit.
    KeptUntil(String),
    /// `ik:neverRecorded true`: no record per party, only aggregate counts.
    NeverRecorded,
    /// `ik:rotatesWithin`: the longest a key or certificate is used before it is replaced.
    RotatesWithin(Duration),
    /// `ik:honoredWithin`: the longest a revoked capability or session is still honored.
    HonoredWithin(Duration),
    /// `ik:storeKind`: a key store's kind and protection in words, never its path.
    StoreKind(String),
    /// `ik:disclosureProcess`: how a disclosure request is made and answered, in words.
    DisclosureProcess(String),
}

/// How a statement is confirmed, and its last result: one `ik:PracticeCheck`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PracticeCheck {
    pub method: CheckMethod,
    /// `None` is refused by every face: a check that has not run is Blocked, with why.
    pub result: Option<CheckResult>,
    /// The result's evidence in one sentence (`ik:checkSummary`), never raw output.
    pub summary: Option<String>,
    /// The date it last ran, `YYYY-MM-DD` (`ik:checkDate`).
    pub date: Option<String>,
    /// The command or test name (`ik:checkCommand`).
    pub command: Option<String>,
    /// How often it reruns (`ik:checkInterval`).
    pub interval: Option<Duration>,
    /// The host revision it ran against (`ik:checkRevision`).
    pub revision: Option<String>,
    /// Resources that show the result, by IRI (`ik:evidence`).
    pub evidence: Vec<String>,
}

impl PracticeCheck {
    /// A check by `method`, with no result yet: give it one with [`PracticeCheck::result`].
    pub fn new(method: CheckMethod) -> Self {
        Self {
            method,
            result: None,
            summary: None,
            date: None,
            command: None,
            interval: None,
            revision: None,
            evidence: Vec::new(),
        }
    }

    pub fn result(mut self, result: CheckResult) -> Self {
        self.result = Some(result);
        self
    }

    pub fn summary(mut self, summary: impl Into<String>) -> Self {
        self.summary = Some(summary.into());
        self
    }

    pub fn date(mut self, date: impl Into<String>) -> Self {
        self.date = Some(date.into());
        self
    }

    pub fn command(mut self, command: impl Into<String>) -> Self {
        self.command = Some(command.into());
        self
    }

    pub fn interval(mut self, interval: Duration) -> Self {
        self.interval = Some(interval);
        self
    }

    pub fn revision(mut self, revision: impl Into<String>) -> Self {
        self.revision = Some(revision.into());
        self
    }

    pub fn evidence(mut self, iri: impl Into<String>) -> Self {
        self.evidence.push(iri.into());
        self
    }
}

/// One practice and its check: one `ik:PracticeStatement`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PracticeStatement {
    /// A short, stable name that keeps its value from version to version (`log-retention`).
    pub id: String,
    pub area: PracticeArea,
    /// What it is about, as a store kind in words (`ikigai-log segments`).
    pub subject: String,
    pub claim: Claim,
    /// The configuration key the value is read from (`ik:practiceConfigKey`).
    pub config_key: Option<String>,
    /// `None` is refused by every face: a statement is never served without a check.
    pub check: Option<PracticeCheck>,
}

impl PracticeStatement {
    pub fn new(
        id: impl Into<String>,
        area: PracticeArea,
        subject: impl Into<String>,
        claim: Claim,
    ) -> Self {
        Self {
            id: id.into(),
            area,
            subject: subject.into(),
            claim,
            config_key: None,
            check: None,
        }
    }

    pub fn config_key(mut self, key: impl Into<String>) -> Self {
        self.config_key = Some(key.into());
        self
    }

    pub fn check(mut self, check: PracticeCheck) -> Self {
        self.check = Some(check);
        self
    }
}

/// One version of a host's practices: one `ik:PracticeSet`, named
/// `urn:iki:practice:host:{host}:version:{n}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PracticeSet {
    pub host: String,
    pub version: u64,
    /// The version this one revises (`prov:wasRevisionOf`), lower than `version`.
    pub revision_of: Option<u64>,
    /// The date it took effect, `YYYY-MM-DD` (`ik:practiceEffective`).
    pub effective: Option<String>,
    pub statements: Vec<PracticeStatement>,
}

impl PracticeSet {
    /// Version `version` of `host`'s practices. A version above 1 revises the one before it
    /// unless [`PracticeSet::revision_of`] says otherwise.
    pub fn new(host: impl Into<String>, version: u64) -> Self {
        Self {
            host: host.into(),
            version,
            revision_of: version.checked_sub(1).filter(|v| *v > 0),
            effective: None,
            statements: Vec::new(),
        }
    }

    pub fn revision_of(mut self, previous: Option<u64>) -> Self {
        self.revision_of = previous;
        self
    }

    pub fn effective(mut self, date: impl Into<String>) -> Self {
        self.effective = Some(date.into());
        self
    }

    pub fn statement(mut self, statement: PracticeStatement) -> Self {
        self.statements.push(statement);
        self
    }

    /// `urn:iki:practice:host:{host}:version:{n}`.
    pub fn iri(&self) -> String {
        practice_version_iri(&self.host, self.version)
    }

    /// `urn:iki:practice:host:{host}:version:{n}:signature`, linked from the Turtle face.
    pub fn signature_iri(&self) -> String {
        practice_signature_iri(&self.host, self.version)
    }
}

/// Why a set was refused. Its `Display` names the statement or field it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PracticeError {
    /// A set with no statement.
    Empty,
    /// Two statements share an id, so they would share an IRI.
    DuplicateStatement(String),
    /// A statement with no check.
    NoCheck(String),
    /// A check with no result.
    NoResult(String),
    /// A Pass or Fail without a summary or a date, or a Blocked without why.
    Unevidenced {
        statement: String,
        result: CheckResult,
        missing: &'static str,
    },
    /// A date that is not `YYYY-MM-DD`.
    BadDate { field: &'static str, value: String },
    /// A duration that is not a whole number of seconds.
    BadDuration { field: &'static str },
    /// Empty text, or text holding a control character (a line break, a terminal escape).
    BadText { field: &'static str, value: String },
    /// An evidence value that is not an IRI.
    BadEvidence(String),
    /// `prov:wasRevisionOf` a version not lower than this one.
    BadRevision { version: u64, revision_of: u64 },
    /// A face this module does not render.
    UnsupportedFace(String),
}

impl fmt::Display for PracticeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "refused: a practice set needs at least one statement"),
            Self::DuplicateStatement(id) => {
                write!(f, "refused: two statements have the id `{id}`")
            }
            Self::NoCheck(id) => write!(
                f,
                "refused: statement `{id}` has no check; a check that has not run is Blocked, with why"
            ),
            Self::NoResult(id) => write!(
                f,
                "refused: the check of statement `{id}` has no result; a check that has not run is Blocked, with why"
            ),
            Self::Unevidenced {
                statement,
                result,
                missing,
            } => write!(
                f,
                "refused: the {} check of statement `{statement}` has no {missing}",
                result.word()
            ),
            Self::BadDate { field, value } => {
                write!(f, "refused: {field} `{value}` is not a date written YYYY-MM-DD")
            }
            Self::BadDuration { field } => {
                write!(f, "refused: {field} is not a whole number of seconds")
            }
            Self::BadText { field, value } => write!(
                f,
                "refused: {field} {value:?} is empty or holds a control character"
            ),
            Self::BadEvidence(value) => write!(f, "refused: evidence {value:?} is not an IRI"),
            Self::BadRevision {
                version,
                revision_of,
            } => write!(
                f,
                "refused: version {version} cannot revise version {revision_of}, which is not earlier"
            ),
            Self::UnsupportedFace(face) => write!(
                f,
                "refused: practices are not rendered as `{face}`; they are rendered as text/turtle, application/ld+json and text/plain"
            ),
        }
    }
}

impl std::error::Error for PracticeError {}

// ---- checks shared by every face ----

fn text(field: &'static str, value: &str) -> Result<(), PracticeError> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err(PracticeError::BadText {
            field,
            value: value.to_string(),
        });
    }
    Ok(())
}

fn date(field: &'static str, value: &str) -> Result<(), PracticeError> {
    let b = value.as_bytes();
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    let ok = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && digits(0..4)
        && digits(5..7)
        && digits(8..10)
        && (1..=12).contains(&value[5..7].parse::<u8>().unwrap_or(0))
        && (1..=31).contains(&value[8..10].parse::<u8>().unwrap_or(0));
    if ok {
        Ok(())
    } else {
        Err(PracticeError::BadDate {
            field,
            value: value.to_string(),
        })
    }
}

fn duration(field: &'static str, d: Duration) -> Result<(), PracticeError> {
    if d.subsec_nanos() == 0 {
        Ok(())
    } else {
        Err(PracticeError::BadDuration { field })
    }
}

fn evidence_iri(value: &str) -> Result<(), PracticeError> {
    let scheme_ok = value.split_once(':').is_some_and(|(s, rest)| {
        !rest.is_empty()
            && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    });
    let chars_ok = !value
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || "<>\"{}|^`\\".contains(c));
    // A JSON-LD reader would expand `ik:…`, `prov:…` or `xsd:…` against the face's own
    // prefixes, so the two graph faces would disagree: refused.
    let prefixed = ["ik:", "prov:", "xsd:"]
        .iter()
        .any(|p| value.starts_with(p));
    if scheme_ok && chars_ok && !prefixed {
        Ok(())
    } else {
        Err(PracticeError::BadEvidence(value.to_string()))
    }
}

/// Refuse what no face renders. Every face calls this first, so all three refuse alike.
pub fn validate(set: &PracticeSet) -> Result<(), PracticeError> {
    text("host", &set.host)?;
    if let Some(previous) = set.revision_of {
        if previous >= set.version {
            return Err(PracticeError::BadRevision {
                version: set.version,
                revision_of: previous,
            });
        }
    }
    if let Some(d) = &set.effective {
        date("effective date", d)?;
    }
    if set.statements.is_empty() {
        return Err(PracticeError::Empty);
    }
    let mut ids = HashSet::new();
    for s in &set.statements {
        text("statement id", &s.id)?;
        if !ids.insert(s.id.as_str()) {
            return Err(PracticeError::DuplicateStatement(s.id.clone()));
        }
        text("subject", &s.subject)?;
        match &s.claim {
            Claim::KeptFor(d) | Claim::RotatesWithin(d) | Claim::HonoredWithin(d) => {
                duration("a claim's duration", *d)?
            }
            Claim::KeptUntil(t) => {
                text("kept-until text", t).map_err(|_| PracticeError::BadText {
                    field: "kept-until text of statement",
                    value: s.id.clone(),
                })?
            }
            Claim::NeverRecorded => {}
            Claim::StoreKind(t) => text("store kind", t)?,
            Claim::DisclosureProcess(t) => text("disclosure process", t)?,
        }
        if let Some(k) = &s.config_key {
            text("configuration key", k)?;
        }
        let check = s
            .check
            .as_ref()
            .ok_or_else(|| PracticeError::NoCheck(s.id.clone()))?;
        let result = check
            .result
            .ok_or_else(|| PracticeError::NoResult(s.id.clone()))?;
        let unevidenced = |missing| PracticeError::Unevidenced {
            statement: s.id.clone(),
            result,
            missing,
        };
        match &check.summary {
            Some(t) => text("check summary", t)?,
            None if result == CheckResult::Blocked => return Err(unevidenced("summary of why")),
            None => return Err(unevidenced("summary")),
        }
        match &check.date {
            Some(d) => date("check date", d)?,
            None if result != CheckResult::Blocked => return Err(unevidenced("date")),
            None => {}
        }
        if let Some(c) = &check.command {
            text("check command", c)?;
        }
        if let Some(d) = check.interval {
            duration("a check's interval", d)?;
        }
        if let Some(r) = &check.revision {
            text("check revision", r)?;
        }
        for e in &check.evidence {
            evidence_iri(e)?;
        }
    }
    Ok(())
}

// ---- durations ----

/// `(xsd:duration, words)`, in the largest unit that divides it.
fn duration_forms(d: Duration) -> (String, String) {
    let secs = d.as_secs();
    let (n, xsd_unit, word) = if secs > 0 && secs.is_multiple_of(86_400) {
        (secs / 86_400, "D", "day")
    } else if secs > 0 && secs.is_multiple_of(3_600) {
        (secs / 3_600, "H", "hour")
    } else if secs > 0 && secs.is_multiple_of(60) {
        (secs / 60, "M", "minute")
    } else {
        (secs, "S", "second")
    };
    let xsd = if xsd_unit == "D" {
        format!("P{n}D")
    } else {
        format!("PT{n}{xsd_unit}")
    };
    let words = format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    (xsd, words)
}

// ---- the graph, shared by both graph faces ----

enum Object {
    /// A concept of this vocabulary, written compact (`ik:PassResult`).
    Term(&'static str),
    /// Any other IRI, written whole.
    Iri(String),
    Str(String),
    Typed(String, &'static str),
    Bool(bool),
}

struct Node {
    iri: String,
    class: &'static str,
    props: Vec<(&'static str, Object)>,
}

fn nodes(set: &PracticeSet) -> Vec<Node> {
    use Object::*;
    let version = set.iri();
    let mut set_props = vec![("prov:specializationOf", Iri(practice_iri(&set.host)))];
    if let Some(previous) = set.revision_of {
        set_props.push((
            "prov:wasRevisionOf",
            Iri(practice_version_iri(&set.host, previous)),
        ));
    }
    if let Some(d) = &set.effective {
        set_props.push(("ik:practiceEffective", Typed(d.clone(), "xsd:date")));
    }
    set_props.push(("ik:practiceSignature", Iri(set.signature_iri())));
    for s in &set.statements {
        set_props.push((
            "ik:practiceStatement",
            Iri(practice_statement_iri(&set.host, set.version, &s.id)),
        ));
    }
    let mut out = vec![Node {
        iri: version,
        class: "ik:PracticeSet",
        props: set_props,
    }];
    for s in &set.statements {
        let check_iri = practice_check_iri(&set.host, set.version, &s.id);
        let mut props = vec![
            ("ik:practiceArea", Term(s.area.term())),
            ("ik:practiceSubject", Str(s.subject.clone())),
        ];
        props.push(match &s.claim {
            Claim::KeptFor(d) => ("ik:keptFor", Typed(duration_forms(*d).0, "xsd:duration")),
            Claim::KeptUntil(t) => ("ik:keptUntil", Str(t.clone())),
            Claim::NeverRecorded => ("ik:neverRecorded", Bool(true)),
            Claim::RotatesWithin(d) => (
                "ik:rotatesWithin",
                Typed(duration_forms(*d).0, "xsd:duration"),
            ),
            Claim::HonoredWithin(d) => (
                "ik:honoredWithin",
                Typed(duration_forms(*d).0, "xsd:duration"),
            ),
            Claim::StoreKind(t) => ("ik:storeKind", Str(t.clone())),
            Claim::DisclosureProcess(t) => ("ik:disclosureProcess", Str(t.clone())),
        });
        if let Some(k) = &s.config_key {
            props.push(("ik:practiceConfigKey", Str(k.clone())));
        }
        props.push(("ik:practiceCheck", Iri(check_iri.clone())));
        out.push(Node {
            iri: practice_statement_iri(&set.host, set.version, &s.id),
            class: "ik:PracticeStatement",
            props,
        });

        // `validate` ran: the check and its result are there.
        let Some(check) = &s.check else { continue };
        let Some(result) = check.result else { continue };
        let mut props = vec![("ik:checkMethod", Term(check.method.term()))];
        if let Some(c) = &check.command {
            props.push(("ik:checkCommand", Str(c.clone())));
        }
        if let Some(d) = check.interval {
            props.push((
                "ik:checkInterval",
                Typed(duration_forms(d).0, "xsd:duration"),
            ));
        }
        props.push(("ik:checkResult", Term(result.term())));
        if let Some(t) = &check.summary {
            props.push(("ik:checkSummary", Str(t.clone())));
        }
        if let Some(d) = &check.date {
            props.push(("ik:checkDate", Typed(d.clone(), "xsd:date")));
        }
        if let Some(r) = &check.revision {
            props.push(("ik:checkRevision", Str(r.clone())));
        }
        for e in &check.evidence {
            props.push(("ik:evidence", Iri(e.clone())));
        }
        out.push(Node {
            iri: check_iri,
            class: "ik:PracticeCheck",
            props,
        });
    }
    out
}

/// The `text/turtle` face: the set, its statements and their checks, every one a named
/// IRI, with `ik:practiceSignature` linking the version's signature resource.
pub fn to_turtle(set: &PracticeSet) -> Result<String, PracticeError> {
    validate(set)?;
    let mut ttl = String::from(
        "@prefix ik:   <https://ikigai-rs.dev/ns#> .\n\
         @prefix prov: <http://www.w3.org/ns/prov#> .\n\
         @prefix xsd:  <http://www.w3.org/2001/XMLSchema#> .\n",
    );
    for node in nodes(set) {
        let mut lines = vec![format!("<{}> a {}", node.iri, node.class)];
        for (p, o) in &node.props {
            let o = match o {
                Object::Term(t) => t.to_string(),
                Object::Iri(i) => format!("<{i}>"),
                Object::Str(s) => lit(s),
                Object::Typed(v, t) => format!("{}^^{t}", lit(v)),
                Object::Bool(b) => b.to_string(),
            };
            lines.push(format!("    {p} {o}"));
        }
        ttl.push('\n');
        ttl.push_str(&lines.join(" ;\n"));
        ttl.push_str(" .\n");
    }
    Ok(ttl)
}

/// The `application/ld+json` face: the same graph as [`to_turtle`], under an inline
/// `@context` whose term definitions are copied from this crate's [`CONTEXT`], so the
/// document needs no fetch to expand.
pub fn to_json_ld(set: &PracticeSet) -> Result<String, PracticeError> {
    use serde_json::{json, Map, Value};
    validate(set)?;
    let published: Value = serde_json::from_str(CONTEXT).expect("the bundled context is JSON");
    let published = &published["@context"];
    let mut context = Map::new();
    for prefix in ["ik", "xsd"] {
        context.insert(prefix.into(), published[prefix].clone());
    }
    context.insert("prov".into(), json!(PROV));
    // The short name of an `ik:` term, as the published context defines it.
    let mut term = |compact: &str| -> String {
        match compact.strip_prefix("ik:") {
            Some(name) if published.get(name).is_some() => {
                context.insert(name.into(), published[name].clone());
                name.to_string()
            }
            _ => compact.to_string(),
        }
    };
    let mut graph = Vec::new();
    for node in nodes(set) {
        let mut obj = Map::new();
        obj.insert("@id".into(), json!(node.iri));
        obj.insert("@type".into(), json!(term(node.class)));
        for (p, o) in &node.props {
            let value = match o {
                Object::Term(t) => json!({ "@id": t }),
                Object::Iri(i) => json!({ "@id": i }),
                Object::Str(s) => json!({ "@value": s }),
                Object::Typed(v, t) => json!({ "@value": v, "@type": t }),
                Object::Bool(b) => json!({ "@value": b }),
            };
            let key = term(p);
            match obj.get_mut(&key) {
                Some(Value::Array(values)) => values.push(value),
                _ => {
                    obj.insert(key, json!([value]));
                }
            }
        }
        graph.push(Value::Object(obj));
    }
    let doc = json!({ "@context": Value::Object(context), "@graph": graph });
    Ok(serde_json::to_string_pretty(&doc).expect("a JSON value serializes"))
}

fn sentence_end(s: &str) -> &str {
    s.trim_end().trim_end_matches('.')
}

/// The `text/plain` face: a header line naming the version, then one line per statement
/// in words, each followed by its check's result as a word, for example
///
/// ```text
/// Retention, ikigai-log segments: kept at most 30 days, then deleted (configuration key log.retention). Check: Pass, by scan (segment age scan, rerun every 1 day), 2026-11-27, revision e9fa2b5: no segment older than 31 days.
/// ```
///
/// No color, terminal escape or markup: host text holding a control character is refused.
pub fn to_text(set: &PracticeSet) -> Result<String, PracticeError> {
    validate(set)?;
    let mut out = format!("Practices of host {}, version {}", set.host, set.version);
    if let Some(d) = &set.effective {
        out.push_str(&format!(", effective {d}"));
    }
    out.push_str(".\n");
    for s in &set.statements {
        let claim = match &s.claim {
            Claim::KeptFor(d) => format!("kept at most {}, then deleted", duration_forms(*d).1),
            Claim::KeptUntil(t) => format!("kept with no time limit, until {}", sentence_end(t)),
            Claim::NeverRecorded => {
                "never recorded per party; only aggregate counts are kept".to_string()
            }
            Claim::RotatesWithin(d) => format!("replaced at least every {}", duration_forms(*d).1),
            Claim::HonoredWithin(d) => format!(
                "no longer honored {} after revocation, at most",
                duration_forms(*d).1
            ),
            Claim::StoreKind(t) => format!("held in {}", sentence_end(t)),
            Claim::DisclosureProcess(t) => format!("disclosed on request: {}", sentence_end(t)),
        };
        let mut line = format!("{}, {}: {claim}", s.area.word(), s.subject);
        if let Some(k) = &s.config_key {
            line.push_str(&format!(" (configuration key {k})"));
        }
        line.push('.');
        if let Some(check) = &s.check {
            let result = check.result.expect("validated: every check has a result");
            line.push_str(&format!(
                " Check: {}, by {}",
                result.word(),
                check.method.word()
            ));
            let mut how = Vec::new();
            if let Some(c) = &check.command {
                how.push(c.clone());
            }
            if let Some(d) = check.interval {
                how.push(format!("rerun every {}", duration_forms(d).1));
            }
            if !how.is_empty() {
                line.push_str(&format!(" ({})", how.join(", ")));
            }
            if let Some(d) = &check.date {
                if result == CheckResult::Blocked {
                    line.push_str(&format!(", last run {d}"));
                } else {
                    line.push_str(&format!(", {d}"));
                }
            }
            if let Some(r) = &check.revision {
                line.push_str(&format!(", revision {r}"));
            }
            if let Some(t) = &check.summary {
                line.push_str(&format!(": {}", sentence_end(t)));
            }
            line.push('.');
            if !check.evidence.is_empty() {
                line.push_str(&format!(" Evidence: {}.", check.evidence.join(", ")));
            }
        }
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

/// The face named by `target`'s media type, as a [`Representation`]: `text/turtle` (also
/// for `*/*` or none), `application/ld+json` or `text/plain`, each `charset=utf-8`.
pub fn render(set: &PracticeSet, target: &ReprType) -> Result<Representation, PracticeError> {
    let (media, body) = match target.media_type.as_str() {
        "text/turtle" | "*/*" | "" => ("text/turtle", to_turtle(set)?),
        "application/ld+json" => ("application/ld+json", to_json_ld(set)?),
        "text/plain" => ("text/plain", to_text(set)?),
        other => return Err(PracticeError::UnsupportedFace(other.to_string())),
    };
    Ok(Representation::new(
        ReprType::new(media).with_param("charset", "utf-8"),
        body.into_bytes(),
    ))
}
