use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::iri::Iri;
use crate::topology::MatchKind;

/// Variables captured when a grammar matches an identifier.
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Bindings(BTreeMap<String, String>);

impl Bindings {
    /// An empty binding set.
    pub fn new() -> Self {
        Bindings(BTreeMap::new())
    }

    /// Look up a captured variable.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    /// Insert a captured variable.
    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.0.insert(key.into(), value.into());
    }

    /// Whether no variables were captured.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Iterate over the captured `(name, value)` pairs.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

/// A grammar decides whether an identifier belongs to an endpoint and, if so,
/// extracts variable bindings from it. Resolution matches a request's target
/// against the grammars in scope.
pub trait Grammar: Send + Sync {
    /// Return captured bindings if `iri` matches this grammar, else `None`.
    ///
    /// **Match the SHAPE here; validate the VALUES in the endpoint's invoke.** Every
    /// walk that describes a space (the catalog, the action manifold,
    /// `urn:kernel:validate`) reaches a template-bound endpoint by expanding its
    /// [`pattern`](Self::pattern) with the literal placeholder `probe` in every
    /// variable and resolving `Meta` on the result. A grammar whose `match_iri`
    /// refuses that capture (`{n}` must be digits, say) makes its own endpoint
    /// undescribable: it drops out of the catalog and the manifold, while still
    /// resolving for a caller who already knows a valid name, and it leaves
    /// [`select_actions_walk`](crate::select_actions_walk) incomplete. Accept any capture the
    /// pattern admits, and let the endpoint refuse a bad value when it runs.
    fn match_iri(&self, iri: &Iri) -> Option<Bindings>;

    /// A human-readable pattern for this grammar, used when enumerating a space
    /// (e.g. the exact IRI, or a template like `urn:demo:echo/{message}`). The
    /// default is uninformative; concrete grammars override it.
    fn pattern(&self) -> String {
        "<opaque>".to_string()
    }

    /// How [`pattern`](Self::pattern) matches, for `urn:kernel:topology`'s
    /// `ik:matchKind`. The default is [`MatchKind::Custom`]: a grammar written
    /// outside core is described by its pattern and not defined by it (it may add
    /// a binding the pattern does not show, or match by rules no pattern states),
    /// so the graph must not claim it can be rebuilt from the text. Core's
    /// [`Exact`] and [`UriTemplate`] answer their own kinds; override it only for a
    /// grammar that matches exactly as one of those would.
    fn match_kind(&self) -> MatchKind {
        MatchKind::Custom
    }
}

/// Matches one exact identifier and captures no variables.
pub struct Exact(String);

impl Exact {
    /// A grammar matching exactly `iri`.
    pub fn new(iri: impl Into<String>) -> Self {
        Exact(iri.into())
    }
}

impl Grammar for Exact {
    fn match_iri(&self, iri: &Iri) -> Option<Bindings> {
        (iri.as_str() == self.0).then(Bindings::new)
    }

    fn pattern(&self) -> String {
        self.0.clone()
    }

    fn match_kind(&self) -> MatchKind {
        MatchKind::Exact
    }
}

/// A constrained RFC 6570 URI template — Level 1 `{var}` expansion only.
///
/// Matching is deterministic: literal text matches verbatim, each `{var}`
/// captures the run up to the next literal — its leftmost occurrence that lets the
/// rest of the template match, so a template matches every IRI it expands to —
/// and a final `{var}` captures the remainder. Captures must be non-empty, and adjacent
/// variables with no separating literal are rejected at construction as
/// ambiguous. (Operators like `{+var}`, `{?q}`, `{/p}` are intentionally out of
/// scope for now; `Grammar` lets richer grammars slot in beside this.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UriTemplate {
    parts: Vec<Part>,
    source: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    Lit(String),
    Var(String),
}

impl UriTemplate {
    /// Parse a template, rejecting malformed or ambiguous forms.
    pub fn parse(template: impl Into<String>) -> Result<Self, TemplateError> {
        let source = template.into();
        let mut parts = Vec::new();
        let mut rest = source.as_str();
        let mut offset = 0;
        while let Some(rel) = rest.find('{') {
            let open = offset + rel;
            if rel > 0 {
                parts.push(Part::Lit(rest[..rel].to_string()));
            }
            let close_rel = rest[rel..]
                .find('}')
                .ok_or_else(|| TemplateError(format!("unclosed '{{' in `{source}`")))?;
            let name = &rest[rel + 1..rel + close_rel];
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(TemplateError(format!(
                    "invalid variable `{{{name}}}` in `{source}`"
                )));
            }
            parts.push(Part::Var(name.to_string()));
            offset = open + close_rel + 1;
            rest = &source[offset..];
        }
        if !rest.is_empty() {
            parts.push(Part::Lit(rest.to_string()));
        }
        for window in parts.windows(2) {
            if matches!(window[0], Part::Var(_)) && matches!(window[1], Part::Var(_)) {
                return Err(TemplateError(format!(
                    "adjacent variables are ambiguous in `{source}`"
                )));
            }
        }
        Ok(UriTemplate { parts, source })
    }

    /// The template's source text.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The template's variable names, in order of appearance — the binding
    /// arguments a caller must supply (via [`expand`](Self::expand)) to form a
    /// concrete IRI from this pattern.
    pub fn variables(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().filter_map(|part| match part {
            Part::Var(name) => Some(name.as_str()),
            Part::Lit(_) => None,
        })
    }

    /// Expand the template with the given bindings, or `None` if a variable is
    /// missing.
    pub fn expand(&self, bindings: &Bindings) -> Option<String> {
        let mut out = String::new();
        for part in &self.parts {
            match part {
                Part::Lit(lit) => out.push_str(lit),
                Part::Var(var) => out.push_str(bindings.get(var)?),
            }
        }
        Some(out)
    }

    /// RFC 6570 simple string expansion: captured UTF-8 bytes are percent-encoded
    /// except ASCII letters, digits and `-._~`. Literal template text is unchanged.
    /// Returns `None` if a variable is missing. Unlike [`expand`](Self::expand),
    /// reserved characters in a binding cannot introduce URI delimiters.
    pub fn expand_encoded(&self, bindings: &Bindings) -> Option<String> {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut out = String::new();
        for part in &self.parts {
            match part {
                Part::Lit(lit) => out.push_str(lit),
                Part::Var(var) => {
                    for byte in bindings.get(var)?.bytes() {
                        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                            out.push(char::from(byte));
                        } else {
                            out.push('%');
                            out.push(char::from(HEX[usize::from(byte >> 4)]));
                            out.push(char::from(HEX[usize::from(byte & 15)]));
                        }
                    }
                }
            }
        }
        Some(out)
    }

    fn match_str(&self, input: &str) -> Option<Bindings> {
        self.match_with_empty(input, &[])
    }

    /// Permit empty values only for captures whose consumer must report an argument
    /// error. Ordinary grammar matching continues to require non-empty captures.
    pub(crate) fn match_with_empty(&self, input: &str, empty: &[&str]) -> Option<Bindings> {
        let mut captures: Vec<(usize, usize)> = Vec::new();
        let mut failed = std::collections::HashSet::new();
        if !self.match_from(input, 0, 0, &mut captures, &mut failed, empty) {
            return None;
        }
        let mut bindings = Bindings::new();
        let names = self.parts.iter().filter_map(|part| match part {
            Part::Var(name) => Some(name),
            Part::Lit(_) => None,
        });
        for (name, (from, to)) in names.zip(captures) {
            bindings.insert(name.clone(), input[from..to].to_string());
        }
        Some(bindings)
    }

    /// Match `self.parts[i..]` against `input[pos..]`, pushing each variable's
    /// capture span. A variable followed by a literal tries that literal's
    /// occurrences leftmost first and BACKTRACKS to the next when the rest does not
    /// match — so the first answer is exactly the one leftmost-only matching gave
    /// whenever that matched, and a value containing the next literal (`v1.json`
    /// under `{name}.json`) still matches its own expansion (ledger #750, C3).
    /// `failed` remembers `(i, pos)` pairs already shown not to match, which bounds
    /// the search to parts × positions.
    fn match_from(
        &self,
        input: &str,
        i: usize,
        pos: usize,
        captures: &mut Vec<(usize, usize)>,
        failed: &mut std::collections::HashSet<(usize, usize)>,
        empty: &[&str],
    ) -> bool {
        let Some(part) = self.parts.get(i) else {
            return pos == input.len();
        };
        if failed.contains(&(i, pos)) {
            return false;
        }
        let matched = match part {
            Part::Lit(lit) => {
                input[pos..].starts_with(lit.as_str())
                    && self.match_from(input, i + 1, pos + lit.len(), captures, failed, empty)
            }
            Part::Var(var) => match self.parts.get(i + 1) {
                Some(Part::Lit(next)) => {
                    // Every occurrence of the next literal — overlapping ones too —
                    // after a non-empty capture, leftmost first.
                    let mut found = false;
                    let mut from = pos;
                    while let Some(rel) = input[from..].find(next.as_str()) {
                        let at = from + rel;
                        if at > pos || empty.contains(&var.as_str()) {
                            captures.push((pos, at));
                            if self.match_from(input, i + 1, at, captures, failed, empty) {
                                found = true;
                                break;
                            }
                            captures.pop();
                        }
                        // Step one character past this occurrence's start.
                        from = at + input[at..].chars().next().map_or(1, char::len_utf8);
                    }
                    found
                }
                // A final variable captures the (non-empty) remainder.
                _ => {
                    if pos == input.len() && !empty.contains(&var.as_str()) {
                        false
                    } else {
                        captures.push((pos, input.len()));
                        true
                    }
                }
            },
        };
        if !matched {
            failed.insert((i, pos));
        }
        matched
    }
}

impl Grammar for UriTemplate {
    fn match_iri(&self, iri: &Iri) -> Option<Bindings> {
        self.match_str(iri.as_str())
    }

    fn pattern(&self) -> String {
        self.source.clone()
    }

    fn match_kind(&self) -> MatchKind {
        MatchKind::Template
    }
}

/// Error parsing a [`UriTemplate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateError(String);

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid URI template: {}", self.0)
    }
}

impl std::error::Error for TemplateError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn iri(s: &str) -> Iri {
        Iri::parse(s).unwrap()
    }

    #[test]
    fn simple_expansion_encodes_only_captures_and_preserves_raw_expansion() {
        let template =
            UriTemplate::parse("https://example.test/{value}?literal=yes#fragment").unwrap();
        let mut bindings = Bindings::new();
        bindings.insert("value", "AZaz09-._~/?:#%@ ü");
        assert_eq!(
            template.expand_encoded(&bindings).unwrap(),
            "https://example.test/AZaz09-._~%2F%3F%3A%23%25%40%20%C3%BC?literal=yes#fragment"
        );
        assert_eq!(
            template.expand(&bindings).unwrap(),
            "https://example.test/AZaz09-._~/?:#%@ ü?literal=yes#fragment"
        );
        assert!(template.expand_encoded(&Bindings::new()).is_none());
    }

    /// Ledger #750, C3: a template matches every IRI it expands to, even when a value
    /// contains the literal that follows its variable — the matcher backtracks past
    /// an occurrence that leaves the rest unmatched.
    #[test]
    fn a_template_matches_its_own_expansion() {
        let cases: &[(&str, &[(&str, &str)])] = &[
            ("urn:x:{name}.json", &[("name", "v1.json")]),
            ("urn:x:{a}.{b}.json", &[("a", "1.2"), ("b", "3.json")]),
            ("urn:x:{a}:{b}", &[("a", "p:q"), ("b", "r")]),
            ("urn:x:{a}aa{b}", &[("a", "a"), ("b", "z")]),
        ];
        for (pattern, values) in cases {
            let template = UriTemplate::parse(*pattern).unwrap();
            let mut bindings = Bindings::new();
            for (name, value) in *values {
                bindings.insert(*name, *value);
            }
            let expanded = template.expand(&bindings).unwrap();
            let matched = template
                .match_iri(&iri(&expanded))
                .unwrap_or_else(|| panic!("`{pattern}` did not match its expansion `{expanded}`"));
            // Matching is leftmost-first, so a value holding the separator may split
            // differently — but the split must re-expand to the same IRI.
            assert_eq!(
                template.expand(&matched).as_deref(),
                Some(expanded.as_str())
            );
        }
        // The case the audit reproduced matches with the original value.
        let template = UriTemplate::parse("urn:x:{name}.json").unwrap();
        let matched = template.match_iri(&iri("urn:x:v1.json.json")).unwrap();
        assert_eq!(matched.get("name"), Some("v1.json"));
    }

    /// Backtracking keeps the leftmost answer wherever leftmost matching already
    /// matched: the first variable takes the shortest run that lets the rest match.
    #[test]
    fn backtracking_keeps_the_leftmost_answer() {
        let template = UriTemplate::parse("urn:x:{a}.{b}").unwrap();
        let matched = template.match_iri(&iri("urn:x:1.2.3")).unwrap();
        assert_eq!(matched.get("a"), Some("1"));
        assert_eq!(matched.get("b"), Some("2.3"));
        assert!(
            template.match_iri(&iri("urn:x:.2")).is_none(),
            "empty capture"
        );
        assert!(
            template.match_iri(&iri("urn:x:12")).is_none(),
            "no separator"
        );
    }

    #[test]
    fn exact_matches_only_itself() {
        let g = Exact::new("urn:test:to-upper");
        assert!(g.match_iri(&iri("urn:test:to-upper")).is_some());
        assert!(g.match_iri(&iri("urn:test:to-lower")).is_none());
    }

    #[test]
    fn template_captures_trailing_var() {
        let t = UriTemplate::parse("urn:test:echo/{message}").unwrap();
        let b = t.match_iri(&iri("urn:test:echo/hello")).unwrap();
        assert_eq!(b.get("message"), Some("hello"));
        assert!(t.match_iri(&iri("urn:test:echo/")).is_none()); // empty capture
        assert!(t.match_iri(&iri("urn:other:echo/hi")).is_none());
    }

    #[test]
    fn template_captures_middle_var() {
        let t = UriTemplate::parse("urn:r:{id}/data").unwrap();
        let b = t.match_iri(&iri("urn:r:42/data")).unwrap();
        assert_eq!(b.get("id"), Some("42"));
        assert!(t.match_iri(&iri("urn:r:42/other")).is_none());
    }

    #[test]
    fn expand_is_inverse_of_match() {
        let t = UriTemplate::parse("urn:r:{id}/data").unwrap();
        let b = t.match_iri(&iri("urn:r:7/data")).unwrap();
        assert_eq!(t.expand(&b).as_deref(), Some("urn:r:7/data"));
    }

    #[test]
    fn pattern_reflects_the_grammar() {
        assert_eq!(
            Exact::new("urn:test:to-upper").pattern(),
            "urn:test:to-upper"
        );
        assert_eq!(
            UriTemplate::parse("urn:demo:echo/{message}")
                .unwrap()
                .pattern(),
            "urn:demo:echo/{message}"
        );
    }

    #[test]
    fn rejects_ambiguous_and_malformed() {
        assert!(UriTemplate::parse("urn:{a}{b}").is_err()); // adjacent vars
        assert!(UriTemplate::parse("urn:{a").is_err()); // unclosed
        assert!(UriTemplate::parse("urn:{}").is_err()); // empty name
    }
}
