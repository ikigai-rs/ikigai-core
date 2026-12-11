# Role templates: published, versioned records a partner reads before accepting

**Status:** proposed (ledger #4921). A design spike: this note and a test-only prototype,
`crates/ikigai-core/tests/role_templates.rs`. Nothing in `src/` changes. The decisions for the
owner are at the end.

**Source.** AT Protocol permission sets. The idea borrowed is that the set of capabilities a role
grants is itself a published resource. Anyone can read it and cite it before consenting, so the
host is not the only party that knows the list.

---

## What core has today

A grant is a row in the host's code. `Kernel::with_grants` takes `(prefix, scopes)` pairs, and
`Kernel::grants()` lists them back the same way. The prototype's first two tests pin the gap:

- `today_a_grant_names_no_template_and_no_version`: the only thing a host can say about a grant is
  a prefix and a scope list. Nothing names the set of scopes, so two grants of one role are not
  recognizable as the same role. Nothing records which revision of the role a grant came from.
- `today_there_is_no_grant_resource_a_partner_could_read`: `urn:kernel:grants` is not built
  (`sub-request-authority.md` already lists it as "not yet built"). Even if it were, it would show
  the host's delegations to its own endpoints, not an offer a partner can read.

A partner offered a grant (a capability attenuated to some scopes, then bound to the partner's
principal with `Capability::with_principal`) can only take the host's word for what it holds. It
also has no way to tell later whether that set changed.

## The template's name

**`urn:role:<name>:v<n>` for one version; `urn:role:<name>` for the newest.**

- **Type first, singular.** `role` comes first and the template's own name second, the way
  `urn:cap:…` names a scope and `urn:kernel:…` an operation. Use `urn:role:`, not `urn:roles:`:
  the name is one role, not a collection. A host that wants roles under its own authority uses a
  host IRI in the same shape (`https://host.example/role/<name>/v<n>`). The rule is the order and
  the number, not the scheme.
- **The name is a stable slug:** lowercase words joined by `-` (`dashboard-reader`). It
  identifies the role across all its versions, so it never carries a version or a date.
- **The version is a segment, not a query.** `:v<n>` is part of the name. A version is then an
  exact binding (`Exact`), which a grant's door rule already requires. A query argument would
  make every version one endpoint answering through arguments.

## Versioning

- **A version is an integer counting up from 1, and a published version is immutable.** Its bytes
  never change. Any change to the scope set, including a narrowing, is a new version. A wording
  fix to the label is a new version too, because the citation is over bytes (below).
- **Each version stays resolvable for as long as any grant may cite it.** It is never deleted and
  never answers `Gone` while such a grant can exist. A host that withdraws a role publishes no
  newer version and revokes the grants. The old records still answer, so an auditor can read
  what was accepted.
- **`urn:role:<name>` is the moving name.** It answers the newest version's record. That is what
  a partner browses, and it is never what a grant cites (`the_moving_name_answers_the_newest_version_but_a_grant_cannot_cite_it`).
- **Readable with no authority.** A partner reads a template before it holds anything, so the
  record's door requires no scope. A host that must keep a role private does not publish it as a
  template. Hiding a template from the partner defeats the point.

The record, in Turtle, with terms the vocabulary would gain:

```turtle
<urn:role:dashboard-reader:v2> a ik:RoleTemplate ;
    ik:templateOf <urn:role:dashboard-reader> ;
    ik:templateVersion 2 ;
    ik:supersedes <urn:role:dashboard-reader:v1> ;
    ik:scope <urn:cap:dash:export> ;
    ik:scope <urn:cap:dash:read> ;
    .
```

`ik:scope` (one capability IRI per triple) and `ik:supersedes` (a sub-property of
`prov:wasRevisionOf`) already exist and keep their meaning; both are declared without a domain so
they can be reused here. The new terms are `ik:RoleTemplate`, `ik:templateOf` and
`ik:templateVersion`. Scopes are written in sorted order, so a host serializing the same set twice
writes the same bytes.

## How a grant cites the version it was made from

**A partner accepts by naming the version and the BLAKE3 digest of the bytes it read.** The host
builds the grant from that record, never from a list held elsewhere:

1. The partner reads `urn:role:<name>:v<n>` and sends back `(template, digest)`. The digest is
   BLAKE3 in derive-key mode under the context `ikigai.role-template.v0`, over the length-prefixed
   bytes, in the same domain-separated style as `hashing.rs` and the decision receipts.
2. The host refuses a citation of the moving name.
3. The host re-reads the cited version and refuses if the digest differs. A version edited in
   place is caught here (`a_rewritten_version_no_longer_matches_the_citation`).
4. The host attenuates its own capability to the record's scopes. It refuses, rather than drops,
   any scope it does not hold, as `GrantError::NotHeld` does for delegations. A dropped scope
   would leave the partner holding less than the version it accepted
   (`a_host_cannot_grant_through_a_template_what_it_does_not_hold`).
5. The grant records the citation beside the capability. In RDF, the grant is the existing
   `ik:Grant` (its `ik:grantee` the partner, one `ik:scope` per scope, copied from the record). It
   also gains `ik:grantedFrom <urn:role:<name>:v<n>>` and `ik:templateDigest "<hex>"`.

The digest is what makes the citation worth anything. A version number alone is a claim by the
host. The digest is a fact the partner can check against its own copy.

## What changes for a grant when a newer version appears

**Nothing, unless someone acts.** (`a_newer_version_changes_nothing_for_a_grant_already_made`)

- The grant keeps exactly the scopes of the version it cites. Its citation still verifies, since
  the old version's bytes are unchanged.
- **A wider version needs a new acceptance.** The partner reads `v<n+1>` and cites it, and the
  host issues a new grant that replaces the old one. A host never widens a grant because a newer
  version exists: that is the consent this design exists to protect.
- **A narrower version does not need consent, but it is still a new grant.** A host can always
  revoke, and narrowing is a partial revocation. The host replaces the grant with one citing the
  narrower version, so the record never says `v1` while the capability holds `v2`'s smaller set.
- **"Behind" is derived, never stored.** A grant is behind when its cited version is not the one
  `urn:role:<name>` answers. A host may show that to the partner as an offer. A stored flag would
  go stale the moment a version is published.

## What stays out of core

Core keeps enforcing capabilities as it does now: a grant is still `Capability::attenuate` plus
`with_principal`, and the floor never reads a template. Templates, acceptance and the grant
record belong to whoever issues grants to partners (a host, or a module such as a ledger). The
prototype builds all of it from public API alone. What core would gain is vocabulary, and at
most a helper that builds the capability from a verified record.

## Decisions for the owner

1. **The scheme.** `urn:role:` as proposed, or host IRIs only. A bare `urn:role:` is not
   globally unique across hosts. That is fine for a host's own partners, and wrong if templates
   are meant to be shared between hosts.
2. **The vocabulary terms.** The new terms are `ik:RoleTemplate`, `ik:templateOf`,
   `ik:templateVersion`, `ik:grantedFrom` (domain `ik:Grant`) and `ik:templateDigest`. The
   existing `ik:scope` and `ik:supersedes` are reused.
3. **Whether core ships the helper** (verify a record's digest, then attenuate or refuse), or the
   whole design stays a convention for hosts and modules.
4. **Whether `urn:kernel:grants` should list template citations** once it is built. Kernel
   delegations go to the host's own endpoints, not to partners, so the answer may be no.
