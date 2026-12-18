//! **Role templates as resolvable, versioned records** (ledger #4921;
//! `docs/design/role-templates.md`). Proposed, test-only: nothing in `src/` changes.
//!
//! Today a grant is a row only the host's code knows: `Kernel::grants()` lists
//! `(prefix, scopes)`, with no name for the set of scopes, no version, and no resource a
//! partner could read before accepting it (`urn:kernel:grants` is not built). The first two
//! tests pin that gap.
//!
//! The rest prove the note's decisions with a prototype built from public API alone: each
//! template version is an immutable record at `urn:role:name:{name}:version:{n}`, readable with no
//! authority; `urn:role:name:{name}` answers the newest version; a partner reads a version and
//! accepts it by citing its name AND the digest of the bytes it read; the host builds the
//! grant from the cited record, so the grant can never hold more than what was read; and a
//! newer version changes nothing for a grant already made.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use futures::executor::block_on;
use ikigai_core::{
    Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType, Representation, Request,
    Verb,
};

const ROLE: &str = "urn:role:name:dashboard-reader";
const V1: &str = "urn:role:name:dashboard-reader:version:1";
const V2: &str = "urn:role:name:dashboard-reader:version:2";
const DASH_READ: &str = "urn:cap:dash:read";
const DASH_EXPORT: &str = "urn:cap:dash:export";
const PARTNER: &str = "https://partner.example/";
/// The digest's domain, so a template digest can never be confused with another BLAKE3 use.
const DOMAIN: &str = "ikigai.role-template.v0";

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn source(target: &str) -> Request {
    Request::new(Verb::Source, iri(target))
}

/// One template version's record, in the shape the note proposes: Turtle, one `ik:scope` per
/// line in sorted order, and the version it supersedes.
fn record(version: u32, scopes: &[&str]) -> String {
    let mut sorted: Vec<&str> = scopes.to_vec();
    sorted.sort_unstable();
    let mut out = format!(
        "<{ROLE}:version:{version}> a ik:RoleTemplate ;\n    ik:templateOf <{ROLE}> ;\n    ik:templateVersion {version} ;\n"
    );
    if version > 1 {
        out.push_str(&format!(
            "    ik:supersedes <{ROLE}:version:{}> ;\n",
            version - 1
        ));
    }
    for scope in sorted {
        out.push_str(&format!("    ik:scope <{scope}> ;\n"));
    }
    out.push_str("    .\n");
    out
}

/// The scopes a record names, read back from its bytes: what a host builds a grant from.
fn scopes_of(bytes: &[u8]) -> BTreeSet<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| line.trim().strip_prefix("ik:scope <"))
        .filter_map(|rest| rest.strip_suffix("> ;"))
        .map(str::to_string)
        .collect()
}

fn digest(bytes: &[u8]) -> String {
    let mut hasher = blake3::Hasher::new_derive_key(DOMAIN);
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
    hasher.finalize().to_hex().to_string()
}

/// A served record. The `Mutex` lets one test play a host that rewrites a published version,
/// which the design forbids and the citation's digest detects.
fn door(body: Arc<Mutex<String>>) -> FnEndpoint {
    FnEndpoint::new("role-template", move |_| {
        Ok(Representation::new(
            ReprType::new("text/turtle"),
            body.lock().unwrap().clone().into_bytes(),
        ))
    })
}

struct Host {
    kernel: Kernel,
    v1: Arc<Mutex<String>>,
}

/// A host publishing `dashboard-reader` v1 and, when `with_v2`, a wider v2. The unversioned
/// name answers the newest version published.
fn host(with_v2: bool) -> Host {
    let v1 = Arc::new(Mutex::new(record(1, &[DASH_READ])));
    let v2 = Arc::new(Mutex::new(record(2, &[DASH_READ, DASH_EXPORT])));
    let newest = if with_v2 { &v2 } else { &v1 };
    let mut space = EndpointSpace::new()
        .bind(Exact::new(V1), door(Arc::clone(&v1)))
        .bind(Exact::new(ROLE), door(Arc::clone(newest)));
    if with_v2 {
        space = space.bind(Exact::new(V2), door(Arc::clone(&v2)));
    }
    Host {
        kernel: Kernel::new(Arc::new(space)),
        v1,
    }
}

/// What a partner sends back when it accepts: the exact version and the digest of what it read.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Acceptance {
    template: String,
    digest: String,
}

/// A grant made from a template: the partner's capability and the citation it was made from.
struct PartnerGrant {
    capability: Capability,
    cites: Acceptance,
}

/// The partner's side: read the version, with no authority at all, and cite what was read.
fn read_and_accept(kernel: &Kernel, template: &str) -> (Vec<u8>, Acceptance) {
    let nobody = Capability::scoped(Vec::<String>::new());
    let read = block_on(kernel.issue(source(template), &nobody)).expect("a template is public");
    let acceptance = Acceptance {
        template: template.to_string(),
        digest: digest(&read.bytes),
    };
    (read.bytes, acceptance)
}

/// The host's side: re-read the cited version, refuse if it is not the bytes the partner
/// read, and build the grant from the record, never from a list held elsewhere.
fn make_grant(
    kernel: &Kernel,
    host_cap: &Capability,
    accepted: &Acceptance,
) -> Result<PartnerGrant, String> {
    if accepted.template == ROLE {
        return Err("a grant cites a version, never the moving name".into());
    }
    let read = block_on(kernel.issue(source(&accepted.template), host_cap))
        .map_err(|e| format!("cited version unreadable: {e:?}"))?;
    if digest(&read.bytes) != accepted.digest {
        return Err(format!(
            "{} is not what the partner read",
            accepted.template
        ));
    }
    let scopes = scopes_of(&read.bytes);
    // As `Kernel::try_with_grants` refuses `NotHeld`: a scope the host does not hold is
    // refused, never silently dropped, or the partner holds less than the version it accepted.
    if let Some(missing) = scopes.iter().find(|scope| !host_cap.allows(scope)) {
        return Err(format!("the host does not hold {missing}"));
    }
    let capability = host_cap
        .attenuate(scopes)
        .with_principal(PARTNER)
        .map_err(|e| format!("{e:?}"))?;
    Ok(PartnerGrant {
        capability,
        cites: accepted.clone(),
    })
}

// ---------------------------------------------------------------------------------------
// The reproduction: what core offers today.
// ---------------------------------------------------------------------------------------

#[test]
fn today_a_grant_names_no_template_and_no_version() {
    let kernel = Kernel::new(Arc::new(EndpointSpace::new()))
        .with_grants(&Capability::root(), [("urn:dash:", [DASH_READ])]);
    // The whole of what the host can say about a grant: a prefix and its scopes. Nothing
    // names the set of scopes, so two grants of the same role cannot be told to be one role,
    // and nothing says which revision of a role a grant was made from.
    let listed: Vec<(String, Vec<String>)> = kernel.grants();
    assert_eq!(
        listed,
        [("urn:dash:".to_string(), vec![DASH_READ.to_string()])]
    );
}

#[test]
fn today_there_is_no_grant_resource_a_partner_could_read() {
    let kernel = Kernel::new(Arc::new(EndpointSpace::new()))
        .with_grants(&Capability::root(), [("urn:dash:", [DASH_READ])]);
    let refused = block_on(kernel.issue(source("urn:kernel:grants"), &Capability::root()));
    assert!(
        refused.is_err(),
        "urn:kernel:grants is not built (sub-request-authority.md): {refused:?}"
    );
}

// ---------------------------------------------------------------------------------------
// The prototype.
// ---------------------------------------------------------------------------------------

#[test]
fn a_partner_reads_a_version_before_accepting_and_the_grant_is_what_it_read() {
    let host = host(false);
    let (bytes, accepted) = read_and_accept(&host.kernel, V1);
    assert_eq!(scopes_of(&bytes), BTreeSet::from([DASH_READ.to_string()]));

    let grant = make_grant(&host.kernel, &Capability::root(), &accepted).unwrap();
    assert!(grant.capability.allows(DASH_READ));
    assert!(!grant.capability.allows(DASH_EXPORT));
    assert!(grant.capability.acts_as(PARTNER));
    assert_eq!(grant.cites.template, V1);
}

#[test]
fn the_moving_name_answers_the_newest_version_but_a_grant_cannot_cite_it() {
    let host = host(true);
    let (newest, _) = read_and_accept(&host.kernel, ROLE);
    let (v2, _) = read_and_accept(&host.kernel, V2);
    assert_eq!(
        newest, v2,
        "the unversioned name answers v2 once v2 is published"
    );

    let (_, moving) = read_and_accept(&host.kernel, ROLE);
    assert!(make_grant(&host.kernel, &Capability::root(), &moving).is_err());
}

#[test]
fn a_newer_version_changes_nothing_for_a_grant_already_made() {
    // Accepted while v1 was the newest…
    let before = host(false);
    let (_, accepted) = read_and_accept(&before.kernel, V1);
    let grant = make_grant(&before.kernel, &Capability::root(), &accepted).unwrap();

    // …then the host publishes a wider v2. v1 stays resolvable and byte-identical, the
    // grant keeps v1's scopes, and its citation still verifies. Widening the partner to v2
    // takes a new acceptance of v2.
    let after = host(true);
    let (still, _) = read_and_accept(&after.kernel, V1);
    assert_eq!(digest(&still), grant.cites.digest);
    assert!(!grant.capability.allows(DASH_EXPORT));
    let (_, newer) = read_and_accept(&after.kernel, V2);
    let regranted = make_grant(&after.kernel, &Capability::root(), &newer).unwrap();
    assert!(regranted.capability.allows(DASH_EXPORT));
    assert_eq!(regranted.cites.template, V2);
}

#[test]
fn a_rewritten_version_no_longer_matches_the_citation() {
    let host = host(false);
    let (_, accepted) = read_and_accept(&host.kernel, V1);
    // A host that edits a published version in place instead of publishing v2.
    *host.v1.lock().unwrap() = record(1, &[DASH_READ, DASH_EXPORT]);
    let refused = make_grant(&host.kernel, &Capability::root(), &accepted);
    assert!(
        refused.is_err(),
        "the digest pins the bytes the partner read"
    );
}

#[test]
fn a_host_cannot_grant_through_a_template_what_it_does_not_hold() {
    let host = host(true);
    let (_, accepted) = read_and_accept(&host.kernel, V2);
    let holds_read_only = Capability::root().attenuate([DASH_READ]);
    // v2 names export and the host does not hold it: refused, not a narrower grant than the
    // partner accepted.
    let refused = make_grant(&host.kernel, &holds_read_only, &accepted);
    assert!(refused.is_err());
}
