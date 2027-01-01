//! Monotone-facts and coordination declarations on an action (ledger #4211,
//! `docs/design/action-consistency.md`, "Contract on an action").
//!
//! The design treats three properties of an action as independent: **replay**
//! ([`Resend`](crate::Resend)), **monotone facts** ([`Monotone`]) and **coordination**
//! ([`Coordination`]). Each is optional on an [`ActionSpec`](crate::ActionSpec), and no
//! declaration means no promise. Neither of the two here implies the other, a resend, or
//! a destructive hint.
//!
//! Both name their subject with a REGISTERED identifier: a fact set for [`Monotone`], a
//! decision for [`Coordination`]. An identifier selects documented, testable semantics,
//! so a client can rely on what it means without reading the module. The registry is
//! [`FACT_SETS`] and [`DECISIONS`], and
//! [`Description::validate`](crate::Description::validate) refuses an identifier that is
//! not in it.
//!
//! # Registering an identifier
//!
//! A module registers an identifier with a pull request to `ikigai-core` that adds one
//! [`Registered`] row to [`FACT_SETS`] or [`DECISIONS`]: a lowercase, hyphenated
//! identifier, the module that owns it, and a summary that says what the facts or the
//! decision are, where the conflict domain ends, and which writes count. The owning module
//! keeps a test that checks the property (inclusion and commutation for a fact set, one
//! legal sequential history for a decision) before any action declares it. A row is
//! never removed or renamed, since a published contract's digest names it; adding one is
//! a patch release.
//!
//! Nothing here discloses a live lock or holder: a declaration says which decision an
//! action takes part in, never who holds it now.

use serde::{Deserialize, Serialize};

/// One registered identifier: a fact set or a decision, with what it means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Registered {
    /// The identifier an action declares, such as `claim-epoch`.
    pub id: &'static str,
    /// The module whose actions it was registered for, such as `ikigai-ledger`.
    pub module: &'static str,
    /// What the fact set or decision is: its facts or outcome, its conflict domain, and
    /// which writes count as part of it.
    pub summary: &'static str,
}

/// The registered fact sets a [`Monotone`] declaration may name.
///
/// ```
/// use ikigai_core::consistency::{is_registered_fact_set, FACT_SETS};
///
/// assert!(is_registered_fact_set("source-event-ids"));
/// assert!(!is_registered_fact_set("latest"));
/// assert!(FACT_SETS.iter().all(|r| !r.summary.is_empty()));
/// ```
pub const FACT_SETS: &[Registered] = &[Registered {
    id: "source-event-ids",
    module: "ikigai-ledger",
    summary: "The imported events on live items, one per distinct source event ID, with \
              their immutable payloads. Colliding payloads, commit order and per-call \
              counts are outside this projection. Deleting an item frees its source IDs.",
}];

/// The registered decisions a [`Coordination`] declaration may name.
///
/// ```
/// use ikigai_core::consistency::{is_registered_decision, DECISIONS};
///
/// assert!(is_registered_decision("claim-epoch"));
/// assert!(is_registered_decision("tuple-attempt"));
/// assert!(!is_registered_decision("Claim-Epoch"));
/// assert_eq!(DECISIONS.len(), 2);
/// ```
pub const DECISIONS: &[Registered] = &[
    Registered {
        id: "claim-epoch",
        module: "ikigai-ledger",
        summary: "A ledger item's claim: its holder and epoch, decided per item. A call \
                  that supplies a fence acts only on the epoch it names.",
    },
    Registered {
        id: "tuple-attempt",
        module: "ikigai-layers",
        summary: "A layer subject's pending-to-taken transition: one winner per pending \
                  attempt, including a take against a revocation. A later lease return \
                  starts another attempt. Feed and receipt writes are recovered \
                  separately.",
    },
];

/// Whether `id` is a registered fact set ([`FACT_SETS`]).
pub fn is_registered_fact_set(id: &str) -> bool {
    FACT_SETS.iter().any(|r| r.id == id)
}

/// Whether `id` is a registered decision ([`DECISIONS`]).
pub fn is_registered_decision(id: &str) -> bool {
    DECISIONS.iter().any(|r| r.id == id)
}

/// A monotone-facts declaration: for the named fact set, every successful call keeps the
/// facts already there, and independent calls over it commute. Serialized
/// `{"fact_set": "…"}`, with `"part"` when it holds for a named part of the effect only.
/// `ik:monotone`.
///
/// ```
/// use ikigai_core::consistency::Monotone;
///
/// let facts = Monotone::new("source-event-ids").part("imported events");
/// assert_eq!(
///     serde_json::to_value(&facts).unwrap(),
///     serde_json::json!({"fact_set": "source-event-ids", "part": "imported events"})
/// );
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Monotone {
    /// The registered fact set ([`FACT_SETS`]).
    pub fact_set: String,
    /// The part of the effect the promise covers, when it is not the whole effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
}

impl Monotone {
    /// A declaration over the whole effect for the fact set `fact_set`.
    pub fn new(fact_set: impl Into<String>) -> Self {
        Monotone {
            fact_set: fact_set.into(),
            part: None,
        }
    }

    /// Limit the promise to a named part of the effect (builder).
    pub fn part(mut self, part: impl Into<String>) -> Self {
        self.part = Some(part.into());
        self
    }
}

/// Which authority decides a [`Coordination`] point. None of them implies coordination
/// across independent authorities. Serialized as its hyphenated word.
///
/// A reader refuses a word it does not know, and the whole contract with it. Release a new
/// authority here before any action declares it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Authority {
    /// One transaction of the same authoritative store. `store-transaction`,
    /// `ik:StoreTransaction`.
    StoreTransaction,
    /// A single mounted layer authority. `layer-host`, `ik:LayerHost`.
    LayerHost,
    /// One live endpoint, and the locks it shares with explicitly named peers.
    /// `endpoint-instance`, `ik:EndpointInstance`.
    EndpointInstance,
}

impl Authority {
    /// The authority's word: `store-transaction`, `layer-host` or `endpoint-instance`.
    pub fn word(self) -> &'static str {
        match self {
            Authority::StoreTransaction => "store-transaction",
            Authority::LayerHost => "layer-host",
            Authority::EndpointInstance => "endpoint-instance",
        }
    }

    /// The authority's vocabulary term, local to the `ik:` namespace: `StoreTransaction`,
    /// `LayerHost` or `EndpointInstance`.
    pub fn term(self) -> &'static str {
        match self {
            Authority::StoreTransaction => "StoreTransaction",
            Authority::LayerHost => "LayerHost",
            Authority::EndpointInstance => "EndpointInstance",
        }
    }
}

/// A coordination declaration: for the named decision, outcomes and the resulting state
/// match a legal sequential history that respects real-time precedence, decided by the
/// named [`Authority`]. Serialized `{"decision": "…", "authority": "…"}`, with `"part"`
/// when it holds for a named part of the effect only. `ik:coordination`.
///
/// ```
/// use ikigai_core::consistency::{Authority, Coordination};
///
/// let claim = Coordination::new("claim-epoch", Authority::StoreTransaction);
/// assert_eq!(
///     serde_json::to_value(&claim).unwrap(),
///     serde_json::json!({"decision": "claim-epoch", "authority": "store-transaction"})
/// );
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Coordination {
    /// The registered decision ([`DECISIONS`]).
    pub decision: String,
    /// The authority that serializes it.
    pub authority: Authority,
    /// The part of the effect the promise covers, when it is not the whole effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
}

impl Coordination {
    /// A declaration over the whole effect for `decision`, decided by `authority`.
    pub fn new(decision: impl Into<String>, authority: Authority) -> Self {
        Coordination {
            decision: decision.into(),
            authority,
            part: None,
        }
    }

    /// Limit the promise to a named part of the effect (builder).
    pub fn part(mut self, part: impl Into<String>) -> Self {
        self.part = Some(part.into());
        self
    }
}

/// The IRI of a monotone declaration's node on the contract `action_iri`:
/// `{action_iri}:monotone:{fact set}`, the fact set encoded as an input name is.
pub fn monotone_node(action_iri: &str, fact_set: &str) -> String {
    format!("{action_iri}:monotone:{}", crate::encode_name(fact_set))
}

/// The IRI of a coordination declaration's node on the contract `action_iri`:
/// `{action_iri}:coordination:{decision}`, the decision encoded as an input name is.
pub fn coordination_node(action_iri: &str, decision: &str) -> String {
    format!("{action_iri}:coordination:{}", crate::encode_name(decision))
}

/// The Turtle that says an action's declarations (ledger #4211), in the `ik:` prefix: the
/// predicate-object pairs for the action's own node (`ik:monotone` and `ik:coordination`,
/// each naming a node of its own under the contract IRI, as an input node is), and one
/// statement per declaration node (`ik:factSet`, or `ik:coordinationDecision` and `ik:coordinationAuthority`,
/// with `ik:effectPart` when the promise covers a named part only). The Meta face's action node
/// and the `ik:ActionMatch` rows of `urn:kernel:actions` both use it, so the two say one
/// thing. Both empty when nothing is declared.
///
/// ```
/// use ikigai_core::consistency::{turtle, Authority, Coordination, Monotone};
///
/// let (pairs, nodes) = turtle(
///     "urn:c",
///     &[Monotone::new("source-event-ids")],
///     &[Coordination::new("tuple-attempt", Authority::LayerHost).part("take")],
/// );
/// assert_eq!(
///     pairs,
///     [
///         "ik:monotone <urn:c:monotone:source-event-ids>",
///         "ik:coordination <urn:c:coordination:tuple-attempt>",
///     ]
/// );
/// assert_eq!(
///     nodes,
///     [
///         "<urn:c:monotone:source-event-ids> a ik:MonotoneFacts ;\n    ik:factSet \"source-event-ids\" .",
///         "<urn:c:coordination:tuple-attempt> a ik:CoordinationPoint ;\n    ik:coordinationDecision \"tuple-attempt\" ;\n    ik:coordinationAuthority ik:LayerHost ;\n    ik:effectPart \"take\" .",
///     ]
/// );
/// assert_eq!(turtle("urn:c", &[], &[]), (vec![], vec![]));
/// ```
pub fn turtle(
    action_iri: &str,
    monotone: &[Monotone],
    coordination: &[Coordination],
) -> (Vec<String>, Vec<String>) {
    let part = |part: &Option<String>| {
        part.as_deref()
            .map(|p| format!(" ;\n    ik:effectPart {}", crate::turtle_literal(p)))
            .unwrap_or_default()
    };
    let (mut pairs, mut nodes) = (Vec::new(), Vec::new());
    for m in monotone {
        let node = monotone_node(action_iri, &m.fact_set);
        pairs.push(format!("ik:monotone <{node}>"));
        nodes.push(format!(
            "<{node}> a ik:MonotoneFacts ;\n    ik:factSet {}{} .",
            crate::turtle_literal(&m.fact_set),
            part(&m.part)
        ));
    }
    for c in coordination {
        let node = coordination_node(action_iri, &c.decision);
        pairs.push(format!("ik:coordination <{node}>"));
        nodes.push(format!(
            "<{node}> a ik:CoordinationPoint ;\n    ik:coordinationDecision {} ;\n    ik:coordinationAuthority ik:{}{} .",
            crate::turtle_literal(&c.decision),
            c.authority.term(),
            part(&c.part)
        ));
    }
    (pairs, nodes)
}
