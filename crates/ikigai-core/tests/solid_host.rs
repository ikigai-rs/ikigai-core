//! **An ikigai Solid host: the premises and a prototype of ACLs as grants** (ledger #5032;
//! design: `docs/design/solid-host.md`).
//!
//! The note's authorization design reads a Web Access Control (WAC) document as a
//! DECLARATION and turns it into capability scopes under the host's ceiling, so the host
//! keeps one authority model. These tests pin what that design rests on, from public API
//! only, with a test-only translator. No `src/` change.
//!
//! - A WebID is a principal as it is: the door mints it verbatim with
//!   `Capability::with_principal`, fragment included, and the WebIDs the kernel refuses
//!   are the ones the host must refuse to sign in.
//! - WAC is not a union of grants: the NEAREST access-control document governs a resource,
//!   and a parent's inherited authorizations stop at a child that has its own. The
//!   prototype keys each scope by the region it governs (`own` for `acl:accessTo`,
//!   `inherited` for `acl:default`), so the positive, monotone scopes the kernel holds
//!   express nearest-wins exactly, with no exclusion.
//! - Every Solid request is checked as a list of (resource, mode) pairs that follows the
//!   Solid Protocol and WAC clauses: N3 Patch modes by what the patch does, creation
//!   checked on the container and on the resource to be created, deletion on the resource
//!   and its container, and an ACL document reachable only with Control on its subject.
//! - A translated grant never leaves the ceiling: `Capability::attenuate` keeps only what
//!   the ceiling holds. The pod owner's Control comes from the storage record, not from an
//!   ACL, so the owner can always repair or remove an ACL the host cannot translate.
//! - What the host advertises (the `WAC-Allow` header) is computed from the capability
//!   by the same function that enforces, and both are compared against an expected table.
//! - What the host cannot honor (`acl:origin`, a group document in another pod, a document
//!   that does not parse) is refused by name, never ignored: ignoring a restriction would
//!   widen access. An unknown access mode is ignored, as WAC requires: it can only narrow.
//!
//! The names under `https://pod.example/` and `https://alice.example/` are fictional
//! (RFC 2606 reserves `example`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::executor::block_on;
use ikigai_core::{
    Capability, Description, EndpointSpace, Error, Exact, FnEndpoint, Iri, Kernel, PrincipalError,
    ReprType, Representation, Request, Verb, MAX_PRINCIPAL_LEN,
};

const POD: &str = "https://pod.example/alice/";
const NOTES: &str = "https://pod.example/alice/notes/";
const NOTE: &str = "https://pod.example/alice/notes/today.ttl";
const PRIVATE: &str = "https://pod.example/alice/private/";
const DIARY: &str = "https://pod.example/alice/private/diary.ttl";
const INBOX: &str = "https://pod.example/alice/inbox/";
const SHARED: &str = "https://pod.example/alice/shared/";
const SHARED_DOC: &str = "https://pod.example/alice/shared/plan.ttl";
const GROUPS: &str = "https://pod.example/alice/groups/";
const FRIENDS: &str = "https://pod.example/alice/groups/friends.ttl";
const OTHER_POD: &str = "https://pod.example/bob/";

const ALICE: &str = "https://alice.example/profile/card#me";
const BOB: &str = "https://bob.example/profile/card#me";
const CAROL: &str = "https://carol.example/profile/card#me";

/// The four WAC access modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Mode {
    Read,
    Append,
    Write,
    Control,
}

use Mode::{Append, Control, Read, Write};

const MODES: [Mode; 4] = [Read, Append, Write, Control];

impl Mode {
    fn word(self) -> &'static str {
        match self {
            Read => "read",
            Append => "append",
            Write => "write",
            Control => "control",
        }
    }

    /// WAC: Write includes Append. Control includes nothing else.
    fn implied(self) -> Vec<Mode> {
        match self {
            Write => vec![Write, Append],
            m => vec![m],
        }
    }
}

/// Who an authorization names.
#[derive(Clone, Debug)]
enum Who {
    /// `acl:agent <webid>`
    Agent(&'static str),
    /// `acl:agentClass foaf:Agent`: anyone, signed in or not.
    Public,
    /// `acl:agentClass acl:AuthenticatedAgent`: any verified WebID.
    Authenticated,
    /// `acl:agentGroup <group>`: members listed in a `vcard:Group` document.
    Group(&'static str),
}

/// One `acl:Authorization`.
#[derive(Clone, Debug, Default)]
struct Authorization {
    who: Vec<Who>,
    modes: Vec<Mode>,
    /// `acl:mode` values outside the four WAC defines. WAC 1.0 section 7.2: processed
    /// "as if those properties were not present", and never increasing access.
    unknown_modes: Vec<&'static str>,
    access_to: Option<&'static str>,
    default: Option<&'static str>,
    origin: Option<&'static str>,
}

/// One access-control document and the resource it governs.
struct Acl {
    governs: &'static str,
    authorizations: Vec<Authorization>,
    /// Set when the stored document does not parse as Turtle (an imported pod; the
    /// door refuses such a write with `422`).
    unparsed: Option<&'static str>,
}

impl Acl {
    fn new(governs: &'static str, authorizations: Vec<Authorization>) -> Acl {
        Acl {
            governs,
            authorizations,
            unparsed: None,
        }
    }
}

/// The region a scope is keyed by: one resource's own ACL, or what a container's ACL
/// passes down to descendants that have none of their own.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Region {
    Own(String),
    Inherited(String),
}

fn scope(mode: Mode, region: &Region) -> String {
    match region {
        Region::Own(iri) => format!("urn:cap:solid:{}:own:{iri}", mode.word()),
        Region::Inherited(iri) => format!("urn:cap:solid:{}:inherited:{iri}", mode.word()),
    }
}

/// What the host refuses to read as a grant, by name.
#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    /// `acl:origin` restricts by the requesting web origin, which a capability does not
    /// carry and a non-browser client can claim freely.
    Origin { acl: String, origin: String },
    /// A group document outside the pod: membership would be read from a party the pod
    /// does not control, at request time.
    RemoteGroup { acl: String, group: String },
    /// `acl:accessTo` or `acl:default` naming a resource other than the one the document
    /// governs.
    GovernsOther { acl: String, names: String },
    /// The document does not parse.
    Unparsed { acl: String, reason: String },
}

/// The body of an N3 Patch (or the SPARQL Update subset), by what it does.
#[derive(Clone, Copy, Debug, Default)]
struct Patch {
    conditions: bool,
    inserts: bool,
    deletes: bool,
}

impl Patch {
    /// Solid Protocol 0.11 section 5.3.1: a non-empty `?conditions` is a Read, a
    /// non-empty `?insertions` (also) an Append, a non-empty `?deletions` a Read and a
    /// Write. A patch that does nothing at all is checked as an Append, so an empty
    /// patch never needs less than an insert.
    fn modes(self) -> BTreeSet<Mode> {
        let mut modes = BTreeSet::new();
        if self.conditions {
            modes.insert(Read);
        }
        if self.inserts {
            modes.insert(Append);
        }
        if self.deletes {
            modes.extend([Read, Write]);
        }
        if modes.is_empty() {
            modes.insert(Append);
        }
        modes
    }
}

/// A Solid request, as the door sees it after the name map.
#[derive(Clone, Copy, Debug)]
enum Op {
    Get,
    Head,
    Put,
    Post { slug: Option<&'static str> },
    Patch(Patch),
    Delete,
}

/// Why a request is refused before or at the authorization check.
#[derive(Debug, PartialEq, Eq)]
enum Refused {
    /// `405`: the method is not offered on this target.
    MethodNotAllowed,
    /// `409`: the target cannot be made to exist this way.
    Conflict,
    /// `401` or `403`: the capability lacks this exact scope.
    Denied(String),
}

/// The ACL document's subject, when `target` names an ACL document (`{subject}.acl`).
/// The name map sends every such name to the ACL space, so no ordinary document can
/// have one.
fn acl_subject(target: &str) -> Option<&str> {
    target.strip_suffix(".acl")
}

fn parent(target: &str) -> Option<&str> {
    let at = target.trim_end_matches('/');
    at.rfind('/').map(|cut| &at[..=cut])
}

/// The pod as the host sees it: its access-control documents, its local groups, which
/// names exist, its owner (from the storage record) and the `urn:acl:pod:{pod}` thread.
struct Pod {
    owner: &'static str,
    acls: Vec<Acl>,
    groups: BTreeMap<&'static str, Vec<&'static str>>,
    existing: BTreeSet<String>,
    /// Cuts of the golden thread `urn:acl:pod:{pod}`.
    acl_cuts: u64,
}

impl Pod {
    /// The region that governs `target`: its own ACL if it has one, else the nearest
    /// ancestor container's inherited authorizations. Never a union of several.
    fn governing(&self, target: &str) -> Region {
        if self.acls.iter().any(|a| a.governs == target) {
            return Region::Own(target.to_string());
        }
        let mut at = target;
        while let Some(container) = parent(at) {
            if self.acls.iter().any(|a| a.governs == container) {
                return Region::Inherited(container.to_string());
            }
            at = container;
        }
        panic!("the pod root always has an ACL: {target}");
    }

    fn regions(&self) -> Vec<Region> {
        let mut regions = Vec::new();
        for acl in &self.acls {
            regions.push(Region::Own(acl.governs.to_string()));
            if acl.governs.ends_with('/') {
                regions.push(Region::Inherited(acl.governs.to_string()));
            }
        }
        regions
    }

    /// Every scope the pod's ACLs could grant, for the modes the operator allows. The
    /// ceiling is finite: two regions per container ACL, one per resource ACL.
    fn ceiling(&self, allowed: &[Mode]) -> Capability {
        let regions = self.regions();
        Capability::scoped(
            regions
                .iter()
                .flat_map(|r| allowed.iter().map(move |m| scope(*m, r))),
        )
    }

    /// What the host refuses in one document, by name.
    fn check(&self, acl: &Acl) -> Vec<Refusal> {
        if let Some(reason) = acl.unparsed {
            return vec![Refusal::Unparsed {
                acl: acl.governs.into(),
                reason: reason.into(),
            }];
        }
        let mut refused = Vec::new();
        for auth in &acl.authorizations {
            if let Some(origin) = auth.origin {
                refused.push(Refusal::Origin {
                    acl: acl.governs.into(),
                    origin: origin.into(),
                });
            }
            for named in [auth.access_to, auth.default].into_iter().flatten() {
                if named != acl.governs {
                    refused.push(Refusal::GovernsOther {
                        acl: acl.governs.into(),
                        names: named.into(),
                    });
                }
            }
            for w in &auth.who {
                if let Who::Group(g) = w {
                    if !g.starts_with(POD) {
                        refused.push(Refusal::RemoteGroup {
                            acl: acl.governs.into(),
                            group: (*g).into(),
                        });
                    }
                }
            }
        }
        refused
    }

    /// Read every ACL as a declaration for `who` (`None`: not signed in) and return the
    /// scopes it asks for. Any refusal anywhere fails the whole translation: the host
    /// never grants from a document it can only partly honor.
    fn translate(&self, who: Option<&str>) -> Result<BTreeSet<String>, Vec<Refusal>> {
        let refused: Vec<Refusal> = self.acls.iter().flat_map(|a| self.check(a)).collect();
        if !refused.is_empty() {
            return Err(refused);
        }
        let mut asked = BTreeSet::new();
        for acl in &self.acls {
            for auth in &acl.authorizations {
                let matches = auth.who.iter().any(|w| match w {
                    Who::Agent(a) => who == Some(*a),
                    Who::Public => true,
                    Who::Authenticated => who.is_some(),
                    Who::Group(g) => who.is_some_and(|me| {
                        self.groups
                            .get(g)
                            .is_some_and(|members| members.contains(&me))
                    }),
                });
                if !matches {
                    continue;
                }
                let mut regions = Vec::new();
                if auth.access_to == Some(acl.governs) {
                    regions.push(Region::Own(acl.governs.into()));
                }
                if auth.default == Some(acl.governs) && acl.governs.ends_with('/') {
                    regions.push(Region::Inherited(acl.governs.into()));
                }
                // `unknown_modes` are not read at all: they grant nothing.
                for mode in auth.modes.iter().flat_map(|m| m.implied()) {
                    for region in &regions {
                        asked.insert(scope(mode, region));
                    }
                }
            }
        }
        Ok(asked)
    }

    /// The unknown modes the pod's ACLs name, by document: ignored for access, and
    /// listed for the owner in the storage description, so an ignored mode is visible.
    fn ignored_modes(&self) -> Vec<(&'static str, &'static str)> {
        self.acls
            .iter()
            .flat_map(|a| {
                a.authorizations
                    .iter()
                    .flat_map(move |auth| auth.unknown_modes.iter().map(move |m| (a.governs, *m)))
            })
            .collect()
    }

    /// The owner's Control on every region of the pod, minted from the storage record,
    /// never from an ACL, so a broken or hostile ACL anywhere cannot lock the owner out
    /// of repairing it.
    fn owner_control(&self) -> Vec<String> {
        self.regions().iter().map(|r| scope(Control, r)).collect()
    }

    /// The door: what a request for `who` runs under. The ceiling bounds the
    /// translation; a pod whose ACLs do not translate grants nothing from them (it fails
    /// closed) and leaves the owner Control alone; the principal is the verified WebID,
    /// minted verbatim.
    fn door(&self, ceiling: &Capability, who: Option<&str>) -> Capability {
        let asked = self.translate(who).unwrap_or_default();
        let mut held: BTreeSet<String> = ceiling
            .attenuate(asked)
            .scopes()
            .expect("a scoped ceiling")
            .clone();
        if who == Some(self.owner) {
            held.extend(self.owner_control());
        }
        let granted = Capability::scoped(held);
        match who {
            Some(webid) => granted.with_principal(webid).expect("a mintable WebID"),
            None => granted,
        }
    }

    /// Enforcement: the one check every mode goes through.
    fn permits(&self, cap: &Capability, target: &str, mode: Mode) -> bool {
        cap.allows(&scope(mode, &self.governing(target)))
    }

    /// The modes `WAC-Allow` advertises for `cap` on `target`: computed by `permits`,
    /// never read from the ACL, so it cannot say more or less than is enforced.
    fn allowed(&self, cap: &Capability, target: &str) -> Vec<Mode> {
        MODES
            .into_iter()
            .filter(|m| self.permits(cap, target, *m))
            .collect()
    }

    /// The name `POST` to `container` creates. `Slug` is a hint: honored only as one
    /// safe segment that is free and does not name an ACL document; otherwise the host
    /// mints a name of its own (here a fixed id; in the host 128 random bits, base32).
    fn mint(&self, container: &str, slug: Option<&str>) -> String {
        if let Some(slug) = slug {
            let safe = !slug.is_empty()
                && slug != "."
                && slug != ".."
                && slug
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                && acl_subject(slug).is_none();
            let name = format!("{container}{slug}");
            if safe && !self.existing.contains(&name) {
                return name;
            }
        }
        format!("{container}r7x3kq")
    }

    /// The (resource, mode) pairs a request needs, every one of them, in the order the
    /// door checks them; or why it is refused before any check.
    fn required(&self, op: Op, target: &str) -> Result<Vec<(String, Mode)>, Refused> {
        // An ACL document: every verb needs Control on its subject, never Read or Write
        // (WAC 1.0: "the operation can only be allowed with the `acl:Control` access
        // mode"). It is never created by POST, and only for a subject that exists.
        if let Some(subject) = acl_subject(target) {
            return match op {
                Op::Post { .. } => Err(Refused::MethodNotAllowed),
                Op::Delete if subject == POD => Err(Refused::MethodNotAllowed),
                _ if !self.existing.contains(subject) => Err(Refused::Conflict),
                _ => Ok(vec![(subject.to_string(), Control)]),
            };
        }
        let exists = self.existing.contains(target);
        let on_target = |modes: BTreeSet<Mode>| {
            modes
                .into_iter()
                .map(|m| (target.to_string(), m))
                .collect::<Vec<_>>()
        };
        match op {
            // Read is checked before existence is told, so a 404 discloses nothing.
            Op::Get | Op::Head => Ok(on_target([Read].into())),
            Op::Put if exists => Ok(on_target([Write].into())),
            Op::Put => Ok(self.creating(target, [Write].into())),
            Op::Patch(p) if exists => Ok(on_target(p.modes())),
            Op::Patch(p) if p.deletes || p.conditions => Err(Refused::Conflict),
            Op::Patch(p) => Ok(self.creating(target, p.modes())),
            Op::Post { slug } => {
                if !target.ends_with('/') || !exists {
                    return Err(Refused::MethodNotAllowed);
                }
                // WAC 1.0: creating "as a member of a container" needs Append or Write
                // "on the resource to be created", and POST needs Append on the
                // container. Write includes Append, so Append is checked on both.
                let minted = self.mint(target, slug);
                Ok(vec![(target.to_string(), Append), (minted, Append)])
            }
            Op::Delete if target == POD => Err(Refused::MethodNotAllowed),
            Op::Delete => {
                // WAC 1.0: Write "on the resource and the containing container".
                let container = parent(target).expect("below the root");
                Ok(vec![
                    (target.to_string(), Write),
                    (container.to_string(), Write),
                ])
            }
        }
    }

    /// Creation by PUT or PATCH: Append on the nearest container that exists (it gains
    /// a member), Append on each missing intermediate container (each is a resource
    /// created as a member, empty), and the operation's own modes on the target.
    fn creating(&self, target: &str, modes: BTreeSet<Mode>) -> Vec<(String, Mode)> {
        let mut missing = Vec::new();
        let mut at = parent(target).expect("below the root");
        while !self.existing.contains(at) {
            missing.push(at.to_string());
            at = parent(at).expect("the root exists");
        }
        let mut needed = vec![(at.to_string(), Append)];
        needed.extend(missing.into_iter().rev().map(|c| (c, Append)));
        needed.extend(modes.into_iter().map(|m| (target.to_string(), m)));
        needed
    }

    /// The door's whole check for one request.
    fn authorize(&self, cap: &Capability, op: Op, target: &str) -> Result<(), Refused> {
        for (resource, mode) in self.required(op, target)? {
            if !self.permits(cap, &resource, mode) {
                return Err(Refused::Denied(scope(mode, &self.governing(&resource))));
            }
        }
        Ok(())
    }

    /// DELETE of a resource: its ACL document goes in the same write (Solid Protocol
    /// 0.11 section 5.4: "the server MUST also delete the associated auxiliary
    /// resources"), and when it had one the pod's ACL thread is cut, so every cached
    /// grant composition is recomputed.
    fn delete(&mut self, target: &str) {
        self.existing.remove(target);
        let before = self.acls.len();
        self.acls.retain(|a| a.governs != target);
        if self.acls.len() != before {
            self.acl_cuts += 1;
        }
    }
}

/// A pod: the root ACL gives alice everything (inherited) and the public read access
/// (inherited); `private/` has its own ACL that names alice alone, for Read only; the
/// inbox lets any signed-in agent append; `notes/` lets alice's friends (a group document
/// in the pod) read; `shared/` lets carol write without reading.
fn pod() -> Pod {
    let owner = Authorization {
        who: vec![Who::Agent(ALICE)],
        modes: MODES.to_vec(),
        access_to: Some(POD),
        default: Some(POD),
        ..Default::default()
    };
    let owns = |c: &'static str| Authorization {
        access_to: Some(c),
        default: Some(c),
        ..owner.clone()
    };
    Pod {
        owner: ALICE,
        acls: vec![
            Acl::new(
                POD,
                vec![
                    owner.clone(),
                    Authorization {
                        who: vec![Who::Public],
                        modes: vec![Read],
                        access_to: Some(POD),
                        default: Some(POD),
                        ..Default::default()
                    },
                ],
            ),
            Acl::new(
                PRIVATE,
                vec![Authorization {
                    who: vec![Who::Agent(ALICE)],
                    modes: vec![Read],
                    access_to: Some(PRIVATE),
                    default: Some(PRIVATE),
                    ..Default::default()
                }],
            ),
            Acl::new(
                INBOX,
                vec![
                    owns(INBOX),
                    Authorization {
                        who: vec![Who::Authenticated],
                        modes: vec![Append],
                        access_to: Some(INBOX),
                        default: Some(INBOX),
                        ..Default::default()
                    },
                ],
            ),
            Acl::new(
                NOTES,
                vec![
                    owns(NOTES),
                    Authorization {
                        who: vec![Who::Group(FRIENDS)],
                        modes: vec![Read],
                        access_to: Some(NOTES),
                        default: Some(NOTES),
                        ..Default::default()
                    },
                ],
            ),
            Acl::new(
                SHARED,
                vec![
                    owns(SHARED),
                    Authorization {
                        who: vec![Who::Agent(CAROL)],
                        modes: vec![Write],
                        access_to: Some(SHARED),
                        default: Some(SHARED),
                        ..Default::default()
                    },
                ],
            ),
        ],
        groups: BTreeMap::from([(FRIENDS, vec![BOB])]),
        existing: [
            POD, NOTES, NOTE, PRIVATE, DIARY, INBOX, SHARED, SHARED_DOC, GROUPS, FRIENDS,
        ]
        .into_iter()
        .map(String::from)
        .collect(),
        acl_cuts: 0,
    }
}

#[test]
fn a_webid_is_a_principal_as_it_is() {
    let minted = Capability::scoped(Vec::<String>::new())
        .with_principal(ALICE)
        .unwrap();
    assert_eq!(
        minted.principal(),
        Some(ALICE),
        "fragment and all, verbatim"
    );
    assert!(minted.acts_as(ALICE));
    assert!(!minted.acts_as("https://alice.example/profile/card"));

    // The WebIDs the kernel cannot carry; the host refuses to sign these in rather than
    // rewriting them, since a rewritten WebID would be a second identity.
    let empty = Capability::scoped(Vec::<String>::new());
    let wildcard = "https://pod.example/*/card#me";
    assert!(matches!(
        empty.with_principal(wildcard),
        Err(PrincipalError::Wildcard { .. })
    ));
    let long = format!("https://alice.example/{}#me", "a".repeat(MAX_PRINCIPAL_LEN));
    assert!(matches!(
        empty.with_principal(&long),
        Err(PrincipalError::TooLong { .. })
    ));
    assert!(matches!(
        empty.with_principal("/profile/card#me"),
        Err(PrincipalError::NotAnIri { .. })
    ));
}

#[test]
fn the_nearest_acl_governs_never_a_union() {
    let pod = pod();
    let ceiling = pod.ceiling(&MODES);
    let anyone = pod.door(&ceiling, None);
    let alice = pod.door(&ceiling, Some(ALICE));

    assert_eq!(pod.governing(NOTE), Region::Inherited(NOTES.into()));
    assert_eq!(pod.governing(DIARY), Region::Inherited(PRIVATE.into()));
    assert_eq!(pod.governing(PRIVATE), Region::Own(PRIVATE.into()));

    // The root's public read reaches what the root's ACL governs, and stops at `private/`.
    assert!(pod.permits(&anyone, POD, Read));
    assert!(!pod.permits(&anyone, DIARY, Read));
    // Alice holds everything at the root, but `private/`'s own ACL gives her Read only:
    // the root's inherited Write does not reach past a nearer ACL. Her Control there is
    // the owner's, from the storage record.
    assert!(pod.permits(&alice, "https://pod.example/alice/a.ttl", Write));
    assert!(pod.permits(&alice, DIARY, Read));
    assert!(!pod.permits(&alice, DIARY, Write));
    // The public read at the root does not reach `notes/`, which has its own ACL either.
    assert!(!pod.permits(&anyone, NOTE, Read));
    // No exclusion was needed for any of it: every scope held is a grant.
    let held = alice.scopes().unwrap();
    assert!(held.iter().all(|s| !ikigai_core::is_deny_scope(s)));
}

#[test]
fn write_includes_append_and_a_local_group_is_read() {
    let pod = pod();
    let ceiling = pod.ceiling(&MODES);
    let bob = pod.door(&ceiling, Some(BOB));
    let carol = pod.door(&ceiling, Some(CAROL));
    let anyone = pod.door(&ceiling, None);

    // The inbox: any signed-in agent appends, nobody else, and appending is not writing.
    assert_eq!(pod.allowed(&carol, INBOX), vec![Append]);
    assert_eq!(pod.allowed(&anyone, INBOX), vec![]);
    // Carol's Write on `shared/` carries Append with it, and no Read.
    assert_eq!(pod.allowed(&carol, SHARED_DOC), vec![Append, Write]);
    // Bob is in the friends group, a document in the pod; Carol is not.
    assert_eq!(pod.allowed(&bob, NOTE), vec![Read]);
    assert_eq!(pod.allowed(&carol, NOTE), vec![]);
}

#[test]
fn a_patch_is_checked_by_what_it_does() {
    let pod = pod();
    let ceiling = pod.ceiling(&MODES);
    let carol = pod.door(&ceiling, Some(CAROL));
    let inserts = Patch {
        inserts: true,
        ..Default::default()
    };
    let deletes = Patch {
        deletes: true,
        ..Default::default()
    };
    let conditional = Patch {
        conditions: true,
        inserts: true,
        ..Default::default()
    };

    // The modes, as Solid Protocol 0.11 section 5.3.1 states them.
    assert_eq!(inserts.modes(), [Append].into());
    assert_eq!(deletes.modes(), [Read, Write].into());
    assert_eq!(conditional.modes(), [Read, Append].into());
    assert_eq!(Patch::default().modes(), [Append].into());

    // Carol may write `shared/` but not read it: an insert passes; a delete needs Read
    // and Write, and a `where` needs Read, so both are refused on the Read.
    let read_scope = format!("urn:cap:solid:read:inherited:{SHARED}");
    assert_eq!(
        pod.authorize(&carol, Op::Patch(inserts), SHARED_DOC),
        Ok(())
    );
    assert_eq!(
        pod.authorize(&carol, Op::Patch(deletes), SHARED_DOC),
        Err(Refused::Denied(read_scope.clone()))
    );
    assert_eq!(
        pod.authorize(&carol, Op::Patch(conditional), SHARED_DOC),
        Err(Refused::Denied(read_scope))
    );
    // In the inbox she holds Append only: an insert passes, a delete is refused.
    let message = "https://pod.example/alice/inbox/m1.ttl";
    let mut pod = pod;
    pod.existing.insert(message.into());
    assert_eq!(pod.authorize(&carol, Op::Patch(inserts), message), Ok(()));
    assert!(pod.authorize(&carol, Op::Patch(deletes), message).is_err());
}

#[test]
fn creating_checks_the_container_and_the_resource_to_be_created() {
    let pod = pod();
    let ceiling = pod.ceiling(&MODES);
    let carol = pod.door(&ceiling, Some(CAROL));
    let bob = pod.door(&ceiling, Some(BOB));

    // PUT of a new document two levels below `shared/`: Append on `shared/` (it gains a
    // member), Append on each missing container, Write on the document.
    let deep = "https://pod.example/alice/shared/a/b/c.ttl";
    assert_eq!(
        pod.required(Op::Put, deep).unwrap(),
        vec![
            (SHARED.to_string(), Append),
            ("https://pod.example/alice/shared/a/".to_string(), Append),
            ("https://pod.example/alice/shared/a/b/".to_string(), Append),
            (deep.to_string(), Write),
        ]
    );
    assert_eq!(pod.authorize(&carol, Op::Put, deep), Ok(()));
    // A creating PATCH gets the same container checks, with the patch's own modes.
    let inserts = Patch {
        inserts: true,
        ..Default::default()
    };
    assert_eq!(
        pod.required(Op::Patch(inserts), deep).unwrap(),
        vec![
            (SHARED.to_string(), Append),
            ("https://pod.example/alice/shared/a/".to_string(), Append),
            ("https://pod.example/alice/shared/a/b/".to_string(), Append),
            (deep.to_string(), Append),
        ]
    );
    // A PATCH that deletes or has a `where` cannot create: there is nothing to match.
    let deletes = Patch {
        deletes: true,
        ..Default::default()
    };
    assert_eq!(
        pod.required(Op::Patch(deletes), deep),
        Err(Refused::Conflict)
    );

    // POST to the inbox: Append on the container and on the name it creates. Carol may.
    let posted = pod.required(Op::Post { slug: None }, INBOX).unwrap();
    assert_eq!(posted[0], (INBOX.to_string(), Append));
    assert_eq!(posted[1].1, Append);
    assert!(posted[1].0.starts_with(INBOX));
    assert_eq!(
        pod.authorize(&carol, Op::Post { slug: None }, INBOX),
        Ok(())
    );
    // Bob may read `notes/` but not add to it.
    assert_eq!(
        pod.authorize(&bob, Op::Post { slug: None }, NOTES),
        Err(Refused::Denied(format!("urn:cap:solid:append:own:{NOTES}")))
    );
    // DELETE: Write on the resource and on its container. Carol holds Write on both
    // `shared/plan.ttl` (`acl:default`) and `shared/` (`acl:accessTo`), so she may
    // delete there; in the inbox she holds Append only, so she may not.
    assert_eq!(pod.authorize(&carol, Op::Delete, SHARED_DOC), Ok(()));
    let mut with_message = pod;
    let message = "https://pod.example/alice/inbox/m1.ttl";
    with_message.existing.insert(message.into());
    assert!(with_message.authorize(&carol, Op::Delete, message).is_err());
    assert_eq!(
        with_message.required(Op::Delete, POD),
        Err(Refused::MethodNotAllowed)
    );
}

#[test]
fn an_acl_document_needs_control_on_its_subject() {
    let pod = pod();
    let ceiling = pod.ceiling(&MODES);
    let alice = pod.door(&ceiling, Some(ALICE));
    let bob = pod.door(&ceiling, Some(BOB));
    let carol = pod.door(&ceiling, Some(CAROL));
    let notes_acl = format!("{NOTES}.acl");
    let shared_acl = format!("{SHARED}.acl");

    let patch = Op::Patch(Patch {
        inserts: true,
        ..Default::default()
    });
    for op in [Op::Get, Op::Head, Op::Put, patch, Op::Delete] {
        assert_eq!(
            pod.required(op, &notes_acl).unwrap(),
            vec![(NOTES.to_string(), Control)],
            "{op:?}"
        );
        assert_eq!(pod.authorize(&alice, op, &notes_acl), Ok(()), "{op:?}");
    }
    // Bob reads `notes/`, Carol writes `shared/`: neither reaches the ACL document.
    assert!(pod.authorize(&bob, Op::Get, &notes_acl).is_err());
    assert!(pod.authorize(&carol, Op::Put, &shared_acl).is_err());
    assert!(pod.authorize(&carol, Op::Get, &shared_acl).is_err());
    // No POST creates an ACL document, a Slug cannot name one, an ACL document for a
    // subject that does not exist is a conflict, and the root's is never deleted.
    assert_eq!(
        pod.required(Op::Post { slug: None }, &notes_acl),
        Err(Refused::MethodNotAllowed)
    );
    assert_eq!(
        pod.mint(NOTES, Some("today.ttl.acl")),
        format!("{NOTES}r7x3kq")
    );
    assert_eq!(pod.mint(NOTES, Some(".acl")), format!("{NOTES}r7x3kq"));
    assert_eq!(pod.mint(NOTES, Some("today.ttl")), format!("{NOTES}r7x3kq"));
    assert_eq!(
        pod.mint(NOTES, Some("tomorrow.ttl")),
        format!("{NOTES}tomorrow.ttl")
    );
    assert_eq!(
        pod.required(Op::Put, &format!("{NOTES}absent.ttl.acl")),
        Err(Refused::Conflict)
    );
    assert_eq!(
        pod.required(Op::Delete, &format!("{POD}.acl")),
        Err(Refused::MethodNotAllowed)
    );
}

#[test]
fn deleting_a_resource_deletes_its_acl_and_cuts_the_acl_thread() {
    let mut pod = pod();
    // `notes/today.ttl` gets an ACL of its own that lets carol read it.
    pod.acls.push(Acl::new(
        NOTE,
        vec![Authorization {
            who: vec![Who::Agent(CAROL)],
            modes: vec![Read],
            access_to: Some(NOTE),
            ..Default::default()
        }],
    ));
    let ceiling = pod.ceiling(&MODES);
    assert!(pod.permits(&pod.door(&ceiling, Some(CAROL)), NOTE, Read));

    pod.delete(NOTE);
    assert_eq!(pod.acl_cuts, 1, "the pod's ACL thread is cut");
    assert!(pod.acls.iter().all(|a| a.governs != NOTE));

    // A document created again at the same name is governed by `notes/`, not by the
    // ACL its predecessor had: carol cannot read it.
    pod.existing.insert(NOTE.into());
    assert_eq!(pod.governing(NOTE), Region::Inherited(NOTES.into()));
    let ceiling = pod.ceiling(&MODES);
    assert!(!pod.permits(&pod.door(&ceiling, Some(CAROL)), NOTE, Read));

    // Deleting a document without an ACL cuts nothing.
    pod.delete(SHARED_DOC);
    assert_eq!(pod.acl_cuts, 1);
}

#[test]
fn a_grant_never_leaves_the_ceiling() {
    let mut pod = pod();
    // An ACL that gives bob Control on `notes/`.
    pod.acls[3].authorizations.push(Authorization {
        who: vec![Who::Agent(BOB)],
        modes: vec![Control],
        access_to: Some(NOTES),
        ..Default::default()
    });
    // An operator's ceiling without Control: an ACL cannot hand out Control.
    let ceiling = pod.ceiling(&[Read, Append, Write]);
    let bob = pod.door(&ceiling, Some(BOB));
    assert!(!pod.permits(&bob, NOTES, Control));
    assert_eq!(pod.allowed(&bob, NOTES), vec![Read]);
    // The owner's Control is the storage record's, not an ACL's: it stays.
    let alice = pod.door(&ceiling, Some(ALICE));
    assert_eq!(pod.allowed(&alice, POD), MODES.to_vec());

    // An authorization that names another pod's resource is refused, not granted.
    pod.acls[0].authorizations.push(Authorization {
        who: vec![Who::Agent(CAROL)],
        modes: vec![Write],
        access_to: Some(OTHER_POD),
        ..Default::default()
    });
    assert_eq!(
        pod.translate(Some(CAROL)),
        Err(vec![Refusal::GovernsOther {
            acl: POD.into(),
            names: OTHER_POD.into(),
        }])
    );
}

#[test]
fn what_cannot_be_honored_is_refused_by_name() {
    let mut pod = pod();
    pod.acls[0].authorizations.push(Authorization {
        who: vec![Who::Agent(CAROL)],
        modes: vec![Read],
        access_to: Some(POD),
        origin: Some("https://app.example"),
        ..Default::default()
    });
    pod.acls[3].authorizations.push(Authorization {
        who: vec![Who::Group("https://groups.example/team.ttl")],
        modes: vec![Read],
        access_to: Some(NOTES),
        ..Default::default()
    });
    pod.acls[1].unparsed = Some("line 3: expected `.`");
    // Every refusal is named, and the whole translation fails: even bob, whom no
    // refused authorization names, gets nothing from a pod the host can only partly
    // honor. The host refuses such a document when it is written (`422`), so this is
    // the load-time case: an imported pod.
    let refused = pod.translate(Some(BOB)).unwrap_err();
    assert_eq!(
        refused,
        vec![
            Refusal::Origin {
                acl: POD.into(),
                origin: "https://app.example".into(),
            },
            Refusal::Unparsed {
                acl: PRIVATE.into(),
                reason: "line 3: expected `.`".into(),
            },
            Refusal::RemoteGroup {
                acl: NOTES.into(),
                group: "https://groups.example/team.ttl".into(),
            },
        ]
    );
    let ceiling = pod.ceiling(&MODES);
    assert_eq!(pod.allowed(&pod.door(&ceiling, Some(BOB)), NOTE), vec![]);
    assert_eq!(pod.allowed(&pod.door(&ceiling, None), POD), vec![]);
}

#[test]
fn an_unknown_mode_grants_nothing_and_fails_nothing() {
    let mut pod = pod();
    pod.acls[3].authorizations.push(Authorization {
        who: vec![Who::Agent(CAROL)],
        modes: vec![Read],
        unknown_modes: vec!["https://vocab.example/ns#Frobnicate"],
        access_to: Some(NOTES),
        default: Some(NOTES),
        ..Default::default()
    });
    // WAC 1.0 section 7.2: processed as if absent, never increasing access.
    let ceiling = pod.ceiling(&MODES);
    let carol = pod.door(&ceiling, Some(CAROL));
    assert_eq!(pod.allowed(&carol, NOTE), vec![Read]);
    assert!(pod.translate(Some(CAROL)).is_ok());
    assert_eq!(
        pod.ignored_modes(),
        vec![(NOTES, "https://vocab.example/ns#Frobnicate")]
    );
}

#[test]
fn the_owner_can_repair_any_acl_that_fails_translation() {
    let mut pod = pod();
    // A nested document's ACL that does not parse, deep below the root.
    pod.acls.push(Acl {
        governs: NOTE,
        authorizations: vec![],
        unparsed: Some("line 1: unexpected end of input"),
    });
    let ceiling = pod.ceiling(&MODES);
    let alice = pod.door(&ceiling, Some(ALICE));
    let bob = pod.door(&ceiling, Some(BOB));

    // The pod fails closed: bob's friend read is gone, and so is alice's own read,
    // since her Read came from an ACL.
    assert!(pod.authorize(&bob, Op::Get, NOTE).is_err());
    assert!(pod.authorize(&alice, Op::Get, NOTE).is_err());
    // But the owner holds Control everywhere, from the storage record: she can read,
    // replace or remove the broken ACL, and any other.
    let note_acl = format!("{NOTE}.acl");
    for op in [Op::Get, Op::Put, Op::Delete] {
        assert_eq!(pod.authorize(&alice, op, &note_acl), Ok(()), "{op:?}");
        assert_eq!(
            pod.authorize(&alice, op, &format!("{PRIVATE}.acl")),
            Ok(()),
            "{op:?}"
        );
    }
    assert!(pod.authorize(&bob, Op::Get, &note_acl).is_err());

    // She removes it; the pod translates again and the reads come back.
    pod.acls.retain(|a| a.governs != NOTE);
    let ceiling = pod.ceiling(&MODES);
    assert_eq!(
        pod.authorize(&pod.door(&ceiling, Some(BOB)), Op::Get, NOTE),
        Ok(())
    );
}

/// The Solid mount's read, as a kernel endpoint: it declares the family the floor checks
/// and enforces the exact scope itself, the shape ikigai-fs and ikigai-store already use.
fn kernel(pod: Arc<Pod>, targets: &[&'static str]) -> Kernel {
    let mut space = EndpointSpace::new();
    for target in targets {
        let pod = Arc::clone(&pod);
        let endpoint = FnEndpoint::new("solid", move |inv| {
            let target = inv.request.target.as_str();
            match pod.authorize(inv.capability, Op::Get, target) {
                Ok(()) => Ok(Representation::new(
                    ReprType::new("text/turtle"),
                    b"<> a <http://www.w3.org/ns/ldp#Resource> .".to_vec(),
                )),
                Err(Refused::Denied(needed)) => Err(Error::Denied(
                    format!("capability does not grant `{needed}`").into(),
                )),
                Err(other) => panic!("a read is never refused otherwise: {other:?}"),
            }
        })
        .with_description(
            Description::new("solid")
                .verb(Verb::Source)
                .requires("urn:cap:solid:read:*"),
        );
        space = space.bind(Exact::new(*target), endpoint);
    }
    Kernel::new(Arc::new(space))
}

#[test]
fn what_is_advertised_is_what_is_enforced() {
    let pod = Arc::new(pod());
    let ceiling = pod.ceiling(&MODES);
    let targets = [POD, NOTE, DIARY, INBOX, SHARED_DOC];
    let kernel = kernel(Arc::clone(&pod), &targets);
    let all = MODES.to_vec();
    // The expected table, written out by hand from the fixture's ACLs, so a wrong
    // `permits` fails here rather than agreeing with itself.
    let expected: [(Option<&str>, [Vec<Mode>; 5]); 4] = [
        (None, [vec![Read], vec![], vec![], vec![], vec![]]),
        (
            Some(ALICE),
            [
                all.clone(),
                all.clone(),
                vec![Read, Control],
                all.clone(),
                all.clone(),
            ],
        ),
        (
            Some(BOB),
            [vec![Read], vec![Read], vec![], vec![Append], vec![]],
        ),
        (
            Some(CAROL),
            [
                vec![Read],
                vec![],
                vec![],
                vec![Append],
                vec![Append, Write],
            ],
        ),
    ];
    for (who, row) in expected {
        let cap = pod.door(&ceiling, who);
        for (target, modes) in targets.iter().zip(row) {
            assert_eq!(pod.allowed(&cap, target), modes, "{who:?} on {target}");
            let request = Request::new(Verb::Source, Iri::parse(*target).unwrap());
            let served = block_on(kernel.issue(request, &cap));
            assert_eq!(
                modes.contains(&Read),
                served.is_ok(),
                "{who:?} reading {target}: expected {modes:?}, served {served:?}"
            );
            if let Err(e) = served {
                assert!(matches!(e, Error::Denied(_)), "{e}");
            }
        }
    }
    // A capability with no Solid scope at all never reaches the endpoint: the kernel's
    // floor refuses it on the declared family.
    let none = Capability::scoped(Vec::<String>::new());
    let refused =
        block_on(kernel.issue(Request::new(Verb::Source, Iri::parse(POD).unwrap()), &none))
            .unwrap_err();
    assert!(
        refused.to_string().contains("urn:cap:solid:read:*"),
        "{refused}"
    );
}
