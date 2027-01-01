//! Selection — match a need against the self-descriptions in a [`Space`], the same way at
//! two scales:
//!
//! - [`select_transreptor`] — find a chain of transreptors converting a representation from
//!   one **media type** to another, using the `from`/`to` each transreptor declares
//!   ([`EndpointKind::Transreptor`](crate::EndpointKind)). This is what metadata rendering,
//!   content-negotiation, and sniff-and-dispatch build on: "give me a way from media type A
//!   to B." v1 finds a **direct single hop**, else a **two-hop pivot via the canonical RDF
//!   type (`text/turtle`)** — the hub our transreptors share. Through **lossless edges
//!   only** by default: a transreptor that declares itself a projection
//!   ([`Description::lossy`](crate::Description::lossy)) is planned through only under an
//!   explicit [`TransreptionPolicy`] ([`select_transreptor_with`]), and every plan reports
//!   which of its steps are lossy.
//! - [`select_action`] — find endpoints whose required inputs are satisfiable by the **RDF
//!   classes** present in a context: "given these typed entities, what can I do with them?"
//!   (the seed of layer action-inference). Matches on [`ArgSpec::class`](crate::ArgSpec).
//!
//! Both are RDF-free Rust walks over the same `entries → Meta → describe` path the catalog
//! uses (no SPARQL, no oxigraph in core). General N-hop path-finding, a cached selection
//! index, and capability-scoped filtering are later refinements; today each enumerates per
//! call.
//!
//! Only **auto-invocable** transreptors are selected — ones drivable with just a piped
//! `content` and a target `as` (see [`is_auto_invocable`]). A *parameterized* transreptor
//! like `urn:xslt:transform` (which requires a `stylesheet`) is still a transreptor for
//! discovery, but can't be invoked automatically, so it's excluded here.

use std::sync::Arc;

use crate::describe::{Description, InputSource};
use crate::grammar::{Bindings, UriTemplate};
use crate::iri::Iri;
use crate::media::media_types_agree;
use crate::request::Request;
use crate::space::{Resolution, Resolved, Scope, Space, SpaceEntry};
use crate::verb::Verb;
use crate::{
    Absence, ContractCaching, DescribeOutcome, EntryOutcome, Gap, Persistence, Unresolved,
    UnresolvedReason,
};

/// The canonical RDF media type the transreptor graph hubs on — the pivot for two-hop
/// conversions when no direct transreptor exists.
pub const CANONICAL: &str = "text/turtle";

/// One step of a transreption plan: invoke the transreptor at `endpoint` with the input
/// piped as `content` and `as` set to `to`. `#[non_exhaustive]`: a step is read, never
/// authored, outside core.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TransreptionStep {
    /// The transreptor endpoint's IRI.
    pub endpoint: String,
    /// The media type to request from it (its `as`).
    pub to: String,
    /// Whether the transreptor DECLARES this edge lossless
    /// ([`Transreption::lossless`](crate::Transreption::lossless)). A plan reports it per
    /// step so a caller that consented to a lossy hop can still see which hop it was;
    /// under the default policy every step is `true` by construction.
    pub lossless: bool,
    /// Whether the transreptor reads its input incrementally
    /// ([`Transreption::incremental`](crate::Transreption::incremental)): a plan hands it
    /// the body as it is, uncollected ([`Invocation::transrept`](crate::Invocation::transrept)).
    pub incremental: bool,
}

impl TransreptionStep {
    fn new(endpoint: &str, to: &str, lossless: bool, incremental: bool) -> Self {
        TransreptionStep {
            endpoint: endpoint.to_string(),
            to: to.to_string(),
            lossless,
            incremental,
        }
    }
}

/// Whether every step of a plan is declared lossless — the plan is a transreption in
/// the formal sense (a composition of injective functions is injective) iff each edge
/// is. A lossy first hop is never rescued by a lossless second; a lossy second hop is
/// lossy for the plan. `true` for the empty plan.
pub fn is_lossless_plan(plan: &[TransreptionStep]) -> bool {
    plan.iter().all(|step| step.lossless)
}

/// How selection may plan: whether a **lossy** edge (a declared projection) may appear
/// in a plan at all. The default is lossless-only — a caller that asks for a
/// representation in another form receives the same resource in that form, or no
/// plan. Consent ([`allow_lossy`](Self::allow_lossy)) WIDENS the search: a lossless plan
/// is still preferred wherever one exists, and a lossy plan is the residual, with its
/// lossy steps reported ([`TransreptionStep::lossless`]). `#[non_exhaustive]`: build
/// it with the constructors — a later axis (cost, capability) is then not a flag day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TransreptionPolicy {
    /// Plan through edges declared lossless only (the default).
    pub lossless_only: bool,
}

impl Default for TransreptionPolicy {
    fn default() -> Self {
        TransreptionPolicy {
            lossless_only: true,
        }
    }
}

impl TransreptionPolicy {
    /// Lossless edges only — the default, and what [`select_transreptor`] applies.
    pub const fn lossless() -> Self {
        TransreptionPolicy {
            lossless_only: true,
        }
    }

    /// Consent to a lossy edge where no lossless plan exists. The plan reports each
    /// lossy step; the consent is the caller's to give per request (`lossy=allow` on a
    /// `Meta` request), never a kernel-wide setting.
    pub const fn allow_lossy() -> Self {
        TransreptionPolicy {
            lossless_only: false,
        }
    }

    /// Whether a lossy edge may appear in a plan under this policy.
    pub const fn allows_lossy(&self) -> bool {
        !self.lossless_only
    }
}

/// A transreptor's declared conversions, paired with its IRI.
struct Candidate {
    iri: String,
    from: Vec<String>,
    to: Vec<String>,
    lossless: bool,
    incremental: bool,
}

impl Candidate {
    /// Whether this transreptor reads `from` and produces `to`, compared as MEDIA TYPES
    /// ([`media_types_agree`], ledger #2163): `text/csv; charset=utf-8` is the `text/csv`
    /// a transreptor declares.
    fn handles(&self, from: &str, to: &str) -> bool {
        self.from.iter().any(|f| media_types_agree(f, from))
            && self.to.iter().any(|t| media_types_agree(t, to))
    }

    fn step(&self, to: &str) -> TransreptionStep {
        TransreptionStep::new(&self.iri, to, self.lossless, self.incremental)
    }
}

/// Whether a transreptor can be invoked automatically — driven with only a piped `content`
/// and a target `as`. True iff every *required* input is `content` or `as`, and every
/// [`ExactlyOne`](crate::GroupKind::ExactlyOne) or [`AtLeastOne`](crate::GroupKind::AtLeastOne)
/// group has `content` or `as` among its members (a group is a required slot too). A
/// transreptor with another required input (e.g. `urn:xslt:transform`'s `stylesheet`) is
/// parameterized and must be invoked explicitly, so it is not auto-selected.
///
/// Read from the Source ACTION (`action_specs()`, both authoring forms), not the flat
/// inputs alone, so a per-verb contract answers like a flat one (the ledger #1272 mistake
/// it made before); a description that declares no Source keeps the flat inputs.
pub fn is_auto_invocable(description: &Description) -> bool {
    let source = description
        .action_specs()
        .into_iter()
        .find(|a| a.verb == Verb::Source);
    let (inputs, groups) = match &source {
        Some(spec) => (spec.inputs.as_slice(), spec.groups.as_slice()),
        None => (description.inputs.as_slice(), description.groups.as_slice()),
    };
    let auto = |name: &str| name == "content" || name == "as";
    inputs.iter().filter(|i| i.required).all(|i| auto(&i.name))
        && groups
            .iter()
            .filter(|g| {
                matches!(
                    g.kind,
                    crate::GroupKind::ExactlyOne | crate::GroupKind::AtLeastOne
                )
            })
            .all(|g| g.members.iter().any(|m| auto(m)))
}

/// Find a chain of auto-invocable transreptors in `root` converting `from` → `to`
/// through **lossless edges only** (the default [`TransreptionPolicy`]): a direct single
/// hop if one exists, else a two-hop pivot via [`CANONICAL`]. `None` if no such chain is
/// available (or if `from` and `to` are one type, which needs no transreption). A transreptor declared
/// lossy ([`Description::lossy`](crate::Description::lossy)) is invisible here; to
/// consent to one, plan with [`select_transreptor_with`].
pub fn select_transreptor(root: &dyn Space, from: &str, to: &str) -> Option<Vec<TransreptionStep>> {
    select_transreptor_with(root, from, to, &TransreptionPolicy::lossless())
}

/// [`select_transreptor`] under an explicit [`TransreptionPolicy`]. The search order is
/// fixed and consent only WIDENS it: (1) a lossless direct hop, (2) a lossless pivot via
/// [`CANONICAL`], then — only if the policy allows lossy edges — (3) any direct hop,
/// (4) any pivot. So a lossless plan is chosen wherever one exists whatever the policy
/// (a two-hop transreption conserves information; a one-hop projection does not), and a
/// plan that crosses a lossy edge says so on the step.
///
/// The two-hop rule is per edge: the pivot is lossless iff BOTH edges are. A lossy first
/// hop under a lossless second is a lossy plan (refused by default, reported when
/// allowed), and so is the converse.
///
/// `from`, `to` and every declaration compare as MEDIA TYPES, not strings (RFC 9110
/// §8.3.1; ledger #2163): the `type/subtype` essence case-insensitively, a parameter
/// ignored unless both sides state it and disagree. So `text/csv; charset=utf-8` finds a
/// transreptor declaring `text/csv`. Each step asks for `to` as written, parameters
/// included, so they reach the transreptor's `as`.
///
/// ```
/// use ikigai_core::{select_transreptor, Description, EndpointSpace, Exact, FnEndpoint};
/// use ikigai_core::{ArgSpec, ReprType, Representation, Verb};
///
/// let csv_json = FnEndpoint::new("csv-json", |_| {
///     Ok(Representation::new(ReprType::new("application/json"), Vec::new()))
/// })
/// .with_description(
///     Description::new("csv-json")
///         .verb(Verb::Source)
///         .input(ArgSpec::new("content"))
///         .input(ArgSpec::new("as"))
///         .transreptor(["text/csv"], ["application/json"]),
/// );
/// let space = EndpointSpace::new().bind(Exact::new("urn:demo:csv-json"), csv_json);
/// let plan = select_transreptor(&space, "text/csv; charset=utf-8", "application/json")
///     .expect("a charset does not make it another type");
/// assert_eq!(plan[0].endpoint, "urn:demo:csv-json");
/// ```
pub fn select_transreptor_with(
    root: &dyn Space,
    from: &str,
    to: &str,
    policy: &TransreptionPolicy,
) -> Option<Vec<TransreptionStep>> {
    select_transreptor_bounded(root, from, to, policy).0
}

/// [`select_transreptor_with`] beside the bound of every description or listing the walk
/// FAILED to read (ledger #5548): [`Persistence::UntilRebind`] when nothing failed, so
/// the plan, "no plan" included, holds until the bindings change. A transreptor whose
/// description timed out is missing from the candidates, and the answer chosen without
/// it holds no longer than that failure does. The ordinary cache bound of a transreptor
/// that WAS described is not folded in.
pub(crate) fn select_transreptor_bounded(
    root: &dyn Space,
    from: &str,
    to: &str,
    policy: &TransreptionPolicy,
) -> (Option<Vec<TransreptionStep>>, Persistence) {
    if media_types_agree(from, to) {
        return (None, Persistence::UntilRebind);
    }
    let (candidates, failures) = collect(root);
    let bound = Persistence::within(failures);
    if let Some(plan) = plan_over(&candidates, from, to, true) {
        return (Some(plan), bound);
    }
    if policy.allows_lossy() {
        return (plan_over(&candidates, from, to, false), bound);
    }
    (None, bound)
}

/// One pass of the star walk over `candidates`: a direct hop, else the pivot through
/// [`CANONICAL`]. With `lossless_only`, only candidates declaring the edge lossless are
/// eligible; otherwise every candidate is, and the steps carry each one's declaration.
fn plan_over(
    candidates: &[Candidate],
    from: &str,
    to: &str,
    lossless_only: bool,
) -> Option<Vec<TransreptionStep>> {
    let eligible = |c: &&Candidate| !lossless_only || c.lossless;

    // Direct: a single transreptor that reads `from` and produces `to`.
    if let Some(c) = candidates
        .iter()
        .filter(eligible)
        .find(|c| c.handles(from, to))
    {
        return Some(vec![c.step(to)]);
    }

    // Pivot: `from → text/turtle` then `text/turtle → to` (two distinct hops).
    if !media_types_agree(from, CANONICAL) && !media_types_agree(to, CANONICAL) {
        let first = candidates
            .iter()
            .filter(eligible)
            .find(|c| c.handles(from, CANONICAL))?;
        let second = candidates
            .iter()
            .filter(eligible)
            .find(|c| c.handles(CANONICAL, to))?;
        return Some(vec![first.step(CANONICAL), second.step(to)]);
    }

    None
}

/// Enumerate `root`'s auto-invocable transreptors over the same fallible walk the
/// catalog and action selection read ([`walk`]), beside the walk's failure bound
/// ([`Walk::failures`]). Template-bound entries are deliberately excluded: a
/// transreption step invokes its endpoint with only `content` + `as`, so a pattern
/// needing binding arguments to form its IRI can never be auto-invoked.
fn collect(root: &dyn Space) -> (Vec<Candidate>, ContractCaching) {
    // Filtered BEFORE describing: a template door is never a candidate, so it is never
    // described (a mounted one would cost its peer a round trip), and a template that
    // fails to describe does not bound the plan.
    let walk = walk_where(root, |entry| Iri::parse(&entry.pattern).is_ok());
    let failures = walk.failures;
    let mut candidates = Vec::new();
    for (entry, outcome) in walk.rows {
        let Some(described) = outcome.described() else {
            continue;
        };
        let description = described.description;
        if let Some(t) = description.transreption() {
            if is_auto_invocable(&description) {
                candidates.push(Candidate {
                    iri: entry.pattern.clone(),
                    from: t.from.clone(),
                    to: t.to.clone(),
                    lossless: t.lossless,
                    incremental: t.incremental,
                });
            }
        }
    }
    (candidates, failures)
}

/// Convenience: select over an `Arc<dyn Space>` root (as a kernel holds) — lossless
/// edges only, as [`select_transreptor`].
pub fn select_transreptor_in(
    root: &Arc<dyn Space>,
    from: &str,
    to: &str,
) -> Option<Vec<TransreptionStep>> {
    select_transreptor(root.as_ref(), from, to)
}

/// Convenience: [`select_transreptor_with`] over an `Arc<dyn Space>` root.
pub fn select_transreptor_in_with(
    root: &Arc<dyn Space>,
    from: &str,
    to: &str,
    policy: &TransreptionPolicy,
) -> Option<Vec<TransreptionStep>> {
    select_transreptor_with(root.as_ref(), from, to, policy)
}

/// The placeholder each `{var}` takes when a template pattern is probe-expanded into a
/// concrete IRI for `Meta` resolution (see [`describe_entry`]). The value is arbitrary:
/// `describe()` does not depend on bindings, and [`describe_entry`]'s identity guard
/// catches the case where the probe IRI resolves elsewhere. Arbitrary to the walk, not to
/// a grammar: one whose `match_iri` validates its captures refuses this value and drops
/// its own endpoint from every walk ([`Grammar::match_iri`](crate::Grammar::match_iri),
/// ledger #70).
const PROBE: &str = "probe";

/// Infallible probe for single-target lookups and transreptor selection.
/// Both this path and [`describe_entry_outcome`] use `resolve_probe` in the empty chain
/// and hand back the resolution — unless it is a hit on ⊥
/// ([`Endpoint::is_limiter`](crate::Endpoint::is_limiter)), which is `None` exactly
/// as a miss is. A [`Limit`](crate::Limit) ahead of a member carves a family out of
/// what resolution reaches; enumeration cannot see that (a pattern list cannot decide
/// membership of a template in a grammar's family), so the walks decide it here, per
/// name, by the same resolution the kernel would perform. Without this the catalog
/// would describe a hole and the manifold would offer a name the kernel refuses —
/// the over-offer R2.3 forbids.
///
/// ★ **And where a forwarder is described by its TARGET** (ledger #2513): a hit whose
/// endpoint [`forwards`](crate::Endpoint::forwards) comes back with that endpoint standing
/// behind the projection of its target's contract (`forward.rs`), the target resolved in
/// this same space, following at most `MAX_FORWARDS` forwards. The fallible walk
/// uses the same projection only after obtaining both contracts.
pub(crate) fn probe(space: &dyn Space, iri: Iri) -> Option<Resolved> {
    probe_within(space, iri, crate::forward::MAX_FORWARDS)
}

/// [`probe`], following at most `forwards` more forwards.
fn probe_within(space: &dyn Space, iri: Iri, forwards: usize) -> Option<Resolved> {
    let mut resolved = resolve_probe(space, iri).ok()?;
    if let Some(forward) = resolved.endpoint.forwards() {
        let target = forwards
            .checked_sub(1)
            .and_then(|left| probe_within(space, forward.target.clone(), left))
            .map(|target| target.endpoint.describe());
        let description =
            crate::forward::project(&forward, resolved.endpoint.describe(), target.as_ref());
        resolved.endpoint = Arc::new(crate::forward::Projected {
            inner: resolved.endpoint,
            description,
        });
    }
    Some(resolved)
}

/// A space entry's self-description, with how its pattern names the endpoint: `None`
/// for an exact, directly resolvable IRI; `Some(vars)` for a URI-template pattern
/// whose variables must be supplied (as `Binding`-source arguments) to form one.
/// What [`describe_entry`] answers.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct EntryDescription {
    /// The bound endpoint's `describe()`.
    pub description: Description,
    /// The template's variable names, in the order the pattern states them, when the
    /// pattern is a template grammar; `None` for an exact IRI.
    pub template_vars: Option<Vec<String>>,
}

/// Describe one space entry — the shared step of every `entries → Meta → describe`
/// walk (catalog, selection, validate's id lookup), exported so a walk outside the
/// kernel (a module's cards, a test sweeping every action a space binds) runs the
/// kernel's own rule rather than a copy that drifts (ledger #52, #73). It works on any
/// [`Space`], not only a kernel's root; over a kernel,
/// [`Kernel::describe_pattern`](crate::Kernel::describe_pattern) is the same walk by
/// pattern. An exact pattern IS the IRI to
/// `Meta`-resolve. A template pattern (`urn:file:{path}`) is not an IRI at all, so it is
/// **probe-expanded**: each `{var}` takes a placeholder, and the concrete probe IRI is
/// resolved the normal way — reaching the same endpoint the template binds, since
/// `describe()` does not depend on bindings. Resolution is first-match-wins, so a probe
/// IRI *could* land on a different binding; such a hit is discarded (better invisible
/// than misdescribed). `None` for patterns that are neither parseable IRIs nor parseable
/// templates, and for misses.
///
/// The guard takes **either witness**: the resolved endpoint's `name()`, or the id of the
/// description it hands back — the very artifact about to be attached to this pattern.
/// One witness is not enough, because over a **mounted** space they are not equally
/// authoritative. A mount resolves nothing locally: it always hits with a forwarder whose
/// `name()` is the client's *guess*, replayed from the remote's pattern STRINGS
/// first-match-wins and blind to the remote's real grammar semantics (ikigai-browse's PR
/// row rejects an `n` spanning a `:`, which no pattern string can express). The forwarder's
/// `describe()` is a Meta round-trip to the remote — its own answer for that very IRI —
/// so the description is right where the label is wrong. On a name-only guard the two
/// PR-grain rows (`…:pr:{n}:explain`, `…:pr:{n}:review`) were swallowed by the shorter
/// `…:pr:{n}` sibling's guess and vanished from every mounted manifold and MCP tool list,
/// while resolving correctly through the REPL.
///
/// A name a [`Limit`](crate::Limit) carves out is `None` here, as it is unresolved on
/// the issue path. And a grammar whose `match_iri` validates its captures refuses the
/// placeholder and is `None` too: match the shape and validate in the endpoint
/// ([`Grammar::match_iri`](crate::Grammar::match_iri)).
///
/// Sweeping every action a space binds is `entries()` and this, nothing else: no
/// hand-written expansion of the template variables.
///
/// ```
/// use ikigai_core::{
///     describe_entry, ArgSpec, Description, EndpointSpace, Exact, FnEndpoint, ReprType,
///     Representation, Space, UriTemplate, Verb,
/// };
///
/// fn door(id: &'static str, description: Description) -> FnEndpoint {
///     FnEndpoint::new(id, move |_| {
///         Ok(Representation::new(ReprType::new("text/plain"), id.as_bytes().to_vec()))
///     })
///     .with_description(description)
/// }
/// let space = EndpointSpace::new()
///     .bind(
///         Exact::new("urn:example:items"),
///         door("items", Description::new("items").verb(Verb::Source)),
///     )
///     .bind(
///         UriTemplate::parse("urn:example:{ledger}:item:{id}").unwrap(),
///         door(
///             "item",
///             Description::new("item")
///                 .verb(Verb::Source)
///                 .verb(Verb::Sink)
///                 .input(ArgSpec::new("ledger").binding())
///                 .input(ArgSpec::new("id").binding()),
///         ),
///     );
///
/// let mut actions = Vec::new();
/// for entry in space.entries().unwrap() {
///     let described = describe_entry(&space, &entry).expect("every door describes itself");
///     for spec in described.description.action_specs() {
///         actions.push(format!("{} {:?}", described.description.id, spec.verb));
///     }
///     if entry.pattern.contains('{') {
///         assert_eq!(
///             described.template_vars,
///             Some(vec!["ledger".to_string(), "id".to_string()])
///         );
///     } else {
///         assert_eq!(described.template_vars, None);
///     }
/// }
/// actions.sort();
/// assert_eq!(actions, ["item Sink", "item Source", "items Source"]);
/// ```
pub fn describe_entry(root: &dyn Space, entry: &SpaceEntry) -> Option<EntryDescription> {
    describe_entry_outcome(root, entry).described()
}

fn resolve_probe(space: &dyn Space, iri: Iri) -> Result<Resolved, Absence> {
    match space.resolve(&Request::new(Verb::Meta, iri), &Scope::empty()) {
        Resolution::Hit(hit) if hit.endpoint.is_limiter() => Err(Absence::Limited),
        Resolution::Hit(hit) => Ok(hit),
        Resolution::Miss => Err(Absence::Unbound),
    }
}

// The infallible probe also serves single-target lookups. During enumeration,
// project only confirmed contracts and pass failures through every forward. A target that
// is not there is an answer, not a failure: the forwarder keeps its own contract.
fn describe_hit(space: &dyn Space, hit: &Resolved, remaining: usize) -> DescribeOutcome {
    let own = hit.endpoint.describe_outcome();
    let DescribeOutcome::Described(description) = own else {
        return own;
    };
    let Some(forward) = hit.endpoint.forwards() else {
        return DescribeOutcome::Described(description);
    };
    // A target past the bound and one that resolves to nothing are the same to a reader:
    // the forwarder is bound either way, so it keeps its own contract and its row, as it
    // does in `probe_within`.
    let next = remaining.checked_sub(1).and_then(|left| {
        let target = resolve_probe(space, forward.target.clone()).ok()?;
        Some((target, left))
    });
    let Some((target, left)) = next else {
        return DescribeOutcome::Described(crate::forward::project(&forward, description, None));
    };
    match describe_hit(space, &target, left) {
        // A name its peer says is missing is a name that is missing: the same row, for as
        // long as the peer's answer stands.
        DescribeOutcome::Absent(_, persistence) => {
            let caching = description.contract_caching;
            let mut kept = crate::forward::project(&forward, description, None);
            kept.contract_caching = caching.most_restrictive(persistence.caching());
            DescribeOutcome::Described(kept)
        }
        outcome => {
            outcome.map(|target| crate::forward::project(&forward, description, Some(&target)))
        }
    }
}

/// Describe one enumerated door through the binding resolution actually reaches.
/// An exact name that is missed is absent: it is the name that was asked. A listed template
/// that refuses the probe name, here or at a peer, is unprobeable: it may answer others.
/// Only a confirmed contract can supply the identity for a template match.
pub fn describe_entry_outcome(root: &dyn Space, entry: &SpaceEntry) -> EntryOutcome {
    describe_entry_narrowed(root, entry).0
}

/// [`describe_entry_outcome`], with the narrowing the door was found under (ledger #5674):
/// what a walk that offers actions by capability narrows the capability by, row by row.
pub(crate) fn describe_entry_narrowed(
    root: &dyn Space,
    entry: &SpaceEntry,
) -> (EntryOutcome, crate::narrow::Narrowing) {
    let mut narrowing = crate::narrow::Narrowing::default();
    let outcome = describe_entry_found(root, entry, &mut narrowing);
    (outcome, narrowing)
}

fn describe_entry_found(
    root: &dyn Space,
    entry: &SpaceEntry,
    narrowing: &mut crate::narrow::Narrowing,
) -> EntryOutcome {
    let unprobeable = EntryOutcome::Unresolved(Unresolved::new(UnresolvedReason::Unprobeable));
    let (iri, template_vars) = if let Ok(iri) = Iri::parse(&entry.pattern) {
        (iri, None)
    } else {
        let Ok(template) = UriTemplate::parse(&entry.pattern) else {
            return EntryOutcome::Absent(Absence::Malformed, Persistence::UntilRebind);
        };
        let vars: Vec<String> = template.variables().map(str::to_string).collect();
        if vars.is_empty() {
            return EntryOutcome::Absent(Absence::Malformed, Persistence::UntilRebind);
        }
        let mut bindings = Bindings::new();
        for var in &vars {
            bindings.insert(var.clone(), PROBE);
        }
        let Some(iri) = template.expand(&bindings).and_then(|s| Iri::parse(s).ok()) else {
            return unprobeable;
        };
        (iri, Some(vars))
    };
    // A miss proves an exact name absent. For a template it says only that the probe name was
    // refused, so what the template offers stays unknown, as long as the miss itself stands.
    let missed = |reason: Absence, persistence: Persistence| {
        if template_vars.is_some() && reason == Absence::Unbound {
            let mut refused = Unresolved::new(UnresolvedReason::Unprobeable);
            refused.persistence = persistence;
            return EntryOutcome::Unresolved(refused);
        }
        EntryOutcome::Absent(reason, persistence)
    };
    let hit = match resolve_probe(root, iri) {
        Ok(hit) => hit,
        Err(reason) => return missed(reason, Persistence::UntilRebind),
    };
    narrowing.clone_from(hit.narrowing());
    let outcome = describe_hit(root, &hit, crate::forward::MAX_FORWARDS);
    if template_vars.is_some()
        && hit.endpoint.name() != entry.endpoint
        && !matches!(&outcome, DescribeOutcome::Described(d) if d.id == entry.endpoint)
    {
        // No witness that this is the listed door. The verdict rests on what the endpoint
        // answered, so it stands no longer than that answer: a mount that lists its peer's
        // ids and times out once must be asked again, not left out until a rebind.
        let mut unprobeable = Unresolved::new(UnresolvedReason::Unprobeable);
        unprobeable.persistence = Persistence::within(outcome.caching());
        return EntryOutcome::Unresolved(unprobeable);
    }
    match outcome {
        DescribeOutcome::Described(description) => EntryOutcome::Described(EntryDescription {
            description,
            template_vars,
        }),
        DescribeOutcome::Unresolved(failure) => EntryOutcome::Unresolved(failure),
        DescribeOutcome::Absent(reason, persistence) => missed(reason, persistence),
    }
}

/// The same rows and bounds feed both consumers, before filtering or deduplication.
pub(crate) struct Walk {
    pub rows: Vec<(SpaceEntry, EntryOutcome)>,
    /// The narrowing each row's door was found under, by position (ledger #5674): empty
    /// lists, unallocated, for every door no `Narrow` encloses.
    pub narrowings: Vec<crate::narrow::Narrowing>,
    pub gaps: Vec<Gap>,
    pub caching: ContractCaching,
    /// The tightest bound of what the walk FAILED to read (ledger #5548): every gap and
    /// every row that is not a description. A described door's own contract caching is
    /// not in it, so a selection over healthy doors stays `UntilRebind`.
    pub failures: ContractCaching,
}

impl Walk {
    /// Whether a name missing from the rows is a name that is not there: every space
    /// listed all its doors, and no listed door's contract is unknown.
    pub(crate) fn is_complete(&self) -> bool {
        self.gaps.is_empty()
            && !self
                .rows
                .iter()
                .any(|(_, outcome)| matches!(outcome, EntryOutcome::Unresolved(_)))
    }
}

pub(crate) fn walk(root: &dyn Space) -> Walk {
    walk_where(root, |_| true)
}

/// [`walk`] over the entries `wanted` keeps; the others are never described.
fn walk_where(root: &dyn Space, wanted: impl Fn(&SpaceEntry) -> bool) -> Walk {
    let listing = root.enumerate();
    let mut caching = ContractCaching::UntilRebind;
    for gap in &listing.gaps {
        caching = caching.most_restrictive(gap.caching());
    }
    let mut failures = caching;
    let mut narrowings = Vec::with_capacity(listing.entries.len());
    let rows = listing
        .entries
        .into_iter()
        .filter(|entry| wanted(entry))
        .map(|entry| {
            let (outcome, narrowing) = describe_entry_narrowed(root, &entry);
            caching = caching.most_restrictive(outcome.caching());
            if !matches!(outcome, EntryOutcome::Described(_)) {
                failures = failures.most_restrictive(outcome.caching());
            }
            narrowings.push(narrowing);
            (entry, outcome)
        })
        .collect();
    Walk {
        rows,
        narrowings,
        gaps: listing.gaps,
        caching,
        failures,
    }
}

/// Whether a template action is drivable from its declared contract: every template
/// variable must be a declared `Binding`-source input ([`ArgSpec::binding`]
/// (crate::ArgSpec::binding)), so a caller — engine, MCP projection, agent — knows to
/// substitute it into the pattern to form the concrete IRI. A template variable that is
/// undeclared (or declared as a by-value argument) leaves the IRI unconstructible from
/// the contract alone, so the action stays out of the manifold — the same principle that
/// keeps untyped required inputs out of typed selection.
fn template_drivable(action: &crate::describe::ActionSpec, vars: &[String]) -> bool {
    vars.iter().all(|var| {
        action
            .inputs
            .iter()
            .any(|i| i.name == *var && i.source == InputSource::Binding)
    })
}

/// One selected action — a (door, verb) pair whose contract the query satisfied: its
/// required capability scopes are allowed, its verb/output fit the asked-for shape, and its
/// required typed inputs are satisfiable by the present RDF classes.
///
/// A match has two identities (ledger #948): its own, [`match_iri`](Self::match_iri) —
/// one per door and verb, the subject of its row in `urn:kernel:actions` — and its
/// contract's, [`action`](Self::action), which is content-addressed, so two doors
/// serving identical contracts share it and a mounted copy with a different contract
/// does not. Neither is named after the endpoint's id alone: an id is not unique in a
/// kernel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionMatch {
    /// The bound pattern — what you invoke. For an exact grammar this is the endpoint's
    /// resolvable IRI; for a template grammar it is the URI-template pattern itself
    /// (`urn:file:{path}`), whose `Binding`-source arguments substitute in to form the
    /// concrete IRI.
    pub endpoint: String,
    /// The endpoint's description id (the catalog subject is `urn:ikigai:endpoint:{id}`).
    /// Not unique: a mounted copy and a second door carry the same id.
    pub id: String,
    /// The matched verb.
    pub verb: Verb,
    /// The contract's content-addressed IRI
    /// ([`ActionSpec::contract_iri`](crate::ActionSpec::contract_iri),
    /// `urn:ikigai:contract:{id}:{verb}:b3:{hex}`) — joins this match to the full
    /// contract in the catalog graph, where the manifold says `ik:contract`. Until core
    /// 0.1.91 this was `urn:ikigai:endpoint:{id}:action:{verb}`, which every copy of an id
    /// shared.
    pub action: String,
    /// The capability scopes the action requires (all satisfied by the query's capability).
    pub requires: Vec<String>,
    /// How many *optional typed* inputs the present classes could not fill — the v1
    /// ranking: fewer = a better-fitted match.
    pub missing_optional: usize,
    /// Whether a resend of the action is safe, and under which key (ledger #3381): the
    /// contract's [`ActionSpec::resend`](crate::ActionSpec::resend). `None` is not safe.
    pub resend: Option<crate::describe::Resend>,
    /// The inputs the action offers that the query's capability may not use (ledger #4814):
    /// input name, then the scopes it lacks, each declared by [`ArgSpec::requires`](crate::ArgSpec::requires).
    /// The action is still offered (its own `requires` are satisfied) and the input is not
    /// hidden: the contract is one thing whoever asks. Empty for a caller that holds every
    /// input's scopes, and for a query with no capability.
    pub unavailable: Vec<(String, Vec<String>)>,
}

impl ActionMatch {
    /// This match's own IRI, one per door and verb:
    /// `urn:ikigai:match:{verb}:{pattern}` (see [`crate::match_iri`]). The subject of
    /// its `ik:ActionMatch` row in `urn:kernel:actions`, and accepted by
    /// `urn:kernel:validate`'s `action=`.
    ///
    /// ```
    /// use ikigai_core::{ActionMatch, ActionSpec, Verb};
    ///
    /// let m = ActionMatch {
    ///     endpoint: "urn:file:{path}".to_string(),
    ///     id: "file".to_string(),
    ///     verb: Verb::Source,
    ///     action: ActionSpec::new(Verb::Source).contract_iri("file"),
    ///     requires: Vec::new(),
    ///     missing_optional: 0,
    ///     resend: None,
    ///     unavailable: Vec::new(),
    /// };
    /// assert_eq!(m.match_iri(), "urn:ikigai:match:source:urn:file:%7Bpath%7D");
    /// ```
    pub fn match_iri(&self) -> String {
        crate::contract::match_iri(self.verb, &self.endpoint)
    }
}

/// A selection query — every axis optional, so the degenerate query lists the caller's
/// whole capability-scoped action manifold ("what can I do at all?"). Set
/// [`fitted_only`](Self::fitted_only) to ask only what fits the classes in `present`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ActionQuery<'a> {
    /// RDF classes present in the context. Empty = no type filter unless `fitted_only`.
    pub present: &'a [&'a str],
    /// Only actions with this verb.
    pub verb: Option<Verb>,
    /// Only actions that can produce this media type. Compared as a media type, not a
    /// string: the essence (`type/subtype`) case-insensitively, and a parameter only
    /// when this asks for one, so `text/turtle` matches a declared
    /// `text/turtle;charset=utf-8`, and `text/turtle;charset=utf-8` matches a declared
    /// `text/turtle` but not a declared `text/turtle;charset=iso-8859-1`.
    pub want: Option<&'a str>,
    /// The caller's capability: actions whose `requires` it does not satisfy are NOT
    /// offered. This is the same [`Capability::satisfies`](crate::Capability::satisfies)
    /// check enforcement uses at invoke time — selection is a pre-flight of enforcement, never a
    /// substitute — so an attenuated agent's manifold simply lacks what it may not do.
    /// `None` = no capability filter (equivalent to root).
    pub capability: Option<&'a crate::Capability>,
    /// Only actions fitted to the present classes. Defaults to false. When true, omit
    /// input-free actions and return no matches if `present` is empty.
    pub fitted_only: bool,
}

/// Find endpoints in `root` whose required inputs are *fully typed and satisfiable* by
/// `present` — the RDF classes available in a context. An endpoint is a **fitted** match
/// iff it has at least one required input and **every** required input declares an
/// [`ArgSpec::class`](crate::ArgSpec) that appears in `present`. This is
/// [`select_transreptor`]'s sibling at the RDF-class level — "given these typed entities,
/// what can I do with them?" — the seed of layer action-inference. Optional inputs are
/// ignored; required inputs without a declared class make an endpoint un-inferable (it can't
/// be driven from the present types alone), so it's excluded. Capability-scoping — offering
/// only what the caller may invoke — composes on top and is **not** applied here.
///
/// An endpoint that declares **no inputs at all** needs nothing, so it is satisfiable under
/// any binding set (ledger #271) — but it says nothing about the present entities, so it is
/// offered only **beside a fitted match**, after every one of them. A `present` that fits
/// nothing answers nothing: "no action fits these types" stays sayable. An empty `present`
/// applies no type filter at all and lists every endpoint.
///
/// ```
/// use ikigai_core::{
///     select_action, ActionSpec, ArgSpec, Description, EndpointSpace, Exact, FnEndpoint,
///     ReprType, Representation, Verb,
/// };
///
/// const PERSON: &str = "https://schema.org/Person";
/// let endpoint = |id: &'static str, description: Description| {
///     FnEndpoint::new(id, |_inv| {
///         Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
///     })
///     .with_description(description)
/// };
/// let space = EndpointSpace::new()
///     // greet(Person): a fitted match whenever a Person is present.
///     .bind(
///         Exact::new("urn:demo:greet"),
///         endpoint(
///             "greet",
///             Description::new("greet")
///                 .verb(Verb::Source)
///                 .input(ArgSpec::new("who").class(PERSON)),
///         ),
///     )
///     // info: declares no inputs, so it needs nothing.
///     .bind(
///         Exact::new("urn:demo:info"),
///         endpoint("info", Description::new("info").action(ActionSpec::new(Verb::Source))),
///     );
/// let offered = |present: &[&str]| -> Vec<String> {
///     select_action(&space, present)
///         .into_iter()
///         .map(|m| m.endpoint)
///         .collect()
/// };
///
/// // A fitted match first, then the input-free one.
/// assert_eq!(offered(&[PERSON]), ["urn:demo:greet", "urn:demo:info"]);
/// // Nothing fits: nothing is offered, the input-free action included.
/// assert!(offered(&["urn:no:Such"]).is_empty());
/// ```
pub fn select_action(root: &dyn Space, present: &[&str]) -> Vec<ActionMatch> {
    select_action_bounded(root, present).0
}

/// [`select_action`] beside the bound of what its walk FAILED to read
/// ([`ActionWalk::failures`], ledger #5548), as the persistence of the answer.
pub(crate) fn select_action_bounded(
    root: &dyn Space,
    present: &[&str],
) -> (Vec<ActionMatch>, Persistence) {
    let query = ActionQuery {
        present,
        ..Default::default()
    };
    // The historical per-endpoint view: dedup the per-action matches by endpoint.
    let walk = select_actions_walk(root, &query);
    let mut matches = walk.matches;
    let mut seen = std::collections::BTreeSet::new();
    matches.retain(|m| seen.insert(m.endpoint.clone()));
    (matches, Persistence::within(walk.failures))
}

/// The action-level selection funnel: walk every bound endpoint's normalized per-verb
/// contracts ([`Description::action_specs`]) and keep the actions the query satisfies —
/// capability first (the caller never sees what it may not invoke), then verb, then the
/// wanted output type, then type-satisfiability of required inputs. Ordered
/// best-fitted-first ([`ActionMatch::missing_optional`], then endpoint/verb for
/// determinism).
///
/// When `present` is non-empty, an action that declares no inputs at all is trivially
/// satisfiable (ledger #271), but it is offered only when at least one FITTED match (an
/// action whose required inputs are all typed and present) survives every other filter,
/// and then after every fitted match. A fitted match the capability, verb or `want=`
/// filter removed does not count, so it cannot unlock the input-free actions. With no
/// fitted match the answer is empty. When `present` is empty there is no type filter and
/// no such rule: every action the other filters keep is offered, best-fitted-first.
/// With [`ActionQuery::fitted_only`], input-free actions are never offered. An empty
/// `present` then returns nothing because no action can fit without a class.
///
/// ```
/// use std::sync::Arc;
/// use ikigai_core::{ActionQuery, ArgSpec, Description, EndpointSpace, Exact,
///     FnEndpoint, Kernel, ReprType, Representation, Verb};
///
/// let endpoint = |id, description| {
///     FnEndpoint::new(id, |_| Ok(Representation::new(ReprType::new("text/plain"), vec![])))
///         .with_description(description)
/// };
/// let person = "https://schema.org/Person";
/// let space = EndpointSpace::new()
///     .bind(Exact::new("urn:demo:greet"), endpoint("greet",
///         Description::new("greet").verb(Verb::Source)
///             .input(ArgSpec::new("who").class(person))))
///     .bind(Exact::new("urn:demo:help"), endpoint("help",
///         Description::new("help").verb(Verb::Source)));
/// let kernel = Kernel::new(Arc::new(space));
/// let matches = kernel.select_actions(&ActionQuery {
///     present: &[person],
///     fitted_only: true,
///     ..Default::default()
/// });
/// assert_eq!(matches.len(), 1);
/// assert_eq!(matches[0].endpoint, "urn:demo:greet");
/// ```
pub fn select_actions(root: &dyn Space, query: &ActionQuery) -> Vec<ActionMatch> {
    select_actions_walk(root, query).matches
}

/// A capability-filtered selection and the completeness of its underlying walk.
/// No missing door, count, peer, or failure detail is exposed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ActionWalk {
    /// Confirmed actions satisfying the query.
    pub matches: Vec<ActionMatch>,
    /// False if a space could not enumerate or any description remains unresolved.
    pub complete: bool,
    /// Tightest bound across the entire walk, including filtered contracts.
    pub caching: ContractCaching,
    /// The tightest bound of what the walk FAILED to read (ledger #5548): an unresolved
    /// description, a peer's bounded "not found", a listing gap. `UntilRebind` when
    /// every door was described, whatever their own contract caching says.
    pub failures: ContractCaching,
}

/// Select actions and report whether the walk had enough evidence to establish absence.
pub fn select_actions_walk(root: &dyn Space, query: &ActionQuery) -> ActionWalk {
    let walk = walk(root);
    let complete = walk.is_complete();
    // Each match beside whether it was offered only because it needs nothing, which
    // ranks it last: it says nothing about the present entities.
    let mut matches: Vec<(bool, ActionMatch)> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for ((entry, outcome), narrowing) in walk.rows.into_iter().zip(walk.narrowings) {
        let Some(described) = outcome.described() else {
            continue;
        };
        // A door under a `Narrow` is offered as far as the narrowed capability allows
        // (ledger #5674), the one dispatch judges it by.
        let narrowed = query
            .capability
            .and_then(|capability| narrowing.apply(capability));
        let capability = narrowed.as_ref().or(query.capability);
        let description = described.description;
        if query.fitted_only && query.present.is_empty() {
            continue;
        }
        for action in description.action_specs() {
            if let Some(vars) = &described.template_vars {
                if !template_drivable(&action, vars) {
                    continue;
                }
            }
            if let Some(verb) = query.verb {
                if action.verb != verb {
                    continue;
                }
            }
            if let Some(want) = query.want {
                if !action.outputs.iter().any(|o| output_fits_want(o, want)) {
                    continue;
                }
            }
            if let Some(capability) = capability {
                if !action
                    .requires
                    .iter()
                    .all(|scope| cap_satisfies(capability, scope))
                {
                    continue;
                }
            }
            let argless = !query.present.is_empty() && action.inputs.is_empty();
            if query.fitted_only && argless {
                continue;
            }
            if !query.present.is_empty() && !spec_satisfiable(&action, query.present) {
                continue;
            }
            // An action nobody can call is not offered (ledger #41): a required input, or
            // every member of a required group, whose enumeration is declared and empty.
            if !callable(&action) {
                continue;
            }
            let missing_optional = action
                .inputs
                .iter()
                .filter(|i| !i.required)
                .filter(|i| {
                    i.class
                        .as_deref()
                        .is_some_and(|c| !query.present.contains(&c))
                })
                .count();
            // One match per door and verb: a pattern two members both enumerate is
            // served by the first, which is the one described, so a second row would
            // repeat it under the same match IRI.
            if !seen.insert((entry.pattern.clone(), action.verb as u8)) {
                continue;
            }
            matches.push((
                argless,
                ActionMatch {
                    endpoint: entry.pattern.clone(),
                    id: description.id.clone(),
                    verb: action.verb,
                    action: action.contract_iri(&description.id),
                    requires: action.requires.clone(),
                    missing_optional,
                    resend: action.resend.clone(),
                    unavailable: capability
                        .map(|capability| {
                            action
                                .inputs
                                .iter()
                                .filter(|i| i.source == crate::describe::InputSource::Argument)
                                .filter_map(|i| {
                                    let lacked: Vec<String> = i
                                        .requires
                                        .iter()
                                        .filter(|scope| !cap_satisfies(capability, scope))
                                        .cloned()
                                        .collect();
                                    (!lacked.is_empty()).then(|| (i.name.clone(), lacked))
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                },
            ));
        }
    }
    // An input-free action rides on a real fit: it says nothing about the present
    // entities, so offering it alone would answer a query that fits nothing and hide that
    // nothing fits (ledger #271). Every filter has already run, so a fitted match the
    // caller may not invoke is gone and unlocks nothing. With `present` empty no match is
    // marked, so this keeps everything.
    if matches.iter().all(|(argless, _)| *argless) {
        matches.clear();
    }
    matches.sort_by(|(a_argless, a), (b_argless, b)| {
        (*a_argless, a.missing_optional, &a.endpoint, a.verb as u8).cmp(&(
            *b_argless,
            b.missing_optional,
            &b.endpoint,
            b.verb as u8,
        ))
    });
    ActionWalk {
        matches: matches.into_iter().map(|(_, m)| m).collect(),
        complete,
        caching: walk.caching,
        failures: walk.failures,
    }
}

/// Whether `capability` satisfies one required scope — [`Capability::allows`] for a plain
/// scope, or, for a `…:*` wildcard, "holds ANY grant under this prefix". The wildcard is
/// how parameterized capability grammars (`urn:cap:net:<host-rule>`,
/// `urn:cap:fs:<action>:<path>`) annotate their actions: no single static IRI names what
/// they require, because authorization depends on the argument (which selection doesn't
/// have yet). Offering-level semantics only — enforcement at invoke time still checks the
/// exact target against the ACL.
///
/// "Any grant" is literally any HELD SCOPE under the prefix, exclusions included
/// ([`crate::is_deny_scope`]): a holder of only `urn:cap:fs:read:-/secret` satisfies
/// `urn:cap:fs:read:*` and is offered the action, which the module then refuses for every
/// path (no allow covers it). Deliberate (ledger #858): the floor only over-offers to a
/// holder who can reach nothing, and filtering exclusions out here would make the
/// manifold's answer depend on a second reading of the grammar the module owns.
pub(crate) fn cap_satisfies(capability: &crate::Capability, scope: &str) -> bool {
    match scope.strip_suffix('*') {
        Some(prefix) => match capability.scopes() {
            None => true, // root
            Some(held) => held.iter().any(|s| s.starts_with(prefix)),
        },
        None => capability.allows(scope),
    }
}

/// Whether a declared output media type fits a `want=` — compared as MEDIA TYPES, not
/// strings (ledger #16): the essence (`type/subtype`) case-insensitively, whitespace
/// ignored, so `text/turtle` and `Text/Turtle ;charset=utf-8` are one type. Parameters
/// are ignored unless the want ASKS for one; then a declaration stating a DIFFERENT
/// value for it is out, and one stating none is in (it does not contradict the ask —
/// the essence is what an output declaration is about). Values compare after unquoting,
/// `charset` case-insensitively (RFC 9110 §8.3.2), every other parameter exactly.
fn output_fits_want(declared: &str, want: &str) -> bool {
    media_types_agree(declared, want)
}

/// Whether every required input of `action` declares a class present in `present`, with
/// at least one required input (a FITTED action) — or whether `action` declares no inputs
/// at all, which needs nothing and so is satisfiable by any `present` (ledger #271). The
/// second kind is satisfiable but not offered on its own: [`select_actions`] drops it
/// unless a fitted match survives beside it and the query allows input-free actions. An action with only
/// OPTIONAL inputs is still not inferable.
///
/// An [`ExactlyOne`](crate::GroupKind::ExactlyOne) or
/// [`AtLeastOne`](crate::GroupKind::AtLeastOne) group is a required slot too: it is
/// satisfied when at least one member declares a class present in `present`, and it makes
/// the action FITTED like a required input does.
fn spec_satisfiable(action: &crate::describe::ActionSpec, present: &[&str]) -> bool {
    if action.inputs.is_empty() {
        return true;
    }
    let class_present = |input: &crate::describe::ArgSpec| {
        input
            .class
            .as_deref()
            .is_some_and(|class| present.contains(&class))
    };
    let mut has_required = false;
    for input in action.inputs.iter().filter(|i| i.required) {
        has_required = true;
        if !class_present(input) {
            return false;
        }
    }
    for group in action.groups.iter().filter(|g| {
        matches!(
            g.kind,
            crate::GroupKind::ExactlyOne | crate::GroupKind::AtLeastOne
        )
    }) {
        has_required = true;
        let satisfied = group.members.iter().any(|member| {
            action
                .inputs
                .iter()
                .any(|input| input.name == *member && class_present(input))
        });
        if !satisfied {
            return false;
        }
    }
    has_required
}

/// Whether any call could satisfy `action`'s contract: false when a required by-value
/// input, or every member of an [`ExactlyOne`](crate::GroupKind::ExactlyOne) or
/// [`AtLeastOne`](crate::GroupKind::AtLeastOne) group, declares an EMPTY enumeration and so
/// accepts no value (ledger #41).
fn callable(action: &crate::describe::ActionSpec) -> bool {
    let accepts_nothing =
        |input: &crate::describe::ArgSpec| input.is_enumerated() && input.one_of.is_empty();
    let required_dead = action
        .inputs
        .iter()
        .any(|i| i.required && i.source == InputSource::Argument && accepts_nothing(i));
    let group_dead = action.groups.iter().any(|g| {
        matches!(
            g.kind,
            crate::GroupKind::ExactlyOne | crate::GroupKind::AtLeastOne
        ) && g.members.iter().all(|m| {
            action
                .inputs
                .iter()
                .find(|i| i.name == *m)
                .is_some_and(accepts_nothing)
        })
    });
    !required_dead && !group_dead
}

/// Convenience: select actions over an `Arc<dyn Space>` root (as a kernel holds).
pub fn select_action_in(root: &Arc<dyn Space>, present: &[&str]) -> Vec<ActionMatch> {
    select_action(root.as_ref(), present)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::describe::Description;
    use crate::endpoint::{Endpoint, FnEndpoint};
    use crate::grammar::Exact;
    use crate::repr::{ReprType, Representation};
    use crate::space::EndpointSpace;

    /// A stub transreptor: declares from/to (auto-invocable: content + as), does nothing.
    fn transreptor(id: &'static str, from: &[&str], to: &[&str]) -> FnEndpoint {
        FnEndpoint::new(id, |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(
            Description::new(id)
                .verb(Verb::Source)
                .input(crate::describe::ArgSpec::new("content"))
                .input(crate::describe::ArgSpec::new("as"))
                .transreptor(from.iter().copied(), to.iter().copied()),
        )
    }

    fn space() -> EndpointSpace {
        EndpointSpace::new()
            // turtle <-> rdf/xml, n-triples, html (an rdf-transrept-like hub)
            .bind(
                Exact::new("urn:rdf:transrept"),
                transreptor(
                    "rdf",
                    &[
                        "text/turtle",
                        "application/rdf+xml",
                        "application/n-triples",
                    ],
                    &[
                        "text/turtle",
                        "application/rdf+xml",
                        "application/n-triples",
                        "text/html",
                    ],
                ),
            )
            // a plain (non-transreptor) endpoint — must be ignored
            .bind(
                Exact::new("urn:test:to-upper"),
                FnEndpoint::new("to-upper", |_inv| {
                    Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
                }),
            )
    }

    /// Ledger #1547: a group is a required slot to both selection readers, and
    /// `is_auto_invocable` reads the Source action, not the flat inputs alone.
    #[test]
    fn selection_reads_input_groups_as_required_slots() {
        use crate::describe::{ActionSpec, ArgSpec, InputGroup};
        const PERSON: &str = "https://schema.org/Person";
        const ORG: &str = "https://schema.org/Organization";
        let piped = Description::new("lift")
            .verb(Verb::Source)
            .input(ArgSpec::new("content").optional())
            .input(ArgSpec::new("in").optional())
            .group(InputGroup::exactly_one(["content", "in"]).pipe("content"));
        assert!(is_auto_invocable(&piped));
        let parameterized = Description::new("xslt")
            .verb(Verb::Source)
            .input(ArgSpec::new("content"))
            .input(ArgSpec::new("stylesheet").optional())
            .input(ArgSpec::new("style").optional())
            .group(InputGroup::exactly_one(["stylesheet", "style"]));
        assert!(!is_auto_invocable(&parameterized));
        // A per-verb contract answers like a flat one.
        let per_verb = Description::new("xslt").action(
            ActionSpec::new(Verb::Source)
                .input(ArgSpec::new("content"))
                .input(ArgSpec::new("stylesheet")),
        );
        assert!(!is_auto_invocable(&per_verb));

        let greet = ActionSpec::new(Verb::Source)
            .input(ArgSpec::new("who").class(PERSON).optional())
            .input(ArgSpec::new("org").class(ORG).optional())
            .group(InputGroup::at_least_one(["who", "org"]));
        assert!(spec_satisfiable(&greet, &[PERSON]));
        assert!(spec_satisfiable(&greet, &[ORG]));
        assert!(!spec_satisfiable(&greet, &["urn:other"]));
        // Without the group, two optional inputs are not inferable at all.
        let loose = ActionSpec {
            groups: Vec::new(),
            ..greet.clone()
        };
        assert!(!spec_satisfiable(&loose, &[PERSON]));
    }

    /// Ledger #41: an action whose required input accepts no value is not offered.
    #[test]
    fn an_action_nobody_can_call_is_not_offered() {
        use crate::describe::{ActionSpec, ArgSpec, InputGroup};
        let none: Vec<String> = Vec::new();
        let dead =
            ActionSpec::new(Verb::Source).input(ArgSpec::new("provider").one_of(none.clone()));
        assert!(!callable(&dead));
        let optional = ActionSpec::new(Verb::Source)
            .input(ArgSpec::new("provider").optional().one_of(none.clone()));
        assert!(callable(&optional));
        let group = ActionSpec::new(Verb::Source)
            .input(ArgSpec::new("a").optional().one_of(none.clone()))
            .input(ArgSpec::new("b").optional().one_of(none.clone()))
            .group(InputGroup::at_least_one(["a", "b"]));
        assert!(!callable(&group));
        let live = ActionSpec::new(Verb::Source).input(ArgSpec::new("provider").one_of(["ollama"]));
        assert!(callable(&live));

        let space = EndpointSpace::new().bind(
            crate::grammar::Exact::new("urn:demo:ask"),
            FnEndpoint::new("ask", |_| {
                Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
            })
            .with_description(
                Description::new("ask")
                    .verb(Verb::Source)
                    .input(ArgSpec::new("provider").one_of(none)),
            ),
        );
        assert!(select_actions(&space, &ActionQuery::default()).is_empty());
    }

    #[test]
    fn finds_a_direct_hop() {
        let plan = select_transreptor(&space(), "application/rdf+xml", "text/turtle").unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].endpoint, "urn:rdf:transrept");
        assert_eq!(plan[0].to, "text/turtle");
    }

    #[test]
    fn pivots_via_turtle_when_no_direct_hop() {
        // rdf/xml → html: no single transreptor declares that pair directly here? It does
        // (rdf handles rdf+xml→html). Use a case needing the pivot: add a turtle→csv-only
        // transreptor and ask rdf+xml → text/csv.
        let space = space().bind(
            Exact::new("urn:demo:csv"),
            transreptor("csv", &["text/turtle"], &["text/csv"]),
        );
        let plan = select_transreptor(&space, "application/rdf+xml", "text/csv").unwrap();
        assert_eq!(plan.len(), 2, "{plan:?}");
        assert_eq!(plan[0].to, "text/turtle"); // pivot
        assert_eq!(plan[1].endpoint, "urn:demo:csv");
        assert_eq!(plan[1].to, "text/csv");
    }

    #[test]
    fn none_when_unreachable_or_identity() {
        assert!(select_transreptor(&space(), "text/turtle", "text/turtle").is_none());
        assert!(select_transreptor(&space(), "application/pdf", "image/png").is_none());
    }

    /// Ledger #2163: selection compares MEDIA TYPES (RFC 9110 §8.3.1), not strings. A
    /// CSV atom served as `text/csv; charset=utf-8` found no transreptor declaring bare
    /// `text/csv`, so a read of it as JSON was refused.
    #[test]
    fn selection_matches_the_essence_not_the_string() {
        let csv = EndpointSpace::new().bind(
            Exact::new("urn:demo:csv-json"),
            transreptor("csv-json", &["text/csv"], &["application/json"]),
        );
        // A parameter on the request: the bare declaration still reads it.
        let plan = select_transreptor(&csv, "text/csv; charset=utf-8", "application/json")
            .expect("text/csv with a charset is text/csv");
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].endpoint, "urn:demo:csv-json");
        // The essence is case-insensitive, whitespace around it ignored.
        assert!(select_transreptor(&csv, " Text/CSV;charset=UTF-8", "application/json").is_some());
        // The target too, and the step asks for the target AS WRITTEN: its parameters pass
        // through to the transreptor's `as`.
        let plan = select_transreptor(&csv, "text/csv", "Application/JSON; charset=utf-8")
            .expect("the target is application/json");
        assert_eq!(plan[0].to, "Application/JSON; charset=utf-8");
        // A different essence is still a different type.
        assert!(
            select_transreptor(&csv, "text/tab-separated-values", "application/json").is_none()
        );

        // The pivot hops match the same way.
        let pivot = space().bind(
            Exact::new("urn:demo:csv"),
            transreptor("csv", &["text/turtle"], &["text/csv"]),
        );
        let plan = select_transreptor(&pivot, "application/rdf+xml; charset=utf-8", "text/csv")
            .expect("pivot via turtle");
        assert_eq!(plan.len(), 2, "{plan:?}");
        // A source that IS Turtle, with a parameter, takes the direct hop.
        let plan =
            select_transreptor(&pivot, "text/turtle; charset=utf-8", "text/csv").expect("direct");
        assert_eq!(plan.len(), 1, "{plan:?}");

        // Identity: the same type with a parameter on one side needs no transreption.
        assert!(select_transreptor(&csv, "text/csv; charset=utf-8", "text/csv").is_none());
    }

    /// Ledger #2163: a parameter is ignored for matching unless BOTH sides state it and
    /// they disagree — then the types are different. No published transreptor declares a
    /// parameter today; this pins what one that did would get.
    #[test]
    fn a_parameter_both_sides_state_must_agree() {
        let space = EndpointSpace::new().bind(
            Exact::new("urn:demo:latin1"),
            transreptor(
                "latin1",
                &["text/plain; charset=iso-8859-1"],
                &["text/plain; charset=utf-8"],
            ),
        );
        // The charset it declares, in another case and quoted: matched.
        let plan = select_transreptor(
            &space,
            "text/plain; charset=\"ISO-8859-1\"",
            "text/plain;charset=utf-8",
        )
        .expect("the declared charsets");
        assert_eq!(plan[0].endpoint, "urn:demo:latin1");
        // A contradicting charset on the input: not this transreptor's input.
        assert!(select_transreptor(
            &space,
            "text/plain; charset=koi8-r",
            "text/plain; charset=utf-8"
        )
        .is_none());
        // Two charsets of one essence are two types, not an identity.
        assert!(select_transreptor(
            &space,
            "text/plain; charset=iso-8859-1",
            "text/plain; charset=koi8-r"
        )
        .is_none());
    }

    // --- lossless by default; a lossy edge only with consent ---

    /// A stub PROJECTION: the same shape as `transreptor`, declared lossy.
    fn projection(id: &'static str, from: &[&str], to: &[&str]) -> FnEndpoint {
        FnEndpoint::new(id, |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(
            Description::new(id)
                .verb(Verb::Source)
                .input(crate::describe::ArgSpec::new("content"))
                .input(crate::describe::ArgSpec::new("as"))
                .transreptor(from.iter().copied(), to.iter().copied())
                .lossy(),
        )
    }

    const ALLOW: TransreptionPolicy = TransreptionPolicy::allow_lossy();

    #[test]
    fn every_default_plan_is_lossless_and_says_so() {
        // Nothing here declares `.lossy()`: the plans of 0.1.76 are unchanged, and each
        // step now carries the declaration it planned on.
        let direct = select_transreptor(&space(), "application/rdf+xml", "text/turtle").unwrap();
        assert!(is_lossless_plan(&direct));
        let space = space().bind(
            Exact::new("urn:demo:csv"),
            transreptor("csv", &["text/turtle"], &["text/csv"]),
        );
        let pivot = select_transreptor(&space, "application/rdf+xml", "text/csv").unwrap();
        assert_eq!(pivot.len(), 2);
        assert!(is_lossless_plan(&pivot));
        assert!(is_lossless_plan(&[]));
    }

    #[test]
    fn a_lossy_direct_hop_is_not_chosen_by_default_but_is_with_consent_and_reported() {
        let space = space().bind(
            Exact::new("urn:demo:summarize"),
            projection("summarize", &["text/turtle"], &["text/x-summary"]),
        );
        // Default: the only route is a projection, so there is no plan.
        assert!(select_transreptor(&space, "text/turtle", "text/x-summary").is_none());
        // Consent: the same route is planned, and the step says it is lossy.
        let plan = select_transreptor_with(&space, "text/turtle", "text/x-summary", &ALLOW)
            .expect("consented");
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].endpoint, "urn:demo:summarize");
        assert!(!plan[0].lossless);
        assert!(!is_lossless_plan(&plan));
    }

    #[test]
    fn consent_widens_the_search_but_a_lossless_plan_still_wins() {
        // Two direct routes to the same type, the projection bound FIRST (first-match
        // would pick it): under consent the lossless one is still chosen — consent
        // admits a lossy edge, it does not prefer one.
        let space = EndpointSpace::new()
            .bind(
                Exact::new("urn:demo:lossy-html"),
                projection("lossy-html", &["text/turtle"], &["text/html"]),
            )
            .bind(
                Exact::new("urn:demo:html"),
                transreptor("html", &["text/turtle"], &["text/html"]),
            );
        for policy in [TransreptionPolicy::lossless(), ALLOW] {
            let plan = select_transreptor_with(&space, "text/turtle", "text/html", &policy)
                .expect("a lossless route exists");
            assert_eq!(plan[0].endpoint, "urn:demo:html", "{policy:?}");
            assert!(is_lossless_plan(&plan));
        }
        // And a lossless TWO-hop beats a lossy ONE-hop: information conservation over
        // hop count (a composition of injections is an injection; a projection is not).
        let space = EndpointSpace::new()
            .bind(
                Exact::new("urn:demo:lossy-direct"),
                projection("lossy-direct", &["application/rdf+xml"], &["text/csv"]),
            )
            .bind(
                Exact::new("urn:rdf:transrept"),
                transreptor("rdf", &["application/rdf+xml"], &["text/turtle"]),
            )
            .bind(
                Exact::new("urn:demo:csv"),
                transreptor("csv", &["text/turtle"], &["text/csv"]),
            );
        let plan =
            select_transreptor_with(&space, "application/rdf+xml", "text/csv", &ALLOW).unwrap();
        assert_eq!(plan.len(), 2, "{plan:?}");
        assert!(is_lossless_plan(&plan));
    }

    #[test]
    fn a_pivot_is_lossless_iff_both_edges_are() {
        // Three pivots to text/csv from rdf+xml, each with one edge lossy — or neither.
        let cases: [(&str, bool, bool); 3] = [
            ("lossless+lossy", true, false),
            ("lossy+lossless", false, true),
            ("lossy+lossy", false, false),
        ];
        for (label, first_lossless, second_lossless) in cases {
            let first = if first_lossless {
                transreptor("rdf", &["application/rdf+xml"], &["text/turtle"])
            } else {
                projection("rdf", &["application/rdf+xml"], &["text/turtle"])
            };
            let second = if second_lossless {
                transreptor("csv", &["text/turtle"], &["text/csv"])
            } else {
                projection("csv", &["text/turtle"], &["text/csv"])
            };
            let space = EndpointSpace::new()
                .bind(Exact::new("urn:rdf:transrept"), first)
                .bind(Exact::new("urn:demo:csv"), second);
            // Refused by default: a lossy edge anywhere in the pivot is a lossy plan —
            // a lossy first hop is never rescued by a lossless second, and a lossless
            // first hop does not make a lossy second one a transreption.
            assert!(
                select_transreptor(&space, "application/rdf+xml", "text/csv").is_none(),
                "{label}: planned through a lossy edge without consent"
            );
            // Allowed with consent, and each step reports its own declaration.
            let plan = select_transreptor_with(&space, "application/rdf+xml", "text/csv", &ALLOW)
                .unwrap_or_else(|| panic!("{label}: consented and still no plan"));
            assert_eq!(plan.len(), 2, "{label}: {plan:?}");
            assert_eq!(plan[0].lossless, first_lossless, "{label}");
            assert_eq!(plan[1].lossless, second_lossless, "{label}");
            assert!(!is_lossless_plan(&plan), "{label}");
        }
    }

    #[test]
    fn the_policy_defaults_to_lossless_only() {
        assert_eq!(
            TransreptionPolicy::default(),
            TransreptionPolicy::lossless()
        );
        assert!(!TransreptionPolicy::default().allows_lossy());
        assert!(ALLOW.allows_lossy());
    }

    #[test]
    fn parameterized_transreptors_are_not_auto_invocable() {
        // An xslt-like transreptor with a required `stylesheet` is excluded from selection.
        let xslt = FnEndpoint::new("xslt", |_inv| {
            Ok(Representation::new(ReprType::new("text/html"), Vec::new()))
        })
        .with_description(
            Description::new("xslt")
                .verb(Verb::Source)
                .input(crate::describe::ArgSpec::new("content"))
                .input(crate::describe::ArgSpec::new("stylesheet"))
                .input(crate::describe::ArgSpec::new("as"))
                .transreptor(["application/xml"], ["text/html"]),
        );
        assert!(!is_auto_invocable(&xslt.describe()));
        let space = EndpointSpace::new().bind(Exact::new("urn:xslt:transform"), xslt);
        assert!(select_transreptor(&space, "application/xml", "text/html").is_none());
    }

    // --- select_action ---

    const PERSON: &str = "https://schema.org/Person";
    const PLACE: &str = "https://schema.org/Place";
    const DATE: &str = "https://schema.org/Date";

    /// An endpoint with the given required, typed inputs (each input named `inN`, classed).
    fn typed_action(id: &'static str, classes: &[&str]) -> FnEndpoint {
        let mut d = Description::new(id).verb(Verb::Source);
        for (n, class) in classes.iter().enumerate() {
            d = d.input(crate::describe::ArgSpec::new(format!("in{n}")).class(*class));
        }
        FnEndpoint::new(id, |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(d)
    }

    fn action_space() -> EndpointSpace {
        EndpointSpace::new()
            // schedule(Person, Place, Date) — the "invite to dinner" action.
            .bind(
                Exact::new("urn:demo:schedule"),
                typed_action("schedule", &[PERSON, PLACE, DATE]),
            )
            // greet(Person) — satisfiable from just a Person.
            .bind(
                Exact::new("urn:demo:greet"),
                typed_action("greet", &[PERSON]),
            )
            // a plain untyped endpoint (content/as) — never an inferred action.
            .bind(
                Exact::new("urn:rdf:transrept"),
                transreptor("rdf", &["text/turtle"], &["text/html"]),
            )
    }

    fn endpoints(matches: &[ActionMatch]) -> Vec<&str> {
        let mut v: Vec<&str> = matches.iter().map(|m| m.endpoint.as_str()).collect();
        v.sort();
        v
    }

    #[test]
    fn action_matches_when_all_required_typed_inputs_are_present() {
        // Canvas with a Person, a Place, and Date(s) → both schedule and greet are offerable.
        let m = select_action(&action_space(), &[PERSON, PLACE, DATE]);
        assert_eq!(endpoints(&m), vec!["urn:demo:greet", "urn:demo:schedule"]);
    }

    #[test]
    fn action_excluded_when_a_required_type_is_missing() {
        // Only a Person present → greet matches, schedule (needs Place + Date) does not.
        let m = select_action(&action_space(), &[PERSON]);
        assert_eq!(endpoints(&m), vec!["urn:demo:greet"]);
    }

    /// Ledger #271: an action that declares NO inputs needs nothing, so it is available
    /// under every binding set. It used to be skipped by class-driven selection
    /// (`spec_satisfiable` demanded a required input), which hid exactly the list and
    /// status actions an agent reaches for first — the ikigai-store shapes below.
    #[test]
    fn a_zero_input_action_is_trivially_satisfiable_and_ranks_last() {
        let argless = |id: &'static str, verb: Verb| {
            FnEndpoint::new(id, |_inv| {
                Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
            })
            .with_description(
                Description::new(id).action(ActionSpec::new(verb).requires("urn:cap:store:read")),
            )
        };
        let space = action_space()
            .bind(
                Exact::new("urn:iki:store:graph-list"),
                argless("graph-list", Verb::Source),
            )
            .bind(
                Exact::new("urn:iki:store:info"),
                argless("info", Verb::Source),
            );
        let reader = crate::Capability::scoped(["urn:cap:store:read"]);
        let query = ActionQuery {
            present: &[PERSON],
            capability: Some(&reader),
            ..Default::default()
        };
        let ranked: Vec<String> = select_actions(&space, &query)
            .into_iter()
            .map(|m| m.endpoint)
            .collect();
        // The fitted match first; the argument-free ones after it, still in a
        // deterministic order. The transreptor (required, UNTYPED inputs) stays out.
        assert_eq!(
            ranked,
            vec![
                "urn:demo:greet",
                "urn:iki:store:graph-list",
                "urn:iki:store:info"
            ]
        );
        // Last even behind a match with missing optional inputs: a fitted match, however
        // loosely, says something about the present entities; an argless one does not.
        let loose = FnEndpoint::new("loose", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(
            Description::new("loose")
                .verb(Verb::Source)
                .input(crate::describe::ArgSpec::new("who").class(PERSON))
                .input(
                    crate::describe::ArgSpec::new("where")
                        .class(PLACE)
                        .optional(),
                ),
        );
        let space = space.bind(Exact::new("urn:demo:loose"), loose);
        let ranked: Vec<String> = select_actions(&space, &query)
            .into_iter()
            .map(|m| m.endpoint)
            .collect();
        assert_eq!(
            ranked.last().map(String::as_str),
            Some("urn:iki:store:info")
        );
        assert_eq!(&ranked[..2], ["urn:demo:greet", "urn:demo:loose"]);
        // The capability still filters them like any action.
        let stranger = crate::Capability::scoped(["urn:cap:unrelated"]);
        let query = ActionQuery {
            present: &[PERSON],
            capability: Some(&stranger),
            ..Default::default()
        };
        assert_eq!(
            endpoints(&select_actions(&space, &query)),
            vec!["urn:demo:greet", "urn:demo:loose"]
        );
        // And the per-endpoint view sees them too.
        assert!(endpoints(&select_action(&space, &[PERSON])).contains(&"urn:iki:store:info"));
    }

    /// An input-free Source action (the ikigai-store list and status shape) with the given
    /// capability requirements and declared outputs.
    fn argless_action(id: &'static str, requires: &[&str], outputs: &[&str]) -> FnEndpoint {
        let mut spec = ActionSpec::new(Verb::Source);
        for scope in requires {
            spec = spec.requires(*scope);
        }
        for media_type in outputs {
            spec = spec.output(*media_type);
        }
        FnEndpoint::new(id, |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(Description::new(id).action(spec))
    }

    /// Ledger #271, option (a): input-free actions ride on a real fit. A typed query that
    /// fits nothing answers nothing, so "no authorized action fits" stays sayable; this is
    /// the shape ikigai-cli's `urn:agent:select types=urn:no:Such` asks.
    #[test]
    fn a_typed_query_that_fits_nothing_offers_no_input_free_action() {
        let space = action_space()
            .bind(
                Exact::new("urn:iki:store:graph-list"),
                argless_action("graph-list", &[], &[]),
            )
            .bind(
                Exact::new("urn:iki:store:info"),
                argless_action("info", &[], &[]),
            );
        let root = crate::Capability::root();
        let query = ActionQuery {
            present: &["urn:no:Such"],
            capability: Some(&root),
            ..Default::default()
        };
        assert!(select_actions(&space, &query).is_empty());
        assert!(select_action(&space, &["urn:no:Such"]).is_empty());
        let fitted = |query| ActionQuery {
            fitted_only: true,
            ..query
        };
        assert!(select_actions(&space, &fitted(query)).is_empty());
        assert!(select_actions(&space, &fitted(ActionQuery::default())).is_empty());

        // One fitted match brings them back, after it (the 0.1.102 ranking), whatever
        // else the present set holds.
        let query = ActionQuery {
            present: &[PERSON, "urn:no:Such"],
            capability: Some(&root),
            ..Default::default()
        };
        let ranked: Vec<String> = select_actions(&space, &query)
            .into_iter()
            .map(|m| m.endpoint)
            .collect();
        assert_eq!(
            ranked,
            [
                "urn:demo:greet",
                "urn:iki:store:graph-list",
                "urn:iki:store:info"
            ]
        );
        assert_eq!(
            endpoints(&select_actions(&space, &fitted(query))),
            ["urn:demo:greet"]
        );
        let per_endpoint: Vec<String> = select_action(&space, &[PERSON, "urn:no:Such"])
            .into_iter()
            .map(|m| m.endpoint)
            .collect();
        assert_eq!(per_endpoint, ranked);
    }

    /// The rule runs after every other filter: a fitted match the caller may not invoke,
    /// or one the verb or `want=` filter removed, is not a fit, so it unlocks nothing.
    #[test]
    fn a_filtered_out_fitted_match_does_not_unlock_the_input_free_actions() {
        let greet = FnEndpoint::new("greet", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(
            Description::new("greet").action(
                ActionSpec::new(Verb::Source)
                    .input(crate::describe::ArgSpec::new("who").class(PERSON))
                    .output("text/turtle")
                    .requires("urn:cap:greet"),
            ),
        );
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:demo:greet"), greet)
            .bind(
                Exact::new("urn:iki:store:info"),
                argless_action("info", &["urn:cap:store:read"], &["text/plain"]),
            );
        let offered = |query: &ActionQuery| -> Vec<String> {
            select_actions(&space, query)
                .into_iter()
                .map(|m| m.endpoint)
                .collect()
        };

        let fitted = |query| ActionQuery {
            fitted_only: true,
            ..query
        };

        // The capability removes greet: info, which the caller MAY invoke, stays out.
        let reader = crate::Capability::scoped(["urn:cap:store:read"]);
        let query = ActionQuery {
            present: &[PERSON],
            capability: Some(&reader),
            ..Default::default()
        };
        assert!(offered(&query).is_empty(), "{:?}", offered(&query));
        assert!(offered(&fitted(query)).is_empty());

        // Holding both: the fit counts, and info follows it.
        let both = crate::Capability::scoped(["urn:cap:store:read", "urn:cap:greet"]);
        let query = ActionQuery {
            present: &[PERSON],
            capability: Some(&both),
            ..Default::default()
        };
        assert_eq!(offered(&query), ["urn:demo:greet", "urn:iki:store:info"]);
        assert_eq!(offered(&fitted(query)), ["urn:demo:greet"]);

        // The verb filter removes greet: nothing.
        let query = ActionQuery {
            present: &[PERSON],
            verb: Some(Verb::Sink),
            capability: Some(&both),
            ..Default::default()
        };
        assert!(offered(&query).is_empty());
        assert!(offered(&fitted(query)).is_empty());

        // The want= filter removes greet (it makes Turtle) while info makes text: nothing.
        let query = ActionQuery {
            present: &[PERSON],
            want: Some("text/plain"),
            capability: Some(&both),
            ..Default::default()
        };
        assert!(offered(&query).is_empty());
        assert!(offered(&fitted(query)).is_empty());

        // With NO present types there is no type filter and no fit to ride on: every
        // action the capability keeps is offered (unchanged by ledger #271).
        let query = ActionQuery {
            capability: Some(&both),
            ..Default::default()
        };
        assert_eq!(
            endpoints(&select_actions(&space, &query)),
            ["urn:demo:greet", "urn:iki:store:info"]
        );
        let query = ActionQuery {
            capability: Some(&reader),
            ..Default::default()
        };
        assert_eq!(offered(&query), ["urn:iki:store:info"]);
    }

    #[test]
    fn fitted_only_still_observes_the_caching_bound_of_an_excluded_contract() {
        let mut description = Description::new("volatile-info").verb(Verb::Source);
        description.contract_caching = crate::ContractCaching::Volatile;
        let info = FnEndpoint::new("volatile-info", |_| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(description);
        let space = action_space().bind(Exact::new("urn:demo:info"), info);
        let query = ActionQuery {
            present: &[PERSON],
            fitted_only: true,
            ..Default::default()
        };
        let ActionWalk {
            matches, caching, ..
        } = select_actions_walk(&space, &query);
        assert_eq!(endpoints(&matches), ["urn:demo:greet"]);
        assert_eq!(caching, crate::ContractCaching::Volatile);
    }

    // --- template grammars in the manifold ---

    use crate::describe::ActionSpec;
    use crate::grammar::UriTemplate;

    /// A file-like endpoint bound by template: one Source action, capability-gated,
    /// with its template variable declared as a Binding-source input.
    fn template_file_endpoint() -> FnEndpoint {
        FnEndpoint::new("file", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(
            Description::new("file").action(
                ActionSpec::new(Verb::Source)
                    .requires("urn:cap:fs:read:*")
                    .input(
                        crate::describe::ArgSpec::new("path")
                            .summary("captured from the IRI")
                            .binding(),
                    ),
            ),
        )
    }

    #[test]
    fn a_template_action_with_declared_binding_args_joins_the_manifold() {
        let space = EndpointSpace::new().bind(
            UriTemplate::parse("urn:file:{path}").unwrap(),
            template_file_endpoint(),
        );

        // Under a capability holding a grant beneath the wildcard, the action is offered
        // — and the match carries the PATTERN string round-trip, not a probe IRI.
        let reader = crate::Capability::scoped(["urn:cap:fs:read:/notes"]);
        let query = ActionQuery {
            capability: Some(&reader),
            ..Default::default()
        };
        let m = select_actions(&space, &query);
        assert_eq!(m.len(), 1, "{m:?}");
        assert_eq!(m[0].endpoint, "urn:file:{path}");
        assert_eq!(m[0].id, "file");
        assert_eq!(m[0].verb, Verb::Source);
        assert!(
            m[0].action
                .starts_with("urn:ikigai:contract:file:source:b3:"),
            "{m:?}"
        );
        assert_eq!(
            m[0].match_iri(),
            "urn:ikigai:match:source:urn:file:%7Bpath%7D"
        );

        // Under a capability with no fs grant, the manifold simply lacks it.
        let denied = crate::Capability::scoped(["urn:cap:unrelated"]);
        let query = ActionQuery {
            capability: Some(&denied),
            ..Default::default()
        };
        assert!(select_actions(&space, &query).is_empty());
    }

    /// Ledger #16: `want=` compared declared outputs by string, so `text/turtle` and
    /// `text/turtle;charset=utf-8` selected DISJOINT sets for no semantic reason.
    #[test]
    fn want_compares_media_types_not_strings() {
        let emits = |id: &'static str, output: &'static str| {
            FnEndpoint::new(id, |_inv| {
                Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
            })
            .with_description(Description::new(id).verb(Verb::Source).output(output))
        };
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:t:bare"), emits("bare", "text/turtle"))
            .bind(
                Exact::new("urn:t:utf8"),
                emits("utf8", "text/turtle;charset=utf-8"),
            )
            .bind(
                Exact::new("urn:t:spaced"),
                emits("spaced", "Text/Turtle; Charset=\"UTF-8\""),
            )
            .bind(
                Exact::new("urn:t:latin1"),
                emits("latin1", "text/turtle;charset=iso-8859-1"),
            )
            .bind(Exact::new("urn:t:plain"), emits("plain", "text/plain"));
        let wanted = |want: &str| {
            let query = ActionQuery {
                want: Some(want),
                ..Default::default()
            };
            endpoints(&select_actions(&space, &query))
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        // The media type alone: parameters on the declaration do not exclude it.
        let every_turtle = vec!["urn:t:bare", "urn:t:latin1", "urn:t:spaced", "urn:t:utf8"];
        assert_eq!(wanted("text/turtle"), every_turtle);
        assert_eq!(wanted("TEXT/Turtle "), every_turtle);
        // A parameter that is ASKED for is honored: a declaration that states a
        // different value is out; one that states none (or the same, in any spelling
        // RFC 9110 calls equal) stays in. So the two wants no longer select disjoint
        // sets: they differ only by the declaration that contradicts the ask.
        let utf8 = vec!["urn:t:bare", "urn:t:spaced", "urn:t:utf8"];
        assert_eq!(wanted("text/turtle;charset=utf-8"), utf8);
        assert_eq!(wanted("text/turtle; charset=\"UTF-8\""), utf8);
        assert_eq!(
            wanted("text/turtle;charset=iso-8859-1"),
            vec!["urn:t:bare", "urn:t:latin1"]
        );
        assert_eq!(wanted("text/plain"), vec!["urn:t:plain"]);
        assert!(wanted("application/ld+json").is_empty());
    }

    #[test]
    fn a_template_whose_variables_lack_binding_argspecs_stays_out() {
        // `path` declared as a by-value ARGUMENT, not a Binding: the contract gives a
        // caller no way to construct the concrete IRI, so the action is not offered —
        // the same principle that keeps untyped required inputs out of typed selection.
        let undeclared = FnEndpoint::new("file", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(
            Description::new("file")
                .verb(Verb::Source)
                .input(crate::describe::ArgSpec::new("path")),
        );
        let space =
            EndpointSpace::new().bind(UriTemplate::parse("urn:file:{path}").unwrap(), undeclared);
        assert!(select_actions(&space, &ActionQuery::default()).is_empty());
    }

    #[test]
    fn a_shadowed_probe_is_discarded_not_misattributed() {
        // The probe IRI for `urn:t:{v}:x` is `urn:t:probe:x` — bound here, FIRST, to a
        // different endpoint. Resolution hands back the shadow; the name guard rejects
        // it rather than attaching the shadow's description to the template pattern.
        let shadow = FnEndpoint::new("shadow", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(Description::new("shadow").verb(Verb::Source).input(
            crate::describe::ArgSpec::new("v").binding(), // even "drivable" on paper
        ));
        let space = EndpointSpace::new()
            .bind(Exact::new("urn:t:probe:x"), shadow)
            .bind(
                UriTemplate::parse("urn:t:{v}:x").unwrap(),
                template_file_endpoint(),
            );
        let matches = select_actions(&space, &ActionQuery::default());
        assert!(
            !matches.iter().any(|m| m.endpoint == "urn:t:{v}:x"),
            "shadowed template must stay invisible, not lie: {matches:?}"
        );
        // The exact binding itself is still offered normally.
        assert!(matches.iter().any(|m| m.endpoint == "urn:t:probe:x"));
    }

    #[test]
    fn a_grammar_that_validates_its_capture_makes_its_endpoint_undescribable() {
        // Ledger #70, pinned as documented on `Grammar::match_iri`: the walks reach a
        // template-bound endpoint through the probe IRI (`{n}` := "probe"), so a
        // grammar that refuses that capture drops its endpoint from the manifold,
        // while the same endpoint keeps resolving for a name that validates.
        use crate::grammar::Grammar;
        struct DigitsOnly(UriTemplate);
        impl Grammar for DigitsOnly {
            fn match_iri(&self, iri: &Iri) -> Option<crate::grammar::Bindings> {
                let bindings = self.0.match_iri(iri)?;
                let n = bindings.get("path")?;
                (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then_some(bindings)
            }
            fn pattern(&self) -> String {
                self.0.pattern()
            }
        }
        let validating = EndpointSpace::new().bind(
            DigitsOnly(UriTemplate::parse("urn:n:{path}").unwrap()),
            template_file_endpoint(),
        );
        let lenient = EndpointSpace::new().bind(
            UriTemplate::parse("urn:n:{path}").unwrap(),
            template_file_endpoint(),
        );
        let offered = |space: &EndpointSpace| {
            select_actions(space, &ActionQuery::default())
                .iter()
                .any(|m| m.endpoint == "urn:n:{path}")
        };
        assert!(offered(&lenient), "the shape-only grammar is offered");
        assert!(
            !offered(&validating),
            "the validating grammar is not: the probe IRI fails its own check"
        );
        assert_eq!(
            describe_entry_outcome(&validating, &validating.entries().unwrap()[0]),
            EntryOutcome::Unresolved(Unresolved::new(UnresolvedReason::Unprobeable)),
            "a refused placeholder is not a door that is not there"
        );
        assert!(!select_actions_walk(&validating, &ActionQuery::default()).complete);
        // …and still resolves a name that validates: invisible, not unbound.
        assert!(probe(&validating, Iri::parse("urn:n:42").unwrap()).is_some());
        assert!(probe(&validating, Iri::parse("urn:n:probe").unwrap()).is_none());
    }

    #[test]
    fn a_probe_that_lands_in_a_limited_family_is_subtracted_not_listed() {
        // Reach by enumeration must not OVER-approximate under a limiter: the raw
        // pattern list still carries every later member's rows, and it is the probe
        // — the same resolution the kernel performs — that subtracts the family.
        // Two shapes: an exact row inside the family, and a template row whose
        // probe expansion (`urn:t:probe:secret`) lands inside it.
        use crate::space::{Fallback, Limit};
        let public = FnEndpoint::new("public", |_inv| {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        })
        .with_description(Description::new("public").verb(Verb::Source));
        let s = Arc::new(
            EndpointSpace::new()
                .bind(Exact::new("urn:t:public"), public)
                .bind(Exact::new("urn:t:probe:secret"), template_file_endpoint())
                .bind(
                    UriTemplate::parse("urn:t:{v}:secret").unwrap(),
                    template_file_endpoint(),
                ),
        );
        let limited: Arc<dyn Space> = Arc::new(Fallback::new(vec![
            Arc::new(Limit::matching(
                UriTemplate::parse("urn:t:{v}:secret").unwrap(),
            )),
            s,
        ]));

        // Enumeration lists all three: it is a list of what is bound.
        let patterns: Vec<String> = limited
            .entries()
            .expect("enumerable")
            .into_iter()
            .map(|e| e.pattern)
            .collect();
        assert_eq!(
            patterns,
            ["urn:t:public", "urn:t:probe:secret", "urn:t:{v}:secret"]
        );
        // The walk subtracts the family — both rows — and keeps the rest.
        let offered: Vec<String> = select_actions(limited.as_ref(), &ActionQuery::default())
            .into_iter()
            .map(|m| m.endpoint)
            .collect();
        assert_eq!(
            offered,
            ["urn:t:public"],
            "a limited name reached the manifold"
        );
        // And the shared step says so for each row directly.
        for pattern in ["urn:t:probe:secret", "urn:t:{v}:secret"] {
            assert!(
                describe_entry(limited.as_ref(), &SpaceEntry::new(pattern, "file")).is_none(),
                "`{pattern}` described a hole"
            );
        }
    }

    // --- template rows behind a MOUNT ---

    /// The two rows a mounted browse family binds for one root, in the remote's own
    /// order: the shorter one ends in a variable and is a prefix of the longer.
    const MOUNTED_ROWS: [(&str, &str); 2] = [
        ("urn:t:pr:{n}", "pr-page"),
        ("urn:t:pr:{n}:explain", "pr-explain"),
    ];

    /// The REMOTE's honest resolution of a concrete IRI: its `pr:{n}` grammar rejects an
    /// `n` spanning a `:` (exactly what ikigai-browse's PR row does), so the probe IRI
    /// `urn:t:pr:probe:explain` genuinely reaches the `:explain` endpoint over there.
    fn remote_endpoint_of(target: &str) -> Option<&'static str> {
        let rest = target.strip_prefix("urn:t:pr:")?;
        match rest.strip_suffix(":explain") {
            Some(n) if !n.is_empty() && !n.contains(':') => Some("pr-explain"),
            _ => (!rest.is_empty() && !rest.contains(':')).then_some("pr-page"),
        }
    }

    /// The CLIENT's guess at the remote endpoint's name: the remote's pattern strings
    /// replayed first-match-wins, which is all a mount has locally (`RemoteNames` in
    /// ikigai-resolve). It cannot see the `:`-rejection above, so the shorter row's
    /// trailing variable swallows the longer row's probe IRI.
    fn guessed_endpoint_of(target: &Iri) -> Option<&'static str> {
        use crate::grammar::Grammar;
        MOUNTED_ROWS.iter().find_map(|(pattern, endpoint)| {
            UriTemplate::parse(*pattern)
                .ok()?
                .match_iri(target)
                .map(|_| *endpoint)
        })
    }

    /// A stand-in for a mounted remote space (ikigai-cli's `MountedRemote`): it resolves
    /// nothing itself — every request is forwarded — so it always hands back a forwarder
    /// whose `name()` is the local guess and whose `describe()` is the remote's own
    /// answer for that very IRI.
    struct MountFace;

    struct Forwarder {
        guessed: &'static str,
        described: Description,
    }

    #[async_trait::async_trait]
    impl crate::Endpoint for Forwarder {
        async fn invoke(&self, _inv: &crate::Invocation<'_>) -> crate::Result<Representation> {
            Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
        }

        fn name(&self) -> &str {
            self.guessed
        }

        fn describe(&self) -> Description {
            self.described.clone()
        }
    }

    fn mounted_description(id: &str) -> Description {
        Description::new(id).action(
            ActionSpec::new(Verb::Source).input(crate::describe::ArgSpec::new("n").binding()),
        )
    }

    impl Space for MountFace {
        fn resolve(&self, request: &Request, _scope: &Scope) -> Resolution {
            // A mount never misses: routing is the prefix's job.
            Resolution::Hit(crate::space::Resolved::new(
                Arc::new(Forwarder {
                    guessed: guessed_endpoint_of(&request.target).unwrap_or("remote"),
                    described: mounted_description(
                        remote_endpoint_of(request.target.as_str()).unwrap_or("remote"),
                    ),
                }),
                Bindings::new(),
            ))
        }

        fn entries(&self) -> Option<Vec<SpaceEntry>> {
            Some(
                MOUNTED_ROWS
                    .iter()
                    .map(|(pattern, endpoint)| SpaceEntry::new(*pattern, *endpoint))
                    .collect(),
            )
        }
    }

    #[test]
    fn a_mounted_template_row_survives_a_sibling_that_shadows_only_the_local_guess() {
        let matches = select_actions(&MountFace, &ActionQuery::default());
        assert_eq!(
            endpoints(&matches),
            vec!["urn:t:pr:{n}", "urn:t:pr:{n}:explain"],
            "both mounted rows join the manifold: the longer row's probe IRI is what the \
             REMOTE resolves, and its description says so, even though the local \
             first-match-wins guess labels it with the shorter sibling's endpoint"
        );
        // The right description is attached — not the shadowing sibling's.
        let explain = matches
            .iter()
            .find(|m| m.endpoint == "urn:t:pr:{n}:explain")
            .expect("the explain row is offered");
        assert_eq!(explain.id, "pr-explain");
        assert!(
            explain
                .action
                .starts_with("urn:ikigai:contract:pr-explain:source:b3:"),
            "{explain:?}"
        );
    }

    #[test]
    fn a_row_whose_description_also_disowns_it_stays_invisible() {
        // Neither witness names the entry's endpoint — the guard still discards it, so a
        // genuinely misresolved probe never attaches a foreign contract to a pattern.
        struct Disowned;
        impl Space for Disowned {
            fn resolve(&self, _request: &Request, _scope: &Scope) -> Resolution {
                Resolution::Hit(crate::space::Resolved::new(
                    Arc::new(Forwarder {
                        guessed: "someone-else",
                        described: mounted_description("someone-else"),
                    }),
                    Bindings::new(),
                ))
            }

            fn entries(&self) -> Option<Vec<SpaceEntry>> {
                Some(vec![SpaceEntry::new("urn:t:pr:{n}:explain", "pr-explain")])
            }
        }
        assert!(select_actions(&Disowned, &ActionQuery::default()).is_empty());
    }

    #[test]
    fn untyped_and_no_required_endpoints_are_never_inferred_actions() {
        // The transreptor's required inputs (content/as) carry no class → not an action,
        // even when every present type is offered.
        let m = select_action(&action_space(), &[PERSON, PLACE, DATE]);
        assert!(!endpoints(&m).contains(&"urn:rdf:transrept"));

        // An endpoint with no required inputs is not an inferred action either.
        let space = EndpointSpace::new().bind(
            Exact::new("urn:demo:ping"),
            FnEndpoint::new("ping", |_inv| {
                Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
            }),
        );
        assert!(select_action(&space, &[PERSON]).is_empty());
    }

    #[test]
    fn the_manifold_order_does_not_depend_on_binding_order() {
        // ledger #791 (4) read the sort's (missing_optional, endpoint, verb) key as able
        // to tie and fall back to enumeration order. It cannot: one match per door and
        // verb is kept, and the door is the endpoint key, so no two matches share
        // (endpoint, verb). Two copies of one contract (same id, same action IRI) on
        // two doors, bound in both orders, are the case a tie would show up in.
        let endpoint = |id: &'static str| {
            FnEndpoint::new(id, |_inv| {
                Ok(Representation::new(ReprType::new("text/plain"), Vec::new()))
            })
            .with_description(Description::new(id).verb(Verb::Source).verb(Verb::Sink))
        };
        let doors = ["urn:demo:b", "urn:demo:a", "urn:demo:c", "urn:demo:a2"];
        let bind = |order: &mut dyn Iterator<Item = &&str>| {
            order.fold(EndpointSpace::new(), |space, door| {
                let id = if door.starts_with("urn:demo:a") {
                    "same"
                } else {
                    "other"
                };
                space.bind(Exact::new(*door), endpoint(id))
            })
        };
        let forward = select_actions(&bind(&mut doors.iter()), &ActionQuery::default());
        let reverse = select_actions(&bind(&mut doors.iter().rev()), &ActionQuery::default());
        assert_eq!(forward.len(), 2 * doors.len());
        assert_eq!(forward, reverse);
    }
}
