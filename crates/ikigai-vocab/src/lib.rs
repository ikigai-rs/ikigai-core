//! The ikigai self-description vocabulary and its RDF (Turtle) projection.
//!
//! Endpoints describe themselves with a neutral [`Description`] (in
//! `ikigai-core`); this crate renders that to RDF so a `Meta` request can return
//! a machine-readable description of an endpoint.
//!
//! The Turtle is hand-rolled, which keeps this crate dependency-free and
//! WASM-trivial — the emitted graph is small and fully controlled. (A future
//! revision may project to Hydra / OpenAPI from the same vocabulary.)

use ikigai_core::{
    space_iri, Description, EndpointSpace, Error, Exact, FnEndpoint, InputSource, Invocation,
    MetaRenderer, ReprType, Representation, Result, Verb,
};

/// The ikigai vocabulary namespace. Provisional — the canonical namespace IRI
/// is a project decision; it is used here purely as a stable identifier.
pub const NS: &str = "https://ikigai-rs.dev/ns#";

/// The ikigai vocabulary itself, as a Turtle ontology — hand-maintained in
/// `src/vocabulary.ttl` and bundled at compile time. Defines the `ns#` classes
/// (`ik:Endpoint`, `ik:Transreptor ⊏ ik:Endpoint`, the process classes `ik:Process` /
/// `ik:Step` / `ik:Argument` / `ik:Fork`, …) and properties. Served by [`space`] at
/// `urn:ikigai:vocab`, and eventually at the external `ns#` URL. Its `owl:versionInfo`
/// is this crate's version (a test enforces it), so a deployed copy can be dated.
pub const VOCABULARY: &str = include_str!("vocabulary.ttl");

/// SHACL shapes for the process vocabulary — what a plan must look like before any
/// step runs: one verb from the five per step, one target, one result, an argument by
/// value or by reference but not both, every edge and `@name` reference inside the plan,
/// each name bound once. Hand-maintained in `src/shapes.ttl`, bundled at compile time,
/// validated in tests by `ikigai-shacl` with its default rudof backend. **Data only**:
/// the published library has no SHACL engine. What they cannot say (full acyclicity — a
/// reference goes through a name, a hop a property path cannot take; catalog binding;
/// ArgSpec fit; transreption routes; capability) is stated in the file's header and
/// belongs to the plan validator.
pub const SHAPES: &str = include_str!("shapes.ttl");

/// A JSON-LD `@context` for the whole vocabulary — every `ns#` term mapped to its
/// short name, with datatype/`@id` coercions (integers, booleans, and IRI-valued
/// properties like `ik:cors`/`ik:shape` typed correctly). **Generated from
/// [`VOCABULARY`]**, so it never drifts from the terms. Serve it at the external
/// `ns#` URL under content negotiation (`application/ld+json`) alongside the Turtle,
/// so a document's `"@context": "https://ikigai-rs.dev/ns"` resolves — letting
/// config surfaces (e.g. the `urn:web:routes` route table) be authored in plain
/// JSON/YAML that lifts to the same RDF.
pub const CONTEXT: &str = include_str!("context.jsonld");

pub mod practices;

/// The conventional IRI the vocabulary is bound to by [`space`].
pub const VOCAB_IRI: &str = "urn:ikigai:vocab";

/// The name [`space`] claims: `urn:iki:space:vocab`.
pub const SPACE_ID: &str = "urn:iki:space:vocab";

/// The request name a host serves its published practices at (docs/design/host-practices.md,
/// ledger #4561): a Source answering the current [`practice_version_iri`], readable with no
/// capability. Reserved here; no endpoint in core binds it.
pub const PRACTICE_REQUEST: &str = "urn:host:practice";

/// The family a host's practices are named under, born under the `urn:iki:` root:
///
/// ```text
/// urn:iki:practice:host:{host}                                       across versions
/// urn:iki:practice:host:{host}:version:{n}                           one ik:PracticeSet
/// urn:iki:practice:host:{host}:version:{n}:signature                 urn:sign:sign over it
/// urn:iki:practice:host:{host}:version:{n}:statement:id:{id}         one ik:PracticeStatement
/// urn:iki:practice:host:{host}:version:{n}:statement:id:{id}:check   its ik:PracticeCheck
/// ```
///
/// `urn:iki:practice:host:{host}` is also the thread a host cuts when its configuration
/// changes or a check reruns. `urn:kernel:topology` links a host to it with `ik:practice`.
pub const PRACTICE_PREFIX: &str = "urn:iki:practice:host:";

/// One segment of the practice family: a name ([`ikigai_core::encode_name`]) with `:` also
/// encoded, so a host name or statement id cannot reach into the family's own keys
/// (`a:version:9` is one host, not host `a` at version 9). Injective: `%` is already `%25`.
fn practice_segment(s: &str) -> String {
    name_fragment(s).replace(':', "%3A")
}

/// `urn:iki:practice:host:{host}`: a host's practices across versions.
pub fn practice_iri(host: &str) -> String {
    format!("{PRACTICE_PREFIX}{}", practice_segment(host))
}

/// `urn:iki:practice:host:{host}:version:{n}`: one version, an `ik:PracticeSet`.
pub fn practice_version_iri(host: &str, version: u64) -> String {
    format!("{}:version:{version}", practice_iri(host))
}

/// `…:version:{n}:signature`: the version's signature, `urn:sign:sign` over its Turtle.
pub fn practice_signature_iri(host: &str, version: u64) -> String {
    format!("{}:signature", practice_version_iri(host, version))
}

/// `…:version:{n}:statement:id:{id}`: one statement, `{id}` stable across versions.
pub fn practice_statement_iri(host: &str, version: u64, id: &str) -> String {
    format!(
        "{}:statement:id:{}",
        practice_version_iri(host, version),
        practice_segment(id)
    )
}

/// `…:version:{n}:statement:id:{id}:check`: that statement's check.
pub fn practice_check_iri(host: &str, version: u64, id: &str) -> String {
    format!("{}:check", practice_statement_iri(host, version, id))
}

/// The plan IRI scheme — the one place it is coded, so the engine that emits a plan, the
/// validator that reads one, and the fixtures that pin the shape agree on every IRI.
///
/// A plan and everything in it is skolemized under `urn:plan:{plan-id}` (no blank nodes:
/// the graph diffs, signs, and answers SPARQL). `{plan-id}` is the plan's name when
/// stored, or its content address when anonymous. `urn:plan:{name}` names the plan graph
/// and its nodes; `urn:script:{name}` stores the plan and `urn:script:{name}:result` runs it.
///
/// Every author-supplied segment is encoded so that a hostile one cannot close the IRI
/// early and the IRI always parses, and each by what it IS (ledger #1352):
///
/// - a bound name, a parameter name and an argument name are NAMES: a `%` in one is a
///   character, written `%25`, then everything an `IRIREF` cannot carry — the rule
///   [`to_turtle`] spells an endpoint's input names with, so
///   `:input:{name}` is one spelling under a plan and under an endpoint;
/// - the plan id is spelled as a NAME too ([`ikigai_core::encode_name`]: `[`, `]`, `#`, `?`
///   and the rest are encoded, since a plan id sits inside a `urn:plan:` path where none of
///   them is legal, ledger #1391), with ONE exception: it is the IRI segment a stored plan
///   is NAMED by, and a reader recovers it by stripping `urn:plan:`, so a real escape in it
///   (`a%20b`) is kept byte for byte and only a `%` that does not start one (`100%`) is
///   written `%25`. Re-encoding every `%` would rename each stored plan carrying an escape
///   and make a plan read back and written again a different plan.
///
/// ```
/// use ikigai_vocab::plan;
///
/// assert_eq!(plan::process_iri("linkcheck"), "urn:plan:linkcheck");
/// assert_eq!(plan::step_iri("linkcheck", 2), "urn:plan:linkcheck:step:2");
/// assert_eq!(plan::var_iri("linkcheck", "checks"), "urn:plan:linkcheck:var:checks");
/// assert_eq!(plan::fork_iri("linkcheck", 1), "urn:plan:linkcheck:fork:1");
/// assert_eq!(plan::input_iri("linkcheck", "ttl"), "urn:plan:linkcheck:input:ttl");
/// assert_eq!(
///     plan::argument_iri("linkcheck", 4, "content"),
///     "urn:plan:linkcheck:step:4:arg:content"
/// );
/// // A content-addressed (anonymous) plan keeps its colons; a hostile name does not
/// // escape the IRI.
/// assert_eq!(plan::step_iri("sha256:9f2c", 1), "urn:plan:sha256:9f2c:step:1");
/// assert_eq!(plan::var_iri("p", "x> . <urn:y"), "urn:plan:p:var:x%3E%20.%20%3Curn:y");
/// // A `%` in a name is the character; in a plan id, only a `%` that starts no escape is.
/// assert_eq!(plan::var_iri("p", "100%"), "urn:plan:p:var:100%25");
/// assert_eq!(plan::process_iri("100%"), "urn:plan:100%25");
/// assert_eq!(plan::process_iri("a%20b"), "urn:plan:a%20b");
/// // A plan id is one path segment: no brackets, no fragment, no query.
/// assert_eq!(plan::process_iri("a[0]"), "urn:plan:a%5B0%5D");
/// assert_eq!(plan::step_iri("a#b", 1), "urn:plan:a%23b:step:1");
/// ```
pub mod plan {
    use std::borrow::Cow;

    use super::name_fragment;

    /// Encode a plan id: as a NAME ([`ikigai_core::encode_name`]), except that a real `%XX`
    /// escape is kept byte for byte, so only a `%` that does not start one is written `%25`.
    /// Idempotent, so an id read back out of a plan IRI is written as the same IRI.
    ///
    /// A plan id sits inside a `urn:plan:` path, where `[`, `]`, `#` and `?` are never legal
    /// (ledger #1391): before 0.1.101 it went through
    /// [`ikigai_core::escape_iri_fragment`], the escaper for AUTHORED IRIs, which keeps
    /// them, so `a[0]` minted an IRI no parser accepts and `a#b` put the rest of every step,
    /// var and input IRI into a fragment.
    fn id_fragment(plan_id: &str) -> Cow<'_, str> {
        if !plan_id.contains('%') {
            return ikigai_core::encode_name(plan_id);
        }
        let bytes = plan_id.as_bytes();
        let starts_escape = |i: usize| {
            bytes.len() > i + 2 && bytes[i + 1..=i + 2].iter().all(u8::is_ascii_hexdigit)
        };
        let mut out = String::with_capacity(plan_id.len() + 8);
        let mut buf = [0u8; 4];
        for (i, c) in plan_id.char_indices() {
            if c == '%' && starts_escape(i) {
                out.push('%');
            } else {
                // `%` (a lone one) is written `%25` here, exactly as a name's.
                out.push_str(&ikigai_core::encode_name(c.encode_utf8(&mut buf)));
            }
        }
        Cow::Owned(out)
    }

    /// The IRI of the plan itself: `urn:plan:{plan-id}`.
    pub fn process_iri(plan_id: &str) -> String {
        format!("urn:plan:{}", id_fragment(plan_id))
    }

    /// One step, by its 1-based position in the text face: `urn:plan:{plan-id}:step:{n}`.
    pub fn step_iri(plan_id: &str, n: usize) -> String {
        format!("{}:step:{n}", process_iri(plan_id))
    }

    /// A bound name — a step's `ik:binds` or a parameter's `ik:inputName` — which is what
    /// an `ik:ref` cites: `urn:plan:{plan-id}:var:{name}`.
    pub fn var_iri(plan_id: &str, name: &str) -> String {
        format!("{}:var:{}", process_iri(plan_id), name_fragment(name))
    }

    /// One fork: `urn:plan:{plan-id}:fork:{n}`.
    pub fn fork_iri(plan_id: &str, n: usize) -> String {
        format!("{}:fork:{n}", process_iri(plan_id))
    }

    /// A declared parameter's ArgSpec node: `urn:plan:{plan-id}:input:{name}` — the same
    /// `:input:{name}` suffix an endpoint's inputs carry under `urn:ikigai:endpoint:{id}`.
    pub fn input_iri(plan_id: &str, name: &str) -> String {
        format!("{}:input:{}", process_iri(plan_id), name_fragment(name))
    }

    /// One named argument of a step: `urn:plan:{plan-id}:step:{n}:arg:{name}`.
    pub fn argument_iri(plan_id: &str, n: usize, name: &str) -> String {
        format!("{}:arg:{}", step_iri(plan_id, n), name_fragment(name))
    }
}

/// Escape a string for use inside a Turtle double-quoted literal.
fn escape_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out
}

fn lit(s: &str) -> String {
    format!("\"{}\"", escape_literal(s))
}

/// Emit an author-supplied value that is *meant* to be an IRI (a declared `class`, a
/// capability scope) — as a resource when it really is one, else as a literal.
///
/// The counterpart to [`lit`], and it exists for the same reason: an emitter must never
/// trust that the strings it interpolates are shaped the way a doc comment says.
/// `Description` validates nothing at construction, so a `>` in any of these would close
/// the IRI early and everything after it would parse as Turtle.
///
/// **Two defenses, because escaping alone is not enough.** Percent-encoding
/// ([`ikigai_core::escape_iri_fragment`]) makes the value a legal Turtle `IRIREF`, but a
/// legal `IRIREF` is not necessarily a legal IRI: encoding `http://ok> . <urn:z` yields
/// `http://ok%3E%20.%20%3Curn:z`, whose authority has a non-numeric port (`z`), and an
/// RDF parser rejects the whole document. So the escaped form is parsed, and anything
/// that still isn't an IRI degrades to a literal — wrong *type* for the predicate, but
/// visible in the graph and never a parse failure for consumers.
///
/// `%` is left alone here, unlike in [`name_fragment`]: a `class` or `requires` value is
/// an authored IRI that may carry real percent-escapes, and re-encoding them would change
/// its identity. A malformed escape (`100%`) fails the parse and degrades to a literal.
///
/// Every `class` and `requires` value in the ecosystem is already a valid IRI, so this
/// changes no existing output.
fn iri_term(s: &str) -> String {
    let escaped = ikigai_core::escape_iri_fragment(s);
    match ikigai_core::Iri::parse(escaped.as_ref()) {
        Ok(_) => format!("<{escaped}>"),
        Err(_) => lit(s),
    }
}

/// Encode a NAME (an endpoint id, an input name, a plan's bound, parameter and argument
/// names) for an IRI position: [`ikigai_core::encode_name`], the ONE spelling core uses for
/// every name it mints an IRI from, so the catalog's endpoint and input nodes are the nodes
/// the explain graph's `ik:answer` and a validation report's `sh:resultPath` name (ledger
/// #1345, #1352, #1361).
///
/// A name is not an authored IRI: `%` is a character (`%25`), and `[`, `]` and every
/// non-`ucschar` code point are encoded too, so whatever a name holds the document parses.
/// [`iri_term`] keeps all of them for an authored IRI.
fn name_fragment(s: &str) -> std::borrow::Cow<'_, str> {
    ikigai_core::encode_name(s)
}

fn verb_name(verb: Verb) -> &'static str {
    match verb {
        Verb::Source => "Source",
        Verb::Sink => "Sink",
        Verb::Exists => "Exists",
        Verb::Delete => "Delete",
        Verb::Meta => "Meta",
    }
}

fn source_name(source: InputSource) -> &'static str {
    match source {
        InputSource::Argument => "argument",
        InputSource::Binding => "binding",
    }
}

/// The vocabulary individual for a failure class (ledger #1546): `ik:{Word}Failure`, the
/// class's [word](ikigai_core::FailureClass::word) in UpperCamelCase, as a full IRI. The
/// value of `ik:mayFail`; one function, so every emitter names a class the same way.
///
/// ```
/// use ikigai_core::FailureClass;
/// use ikigai_vocab::failure_class_iri;
///
/// assert_eq!(
///     failure_class_iri(FailureClass::RetryAfter),
///     "https://ikigai-rs.dev/ns#RetryAfterFailure"
/// );
/// assert_eq!(
///     failure_class_iri(FailureClass::Transient),
///     "https://ikigai-rs.dev/ns#TransientFailure"
/// );
/// ```
pub fn failure_class_iri(class: ikigai_core::FailureClass) -> String {
    format!("{NS}{}", failure_class_local(class))
}

/// `RetryAfterFailure` for `retry-after`: derived from the word rather than matched, so a
/// class added to core has a name here the day it exists (a test checks every class has a
/// term in the vocabulary).
fn failure_class_local(class: ikigai_core::FailureClass) -> String {
    let mut local = String::new();
    for part in class.word().split('-') {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            local.extend(first.to_uppercase());
            local.push_str(chars.as_str());
        }
    }
    local.push_str("Failure");
    local
}

/// `ik:mayFail`'s object in this module's Turtle: the prefixed name.
fn failure_class_term(class: ikigai_core::FailureClass) -> String {
    format!("ik:{}", failure_class_local(class))
}

/// A capability scope is an IRI when it looks like one (`urn:…`, `http(s)://…`) — emitted
/// as a resource so selection can join on it — else a legacy descriptive label (literal).
fn cap_term(scope: &str) -> String {
    if scope.starts_with("urn:") || scope.starts_with("http://") || scope.starts_with("https://") {
        iri_term(scope)
    } else {
        lit(scope)
    }
}

/// The predicates of one input node (shared by the endpoint-level and action-level forms).
/// `owner` is the IRI the input nodes hang off (the endpoint's or the contract's), so a
/// dependency names its sibling node.
fn input_predicates(owner: &str, input: &ikigai_core::ArgSpec) -> String {
    let mut node = format!(
        "ik:inputName {} ;
    ik:source {} ;
    ik:required {}",
        lit(&input.name),
        lit(source_name(input.source)),
        input.required
    );
    if !input.summary.is_empty() {
        node.push_str(&format!(
            " ;
    ik:summary {}",
            lit(&input.summary)
        ));
    }
    if let Some(class) = &input.class {
        // The declared class/datatype is an IRI — emit it as a resource, not a literal.
        node.push_str(&format!(
            " ;
    ik:class {}",
            iri_term(class)
        ));
    }
    if let Some(default) = &input.default {
        node.push_str(&format!(
            " ;
    ik:default {}",
            lit(default)
        ));
    }
    for value in &input.one_of {
        node.push_str(&format!(
            " ;
    ik:oneOf {}",
            lit(value)
        ));
    }
    if input.is_enumerated() && input.one_of.is_empty() {
        node.push_str(
            " ;
    ik:enumerated true",
        );
    }
    for example in &input.examples {
        node.push_str(&format!(
            " ;
    ik:example {}",
            lit(example)
        ));
    }
    if let Some(separator) = input.list {
        node.push_str(&format!(
            " ;
    ik:listSeparator {}",
            lit(separator.word())
        ));
    }
    for needed in &input.needs {
        node.push_str(&format!(
            " ;
    ik:needs <{owner}:input:{}>",
            name_fragment(needed)
        ));
    }
    if input.reads_body {
        // Only when declared (ledger #2402), so an input that does not read a body renders
        // exactly as before.
        node.push_str(
            " ;
    ik:readsBody true",
        );
    }
    if let Some(fixed) = &input.fixed {
        // Only on a named request's contract (ledger #2512), so every other input renders
        // exactly as before.
        node.push_str(&format!(
            " ;
    ik:fixed {}",
            lit(fixed)
        ));
    }
    for cap in &input.requires {
        // Only on an input that adds a scope when given (ledger #4814): the property the
        // action node uses, so every other input renders exactly as before.
        node.push_str(&format!(
            " ;
    ik:requires {}",
            cap_term(cap)
        ));
    }
    for value in input.values.keys() {
        node.push_str(&format!(
            " ;
    ik:valueNote <{}>",
            value_node_iri(owner, &input.name, value)
        ));
    }
    node
}

/// The node of one described value of an input: `{owner}:input:{name}:value:{value}`, the
/// input's node with the value as a NAME under it.
fn value_node_iri(owner: &str, input: &str, value: &str) -> String {
    format!(
        "{owner}:input:{}:value:{}",
        name_fragment(input),
        name_fragment(value)
    )
}

/// The statements of an input's described values (ledger #708): each a `skos:Concept`
/// (written as full IRIs, so a description without value notes renders exactly as before
/// and needs no extra prefix) with its notation, meaning, tags and dependencies.
fn value_nodes(owner: &str, input: &ikigai_core::ArgSpec) -> Vec<String> {
    const SKOS: &str = "http://www.w3.org/2004/02/skos/core#";
    input
        .values
        .iter()
        .map(|(value, note)| {
            let mut preds = vec![
                format!("a <{SKOS}Concept>"),
                format!("<{SKOS}notation> {}", lit(value)),
            ];
            if !note.summary.is_empty() {
                preds.push(format!("<{SKOS}definition> {}", lit(&note.summary)));
            }
            for tag in &note.tags {
                preds.push(format!("ik:tag {}", lit(tag)));
            }
            for needed in &note.needs {
                preds.push(format!(
                    "ik:needs <{owner}:input:{}>",
                    name_fragment(needed)
                ));
            }
            format!(
                "<{}> {} .",
                value_node_iri(owner, &input.name, value),
                preds.join(" ;\n    ")
            )
        })
        .collect()
}

/// The `ik:outputFrom` predicate of an action (or the flat form), if it has one.
fn output_from_predicate(owner: &str, from: Option<&ikigai_core::OutputFrom>) -> Option<String> {
    match from? {
        ikigai_core::OutputFrom::Input(name) => Some(format!(
            "ik:outputFrom <{owner}:input:{}>",
            name_fragment(name)
        )),
        ikigai_core::OutputFrom::Origin => Some("ik:outputFrom ik:Origin".to_string()),
        _ => None,
    }
}

/// The argument-set predicate of an action (or the flat form), if it is not closed.
fn arguments_predicate(owner: &str, arguments: &ikigai_core::Arguments) -> Option<String> {
    match arguments {
        ikigai_core::Arguments::Open(summary) => Some(format!("ik:openArguments {}", lit(summary))),
        ikigai_core::Arguments::Envelope(carrier) => Some(format!(
            "ik:envelope <{owner}:input:{}>",
            name_fragment(carrier)
        )),
        _ => None,
    }
}

/// One input group's node, hung off `owner` (the endpoint's or the contract's IRI):
/// `{owner}:group:{kind}:{members}` ([`ikigai_core::InputGroup::node_segment`]), its members
/// and pipe naming the sibling input nodes. Returns the node's IRI and its statement.
fn group_node(owner: &str, group: &ikigai_core::InputGroup) -> (String, String) {
    let iri = format!("{owner}:{}", group.node_segment());
    let mut preds = vec![
        "a ik:InputGroup".to_string(),
        format!("ik:groupKind {}", lit(group.kind.word())),
    ];
    for member in &group.members {
        preds.push(format!(
            "ik:member <{owner}:input:{}>",
            name_fragment(member)
        ));
    }
    if let Some(pipe) = &group.pipe {
        preds.push(format!("ik:pipe <{owner}:input:{}>", name_fragment(pipe)));
    }
    let statement = format!("<{iri}> {} .", preds.join(" ;\n    "));
    (iri, statement)
}

/// Render a [`Description`] as a Turtle document using the ikigai vocabulary.
///
/// Every identifier that lands in an IRI position — the endpoint id, each input name,
/// each declared class, each capability scope — is percent-encoded on the way out;
/// `Description` enforces nothing at construction, so this function must not assume
/// anything about their shape. Names (the id, input names) encode `%` too, as core's
/// contract IRIs do; an authored IRI (a class, a scope) keeps its escapes and degrades to
/// a literal when it still is not an IRI (see the private `iri_term`). So no character
/// can close an IRI early or inject a triple, and a `%` anywhere still parses. Call
/// [`Description::validate`] if you want a description carrying a character an `IRIREF`
/// forbids refused instead of encoded.
///
/// ⚠ **Not every input parses.** A name carrying a code point an IRI cannot hold at all
/// (outside RFC 3987's `ucschar`: DEL, a C1 control, a private-use character, a Unicode
/// noncharacter) is emitted as is, in the endpoint node AND in the contract IRI core
/// builds, and a strict parser refuses the document. `validate` does not catch these
/// either: it checks what a Turtle `IRIREF` forbids, not what an IRI does.
///
/// ```
/// use ikigai_core::{Description, Verb};
///
/// let ttl = ikigai_vocab::to_turtle(&Description::new("100% sure").verb(Verb::Source));
/// assert!(ttl.contains("<urn:ikigai:endpoint:100%25%20sure> a ik:Endpoint"), "{ttl}");
/// ```
pub fn to_turtle(description: &Description) -> String {
    // The endpoint's node, computed ONCE so the subject and every IRI hung off it
    // (inputs, actions) cannot disagree about how the id was encoded.
    let endpoint_iri = format!("urn:ikigai:endpoint:{}", name_fragment(&description.id));
    let subject = format!("<{endpoint_iri}>");

    // A transreptor is typed as both classes explicitly (`ik:Transreptor ⊏ ik:Endpoint`),
    // so consumers that don't reason over the subclass axiom still see `ik:Endpoint`.
    let rdf_type = if description.transreption().is_some() {
        "a ik:Endpoint, ik:Transreptor"
    } else {
        "a ik:Endpoint"
    };
    let mut predicates: Vec<String> = vec![
        rdf_type.to_string(),
        format!("ik:id {}", lit(&description.id)),
    ];
    if !description.title.is_empty() {
        predicates.push(format!("ik:title {}", lit(&description.title)));
    }
    if !description.summary.is_empty() {
        predicates.push(format!("ik:summary {}", lit(&description.summary)));
    }
    if let Some(target) = &description.forward_target {
        predicates.push(format!("ik:forwardTarget {}", iri_term(target.as_str())));
    }
    if let Some(verb) = description.forward_verb {
        predicates.push(format!("ik:forwardVerb {}", lit(verb_name(verb))));
    }
    if !description.verbs.is_empty() {
        let verbs = description
            .verbs
            .iter()
            .map(|v| lit(verb_name(*v)))
            .collect::<Vec<_>>()
            .join(", ");
        predicates.push(format!("ik:verb {verbs}"));
    }
    if !description.outputs.is_empty() {
        let outputs = description
            .outputs
            .iter()
            .map(|o| lit(o))
            .collect::<Vec<_>>()
            .join(", ");
        predicates.push(format!("ik:output {outputs}"));
    }
    if !description.requires.is_empty() {
        let reqs = description
            .requires
            .iter()
            .map(|c| cap_term(c))
            .collect::<Vec<_>>()
            .join(", ");
        predicates.push(format!("ik:requires {reqs}"));
    }
    if description.existence_sensitive {
        predicates.push("ik:existenceSensitive true".to_string());
    }
    if let Some(classes) = description.failures.classes() {
        if !classes.is_empty() {
            let terms = classes
                .iter()
                .map(|c| failure_class_term(*c))
                .collect::<Vec<_>>()
                .join(", ");
            predicates.push(format!("ik:mayFail {terms}"));
        }
    }
    if let Some(t) = description.transreption() {
        if !t.from.is_empty() {
            let from = t.from.iter().map(|m| lit(m)).collect::<Vec<_>>().join(", ");
            predicates.push(format!("ik:transreptsFrom {from}"));
        }
        if !t.to.is_empty() {
            let to = t.to.iter().map(|m| lit(m)).collect::<Vec<_>>().join(", ");
            predicates.push(format!("ik:transreptsTo {to}"));
        }
        // Always emitted, `true` included: the graph states the declaration rather than
        // implying it by absence, so `?t ik:lossless false` finds every projection and a
        // consumer never has to know the default.
        predicates.push(format!("ik:lossless {}", t.lossless));
    }
    // Flat inputs: skolemized under the endpoint (stable IRIs — catalogs SPARQL and
    // diff cleanly; no blank nodes). The endpoint-level view; each action states its
    // own inputs again under its content-addressed contract node, below.
    let mut extra_nodes: Vec<String> = Vec::new();
    for input in &description.inputs {
        let node_iri = format!("{endpoint_iri}:input:{}", name_fragment(&input.name));
        predicates.push(format!("ik:input <{node_iri}>"));
        extra_nodes.push(format!(
            "<{node_iri}> {} .",
            input_predicates(&endpoint_iri, input)
        ));
        extra_nodes.extend(value_nodes(&endpoint_iri, input));
    }
    if let Some(arguments) = arguments_predicate(&endpoint_iri, &description.arguments) {
        predicates.push(arguments);
    }
    if let Some(from) = output_from_predicate(&endpoint_iri, description.output_from.as_ref()) {
        predicates.push(from);
    }
    for group in &description.groups {
        let (iri, statement) = group_node(&endpoint_iri, group);
        predicates.push(format!("ik:group <{iri}>"));
        extra_nodes.push(statement);
    }
    // The host's fixed grants (ledger #4163): authority the endpoint acts under that its
    // caller does not hold, one ik:Delegation node per door, skolemized under the endpoint
    // by the door's name. ik:replacesCallerCapability is always written, so the graph
    // states the rule rather than leaving a reader to know it.
    for delegation in &description.delegations {
        let node_iri = format!(
            "{endpoint_iri}:delegation:{}",
            name_fragment(&delegation.door)
        );
        predicates.push(format!("ik:actsUnder <{node_iri}>"));
        let mut preds = vec![
            "a ik:Delegation".to_string(),
            format!("ik:delegatedAt {}", iri_term(&delegation.door)),
            format!("ik:delegationPrefix {}", lit(&delegation.prefix)),
        ];
        for scope in &delegation.scopes {
            preds.push(format!("ik:scope {}", cap_term(scope)));
        }
        preds.push("ik:replacesCallerCapability true".to_string());
        extra_nodes.push(format!("<{node_iri}> {} .", preds.join(" ;\n    ")));
    }

    // The per-verb ACTION view — the unit of selection. One ik:Action node per
    // non-Meta verb, normalized from either authoring form (explicit ActionSpec
    // wins; flat fields synthesize the rest), so catalog consumers never know
    // which form authored an endpoint.
    //
    // The node is CONTENT-ADDRESSED (`ActionSpec::contract_iri`,
    // `urn:ikigai:contract:{id}:{verb}:b3:{hex}`), and so is everything hung off it:
    // its inputs live under its own IRI, never the endpoint's. An id is not unique in
    // a kernel — a mounted peer's copy, a second door — so a catalog holds every copy's
    // description at once; identical contracts then share one node and different ones
    // never merge (ledger #948). The endpoint node is the id's, shared by every copy,
    // and points at each contract by ik:action.
    for action in description.action_specs() {
        let verb = verb_name(action.verb);
        let action_iri = action.contract_iri(&description.id);
        predicates.push(format!("ik:action <{action_iri}>"));
        let mut preds: Vec<String> =
            vec!["a ik:Action".to_string(), format!("ik:verb {}", lit(verb))];
        if !action.summary.is_empty() {
            preds.push(format!("ik:summary {}", lit(&action.summary)));
        }
        for output in &action.outputs {
            preds.push(format!("ik:output {}", lit(output)));
        }
        for cap in &action.requires {
            preds.push(format!("ik:requires {}", cap_term(cap)));
        }
        for class in action.failures.classes().unwrap_or_default() {
            preds.push(format!("ik:mayFail {}", failure_class_term(*class)));
        }
        if action.verb == ikigai_core::Verb::Source && action.append_only {
            preds.push("ik:sourceAppendOnly true".to_string());
        }
        if action.existence_sensitive {
            preds.push("ik:existenceSensitive true".to_string());
        }
        // The author's opt-in to refusing undeclared arguments (ledger #5328), on the
        // content-addressed contract node: only when set.
        if action.refuses_undeclared {
            preds.push("ik:refusesUndeclared true".to_string());
        }
        // Resend safety (ledger #3381): unconditional, or under the key, which is one of
        // this contract's input nodes, or never. Nothing when undeclared: the verb's default.
        match &action.resend {
            None => {}
            Some(ikigai_core::Resend::Safe) => preds.push("ik:resendSafe true".to_string()),
            // Never safe (ledger #4063): a write, a Delete above all, that is not idempotent.
            Some(ikigai_core::Resend::Unsafe) => preds.push("ik:resendSafe false".to_string()),
            Some(ikigai_core::Resend::Key(key)) => preds.push(format!(
                "ik:resendKey <{action_iri}:input:{}>",
                name_fragment(key)
            )),
            Some(_) => {}
        }
        // How long a keyed resend is remembered (ledger #4056), as an xsd:duration in whole
        // seconds. Nothing when undeclared.
        if let Some(secs) = action.resend_window_secs {
            preds.push(format!(
                "ik:resendWindow \"PT{secs}S\"^^<http://www.w3.org/2001/XMLSchema#duration>"
            ));
        }
        // Monotone facts and coordination (ledger #4211): a node per declaration under the
        // contract IRI, the same pairs `urn:kernel:actions` says on the match row. Nothing when
        // undeclared.
        let (pairs, nodes) =
            ikigai_core::consistency::turtle(&action_iri, &action.monotone, &action.coordination);
        preds.extend(pairs);
        extra_nodes.extend(nodes);
        for input in &action.inputs {
            let name = name_fragment(&input.name);
            let node_iri = format!("{action_iri}:input:{name}");
            extra_nodes.push(format!(
                "<{node_iri}> {} .",
                input_predicates(&action_iri, input)
            ));
            extra_nodes.extend(value_nodes(&action_iri, input));
            preds.push(format!("ik:input <{node_iri}>"));
        }
        if let Some(arguments) = arguments_predicate(&action_iri, &action.arguments) {
            preds.push(arguments);
        }
        if let Some(from) = output_from_predicate(&action_iri, action.output_from.as_ref()) {
            preds.push(from);
        }
        for group in &action.groups {
            let (iri, statement) = group_node(&action_iri, group);
            preds.push(format!("ik:group <{iri}>"));
            extra_nodes.push(statement);
        }
        extra_nodes.push(format!("<{action_iri}> {} .", preds.join(" ;\n    ")));
    }

    let mut ttl = format!(
        "@prefix ik: <{NS}> .\n\n{subject} {} .\n",
        predicates.join(" ;\n    ")
    );
    for node in extra_nodes {
        ttl.push_str(&format!("\n{node}\n"));
    }
    ttl
}

/// Render a [`Description`] as a `text/turtle` [`Representation`].
pub fn describe_turtle(description: &Description) -> Representation {
    Representation::new(
        ReprType::new("text/turtle"),
        to_turtle(description).into_bytes(),
    )
}

/// A space binding [`VOCAB_IRI`] (`urn:ikigai:vocab`) to the [`VOCABULARY`] Turtle. Mount it
/// in a kernel's root so the vocabulary is `source`-able as a resource — and, via the http
/// arc, servable at the external `ns#` URL. (Cacheable; lists in the catalog as a plain
/// endpoint.)
///
/// Configuration-free (one door over a compiled-in constant), so it names itself
/// [`SPACE_ID`].
pub fn space() -> EndpointSpace {
    EndpointSpace::new()
        .bind(
        Exact::new(VOCAB_IRI),
        FnEndpoint::new("ikigai-vocab", |_inv: &Invocation<'_>| {
            Ok(Representation::new(
                ReprType::new("text/turtle").with_param("charset", "utf-8"),
                VOCABULARY.as_bytes().to_vec(),
            )
            .cacheable())
        })
        .with_description(
            Description::new("ikigai-vocab")
                .title("ikigai vocabulary")
                .summary(
                    "The ikigai self-description vocabulary (the ns# ontology): the endpoint and \
                     transreptor classes and their properties.",
                )
                .verb(Verb::Source)
                .verb(Verb::Meta)
                .output("text/turtle;charset=utf-8"),
        ),
    )
        // Last, after every door: since core 0.1.89 a later bind drops the name.
        .named(space_iri("vocab"))
}

/// Render a [`Description`] as human-readable plain text (for the CLI `describe`).
pub fn to_text(description: &Description) -> String {
    let mut s = format!("{} — {}\n", description.id, description.title);
    if !description.summary.is_empty() {
        s.push_str(&format!("{}\n", description.summary));
    }
    if !description.verbs.is_empty() {
        let verbs: Vec<&str> = description.verbs.iter().map(|v| verb_name(*v)).collect();
        s.push_str(&format!("verbs: {}\n", verbs.join(", ")));
    }
    if description
        .action_specs()
        .iter()
        .any(|a| a.verb == ikigai_core::Verb::Source && a.append_only)
    {
        s.push_str("source history: append-only\n");
    }
    for input in &description.inputs {
        let opt = if input.required { "" } else { " (optional)" };
        s.push_str(&format!(
            "  input {} [{}]{}: {}\n",
            input.name,
            source_name(input.source),
            opt,
            input.summary
        ));
    }
    for group in &description.groups {
        let pipe = group
            .pipe
            .as_deref()
            .map(|p| format!(" (a pipe fills {p})"))
            .unwrap_or_default();
        s.push_str(&format!(
            "  {} of: {}{pipe}\n",
            group.kind.word(),
            group.members.join(", ")
        ));
    }
    if !description.outputs.is_empty() {
        s.push_str(&format!("outputs: {}\n", description.outputs.join(", ")));
    }
    for delegation in &description.delegations {
        s.push_str(&format!(
            "acts under a host grant at {}: {}; each sub-request it issues under the grant \
             runs with these scopes instead of the caller's capability\n",
            delegation.door,
            delegation.scopes.join(", ")
        ));
    }
    if let Some(t) = description.transreption() {
        let lossy = if t.lossless { "" } else { " (lossy)" };
        s.push_str(&format!(
            "transrepts: {} → {}{lossy}\n",
            t.from.join(", "),
            t.to.join(", ")
        ));
    }
    s
}

/// A [`MetaRenderer`] projecting descriptions to `text/turtle` (the default) or
/// `text/plain`. Inject it into a kernel via `Kernel::with_meta_renderer`.
pub struct TurtleRenderer;

impl MetaRenderer for TurtleRenderer {
    fn render(&self, description: &Description, target: &ReprType) -> Result<Representation> {
        match target.media_type.as_str() {
            "text/turtle" | "*/*" | "" => Ok(describe_turtle(description)),
            "text/plain" => Ok(Representation::new(
                ReprType::new("text/plain").with_param("charset", "utf-8"),
                to_text(description).into_bytes(),
            )),
            // The JSON Meta face: the Description via its serde derive. A client
            // engine fetches this to learn an endpoint's declared arguments and
            // route `key=value` — over a socket as much as in-process — so every
            // server that mounts this renderer supports remote argument routing.
            "application/json" => serde_json::to_vec(description)
                .map(|bytes| Representation::new(ReprType::new("application/json"), bytes))
                .map_err(|e| Error::Endpoint(format!("describe as json: {e}"))),
            other => Err(Error::Endpoint(format!(
                "meta renderer does not support target `{other}`"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ikigai_core::{ArgSpec, Space};

    fn sample() -> Description {
        Description::new("to-upper")
            .title("Upper-case")
            .summary("Upper-cases its input.")
            .verb(Verb::Source)
            .verb(Verb::Meta)
            .input(ArgSpec::new("in").summary("the string"))
            .output("text/plain;charset=utf-8")
    }

    #[test]
    fn renders_the_json_meta_face() {
        use ikigai_core::{ArgSpec, Verb};
        let d = Description::new("wc")
            .verb(Verb::Source)
            .input(ArgSpec::new("count").one_of(["lines", "words"]));
        let repr = TurtleRenderer
            .render(&d, &ReprType::new("application/json"))
            .unwrap();
        assert_eq!(repr.repr_type.media_type, "application/json");
        // round-trips back into the same Description (what a client engine does)
        let back: Description = serde_json::from_slice(&repr.bytes).unwrap();
        assert_eq!(back.id, "wc");
        assert_eq!(back.inputs[0].name, "count");
        assert_eq!(back.inputs[0].one_of, vec!["lines", "words"]);
    }

    #[test]
    fn renders_expected_triples() {
        let ttl = to_turtle(&sample());
        assert!(ttl.starts_with("@prefix ik: <https://ikigai-rs.dev/ns#> ."));
        assert!(ttl.contains("a ik:Endpoint"));
        assert!(ttl.contains("ik:id \"to-upper\""));
        assert!(ttl.contains("ik:verb \"Source\", \"Meta\""));
        assert!(ttl.contains("ik:output \"text/plain;charset=utf-8\""));
        assert!(ttl.contains("ik:inputName \"in\""));
        assert!(ttl.contains("ik:source \"argument\""));
        assert!(ttl.contains("ik:required true"));
        assert!(ttl.trim_end().ends_with('.'));
    }

    #[test]
    fn a_multi_verb_endpoint_projects_per_verb_actions() {
        // The design's worked example: a calendar whose Source (read cap, read args)
        // and Sink (write cap, write args) are DIFFERENT actions.
        use ikigai_core::ActionSpec;
        let d = Description::new("personal-calendar")
            .action(
                ActionSpec::new(Verb::Source)
                    .requires("urn:cap:personal:calendar:read:detail")
                    .output("text/turtle")
                    .input(ArgSpec::new("calendar").optional()),
            )
            .action(
                ActionSpec::new(Verb::Sink)
                    .requires("urn:cap:personal:calendar:write")
                    .input(
                        ArgSpec::new("start")
                            .class("http://www.w3.org/2001/XMLSchema#dateTime")
                            .summary("event start"),
                    )
                    .input(ArgSpec::new("alert").optional()),
            );
        let ttl = to_turtle(&d);
        let specs = d.action_specs();
        let source = specs[0].contract_iri("personal-calendar");
        let sink = specs[1].contract_iri("personal-calendar");
        assert!(source.starts_with("urn:ikigai:contract:personal-calendar:source:b3:"));
        assert!(sink.starts_with("urn:ikigai:contract:personal-calendar:sink:b3:"));
        // content-addressed action nodes, typed and linked
        assert!(ttl.contains(&format!("ik:action <{source}>")), "{ttl}");
        assert!(ttl.contains(&format!("<{sink}> a ik:Action")), "{ttl}");
        // capability IRIs are resources, not literals
        assert!(
            ttl.contains("ik:requires <urn:cap:personal:calendar:write>"),
            "{ttl}"
        );
        assert!(
            !ttl.contains("\"urn:cap:"),
            "cap IRIs must not be literals: {ttl}"
        );
        // action-scoped skolemized inputs with datatype
        assert!(
            ttl.contains(&format!("<{sink}:input:start> ik:inputName \"start\"")),
            "{ttl}"
        );
        assert!(ttl.contains("ik:class <http://www.w3.org/2001/XMLSchema#dateTime>"));
        // the Sink action does not carry the Source's args or cap
        let sink = ttl
            .split(&format!("<{sink}> "))
            .nth(1)
            .unwrap()
            .split(" .")
            .next()
            .unwrap();
        assert!(
            !sink.contains("calendar:read"),
            "sink action carries only its own cap"
        );
    }

    #[test]
    fn a_single_verb_endpoint_synthesizes_its_action_from_flat_fields() {
        // The 93% case: flat authoring IS the action spec — one ik:Action node,
        // synthesized from the flat fields. Its inputs live under its own
        // content-addressed IRI, beside the endpoint-level view of the same inputs: a
        // contract node must carry its whole contract, or two copies of an id with
        // different inputs would merge at a shared input node (ledger #948).
        let d = Description::new("to-upper")
            .verb(Verb::Source)
            .input(ArgSpec::new("in").summary("the string"))
            .output("text/plain");
        let ttl = to_turtle(&d);
        let contract = d.action_specs()[0].contract_iri("to-upper");
        assert!(ttl.contains(&format!("<{contract}> a ik:Action")), "{ttl}");
        assert!(
            ttl.contains("ik:input <urn:ikigai:endpoint:to-upper:input:in>"),
            "{ttl}"
        );
        assert!(
            ttl.contains(&format!("ik:input <{contract}:input:in>")),
            "{ttl}"
        );
        // the input body is stated once per view: the endpoint's and the contract's
        assert_eq!(ttl.matches("ik:inputName \"in\"").count(), 2, "{ttl}");
        // Meta is never a selectable action
        assert!(!ttl.contains("action:meta"), "{ttl}");
    }

    #[test]
    fn enumerated_inputs_project_default_and_one_of() {
        let d = Description::new("diff").verb(Verb::Source).input(
            ArgSpec::new("mode")
                .one_of(["added", "removed"])
                .default_value("added"),
        );
        let ttl = to_turtle(&d);
        assert!(ttl.contains("ik:default \"added\""), "{ttl}");
        assert!(ttl.contains("ik:oneOf \"added\""), "{ttl}");
        assert!(ttl.contains("ik:oneOf \"removed\""), "{ttl}");
    }

    #[test]
    fn projects_typed_inputs_and_required_capabilities() {
        let d = Description::new("schedule")
            .verb(Verb::Source)
            .requires("cap:net")
            .input(ArgSpec::new("who").class("https://schema.org/Person"))
            .input(ArgSpec::new("content")); // untyped → no ik:class
        let ttl = to_turtle(&d);
        // Endpoint-level required capability scope.
        assert!(ttl.contains("ik:requires \"cap:net\""), "{ttl}");
        // The typed input carries its RDF class as an IRI (resource, not a literal).
        assert!(
            ttl.contains("ik:class <https://schema.org/Person>"),
            "{ttl}"
        );
        // The untyped input has no ik:class: one class per view of the typed input (the
        // endpoint's and its contract's).
        assert_eq!(ttl.matches("ik:class").count(), 2, "{ttl}");
        // No `requires` triple when none declared.
        assert!(!to_turtle(&sample()).contains("ik:requires"));
    }

    /// Existence sensitivity (ledger #2176): on the endpoint node for the flat form, on
    /// each action node it covers, never written when false, and parsed as Turtle.
    #[test]
    fn projects_existence_sensitivity_on_the_endpoint_and_its_actions() {
        let d = Description::new("governor-state")
            .verb(Verb::Source)
            .requires("urn:cap:throttle:state")
            .existence_sensitive()
            .action(ikigai_core::ActionSpec::new(Verb::Sink).requires("urn:cap:throttle:set"));
        let ttl = to_turtle(&d);
        // The endpoint node and the Source action, not the Sink action.
        assert_eq!(
            ttl.matches("ik:existenceSensitive true").count(),
            2,
            "{ttl}"
        );
        let source = d.action_specs()[0].contract_iri(&d.id);
        let node = ttl
            .split("\n\n")
            .find(|block| block.starts_with(&format!("<{source}>")))
            .expect("the source contract node");
        assert!(node.contains("ik:existenceSensitive true"), "{node}");
        let triples: Vec<_> = oxttl::TurtleParser::new()
            .for_reader(ttl.as_bytes())
            .map(|t| t.expect("parses"))
            .collect();
        assert_eq!(
            triples
                .iter()
                .filter(|t| t.predicate.as_str() == format!("{NS}existenceSensitive"))
                .count(),
            2
        );
        assert!(!to_turtle(&sample()).contains("existenceSensitive"));
    }

    /// Resend safety (ledger #3381): `ik:resendSafe true` on an unconditionally safe
    /// action's node, `ik:resendKey` naming the key's input node of the SAME contract on a
    /// keyed one, nothing on an action that declares neither (not safe), and parsed as Turtle.
    #[test]
    fn projects_resend_safety_on_the_action_nodes() {
        use ikigai_core::{ActionSpec, ArgSpec};
        let d = Description::new("ledger")
            .action(
                ActionSpec::new(Verb::Sink)
                    .input(ArgSpec::new("content"))
                    .input(ArgSpec::new("key").optional())
                    .resend_safe_with_key("key"),
            )
            .action(ActionSpec::new(Verb::Delete).resend_safe())
            .action(ActionSpec::new(Verb::Source));
        let ttl = to_turtle(&d);
        let node = |verb: Verb| {
            let iri = d
                .action_specs()
                .into_iter()
                .find(|a| a.verb == verb)
                .unwrap()
                .contract_iri(&d.id);
            let block = ttl
                .split("\n\n")
                .find(|block| block.starts_with(&format!("<{iri}> a ik:Action")))
                .expect("the contract node")
                .to_string();
            (iri, block)
        };
        let (sink, sink_node) = node(Verb::Sink);
        assert!(
            sink_node.contains(&format!("ik:resendKey <{sink}:input:key>")),
            "{sink_node}"
        );
        assert!(ttl.contains(&format!("<{sink}:input:key>")), "{ttl}");
        assert!(node(Verb::Delete).1.contains("ik:resendSafe true"));
        let (_, source_node) = node(Verb::Source);
        assert!(!source_node.contains("ik:resend"), "{source_node}");
        let triples: Vec<_> = oxttl::TurtleParser::new()
            .for_reader(ttl.as_bytes())
            .map(|t| t.expect("parses"))
            .collect();
        let count = |p: &str| {
            triples
                .iter()
                .filter(|t| t.predicate.as_str() == format!("{NS}{p}"))
                .count()
        };
        assert_eq!((count("resendSafe"), count("resendKey")), (1, 1));
        assert!(!to_turtle(&sample()).contains("ik:resend"));
    }

    /// Ledger #4063: a Delete that is not idempotent says `ik:resendSafe false` on its
    /// action node, a boolean literal that parses.
    #[test]
    fn projects_an_unsafe_delete_as_resend_safe_false() {
        use ikigai_core::ActionSpec;
        let d = Description::new("space")
            .verb(Verb::Source)
            .action(ActionSpec::new(Verb::Delete).resend_unsafe());
        let ttl = to_turtle(&d);
        let take = d
            .action_specs()
            .into_iter()
            .find(|a| a.verb == Verb::Delete)
            .unwrap()
            .contract_iri(&d.id);
        let triples: Vec<_> = oxttl::TurtleParser::new()
            .for_reader(ttl.as_bytes())
            .map(|t| t.expect("parses"))
            .collect();
        let said: Vec<String> = triples
            .iter()
            .filter(|t| t.predicate.as_str() == format!("{NS}resendSafe"))
            .map(|t| format!("{} {}", t.subject, t.object))
            .collect();
        assert_eq!(
            said,
            [format!(
                "<{take}> \"false\"^^<http://www.w3.org/2001/XMLSchema#boolean>"
            )]
        );
    }

    /// Ledger #4056: a declared resend window says `ik:resendWindow` on the keyed action's
    /// node, an `xsd:duration` in whole seconds, and nothing when undeclared.
    #[test]
    fn projects_the_resend_window_on_the_keyed_action_node() {
        use ikigai_core::{ActionSpec, ArgSpec};
        let d = Description::new("ledger").action(
            ActionSpec::new(Verb::Sink)
                .input(ArgSpec::new("idempotency-key").optional())
                .resend_safe_with_key("idempotency-key")
                .resend_window(std::time::Duration::from_secs(86_400)),
        );
        assert!(d.validate().is_ok());
        let ttl = to_turtle(&d);
        let triples: Vec<_> = oxttl::TurtleParser::new()
            .for_reader(ttl.as_bytes())
            .map(|t| t.expect("parses"))
            .collect();
        let window: Vec<_> = triples
            .iter()
            .filter(|t| t.predicate.as_str() == format!("{NS}resendWindow"))
            .collect();
        assert_eq!(window.len(), 1, "{ttl}");
        assert_eq!(
            window[0].object.to_string(),
            "\"PT86400S\"^^<http://www.w3.org/2001/XMLSchema#duration>"
        );
        assert!(!to_turtle(&sample()).contains("resendWindow"));
    }

    /// Ledger #2512: an input a named request fixes says `ik:fixed "…"` on the endpoint's
    /// and the contract's input node, a plain string literal, is absent otherwise, and comes
    /// back from the JSON Meta face as it went in.
    #[test]
    fn projects_a_fixed_input_on_the_input_nodes_and_round_trips_the_json() {
        let d = Description::new("count")
            .verb(Verb::Source)
            .input(ArgSpec::new("graph").fixed_to("urn:example:graph"))
            .input(ArgSpec::new("query").fixed_to("<urn:example:count.rq>"))
            .input(ArgSpec::new("limit").optional());
        let ttl = to_turtle(&d);
        assert_eq!(
            ttl.matches("ik:fixed \"urn:example:graph\"").count(),
            2,
            "{ttl}"
        );
        assert_eq!(ttl.matches("ik:fixed ").count(), 4, "{ttl}");
        let fixed = oxttl::TurtleParser::new()
            .for_reader(ttl.as_bytes())
            .map(|t| t.expect("parses"))
            .filter(|t| t.predicate.as_str() == format!("{NS}fixed"))
            .count();
        assert_eq!(fixed, 4);
        assert!(!to_turtle(&sample()).contains("ik:fixed"));
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["inputs"][0]["fixed"], "urn:example:graph");
        assert!(json["inputs"][2].get("fixed").is_none());
        assert_eq!(serde_json::from_value::<Description>(json).unwrap(), d);
    }

    /// Ledger #4814: an input that adds a scope when given says `ik:requires` on its own node,
    /// the property the action node uses, and round-trips through the JSON face. An input that
    /// declares none renders exactly as before.
    #[test]
    fn projects_an_inputs_requires_on_its_node_and_round_trips_the_json() {
        let description = Description::new("email-send").action(
            ikigai_core::ActionSpec::new(Verb::Sink)
                .requires("urn:cap:email:send")
                .input(ArgSpec::new("to"))
                .input(
                    ArgSpec::new("attach")
                        .optional()
                        .requires("urn:cap:email:attach"),
                ),
        );
        let ttl = to_turtle(&description);
        let node = ttl
            .split("\n\n")
            .find(|block| block.starts_with("<") && block.contains(":input:attach> ik:inputName"))
            .unwrap_or_else(|| panic!("no attach node in\n{ttl}"));
        assert!(
            node.contains("ik:requires <urn:cap:email:attach>"),
            "{node}"
        );
        assert_eq!(
            ttl.matches("ik:requires <urn:cap:email:attach>").count(),
            1,
            "{ttl}"
        );
        assert_eq!(
            ttl.matches("ik:requires <urn:cap:email:send>").count(),
            1,
            "{ttl}"
        );
        assert!(!to_turtle(&sample()).contains("ik:requires"));
        let json = serde_json::to_value(&description).unwrap();
        let back: Description = serde_json::from_value(json).unwrap();
        assert_eq!(back, description);
    }

    /// Ledger #2402: an input read as a body says `ik:readsBody true` on the endpoint's and
    /// the contract's input node, is absent otherwise, parses as an `xsd:boolean`, and comes
    /// back from the JSON Meta face as it went in.
    #[test]
    fn projects_reads_body_on_the_input_nodes_and_round_trips_the_json() {
        let d = Description::new("head")
            .verb(Verb::Source)
            .input(ArgSpec::new("content").reads_body())
            .input(ArgSpec::new("lines").optional());
        let ttl = to_turtle(&d);
        // One per view of the input (the endpoint's and its contract's), never for `lines`.
        assert_eq!(ttl.matches("ik:readsBody true").count(), 2, "{ttl}");
        let source = d.action_specs()[0].contract_iri(&d.id);
        let reader = format!("<{source}:input:content>");
        let node = ttl
            .split("\n\n")
            .find(|block| block.starts_with(&reader))
            .expect("the contract's content input node");
        assert!(node.contains("ik:readsBody true"), "{node}");
        let triples: Vec<_> = oxttl::TurtleParser::new()
            .for_reader(ttl.as_bytes())
            .map(|t| t.expect("parses"))
            .collect();
        let flagged: Vec<_> = triples
            .iter()
            .filter(|t| t.predicate.as_str() == format!("{NS}readsBody"))
            .collect();
        assert_eq!(flagged.len(), 2);
        for t in flagged {
            match &t.object {
                oxrdf::Term::Literal(l) => {
                    assert_eq!(l.value(), "true");
                    assert_eq!(
                        l.datatype().as_str(),
                        "http://www.w3.org/2001/XMLSchema#boolean"
                    );
                }
                other => panic!("ik:readsBody is a literal, got {other}"),
            }
        }
        assert!(!to_turtle(&sample()).contains("readsBody"));
        // The JSON Meta face carries it, and reads it back.
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["inputs"][0]["reads_body"], true);
        assert!(json["inputs"][1].get("reads_body").is_none());
        let back: Description = serde_json::from_value(json).unwrap();
        assert!(back.inputs[0].reads_body && !back.inputs[1].reads_body);
        assert_eq!(back.action_specs(), d.action_specs());
    }

    /// Ledger #1546: stated failure classes are `ik:mayFail` triples on the contract node
    /// (and on the endpoint node for the flat form), naming the vocabulary's individuals;
    /// an unstated declaration emits nothing, and "only the implied ones" (an empty list)
    /// emits nothing either, though its contract IRI differs.
    #[test]
    fn projects_declared_failure_classes() {
        use ikigai_core::{ActionSpec, FailureClass, Failures};
        let flat = Description::new("fetch")
            .verb(Verb::Source)
            .fails(FailureClass::RetryAfter)
            .fails(FailureClass::Transient);
        let ttl = to_turtle(&flat);
        let contract = flat.action_specs()[0].contract_iri("fetch");
        let triples: Vec<(String, String, String)> = oxttl::TurtleParser::new()
            .for_reader(ttl.as_bytes())
            .map(|t| {
                let t = t.expect("parses");
                (
                    t.subject.to_string(),
                    t.predicate.to_string(),
                    t.object.to_string(),
                )
            })
            .collect();
        let may_fail = |subject: &str| -> Vec<String> {
            triples
                .iter()
                .filter(|(s, p, _)| s == subject && p == "<https://ikigai-rs.dev/ns#mayFail>")
                .map(|(_, _, o)| o.clone())
                .collect()
        };
        let expected = [
            "<https://ikigai-rs.dev/ns#RetryAfterFailure>".to_string(),
            "<https://ikigai-rs.dev/ns#TransientFailure>".to_string(),
        ];
        assert_eq!(may_fail(&format!("<{contract}>")), expected, "{ttl}");
        assert_eq!(may_fail("<urn:ikigai:endpoint:fetch>"), expected, "{ttl}");

        // Per verb: the explicit action carries its own, the endpoint node none.
        let explicit = Description::new("cal")
            .action(ActionSpec::new(Verb::Sink).fails(FailureClass::Refused))
            .action(ActionSpec::new(Verb::Source));
        let ttl = to_turtle(&explicit);
        assert_eq!(ttl.matches("ik:mayFail").count(), 1, "{ttl}");
        assert!(ttl.contains("ik:mayFail ik:RefusedFailure"), "{ttl}");

        // Unstated, and stated-empty, emit no triple.
        assert!(!to_turtle(&sample()).contains("ik:mayFail"));
        let mut empty = Description::new("fetch").verb(Verb::Source);
        empty.failures = Failures::Only(vec![]);
        assert!(!to_turtle(&empty).contains("ik:mayFail"));
    }

    /// Every failure class core knows has its individual in the vocabulary, typed
    /// ik:FailureClass, so `failure_class_iri` never names a term the vocabulary lacks.
    #[test]
    fn every_failure_class_is_a_vocabulary_individual() {
        for class in ikigai_core::FailureClass::ALL {
            let local = failure_class_local(class);
            let declaration = format!("ik:{local} a ik:FailureClass , owl:NamedIndividual ;");
            assert!(VOCABULARY.contains(&declaration), "{class}: {declaration}");
            let label = format!("rdfs:label \"{}\"", class.word());
            let at = VOCABULARY.find(&declaration).unwrap();
            assert!(
                VOCABULARY[at..].lines().nth(1).unwrap().contains(&label),
                "{class}: labeled with its word"
            );
        }
    }

    /// Ledger #15: a group and a dependency are triples on the contract, skolemized under
    /// it, naming the sibling input nodes; and the document parses.
    #[test]
    fn renders_input_groups_and_dependencies() {
        use ikigai_core::{ActionSpec, InputGroup};
        let d = Description::new("cut").verb(Verb::Meta).action(
            ActionSpec::new(Verb::Sink)
                .input(ArgSpec::new("thread").optional())
                .input(ArgSpec::new("content").optional().needs(["thread"]))
                .group(InputGroup::exactly_one(["thread", "content"]).pipe("content")),
        );
        let ttl = to_turtle(&d);
        let contract = d.action_specs()[0].contract_iri("cut");
        let group = format!("<{contract}:group:exactly-one:content,thread>");
        assert!(ttl.contains(&format!("ik:group {group}")), "{ttl}");
        assert!(ttl.contains(&format!("{group} a ik:InputGroup")), "{ttl}");
        assert!(ttl.contains("ik:groupKind \"exactly-one\""), "{ttl}");
        assert!(
            ttl.contains(&format!("ik:member <{contract}:input:thread>")),
            "{ttl}"
        );
        assert!(
            ttl.contains(&format!("ik:pipe <{contract}:input:content>")),
            "{ttl}"
        );
        assert!(
            ttl.contains(&format!("ik:needs <{contract}:input:thread>")),
            "{ttl}"
        );
        assert!(parse_count(&ttl) > 0);
        let listed = to_turtle(
            &Description::new("q")
                .verb(Verb::Source)
                .input(ArgSpec::new("graph").list(ikigai_core::ListSeparator::CommaOrWhitespace)),
        );
        assert!(
            listed.contains("ik:listSeparator \"comma-or-whitespace\""),
            "{listed}"
        );
        // Value notes and argument sets (ledger #708, #607, #358).
        let noted = Description::new("finding")
            .verb(Verb::Sink)
            .input(
                ArgSpec::new("decision")
                    .one_of(["publish", "retract"])
                    .value(
                        "retract",
                        ikigai_core::ValueNote::new()
                            .summary("withdraw")
                            .tag("revision")
                            .needs(["revises"]),
                    ),
            )
            .input(ArgSpec::new("revises").optional())
            .open_arguments("anything else");
        let ttl = to_turtle(&noted);
        let contract = noted.action_specs()[0].contract_iri("finding");
        let node = format!("<{contract}:input:decision:value:retract>");
        assert!(ttl.contains(&format!("ik:valueNote {node}")), "{ttl}");
        assert!(
            ttl.contains(&format!(
                "{node} a <http://www.w3.org/2004/02/skos/core#Concept>"
            )),
            "{ttl}"
        );
        assert!(ttl.contains("core#notation> \"retract\""), "{ttl}");
        assert!(ttl.contains("core#definition> \"withdraw\""), "{ttl}");
        assert!(ttl.contains("ik:tag \"revision\""), "{ttl}");
        assert!(
            ttl.contains(&format!("ik:needs <{contract}:input:revises>")),
            "{ttl}"
        );
        assert!(ttl.contains("ik:openArguments \"anything else\""), "{ttl}");
        assert!(parse_count(&ttl) > 0);
        let enveloped = to_turtle(
            &Description::new("intake")
                .verb(Verb::Sink)
                .input(ArgSpec::new("content"))
                .envelope("content"),
        );
        assert!(
            enveloped.contains("ik:envelope <urn:ikigai:endpoint:intake:input:content>"),
            "{enveloped}"
        );
        // An empty enumeration, examples and an output's source (ledger #41, #357, #45).
        let none: Vec<String> = Vec::new();
        let passthrough = Description::new("fetch")
            .verb(Verb::Source)
            .input(ArgSpec::new("provider").optional().one_of(none))
            .input(ArgSpec::new("color").optional().example("#336699"))
            .output_from(ikigai_core::OutputFrom::Origin);
        let ttl = to_turtle(&passthrough);
        assert!(ttl.contains("ik:enumerated true"), "{ttl}");
        assert!(ttl.contains("ik:example \"#336699\""), "{ttl}");
        assert!(ttl.contains("ik:outputFrom ik:Origin"), "{ttl}");
        assert!(parse_count(&ttl) > 0);
        let by_input = to_turtle(
            &Description::new("compose")
                .verb(Verb::Source)
                .input(ArgSpec::new("src"))
                .output_from(ikigai_core::OutputFrom::Input("src".to_string())),
        );
        assert!(
            by_input.contains("ik:outputFrom <urn:ikigai:endpoint:compose:input:src>"),
            "{by_input}"
        );
        // A member name with a comma cannot run two lists together.
        let odd = InputGroup::exactly_one(["a,b", "c"]).node_segment();
        assert_ne!(odd, InputGroup::exactly_one(["a", "b,c"]).node_segment());
    }

    #[test]
    fn renders_binding_inputs() {
        let d = Description::new("echo").verb(Verb::Source).input(
            ArgSpec::new("message")
                .summary("captured from the path")
                .binding(),
        );
        let ttl = to_turtle(&d);
        assert!(ttl.contains("ik:inputName \"message\""));
        assert!(ttl.contains("ik:source \"binding\""));
        let text = to_text(&d);
        assert!(text.contains("input message [binding]"));
    }

    #[test]
    fn escapes_literals() {
        let d = Description::new("x").title("a \"quote\" and \\ slash");
        let ttl = to_turtle(&d);
        assert!(ttl.contains(r#"ik:title "a \"quote\" and \\ slash""#));
    }

    #[test]
    fn describe_turtle_is_text_turtle() {
        let rep = describe_turtle(&sample());
        assert_eq!(rep.repr_type.media_type, "text/turtle");
    }

    /// A description exercising every IRI position at once: the id, an input name, a
    /// declared class, and a capability scope.
    fn every_iri_position(id: &str, input: &str, class: &str, cap: &str) -> Description {
        Description::new(id)
            .verb(Verb::Source)
            .input(ArgSpec::new(input).class(class))
            .requires(cap)
    }

    #[test]
    fn escaping_the_iri_positions_changes_no_real_endpoint() {
        // The claim the guard rail rests on, asserted rather than assumed: for every id
        // shape actually in the ecosystem — kebab, lowerCamel, and the 27 full-IRI ids —
        // the emitted Turtle is byte-for-byte what raw interpolation produced.
        for id in [
            "camel-case",
            "toUpper",
            "urn:cms:graph",
            "urn:meeting:zoom:schedule",
            "urn:secret",
        ] {
            let ttl = to_turtle(&every_iri_position(
                id,
                "path",
                "http://www.w3.org/2001/XMLSchema#string",
                "urn:cap:fs:read",
            ));
            assert!(
                ttl.contains(&format!("<urn:ikigai:endpoint:{id}> a ik:Endpoint")),
                "{ttl}"
            );
            assert!(
                ttl.contains(&format!("<urn:ikigai:endpoint:{id}:input:path>")),
                "{ttl}"
            );
            assert!(
                ttl.contains(&format!("<urn:ikigai:contract:{id}:source:b3:")),
                "{ttl}"
            );
            assert!(
                ttl.contains("ik:class <http://www.w3.org/2001/XMLSchema#string>"),
                "{ttl}"
            );
            assert!(ttl.contains("ik:requires <urn:cap:fs:read>"), "{ttl}");
            assert!(
                !ttl.contains('%'),
                "something was encoded that need not be: {ttl}"
            );
        }
    }

    #[test]
    fn a_hostile_identifier_cannot_inject_triples() {
        // `Description::new` validates nothing, so this is constructible today. Before the
        // IRI positions were escaped, the `>` closed the subject IRI and everything after
        // it parsed as Turtle — arbitrary triples in every Meta response.
        let ttl = to_turtle(&every_iri_position(
            "evil> ; a <urn:x> . <urn:y",
            "a b",
            "http://ok> . <urn:z> a <urn:w",
            "urn:cap:x> . <urn:everything",
        ));
        // It still parses (the bound encodes; it does not truncate or emit garbage) …
        let triples: Vec<_> = oxttl::TurtleParser::new()
            .for_reader(ttl.as_bytes())
            .map(|t| t.expect("hostile ids must still emit parseable Turtle"))
            .collect();
        // … and none of the injected subjects made it into the graph.
        for t in &triples {
            let s = t.subject.to_string();
            assert!(
                s.starts_with("<urn:ikigai:endpoint:evil%3E")
                    || s.starts_with("<urn:ikigai:contract:evil%3E"),
                "injected subject {s}"
            );
            let o = t.object.to_string();
            assert!(
                !matches!(
                    o.as_str(),
                    "<urn:x>" | "<urn:z>" | "<urn:w>" | "<urn:everything>"
                ),
                "injected object {o}"
            );
        }
        // A urn: scope survives encoding as a real IRI …
        assert!(
            ttl.contains("ik:requires <urn:cap:x%3E%20.%20%3Curn:everything>"),
            "{ttl}"
        );
        // … while the mangled http:// class does not (its authority gains a non-numeric
        // "port"), so it degrades to a literal rather than breaking the document.
        assert!(
            ttl.contains(r#"ik:class "http://ok> . <urn:z> a <urn:w""#),
            "{ttl}"
        );
        // The literal face is unaffected: `ik:id` still carries the id verbatim, because
        // literal escaping was never the hole.
        assert!(
            ttl.contains(r#"ik:id "evil> ; a <urn:x> . <urn:y""#),
            "{ttl}"
        );
    }

    #[test]
    fn validate_rejects_what_the_emitter_has_to_encode() {
        // What the opt-in predicate refuses, the emitter encodes: a description refused for
        // an IRIREF character still emits Turtle, with that character encoded. (The converse
        // no longer holds: a validating name may hold `[` or `]`, which a name encodes.)
        let ok = every_iri_position(
            "tag-suggest",
            "book",
            "https://schema.org/Person",
            "urn:cap:llm",
        );
        ok.validate().expect("a real endpoint validates");
        assert!(!to_turtle(&ok).contains('%'));

        for bad in [
            every_iri_position("ev>il", "book", "https://schema.org/Person", "urn:cap:llm"),
            every_iri_position("ok", "bo ok", "https://schema.org/Person", "urn:cap:llm"),
            every_iri_position("ok", "book", "https://schema.org/Pe rson", "urn:cap:llm"),
            every_iri_position("ok", "book", "https://schema.org/Person", "urn:cap:l>lm"),
        ] {
            bad.validate().expect_err("must be refused");
            assert!(to_turtle(&bad).contains('%'), "emitter did not encode it");
        }
    }

    /// Parse Turtle and return the triple count, panicking on any syntax error.
    fn parse_count(ttl: &str) -> usize {
        let mut count = 0;
        for triple in oxttl::TurtleParser::new().for_reader(ttl.as_bytes()) {
            triple.expect("valid turtle");
            count += 1;
        }
        count
    }

    #[test]
    fn renders_a_transreptor() {
        let d = Description::new("rdf-transrept")
            .verb(Verb::Source)
            .transreptor(
                ["text/turtle", "application/rdf+xml"],
                ["text/turtle", "text/html"],
            );
        let ttl = to_turtle(&d);
        assert!(ttl.contains("a ik:Endpoint, ik:Transreptor"), "{ttl}");
        assert!(
            ttl.contains("ik:transreptsFrom \"text/turtle\", \"application/rdf+xml\""),
            "{ttl}"
        );
        assert!(
            ttl.contains("ik:transreptsTo \"text/turtle\", \"text/html\""),
            "{ttl}"
        );
        // The declaration is stated, not implied: a transreptor that says nothing
        // claims the definition, and the graph says so.
        assert!(ttl.contains("ik:lossless true"), "{ttl}");
        assert!(parse_count(&ttl) > 0, "emitted transreptor turtle parses");
        // A plain endpoint stays just ik:Endpoint, and carries no ik:lossless.
        let plain = to_turtle(&sample());
        assert!(
            plain.contains("a ik:Endpoint") && !plain.contains("ik:Transreptor"),
            "{plain}"
        );
        assert!(!plain.contains("ik:lossless"), "{plain}");
    }

    #[test]
    fn renders_a_projection_as_a_lossy_transreptor() {
        // A projection is still an ik:Transreptor — the class is the shape of the
        // edge, and selection still walks it under consent — with `ik:lossless false`.
        let d = Description::new("summarize")
            .verb(Verb::Source)
            .transreptor(["text/turtle"], ["text/x-summary"])
            .lossy();
        let ttl = to_turtle(&d);
        assert!(ttl.contains("a ik:Endpoint, ik:Transreptor"), "{ttl}");
        assert!(ttl.contains("ik:lossless false"), "{ttl}");
        assert!(parse_count(&ttl) > 0, "emitted projection turtle parses");
        // Every face carries it: the text face marks the edge, the JSON face is the
        // contract a client engine reads, and it round-trips.
        assert!(
            to_text(&d).contains("→ text/x-summary (lossy)"),
            "{}",
            to_text(&d)
        );
        let repr = TurtleRenderer
            .render(&d, &ReprType::new("application/json"))
            .unwrap();
        let json = String::from_utf8(repr.bytes.clone()).unwrap();
        assert!(json.contains("\"lossless\":false"), "{json}");
        let back: Description = serde_json::from_slice(&repr.bytes).unwrap();
        assert!(!back.transreption().unwrap().is_lossless());
        assert!(!to_text(&Description::new("rdf").transreptor(["a/b"], ["c/d"])).contains("lossy"));
    }

    #[test]
    fn bundled_vocabulary_is_valid_turtle_with_the_subclass_axiom() {
        assert!(parse_count(VOCABULARY) > 0, "vocabulary.ttl parses");
        assert!(VOCABULARY.contains("ik:Transreptor"));
        assert!(VOCABULARY.contains("rdfs:subClassOf ik:Endpoint"));
        assert!(VOCABULARY.contains("ik:transreptsFrom") && VOCABULARY.contains("ik:transreptsTo"));
    }

    #[test]
    fn vocab_space_binds_the_vocab_iri() {
        let entries = space().entries().expect("space enumerates");
        assert!(
            entries.iter().any(|e| e.pattern == VOCAB_IRI),
            "{entries:?}"
        );
    }

    #[test]
    fn bundled_context_is_valid_jsonld_covering_the_whole_vocab() {
        let v: serde_json::Value = serde_json::from_str(CONTEXT).expect("CONTEXT is valid JSON");
        let ctx = &v["@context"];
        assert_eq!(ctx["ik"], NS);
        // classes map to their ik: term
        assert_eq!(ctx["Route"], "ik:Route");
        assert_eq!(ctx["Endpoint"], "ik:Endpoint");
        // datatype coercions
        assert_eq!(ctx["order"]["@type"], "xsd:integer");
        assert_eq!(ctx["corsCredentials"]["@type"], "xsd:boolean");
        // IRI-valued property coerced to @id (so a string value is an IRI ref)
        assert_eq!(ctx["cors"]["@type"], "@id");
        assert_eq!(ctx["shape"]["@type"], "@id");
        // … including the ones that used to be special-cased in the generator, now
        // carried by a declared rdfs:range: a range change is a context change.
        for iri_valued in ["requires", "input", "endpoint", "class", "resolves", "ref"] {
            assert_eq!(ctx[iri_valued]["@type"], "@id", "{iri_valued}");
        }
        // a literal-valued term stays plain
        assert_eq!(ctx["value"], "ik:value");
        assert_eq!(ctx["binds"], "ik:binds");
        // plain string term
        assert_eq!(ctx["match"], "ik:match");
        // whole-vocab, not just routes — an unrelated term is present
        assert_eq!(ctx["verb"], "ik:verb");
    }

    // Drift guard: the JSON-LD context must map exactly the vocabulary's terms — no
    // more, no fewer. Fails if a term was added/removed in vocabulary.ttl without
    // regenerating context.jsonld (`python3 crates/ikigai-vocab/context.gen.py`).
    #[test]
    fn context_covers_every_vocabulary_term() {
        let vocab_terms: std::collections::BTreeSet<String> = VOCABULARY
            .lines()
            .filter_map(|l| {
                let rest = l.trim_start().strip_prefix("ik:")?;
                let (name, tail) = rest.split_once(' ')?;
                (tail.starts_with("a rdf:Property") || tail.starts_with("a rdfs:Class"))
                    .then(|| name.to_string())
            })
            .collect();

        let ctx: serde_json::Value = serde_json::from_str(CONTEXT).unwrap();
        let context_terms: std::collections::BTreeSet<String> = ctx["@context"]
            .as_object()
            .unwrap()
            .keys()
            .filter(|k| *k != "ik" && *k != "xsd")
            .cloned()
            .collect();

        assert_eq!(
            vocab_terms, context_terms,
            "context.jsonld is out of sync with vocabulary.ttl — regenerate it: \
             `python3 crates/ikigai-vocab/context.gen.py`"
        );
    }

    // The name-set test above cannot see a changed COERCION (a term that moved from a
    // string to an @id when its rdfs:range was declared). `--check` regenerates to a
    // string and compares bytes, so this is the test that keeps a range edit honest.
    #[test]
    fn context_generator_sees_no_drift() {
        let out = std::process::Command::new("python3")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/context.gen.py"))
            .arg("--check")
            .output()
            .expect("python3 runs the generator");
        assert!(
            out.status.success(),
            "context.jsonld is stale — regenerate it: `python3 crates/ikigai-vocab/context.gen.py`\n\
             stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // The deployed /ns is a copy of VOCABULARY; owl:versionInfo is how one deploy is told
    // apart from the last. It is the crate version, and the release bump must move it.
    #[test]
    fn ontology_version_is_the_crate_version() {
        let declared = VOCABULARY
            .lines()
            .find_map(|l| l.trim().strip_prefix("owl:versionInfo \""))
            .and_then(|rest| rest.split('"').next())
            .expect("the ontology header declares owl:versionInfo");
        assert_eq!(
            declared,
            env!("CARGO_PKG_VERSION"),
            "vocabulary.ttl's owl:versionInfo must be bumped with the crate version"
        );
    }

    // The endpoint-contract properties are emitted on ik:Action and input nodes too; a
    // `rdfs:domain ik:Endpoint` on them made every action an endpoint under RDFS
    // entailment. Keep them domain-free.
    #[test]
    fn shared_contract_properties_declare_no_domain() {
        for term in ["summary", "verb", "output", "input", "requires", "order"] {
            let block = VOCABULARY
                .split("\n\n")
                .find(|b| {
                    b.trim_start()
                        .starts_with(&format!("ik:{term} a rdf:Property"))
                })
                .unwrap_or_else(|| panic!("ik:{term} is declared"));
            assert!(
                !block.contains("rdfs:domain"),
                "ik:{term} is shared across node kinds and must not declare a domain:\n{block}"
            );
        }
    }

    // Every term carries a label and a comment (the /ns page and the catalog UI read
    // them); ik:missingOptional once shipped without a label.
    #[test]
    fn every_term_has_a_label_and_a_comment() {
        for block in VOCABULARY.split("\n\n") {
            let head = block.trim_start();
            if !(head.starts_with("ik:")
                && (head.contains(" a rdf:Property") || head.contains(" a rdfs:Class")))
            {
                continue;
            }
            let name = head.split_whitespace().next().unwrap();
            assert!(block.contains("rdfs:label"), "{name} has no rdfs:label");
            assert!(block.contains("rdfs:comment"), "{name} has no rdfs:comment");
        }
    }

    /// The six terms the conformance wave found: every `ik:` name a shipped module
    /// SERVES in its Turtle face that this vocabulary did not define. Each was pinned
    /// as an exact finding in its own module's conformance test, so this list is the
    /// other half of three pins in three repos — `ikigai-llm`'s
    /// `batch_at_is_the_one_term_the_vocabulary_lacks`, `ikigai-meeting`'s `conforms`,
    /// and `ikigai-browse`'s `the_review_graph_uses_four_terms_the_vocabulary_owes_it`
    /// (whose `browse-review` opt-out exists ONLY because of the four).
    ///
    /// Those pins go red on the first CI run that resolves the version carrying these,
    /// by design: red there means the term arrived. Asserted here so the day someone
    /// deletes one from `vocabulary.ttl`, this crate says which face it breaks rather
    /// than three other repos discovering it separately.
    #[test]
    fn the_terms_three_modules_serve_are_defined() {
        // Asserted the way `ikigai_conformance::rdf::is_defined` asks it — over PARSED
        // subjects under the namespace, not a substring of the file. A term declared in
        // syntax the parser does not accept as a subject reads as present to `contains`
        // and as missing to every module's VOCABULARY check.
        let subjects: std::collections::BTreeSet<String> = oxttl::TurtleParser::new()
            .for_reader(VOCABULARY.as_bytes())
            .map(|t| t.expect("valid turtle").subject.to_string())
            .collect();
        for (term, served_by) in [
            (
                "batchAt",
                "ikigai-llm, on an ik:LlmBackend in urn:llm:models",
            ),
            (
                "passcode",
                "ikigai-meeting, on the ical:Vevent of urn:meeting:zoom:*",
            ),
            ("Review", "ikigai-browse, the review pass's archive entry"),
            (
                "orphanedItems",
                "ikigai-browse, unanchorable findings of a pass",
            ),
            (
                "reviewedBytes",
                "ikigai-browse, prompt-truncation accounting",
            ),
            ("totalBytes", "ikigai-browse, prompt-truncation accounting"),
        ] {
            assert!(
                subjects.contains(&format!("<{NS}{term}>")),
                "ik:{term} is served today by {served_by} — without it that face \
                 emits an undefined term again"
            );
        }
    }

    /// The archive keys and stamps are shared by `ik:Explanation` and `ik:Review`, and
    /// a `rdfs:domain ik:Explanation` on them typed every review entry an explanation
    /// under RDFS entailment — the V-1 mistake (`rdfs:domain ik:Endpoint` on the four
    /// contract properties) repeated one archive over. The review face has emitted
    /// `ik:versionTag` and `ik:derivedAt` on `ik:Review` nodes since it shipped; the
    /// domains came off when `ik:Review` was declared. Keep them off.
    #[test]
    fn archive_properties_shared_with_review_declare_no_domain() {
        for term in [
            "versionTag",
            "derivedAt",
            "contentHash",
            "model",
            "path",
            "repo",
        ] {
            let block = VOCABULARY
                .split("\n\n")
                .find(|b| {
                    b.trim_start()
                        .starts_with(&format!("ik:{term} a rdf:Property"))
                })
                .unwrap_or_else(|| panic!("ik:{term} is declared"));
            // A DECLARATION line, not a mention: these comments say in prose which
            // domain came off, and a substring match on the whole block would read
            // that explanation as the axiom it warns about.
            assert!(
                !block
                    .lines()
                    .any(|l| l.trim_start().starts_with("rdfs:domain")),
                "ik:{term} is stamped on ik:Explanation AND ik:Review entries, so a \
                 domain types one as the other:\n{block}"
            );
        }
    }

    /// The finding family: the six terms a review pass and the pending queue it
    /// writes into need in order to stop borrowing. Asserted here the same way and
    /// for the same reason as [`the_terms_three_modules_serve_are_defined`] — over
    /// PARSED subjects, so a term declared in syntax the parser rejects reads as
    /// missing here rather than as present to `contains`.
    ///
    /// Each replaces a borrowed term or an absence:
    /// `ik:Finding` a bare `prov:Entity`, `ik:severity` a `sh:resultSeverity`,
    /// `ik:outcome` a `dcterms:type`, and the three counts nothing at all — a fate
    /// no triple recorded.
    #[test]
    fn the_finding_family_is_defined() {
        let subjects: std::collections::BTreeSet<String> = oxttl::TurtleParser::new()
            .for_reader(VOCABULARY.as_bytes())
            .map(|t| t.expect("valid turtle").subject.to_string())
            .collect();
        for (term, replaces) in [
            ("Finding", "a pending finding typed only `a prov:Entity`"),
            ("severity", "the borrowed sh:resultSeverity"),
            ("outcome", "a dcterms:type carrying an outcome IRI"),
            (
                "findingCount",
                "a clean pass being an ABSENCE of prov:generated",
            ),
            (
                "droppedItems",
                "a suggestion over budget, discarded uncounted",
            ),
            (
                "suppressedItems",
                "a claim withheld as already declined, uncounted",
            ),
        ] {
            assert!(
                subjects.contains(&format!("<{NS}{term}>")),
                "ik:{term} exists to replace {replaces} — removing it sends that face \
                 back to borrowing a term whose domain types it into another family"
            );
        }
    }

    /// Every `ik:` term `urn:kernel:explain`'s Turtle face emits (ledger #906), over
    /// PARSED subjects as the two tests above ask it. The face lives in `ikigai-core`,
    /// which cannot see this file, so the list is the other half of the face's own
    /// test (`the_turtle_face_parses_and_joins_the_topology_and_the_catalog`): delete
    /// a term here and this says which face it leaves emitting an undefined term.
    #[test]
    fn the_terms_the_explain_face_emits_are_defined() {
        let subjects: std::collections::BTreeSet<String> = oxttl::TurtleParser::new()
            .for_reader(VOCABULARY.as_bytes())
            .map(|t| t.expect("valid turtle").subject.to_string())
            .collect();
        for term in [
            // Its own.
            "DryRun",
            "Consultation",
            "asked",
            "resolvedAs",
            "chain",
            "consulted",
            "layer",
            "opaque",
            "answer",
            "binding",
            "bindingValue",
            "lacks",
            "rewrote",
            // Reused, unchanged.
            "verb",
            "outcome",
            "requires",
            "RewriteRule",
            "ruleKind",
            "logical",
            "canonical",
            "Binding",
            "var",
        ] {
            assert!(
                subjects.contains(&format!("<{NS}{term}>")),
                "ik:{term} is emitted by urn:kernel:explain's Turtle face"
            );
        }
    }

    /// Every `ik:` term the cache's graph faces emit — `urn:kernel:cache`,
    /// `urn:kernel:threads` and `urn:kernel:dependents` as `text/turtle` (ledger #907)
    /// — asked the same way as the explain face's, and for the same reason: the faces
    /// live in `ikigai-core`, and this is the half that can see the vocabulary.
    #[test]
    fn the_terms_the_cache_graph_emits_are_defined() {
        let subjects: std::collections::BTreeSet<String> = oxttl::TurtleParser::new()
            .for_reader(VOCABULARY.as_bytes())
            .map(|t| t.expect("valid turtle").subject.to_string())
            .collect();
        for term in [
            "CacheEntry",
            "GoldenThread",
            "resolvedFrom",
            "entryState",
            "mediaType",
            "sizeBytes",
            "hangsFrom",
            "threadName",
            "cutCount",
            "chain",
        ] {
            assert!(
                subjects.contains(&format!("<{NS}{term}>")),
                "ik:{term} is emitted by the cache's Turtle faces"
            );
        }
    }

    /// ⚠ The finding family's domains, pinned OFF — the axiom this neighborhood has
    /// already paid for twice.
    ///
    /// `ik:severity` is the sharpest: three node classes carry it one hop apart — the
    /// `ik:Finding` (the model's proposal), the `prov:Activity` decision node (the
    /// human's final rating), and the `oa:Annotation` a publication mints. A domain
    /// would type two of those as the third and destroy the only signal that can
    /// answer whether a reviewer is calibrated. `ik:outcome`'s subject is an external
    /// class (`prov:Activity`), and this vocabulary declares only its own. The three
    /// counts state "I checked and found n", which any checker claims.
    ///
    /// ★ `ik:orphanedItems` is NOT in this list and keeps its `rdfs:domain ik:Review`
    /// deliberately: it names a mechanism — a quote that did not anchor
    /// character-for-character — that only an anchored-quote LLM pass has. That is
    /// the line between the two halves of this family, and it is the whole test.
    #[test]
    fn the_finding_family_declares_no_domain() {
        for (term, kind, why) in [
            (
                "severity",
                "rdf:Property",
                "a finding, a decision activity and an annotation all carry it",
            ),
            (
                "outcome",
                "rdf:Property",
                "its subject is a prov:Activity, an external class",
            ),
            (
                "findingCount",
                "rdf:Property",
                "any checker can say it found nothing",
            ),
            ("droppedItems", "rdf:Property", "ditto, one fate over"),
            ("suppressedItems", "rdf:Property", "ditto, one fate over"),
            (
                "Finding",
                "rdfs:Class",
                "a class carries no domain; here to keep the family in one list",
            ),
        ] {
            let block = VOCABULARY
                .split("\n\n")
                .find(|b| b.trim_start().starts_with(&format!("ik:{term} a {kind}")))
                .unwrap_or_else(|| panic!("ik:{term} is declared"));
            // A DECLARATION line, not a mention: the comments argue in prose about
            // domains, and a substring match would read the argument as the axiom.
            assert!(
                !block
                    .lines()
                    .any(|l| l.trim_start().starts_with("rdfs:domain")),
                "ik:{term} must declare no domain — {why}:\n{block}"
            );
        }
    }

    /// The coercion is a function of the declared range, so a range the generator has
    /// never seen must still be carried — `xsd:nonNegativeInteger` and
    /// `xsd:positiveInteger` arrived with the review and LLM terms and neither was
    /// enumerated in `context.gen.py`. (`ikigai-browse` emits its counts with the
    /// `^^xsd:nonNegativeInteger` tag already, so the two faces agree term-for-term.)
    /// The topology family — what `urn:kernel:topology` emits (ikigai-core 0.1.78,
    /// ledger #515): a space is a node typed by its kind, a fallback's order is an
    /// `rdf:List`, and a leaf's doors are `ik:pattern` literals. ★ `ik:pattern` and
    /// not `ik:binds`, which the draft sketched: `ik:binds` carries
    /// `rdfs:domain ik:Step`, so reusing it would have typed every leaf space a plan
    /// step under RDFS entailment — the V-1 mistake a third time.
    #[test]
    fn the_topology_family_is_defined() {
        let subjects: std::collections::BTreeSet<String> = oxttl::TurtleParser::new()
            .for_reader(VOCABULARY.as_bytes())
            .map(|t| t.expect("valid turtle").subject.to_string())
            .collect();
        for term in [
            "Space",
            "EndpointSpace",
            "Fallback",
            "Mount",
            "Rewrite",
            "Alias",
            "RewriteRule",
            "Limit",
            "Confine",
            "OpaqueSpace",
            "Chain",
            "layers",
            "space",
            "prefix",
            "family",
            "pattern",
            "severed",
            "rewrites",
            "ruleKind",
            "logical",
            "canonical",
            // 0.1.83 (ledger #608): each door names the endpoint that answers it,
            // and the graph says how a pattern matches — enough to rebuild from.
            "Door",
            "doors",
            "endpointName",
            "matchKind",
            "confinedTo",
            "maxHops",
            // Ledger #2061: a rule that resolves from the root, a view.
            "resolveAt",
            // Ledger #5674: a space whose endpoints run under only the scopes given to it.
            "Narrow",
            "narrowsTo",
        ] {
            assert!(
                subjects.contains(&format!("<{NS}{term}>")),
                "ik:{term} is emitted by urn:kernel:topology — without it that face \
                 emits an undefined term"
            );
        }
        // The shared structural properties carry no domain: `ik:layers` sits on a
        // chain and a fallback, `ik:space` on four kinds, `ik:pattern` on a leaf
        // today and on a remote that reports its published patterns tomorrow.
        // `ik:matchKind` sits on a door and on a limiter; `ik:doors` is an ordered
        // list like `ik:layers`.
        for term in [
            "layers",
            "space",
            "prefix",
            "family",
            "pattern",
            "rewrites",
            "doors",
            "matchKind",
        ] {
            let block = VOCABULARY
                .split("\n\n")
                .find(|b| {
                    b.trim_start()
                        .starts_with(&format!("ik:{term} a rdf:Property"))
                })
                .unwrap_or_else(|| panic!("ik:{term} is declared"));
            assert!(
                !block.contains("rdfs:domain"),
                "ik:{term} is shared across node kinds and must not declare a domain:\n{block}"
            );
        }
    }

    /// The natural-language drafting family (ledger #974): every `ik:` term
    /// `ikigai-nl` emits once it switches off `https://ikigai-rs.dev/ns/nl#` — the
    /// grounding's Turtle face (`urn:nl:grounding`) and the PROV a drafting writes
    /// (`urn:nl:sparql`). Asked over PARSED subjects as the families above ask it.
    /// Each pair is the `nl:` term it replaces, so this list is also the mapping the
    /// switch follows; `ik:model` is reused rather than minted.
    #[test]
    fn the_terms_the_nl_faces_emit_are_defined() {
        let subjects: std::collections::BTreeSet<String> = oxttl::TurtleParser::new()
            .for_reader(VOCABULARY.as_bytes())
            .map(|t| t.expect("valid turtle").subject.to_string())
            .collect();
        for (term, replaces) in [
            ("Grounding", "nl:Grounding"),
            ("GroundingPart", "nl:Part"),
            ("groundingFocus", "nl:focus"),
            ("shownItems", "nl:shown"),
            ("offeredItems", "nl:of"),
            ("sampleTriple", "nl:sample"),
            ("shownSampleTriples", "nl:samplesShown"),
            ("shownClassPartitions", "nl:classesShown"),
            ("shownPropertyPartitions", "nl:propertiesShown"),
            ("draftAsk", "nl:ask"),
            ("model", "nl:model"),
            ("draftValid", "nl:valid"),
            ("draftError", "nl:error"),
            ("draftWarning", "nl:warning"),
        ] {
            assert!(
                subjects.contains(&format!("<{NS}{term}>")),
                "ik:{term} replaces {replaces} in ikigai-nl's faces — without it they \
                 emit an undefined term"
            );
        }
        // Only ik:groundingFocus is genuinely single-domain. The rest sit on external
        // classes (a void:Dataset, a prov:Activity, a prov:Entity) or are claims any
        // bounded listing makes, and a domain would type those subjects into ours.
        for term in [
            "shownItems",
            "offeredItems",
            "sampleTriple",
            "shownSampleTriples",
            "shownClassPartitions",
            "shownPropertyPartitions",
            "draftAsk",
            "draftValid",
            "draftError",
            "draftWarning",
        ] {
            let block = VOCABULARY
                .split("\n\n")
                .find(|b| {
                    b.trim_start()
                        .starts_with(&format!("ik:{term} a rdf:Property"))
                })
                .unwrap_or_else(|| panic!("ik:{term} is declared"));
            assert!(
                !block
                    .lines()
                    .any(|l| l.trim_start().starts_with("rdfs:domain")),
                "ik:{term} must declare no domain:\n{block}"
            );
        }
        // The counts coerce to what the face emits: an oxrdf u64 literal is
        // xsd:integer, and a coercion that disagrees with the emitted datatype
        // leaves every count uncompacted in the JSON-LD face.
        let ctx: serde_json::Value = serde_json::from_str(CONTEXT).unwrap();
        let ctx = &ctx["@context"];
        for counted in [
            "shownItems",
            "offeredItems",
            "shownSampleTriples",
            "shownClassPartitions",
            "shownPropertyPartitions",
        ] {
            assert_eq!(ctx[counted]["@type"], "xsd:integer", "{counted}");
        }
        assert_eq!(ctx["draftValid"]["@type"], "xsd:boolean");
        assert_eq!(ctx["sampleTriple"], "ik:sampleTriple");
    }

    #[test]
    fn a_range_the_generator_never_enumerated_still_coerces() {
        let ctx: serde_json::Value = serde_json::from_str(CONTEXT).unwrap();
        let ctx = &ctx["@context"];
        assert_eq!(ctx["batchAt"]["@type"], "xsd:positiveInteger");
        for counted in [
            "orphanedItems",
            "reviewedBytes",
            "totalBytes",
            "findingCount",
            "droppedItems",
            "suppressedItems",
        ] {
            assert_eq!(ctx[counted]["@type"], "xsd:nonNegativeInteger", "{counted}");
        }
        // An IRI-valued property declares `rdfs:range rdfs:Resource` and gets `@id`
        // from that alone. Both of these name a value from a closed set that lives
        // in the serving code, so a range slipped to xsd:string would quietly turn
        // every severity and every outcome into a JSON string in the same edit.
        for iri_valued in ["severity", "outcome"] {
            assert_eq!(ctx[iri_valued]["@type"], "@id", "{iri_valued}");
        }
        // xsd:string stays a plain term, and a class is still just its ik: name.
        assert_eq!(ctx["passcode"], "ik:passcode");
        assert_eq!(ctx["Review"], "ik:Review");
        assert_eq!(ctx["Finding"], "ik:Finding");
    }

    #[test]
    fn bundled_shapes_are_valid_turtle_over_declared_terms() {
        assert!(parse_count(SHAPES) > 0, "shapes.ttl parses");
        // Every ik: term a shape constrains (sh:path / sh:targetClass / sh:class) is a
        // declared vocabulary term — a shape over a term that does not exist would
        // silently constrain nothing.
        let declared: std::collections::BTreeSet<&str> = VOCABULARY
            .lines()
            .filter_map(|l| {
                let rest = l.trim_start().strip_prefix("ik:")?;
                let (name, tail) = rest.split_once(' ')?;
                (tail.starts_with("a rdf:Property") || tail.starts_with("a rdfs:Class"))
                    .then_some(name)
            })
            .collect();
        for line in SHAPES.lines() {
            let line = line.trim();
            for key in ["sh:path ik:", "sh:targetClass ik:", "sh:class ik:"] {
                if let Some(rest) = line.strip_prefix(key) {
                    let term = rest.trim_end_matches([' ', ';', '.']);
                    assert!(
                        declared.contains(term),
                        "shapes.ttl constrains undeclared ik:{term}"
                    );
                }
            }
        }
    }

    // The generator must fail loudly when vocabulary.ttl declares a term twice —
    // a duplicate once last-won silently and flipped a term's mapping to an @id
    // coercion. Runs the real script against a fixture tree with a duplicate.
    #[test]
    fn context_generator_rejects_duplicate_term_declarations() {
        let dir = std::env::temp_dir().join(format!("ikigai-vocab-dupe-{}", std::process::id()));
        let src = dir.join("src");
        std::fs::create_dir_all(&src).expect("fixture tree");
        std::fs::copy(
            concat!(env!("CARGO_MANIFEST_DIR"), "/context.gen.py"),
            dir.join("context.gen.py"),
        )
        .expect("copy generator");
        std::fs::write(
            src.join("vocabulary.ttl"),
            "ik:target a rdf:Property ;\n    rdfs:range rdfs:Resource .\n\n\
             ik:other a rdf:Property .\n\n\
             ik:target a rdf:Property ;\n    rdfs:range xsd:string .\n",
        )
        .expect("write fixture ttl");

        let out = std::process::Command::new("python3")
            .arg(dir.join("context.gen.py"))
            .output()
            .expect("python3 runs the generator");
        let wrote_context = src.join("context.jsonld").exists();
        std::fs::remove_dir_all(&dir).ok();

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "generator must fail on a duplicate declaration; stderr: {stderr}"
        );
        assert!(stderr.contains("ik:target"), "names the term: {stderr}");
        assert!(
            stderr.contains("lines 1 and 6"),
            "names both declaration lines: {stderr}"
        );
        assert!(!wrote_context, "must not write context.jsonld on failure");
    }
}
