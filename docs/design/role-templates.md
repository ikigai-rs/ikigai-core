# Role templates: published, versioned records a partner reads before accepting

**Status:** decisions accepted (Brian, 2026-12-11; ledger #4921). A design spike: this note and
a test-only prototype, `crates/ikigai-core/tests/role_templates.rs`. Nothing in `src/` changes.
The decisions for the owner, all ten accepted, are at the end.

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

**`urn:role:name:{name}:version:{n}` for one version; `urn:role:name:{name}` for the newest.**

- **Type first, singular, and every level below it keyed.** `role` comes first and is singular
  (`urn:role:`, not `urn:roles:`). Each level below the type is partitioned by a NAMED key, the
  way `/account/id/12345` is, never `/account/12345`. So the role's name sits under the key
  `name`, and a version under the key `version`: `urn:role:name:{name}` and
  `urn:role:name:{name}:version:{n}`. The earlier `urn:role:<name>:v<n>` broke the rule twice:
  the name was an unkeyed segment, and `v<n>` fused the key into the value.
- **Host-IRI variant.** A host that wants roles under its own authority keeps the same shape:
  `https://host.example/role/name/{name}` and `https://host.example/role/name/{name}/version/{n}`.
- **The name is a stable slug:** lowercase words joined by `-` (`dashboard-reader`). It
  identifies the role across all its versions, so it never carries a version or a date.
- **The version is a keyed segment, not a query.** `:version:{n}` is part of the name. A version
  is then an exact binding (`Exact`), which a grant's door rule already requires. A query
  argument would make every version one endpoint answering through arguments.

## Versioning

- **A version is an integer counting up from 1, and a published version is immutable.** Its bytes
  never change. Any change to the scope set, including a narrowing, is a new version. A wording
  fix to the label is a new version too, because the citation is over bytes (below).
- **Each version stays resolvable for as long as any grant may cite it.** It is never deleted and
  never answers `Gone` while such a grant can exist. A host that withdraws a role publishes no
  newer version and revokes the grants. The old records still answer, so an auditor can read
  what was accepted.
- **`urn:role:name:{name}` is the moving name.** It answers the newest version's record. That is what
  a partner browses, and it is never what a grant cites (`the_moving_name_answers_the_newest_version_but_a_grant_cannot_cite_it`).
- **Readable with no authority.** A partner reads a template before it holds anything, so the
  record's door requires no scope. A host that must keep a role private does not publish it as a
  template. Hiding a template from the partner defeats the point.

The record, in Turtle, with terms the vocabulary would gain:

```turtle
<urn:role:name:dashboard-reader:version:2> a ik:RoleTemplate ;
    ik:templateOf <urn:role:name:dashboard-reader> ;
    ik:templateVersion 2 ;
    ik:supersedes <urn:role:name:dashboard-reader:version:1> ;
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

1. The partner reads `urn:role:name:{name}:version:{n}` (as `text/turtle`) and sends back
   `(template, media type, digest)`. The digest is BLAKE3 in derive-key mode under the context `ikigai.role-template.v0`, over the length-prefixed
   bytes, in the same domain-separated style as `hashing.rs` and the decision receipts.
2. The host refuses a citation of the moving name.
3. The host re-reads the cited version and refuses if the digest differs. A version edited in
   place is caught here (`a_rewritten_version_no_longer_matches_the_citation`), provided the
   edit cut the cached version (see "Caching and dependencies").
4. The host attenuates its own capability to the record's scopes. It refuses, rather than drops,
   any scope it does not hold, as `GrantError::NotHeld` does for delegations. A dropped scope
   would leave the partner holding less than the version it accepted
   (`a_host_cannot_grant_through_a_template_what_it_does_not_hold`).
5. The grant records the citation beside the capability. In RDF, the grant is the existing
   `ik:Grant` (its `ik:grantee` the partner, one `ik:scope` per scope, copied from the record). It
   also gains `ik:grantedFrom <urn:role:name:{name}:version:{n}>` and `ik:templateDigest "<hex>"`.

The digest is what makes the citation worth anything. A version number alone is a claim by the
host. The digest is a fact the partner can check against its own copy.

## What changes for a grant when a newer version appears

**Nothing, unless someone acts.** (`a_newer_version_changes_nothing_for_a_grant_already_made`)

- The grant keeps exactly the scopes of the version it cites. Its citation still verifies, since
  the old version's bytes are unchanged.
- **A wider version needs a new acceptance.** The partner reads version `n+1` and cites it, and the
  host issues a new grant that replaces the old one. A host never widens a grant because a newer
  version exists: that is the consent this design exists to protect.
- **A narrower version does not need consent, but it is still a new grant.** A host can always
  revoke, and narrowing is a partial revocation. The host replaces the grant with one citing the
  narrower version, so the record never says `v1` while the capability holds `v2`'s smaller set.
- **"Behind" is derived, never stored.** A grant is behind when its cited version is not the one
  `urn:role:name:{name}` answers. A host may show that to the partner as an offer. A stored flag would
  go stale the moment a version is published.

## Caching and dependencies, in kernel terms

- **A version is `.cacheable()`.** `urn:role:name:{name}:version:{n}` is immutable, so its
  answer is built with `Representation::cacheable()` and no thread. A version never needs
  invalidating, so it needs no `depends_on`.
- **A version is stored as fixed bytes.** The host keeps the exact bytes it published and
  serves them as they are. It never re-serializes the record from a graph on each read: a
  serializer upgrade (a new prefix order, whitespace, a different literal form) would change
  the bytes, and with them the digest, of a version nobody edited.
- **An edit in place is caught only if it cuts the cached version.** Because a version is
  `cacheable()` with no thread, the kernel keeps serving its cached answer after the stored
  bytes change, and the host's re-read in step 3 would then see the old bytes and pass. A
  rewrite is caught only when whatever wrote it also cuts that cached version: a Sink on the
  version's store, or a watcher on its file, that calls `Kernel::cut` for it. Without one, the
  edit goes unseen until the cache drops the entry.
- **The moving name depends on a golden thread.** `urn:role:name:{name}` answers whatever is
  newest, so it can go stale. The host declares one virtual resource per role, for example
  `urn:role:name:{name}:published` (a golden thread: a declared virtual resource, never read for
  content), and the moving name's answer calls `depends_on` on it. Publishing a new version ends
  with `Kernel::cut` on that thread, which drops the moving name's cached answer and everything
  built from it. The order matters: write the new version first, cut second, so a read after
  the cut sees the new version.
- **"Behind" inherits that thread.** "Behind" is computed by reading the moving name and
  comparing its version to the one the grant cites (see above). That is a read of the moving
  name, so the answer carries its dependency set, and the thread is cut when a version
  publishes. A cached "behind" answer therefore turns stale exactly when the moving name does,
  with no thread of its own. The cited version is immutable and adds none.
- **The digest is over the bytes of ONE media type.** A transreptor can serve the same record
  as JSON-LD with different bytes, and a digest of one is not a digest of the other. The
  design fixes the canonical representation as **`text/turtle`, scopes sorted**. The partner
  reads it with that type and the host re-reads it with that type (the prototype's `door`
  serves `text/turtle`), and a citation carries the media type beside the digest. A partner
  that read JSON-LD re-reads Turtle to get the bytes to check. The digest is never computed
  over a transreptor's output.
- **`Expiry::Never` is not "immutable" at an HTTP edge.** In the kernel a `cacheable()`
  version never expires and nothing cuts it. An HTTP cache needs more than that. A host
  exposing these over HTTP must still say so explicitly, for example `Cache-Control:
  immutable` on a version with a long `max-age`, and must not do that for the moving name,
  which needs a short or revalidated lifetime. A layer must not infer "immutable" from
  `Expiry::Never`.

## Reconciling with gonk's role design

This note was written without the gonk design. `docs/grants/roles-and-assignments.md` in
ikigai-rs/ikigai-gonk already names role revisions, parameters and a read capability. Point by
point:

| Topic | gonk | This note | Agree? |
| --- | --- | --- | --- |
| Identity of a published role | `urn:iki:gonk:role:organization:{org}:id:{id}:revision:{digest}`: content digest | `urn:role:name:{name}:version:{n}`: an integer, with the digest in the citation | Differs (decision 1) |
| Immutable published revision | Yes, a revision is an atom, never rewritten | Yes, a version is immutable | Agrees |
| Keyed partitions | Every level keyed (`organization:`, `id:`, `revision:`) | Now keyed (`name:`, `version:`) | Agrees |
| Parameters | A role has a parameter schema (`ledger-worker` takes `ledger`); expansions are keyed `…:expansion:{parameters-digest}` | Takes none: a template is a literal scope list | Differs (decision 2) |
| Generator roles | Body is a function plus an evaluator version; the expansion moves when a library upgrades | Not modeled: a template is literal bytes | Differs (decision 3) |
| Who may read | `urn:cap:gonk:policy:read:{org}` | No authority needed | Differs (decision 4) |
| A grant cites | An exact role revision plus parameters, in an assignment | A version and the digest of its bytes | Agrees in kind |
| A newer revision | Changes nothing until an assignment is rebound or approved | Changes nothing until the partner re-accepts | Agrees |
| Where it lives | gonk, in a policy graph | Convention for any host | Differs (decision 5) |

**Integer versions vs digest revisions.** gonk's revision is the digest, so "which revision"
and "which bytes" are one fact and no ordering exists between revisions. An integer gives a
partner a readable order and a supersedes chain, which "behind" needs, but it is a claim until
the digest checks it. The two are compatible: keep the integer as the label and the digest as
the proof, which is what the citation already does.

**Parameters.** A template with holes (`ledger-worker` with `ledger`) cannot be accepted as
written: what the partner holds is the expansion. So a citation is `(version, parameters)`, and
the partner reads the expansion at `urn:role:name:{name}:version:{n}:expansion:{parameters-digest}`,
keyed the way gonk keys it. The digest in the citation should be over the **expansion**, the
scopes the grant will hold, in the canonical media type. A digest over the template alone would
still be true after a generator's expansion changes, and then proves nothing about what the
partner holds. The template's own digest is still stored, to show which template produced it.

**A newer version with no new revision.** For a generator role, the expansion can move while
the role revision is unchanged, as when a library upgrade added `session`. In this note's
terms there is no "newer version", yet what the partner holds is not what it read. The
expansion's key already includes the evaluator version in gonk (a new evaluator is a new
name), so the rule here is: an expansion changed by an evaluator upgrade is a **new version
of the role** to a partner, published like any other, and a widening needs the partner's new
acceptance. Until then the host keeps serving the old expansion, as gonk's decision 6 holds a
widening at startup.

**Readable with no authority vs `policy:read`.** gonk gates role reads because its roles
include internal ones. That conflicts with the point of this note, that a partner reads before
it holds anything. The resolution is to separate the two: the **published** template a partner is
offered is readable with no authority, and gonk's full policy graph stays under `policy:read`.
A host chooses which roles to publish.

**Core or gonk?** Neither whole. The record shape, the keyed names, the digest and the caching
rules are generic and belong in core as vocabulary and documentation. Parameters, generators
and policy belong to gonk, and this note should extend gonk's design for them rather than
define a second one. The prototype's partner-facing read is a thin publication layer over
gonk's revisions, not a replacement.

## What stays out of core

Core keeps enforcing capabilities as it does now: a grant is still `Capability::attenuate` plus
`with_principal`, and the floor never reads a template. Templates, acceptance and the grant
record belong to whoever issues grants to partners (a host, or a module such as a ledger). The
prototype builds all of it from public API alone. What core would gain is vocabulary, and at
most a helper that builds the capability from a verified record.

## Decisions for the owner

All ten recommendations below were accepted (Brian, 2026-12-11).

1. **Integer versions or digest revisions.** *Accepted:* keep the integer version as the
   label and make the digest the citation's proof; map a version to a gonk revision. A partner
   needs an order for "behind", and the digest keeps it honest.
2. **Parameters.** *Accepted:* cite `(version, parameters)` and digest the **expansion**, at a
   `…:expansion:{parameters-digest}` name as in gonk. Digesting the template alone would stay
   valid when the expansion moves.
3. **Generator expansions that move with no new revision.** *Accepted:* publish the changed
   expansion as a new version and hold a widening until the partner accepts it. Otherwise a
   partner silently holds more than it read.
4. **No authority vs `policy:read`.** *Accepted:* published templates are readable with no
   authority, and everything else stays under `policy:read`. A partner cannot read a role it
   has not been offered.
5. **Core or gonk.** *Accepted:* core takes the vocabulary, naming and caching rules, and
   gonk's design is extended for parameters and generators. One design, not two.
6. **The canonical media type.** *Accepted:* `text/turtle` with sorted scopes. The digest is
   only stable over fixed bytes.
7. **The scheme.** *Accepted:* `urn:role:` for a host's own partners, host IRIs if templates
   are shared across hosts. A bare `urn:role:` is not globally unique.
8. **The vocabulary terms** (`ik:RoleTemplate`, `ik:templateOf`, `ik:templateVersion`,
   `ik:grantedFrom`, `ik:templateDigest`; `ik:scope` and `ik:supersedes` reused).
   *Accepted:* add them. They are small and the existing terms keep their meaning.
9. **Whether core ships the helper** (verify a digest, then attenuate or refuse).
   *Accepted:* not yet. Ship the vocabulary and note first and let one host use the
   convention.
10. **Whether `urn:kernel:grants` lists template citations** once built. *Accepted:* no.
    Kernel delegations go to the host's own endpoints, not partners.
