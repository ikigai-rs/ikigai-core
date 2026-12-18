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
//! - A translated grant never leaves the ceiling: `Capability::attenuate` keeps only what
//!   the ceiling holds, so an ACL that grants `Control` under a ceiling without it grants
//!   nothing, and an authorization naming another pod's resource is refused.
//! - What the host advertises (the `WAC-Allow` header) is computed from the capability
//!   by the same function that enforces, so declared equals enforced; the kernel's floor
//!   declares the family `urn:cap:solid:read:*`, and the endpoint enforces the exact scope.
//! - What the host cannot honor (`acl:origin`, a group document in another pod) is
//!   refused by name, never ignored: ignoring a restriction would widen access.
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

const MODES: [Mode; 4] = [Mode::Read, Mode::Append, Mode::Write, Mode::Control];

impl Mode {
    fn word(self) -> &'static str {
        match self {
            Mode::Read => "read",
            Mode::Append => "append",
            Mode::Write => "write",
            Mode::Control => "control",
        }
    }

    /// WAC: Write includes Append. Control includes nothing else.
    fn implied(self) -> Vec<Mode> {
        match self {
            Mode::Write => vec![Mode::Write, Mode::Append],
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
    access_to: Option<&'static str>,
    default: Option<&'static str>,
    origin: Option<&'static str>,
}

/// One access-control document and the resource it governs.
struct Acl {
    governs: &'static str,
    authorizations: Vec<Authorization>,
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
}

/// The pod as the host sees it: its access-control documents and its local groups.
struct Pod {
    acls: Vec<Acl>,
    groups: BTreeMap<&'static str, Vec<&'static str>>,
}

impl Pod {
    /// The region that governs `target`: its own ACL if it has one, else the nearest
    /// ancestor container's inherited authorizations. Never a union of several.
    fn governing(&self, target: &str) -> Region {
        if self.acls.iter().any(|a| a.governs == target) {
            return Region::Own(target.to_string());
        }
        let mut at = target.trim_end_matches('/');
        while let Some(cut) = at.rfind('/') {
            let container = &at[..=cut];
            if self.acls.iter().any(|a| a.governs == container) {
                return Region::Inherited(container.to_string());
            }
            at = &at[..cut];
        }
        panic!("the pod root always has an ACL: {target}");
    }

    /// Every scope the pod's ACLs could grant, for the modes the operator allows. The
    /// ceiling is finite: two regions per container ACL, one per resource ACL.
    fn ceiling(&self, allowed: &[Mode]) -> Capability {
        let mut scopes = Vec::new();
        for acl in &self.acls {
            let mut regions = vec![Region::Own(acl.governs.to_string())];
            if acl.governs.ends_with('/') {
                regions.push(Region::Inherited(acl.governs.to_string()));
            }
            for region in &regions {
                for mode in allowed {
                    scopes.push(scope(*mode, region));
                }
            }
        }
        Capability::scoped(scopes)
    }

    /// Read every ACL as a declaration for `who` (`None`: not signed in) and return the
    /// scopes it asks for. Any refusal anywhere fails the whole translation: the host
    /// never grants from a document it can only partly honor.
    fn translate(&self, who: Option<&str>) -> Result<BTreeSet<String>, Vec<Refusal>> {
        let mut asked = BTreeSet::new();
        let mut refused = Vec::new();
        for acl in &self.acls {
            for auth in &acl.authorizations {
                if let Some(origin) = auth.origin {
                    refused.push(Refusal::Origin {
                        acl: acl.governs.into(),
                        origin: origin.into(),
                    });
                    continue;
                }
                for named in [auth.access_to, auth.default].into_iter().flatten() {
                    if named != acl.governs {
                        refused.push(Refusal::GovernsOther {
                            acl: acl.governs.into(),
                            names: named.into(),
                        });
                    }
                }
                let mut matches = false;
                for w in &auth.who {
                    matches |= match w {
                        Who::Agent(a) => who == Some(*a),
                        Who::Public => true,
                        Who::Authenticated => who.is_some(),
                        Who::Group(g) if !g.starts_with(POD) => {
                            refused.push(Refusal::RemoteGroup {
                                acl: acl.governs.into(),
                                group: (*g).into(),
                            });
                            false
                        }
                        Who::Group(g) => who.is_some_and(|me| {
                            self.groups
                                .get(g)
                                .is_some_and(|members| members.contains(&me))
                        }),
                    };
                }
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
                for mode in auth.modes.iter().flat_map(|m| m.implied()) {
                    for region in &regions {
                        asked.insert(scope(mode, region));
                    }
                }
            }
        }
        if refused.is_empty() {
            Ok(asked)
        } else {
            Err(refused)
        }
    }

    /// The door: what a request for `who` runs under. The ceiling bounds the
    /// translation; the principal is the verified WebID, minted verbatim.
    fn door(&self, ceiling: &Capability, who: Option<&str>) -> Capability {
        let asked = self.translate(who).expect("the pod's ACLs translate");
        let granted = ceiling.attenuate(asked);
        match who {
            Some(webid) => granted.with_principal(webid).expect("a mintable WebID"),
            None => granted,
        }
    }

    /// Enforcement: the one check every verb goes through.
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
}

/// A pod: the root ACL gives alice everything (inherited) and the public read access
/// (inherited); `private/` has its own ACL that names alice alone, for Read only; the
/// inbox lets any signed-in agent append; `notes/` lets alice's friends (a group document
/// in the pod) read.
fn pod() -> Pod {
    let owner = Authorization {
        who: vec![Who::Agent(ALICE)],
        modes: MODES.to_vec(),
        access_to: Some(POD),
        default: Some(POD),
        ..Default::default()
    };
    Pod {
        acls: vec![
            Acl {
                governs: POD,
                authorizations: vec![
                    owner.clone(),
                    Authorization {
                        who: vec![Who::Public],
                        modes: vec![Mode::Read],
                        access_to: Some(POD),
                        default: Some(POD),
                        ..Default::default()
                    },
                ],
            },
            Acl {
                governs: PRIVATE,
                authorizations: vec![Authorization {
                    who: vec![Who::Agent(ALICE)],
                    modes: vec![Mode::Read],
                    access_to: Some(PRIVATE),
                    default: Some(PRIVATE),
                    ..Default::default()
                }],
            },
            Acl {
                governs: INBOX,
                authorizations: vec![
                    Authorization {
                        access_to: Some(INBOX),
                        default: Some(INBOX),
                        ..owner.clone()
                    },
                    Authorization {
                        who: vec![Who::Authenticated],
                        modes: vec![Mode::Append],
                        access_to: Some(INBOX),
                        ..Default::default()
                    },
                ],
            },
            Acl {
                governs: NOTES,
                authorizations: vec![
                    Authorization {
                        access_to: Some(NOTES),
                        default: Some(NOTES),
                        ..owner
                    },
                    Authorization {
                        who: vec![Who::Group(FRIENDS)],
                        modes: vec![Mode::Read],
                        access_to: Some(NOTES),
                        default: Some(NOTES),
                        ..Default::default()
                    },
                ],
            },
        ],
        groups: BTreeMap::from([(FRIENDS, vec![BOB])]),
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
    assert!(pod.permits(&anyone, POD, Mode::Read));
    assert!(!pod.permits(&anyone, DIARY, Mode::Read));
    // Alice holds everything at the root, but `private/`'s own ACL gives her Read only:
    // the root's inherited Write does not reach past a nearer ACL.
    assert!(pod.permits(&alice, "https://pod.example/alice/a.ttl", Mode::Write));
    assert!(pod.permits(&alice, DIARY, Mode::Read));
    assert!(!pod.permits(&alice, DIARY, Mode::Write));
    assert!(!pod.permits(&alice, PRIVATE, Mode::Control));
    // The public read at the root does not reach `notes/`, which has its own ACL either.
    assert!(!pod.permits(&anyone, NOTE, Mode::Read));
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
    assert_eq!(pod.allowed(&carol, INBOX), vec![Mode::Append]);
    assert_eq!(pod.allowed(&anyone, INBOX), vec![]);
    // Alice's Write on the inbox carries Append with it.
    let alice = pod.door(&ceiling, Some(ALICE));
    assert_eq!(pod.allowed(&alice, INBOX), MODES.to_vec());
    // Bob is in the friends group, a document in the pod; Carol is not.
    assert_eq!(pod.allowed(&bob, NOTE), vec![Mode::Read]);
    assert_eq!(pod.allowed(&carol, NOTE), vec![]);
}

#[test]
fn a_grant_never_leaves_the_ceiling() {
    let pod = pod();
    // An operator's ceiling without Control: access-control documents are edited only
    // through the owner's own door, never by an ACL-derived grant.
    let ceiling = pod.ceiling(&[Mode::Read, Mode::Append, Mode::Write]);
    let alice = pod.door(&ceiling, Some(ALICE));
    // The root ACL gives alice Control; the capability does not hold it, so the header
    // does not advertise it and the check refuses it.
    assert_eq!(
        pod.allowed(&alice, POD),
        vec![Mode::Read, Mode::Append, Mode::Write]
    );
    assert!(!pod.permits(&alice, POD, Mode::Control));

    // An authorization that names another pod's resource is refused, not granted.
    let mut reaching = pod;
    reaching.acls[0].authorizations.push(Authorization {
        who: vec![Who::Agent(CAROL)],
        modes: vec![Mode::Write],
        access_to: Some(OTHER_POD),
        ..Default::default()
    });
    assert_eq!(
        reaching.translate(Some(CAROL)),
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
        modes: vec![Mode::Read],
        access_to: Some(POD),
        origin: Some("https://app.example"),
        ..Default::default()
    });
    pod.acls[3].authorizations.push(Authorization {
        who: vec![Who::Group("https://groups.example/team.ttl")],
        modes: vec![Mode::Read],
        access_to: Some(NOTES),
        ..Default::default()
    });
    // Both refusals are named, and the whole translation fails: even alice, whom neither
    // authorization names, gets nothing from a pod the host can only partly honor. The
    // host refuses such a document when it is written (`422`), so this is the load-time
    // case: an imported pod.
    let refused = pod.translate(Some(ALICE)).unwrap_err();
    assert_eq!(
        refused,
        vec![
            Refusal::Origin {
                acl: POD.into(),
                origin: "https://app.example".into(),
            },
            Refusal::RemoteGroup {
                acl: NOTES.into(),
                group: "https://groups.example/team.ttl".into(),
            },
        ]
    );
}

/// The Solid mount's read, as a kernel endpoint: it declares the family the floor checks
/// and enforces the exact scope itself, the shape ikigai-fs and ikigai-store already use.
fn kernel(pod: Arc<Pod>) -> Kernel {
    let mut space = EndpointSpace::new();
    for target in [POD, NOTE, DIARY, INBOX] {
        let pod = Arc::clone(&pod);
        let endpoint = FnEndpoint::new("solid", move |inv| {
            let target = inv.request.target.as_str();
            if pod.permits(inv.capability, target, Mode::Read) {
                Ok(Representation::new(
                    ReprType::new("text/turtle"),
                    b"<> a <http://www.w3.org/ns/ldp#Resource> .".to_vec(),
                ))
            } else {
                let needed = scope(Mode::Read, &pod.governing(target));
                Err(Error::Denied(
                    format!("capability does not grant `{needed}`").into(),
                ))
            }
        })
        .with_description(
            Description::new("solid")
                .verb(Verb::Source)
                .requires("urn:cap:solid:read:*"),
        );
        space = space.bind(Exact::new(target), endpoint);
    }
    Kernel::new(Arc::new(space))
}

#[test]
fn what_is_advertised_is_what_is_enforced() {
    let pod = Arc::new(pod());
    let ceiling = pod.ceiling(&MODES);
    let kernel = kernel(Arc::clone(&pod));
    let callers = [None, Some(ALICE), Some(BOB), Some(CAROL)];
    for who in callers {
        let cap = pod.door(&ceiling, who);
        for target in [POD, NOTE, DIARY, INBOX] {
            let advertised = pod.allowed(&cap, target).contains(&Mode::Read);
            let request = Request::new(Verb::Source, Iri::parse(target).unwrap());
            let served = block_on(kernel.issue(request, &cap));
            assert_eq!(
                advertised,
                served.is_ok(),
                "{who:?} reading {target}: advertised {advertised}, served {served:?}"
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
