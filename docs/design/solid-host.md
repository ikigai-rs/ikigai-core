# An ikigai Solid host: the Solid Protocol over ikigai resources, ACLs as grants, Solid-OIDC

**Status:** design spike (ledger #5032), 2026-12-16, reworked 2026-12-23 after the first review,
accepted 2026-12-29 with one change: SPARQL Update follows version one (decision 7). A second set
of decisions the same day (16 to 24, at the end) gives each pod its own host name and lets an owner
limit an app; it changes decisions 1, 3, 12 and 13.
Nothing here is built. The only code is a test-only prototype of the authorization translation
and the per-request mode check,
[`crates/ikigai-core/tests/solid_host.rs`](../../crates/ikigai-core/tests/solid_host.rs). No
`src/` change, no new crate, no repository. The decisions are at the end.

**The question.** Can a host speak the Solid Protocol over ikigai resources well enough that
existing Solid apps (pod managers such as the KNoWS group's solid-cockpit, and SolidOS) run against
it, without a second authority model and without bearer credentials where a holder-bound one
works?

**The answer.** Yes, for the WAC side of Solid, if five things hold. The containment list is a
composition, never stored. A WAC document is read as a declaration and becomes positive scopes
keyed by the region it governs (the prototype shows nearest-ACL-wins needs no exclusion), and
every request is checked as the exact (resource, mode) pairs the Protocol and WAC name. Every
Solid-OIDC token is DPoP-bound, checked with maintained libraries, never our own code.
Notifications are derived from re-reading state after a cut, never from the cut alone, and a
channel closes when its subscriber's grant changes. Outbound fetches of profiles and issuer keys
reach public addresses only. Build against Solid Protocol 0.11 now. Linked Web Storage, the W3C
successor, is a Working Draft whose OAuth profile presents access tokens with the RFC 6750
header and describes DPoP binding only in its informative security considerations, so it is not
a target until it reaches Candidate Recommendation and a resource server may require a bound
token. Ship it as one new repository holding a mount crate and a thin host binary.

**Anchor types (existing, checked at `2c6cf19`, 2026-12-21):** `ikigai_core::{Capability,
Kernel, Invocation, Description, CutListener, ListenSpec, CAP_LISTEN, Error}`,
`Capability::{attenuate, with_principal, allows, satisfies}`, `Kernel::{listen, revoke_listeners,
with_grants}`, `Invocation::issue_attenuated`, `is_deny_scope`, `MAX_PRINCIPAL_LEN` (512).
**Companions:** [principal-capability.md](principal-capability.md) (WebIDs as principals),
[sub-request-authority.md](sub-request-authority.md) (grants, attenuation),
[events-and-resources.md](events-and-resources.md) (a cut is a hint),
[push.md](push.md) (subscriptions to delivered answers),
[spaces-as-named-graphs.md](spaces-as-named-graphs.md) (the personal space),
[host-practices.md](host-practices.md).

---

## Sources

Pages were read on 2026-12-16; the ones marked † were read again on 2026-12-23 for the rework.
The version and date are the ones the page shows.

| Source | Version, date on the page |
|---|---|
| Solid Protocol, <https://solidproject.org/TR/protocol> † | 0.11.0, Draft Community Group Report, 2024-05-12 (the `/TR` index, dated 2026-10-17, still lists it as latest) |
| Solid-OIDC, <https://solidproject.org/TR/oidc> † | 0.1.0, 2022-03-28 (cites the DPoP Internet-Draft; the RFC is [RFC 9449](https://www.rfc-editor.org/rfc/rfc9449), 2023-09) |
| Solid WebID Profile, <https://solid.github.io/webid-profile/> | 1.0.0, Draft Community Group Report, 2026-01-28 |
| Web Access Control, <https://solidproject.org/TR/wac> † | 1.0.0, Draft Community Group Report, 2024-05-12 |
| Access Control Policy, <https://solidproject.org/TR/acp> | 0.9.0, Editor's Draft, 2022-05-18 |
| Solid Notifications Protocol, <https://solidproject.org/TR/notifications-protocol> | 0.3.0, Draft Community Group Report, 2024-05-12 |
| WebSocketChannel2023, <https://solid.github.io/notifications/websocket-channel-2023> | Editor's Draft, 2022-12-27 |
| StreamingHTTPChannel2023, <https://solid.github.io/notifications/streaming-http-channel-2023> | 0.1, Draft Community Group Report, 2026-08-04 |
| WebhookChannel2023, <https://solid.github.io/notifications/webhook-channel-2023> | 0.1, Draft Community Group Report, 2026-08-04 |
| W3C Linked Web Storage WG, <https://www.w3.org/groups/wg/lws/> and its active charter, <https://www.w3.org/groups/wg/lws/charters/active/> | chartered 2026-12-11 to 2028-12-13 |
| Linked Web Storage Protocol 1.0, <https://www.w3.org/TR/2026/WD-lws10-core-20261215/> | Working Draft, 2026-12-15 |
| LWS Authentication Suite: OpenID Connect, <https://www.w3.org/TR/lws10-authn-openid/> | Working Draft, 2026-12-03 |
| LWS OAuth Profile 1.0, <https://w3c.github.io/lws-protocol/lws10-oauth/>, its sections read as source in <https://github.com/w3c/lws-protocol/tree/main/lws10-oauth> † | Editor's Draft, no date on the page; `Security-Considerations.html` last changed 2026-12-15 (`44b0657`) |
| RFC 9449 (DPoP), <https://www.rfc-editor.org/rfc/rfc9449>, section 4.3 and section 8 (nonces) | 2023-09 |
| RFC 9728 (OAuth 2.0 Protected Resource Metadata), <https://www.rfc-editor.org/rfc/rfc9728> | 2025-04 |
| LWS test suite, <https://github.com/lws-contrib/lws-test-suite> | last push 2026-10-19 |
| Conformance test harness, <https://github.com/solid-contrib/conformance-test-harness> | release v1.2.2 (2025-11-17), last push 2026-08-31, not archived; image `solidproject/conformance-test-harness:1.2.2` |
| Specification tests, <https://github.com/solid-contrib/specification-tests> | last commit 2025-12-01 |
| Community Solid Server branches, `git ls-remote --heads https://github.com/CommunitySolidServer/CommunitySolidServer` † | 16 branches, none with `lws` in the name |
| solid-cockpit, <https://github.com/KNowledgeOnWebScale/solid-cockpit> | v1.4.0, last commit 2026-10-22 |
| SolidOS rdflib.js `UpdateManager`, <https://github.com/linkeddata/rdflib.js/blob/main/src/update-manager.ts> | rdflib 2.4.2, 2026-12-07 |
| ikigai-http's HTTP consistency research, `docs/research/http-consistency.md` in ikigai-rs/ikigai-http | `ac88804`, 2026-11-24 |
| ikigai-http's security library research, `docs/research/http-security-libraries.md`, ikigai-rs/ikigai-http pull request 61 (open) † | read at its head, 2026-12-23 |
| ikigai-http `src/lib.rs` (the `urn:cap:net:` grammar; `Method::Head` maps to `Verb::Exists`) † | `main`, 2026-12-23 |
| ikigai-web `src/serve.rs` and `src/lib.rs` (HEAD maps to `Exists`) and its open pull request 44 ("Make HEAD follow GET response semantics") † | `main` at `0274e9c`, 2026-12-23 |
| ikigai-cli's Memento design, `docs/design/memento.md` (pull request 796, merged 2026-12-17) † | `main`, 2026-12-23 |
| ikigai-ui's native sign-in study, `docs/security/native-auth.md` in ikigai-rs/ikigai-ui | read at `main`, 2026-12-16 |
| ikigai-store README, ikigai-rs/ikigai-store | read at `main`, 2026-12-16; scope table rechecked 2026-12-23 |

---

## What was checked first

The item is a brief, and some of it is claims. Each was checked before designing.

- **"An earlier review (October 2026) rejected Solid-OIDC only because ikigai had no Solid
  peer."** Not found as stated. The ledger record that does exist is the evaluation of the KNoWS
  group's repositories, ledger #5025 (2026-12-16), which skipped "the Solid apps" with the reason
  "bearer tokens, dormant". Neither half holds for the app the item names: solid-cockpit's last
  commit is 2026-10-22, and it signs in through `@inrupt/solid-client-authn-browser`, which uses
  DPoP-bound tokens by default **(verify against that library's current release)**. So the
  credential objection is answered by requiring DPoP (section 3), not by having a peer. No review
  of October 2026 was found in this repository or by the ledger's title search.
- **"ikigai's principals graph is already WebID-shaped."** True of the kernel: a principal is an
  absolute IRI carried verbatim, fragment included ([principal-capability.md](principal-capability.md):
  "A fragment is allowed: WebIDs carry one"). Pinned by the prototype's
  `a_webid_is_a_principal_as_it_is`, which also pins the WebIDs the kernel refuses (one holding
  `*`, one longer than `MAX_PRINCIPAL_LEN`, a relative one). Whether gonk's principals graph
  describes its principals with WebID profile terms was not checked here **(verify in gonk)**.
- **Solid requires N3 Patch.** True: "Servers MUST accept a PATCH request with an N3 Patch body"
  and list `text/n3` in `Accept-Patch`. SPARQL Update is not required. SolidOS
  sends SPARQL Update whenever `Accept-Patch` offers it, and N3 Patch otherwise.
- **Solid uses WAC or ACP.** "Servers MUST conform to either or both". Both target apps write
  access with WAC: solid-cockpit's sharing code calls the `@inrupt/solid-client` WAC functions
  (`getResourceAcl`, `setAgentResourceAccess`, `setAgentDefaultAccess`,
  `setPublicResourceAccess`), and SolidOS's sharing pane is `solid-ui/src/acl`. No ACP use was
  found in either. **WAC is the one to build.**
- **What the store already does.** ikigai-store holds named graphs with a read and a write scope
  per graph (`urn:cap:store:read:graph:<iri>`, `urn:cap:store:write:graph:<iri>`), applies SPARQL
  Update to one named graph (`urn:iki:store:graph-update`), and reports one graph's size
  (`urn:iki:store:graph-info`). A Solid RDF document fits one named graph. Its scopes are exact:
  "inventing prefix semantics for one token" is refused there, so writing three graphs takes three
  scopes. Section 5 says what that means for a pod's run-time graphs.
- **How the house HTTP doors map `HEAD` today** (rechecked 2026-12-23, against the review's
  statement that ikigai-web maps it to `Source`). ikigai-web on `main` (`0274e9c`) maps `HEAD` to
  `Exists`: `src/serve.rs`, `async fn head`, issues `Request::new(Verb::Exists, target)`, and the
  crate's verb map says "`HEAD {uri}` → `Exists`". Its open pull request 44 proposes that `HEAD`
  follow `GET`. ikigai-http's client goes the other way: `Exists` is sent as `HEAD`
  (`Method::Head => Verb::Exists`). The Solid door maps `HEAD` to `Source` in any case (section 1).

---

## 1. Protocol mapping

### Names

Solid names a resource by an `https` URL with slash semantics; ikigai names it by a URN the
kernel resolves. The door rewrites one to the other, and nothing else does:

```text
https://{host of the pod}/{path}       <->   urn:solid:document:pod:{pod}:path:{path}
https://{host of the pod}/{path}.acl   <->   urn:solid:acl:pod:{pod}:path:{path}
```

**Each pod has its own host name** (decision 16): a name under a domain used only for pods, or the
person's own domain. The door finds the pod by the request's host in a table, and a pod may have
several host names, one of them canonical. A host the table does not hold is refused (`421`) and
never falls back to a pod. Sign-in is served on a different domain, never on a pod's or on its
parent. The reason is the Solid Security Considerations: on one shared web origin, a page stored in
one pod can act for the person who opens it on every other pod. A server with one owner may keep
one origin and put pods at paths, `https://{origin}/{pod}/{path}`, as a setting; the `urn:solid:`
names are the same either way.

`{pod}` is one segment, the pod's key; `{path}` is the rest, verbatim (percent-encoding kept, never
decoded, so one URL has one name). A path ending in `/` names a container. The pod root is
`urn:solid:document:pod:{pod}:path:` (an empty path). **Every URL whose last segment ends in
`.acl` is an ACL document**, mapped to the ACL space and never to a document, so no document can
be named `….acl` by any method. This is a pure function with its vectors as a test (build item
B1), and the inverse is the `Location` and `Link` headers the door writes. The `urn:solid:`
prefix is decision 9.

### The verbs and the modes they need

Each request is checked as a list of (resource, mode) pairs, every one of which must pass. The
prototype's `Pod::required` is this table as code, and the tests named in the last column pin it.

| Solid | ikigai | Checked (WAC mode on resource) | Notes |
|---|---|---|---|
| `GET` | `Source` | Read on the target | Face by `Accept` (below). `ETag` is the representation's content digest, a strong validator per face. Read is checked before existence is told, so a `404` discloses nothing a `403` would hide. |
| `HEAD` | `Source`, body dropped | Read on the target | Not `Exists`, which ikigai-web uses today: a Solid `HEAD` must carry the same `Link`, `WAC-Allow`, `ETag` and `Content-Type` as `GET`, which only the read computes. The cache makes it cheap. |
| `OPTIONS` | `Meta` | none | `Allow`, `Accept-Patch`, `Accept-Post`, `Accept-Put` come from the endpoint's description, so what is advertised is what the endpoint declares. The CORS preflight is answered at the door from the same description. |
| `PUT`, existing | `Sink` | Write on the target | Replaces. A `PUT` to a container may set only its own triples; containment in the body is refused `409`. |
| `PUT`, creating | `Sink` | Append on the nearest existing container; Append on each missing intermediate container; Write on the target | WAC 1.0: "_Creating_ a new resource requires `acl:Append` and/or `acl:Write` access to the container as well as `acl:Write` access to the (new) resource." `creating_checks_the_container_and_the_resource_to_be_created`. |
| `POST` to a container | `Sink` on a minted name | Append on the container; Append on the name to be created | WAC 1.0: "When an operation requests to create a resource as a member of a container resource, the server MUST match an Authorization allowing the `acl:Append` or `acl:Write` access privilege (as needed by the operation) on the resource to be created." A POST only adds, so Append is what it needs; Write includes it. The host mints `{container}{id}` (a random 128-bit id, base32) and answers `201` with `Location`. `Slug` is a hint: honored only when it is one safe segment, free, and does not end in `.acl`. |
| `PATCH`, existing | `Sink` with the patch as its argument | By what the patch does, on the target (below) | N3 Patch, and later the SPARQL Update subset (decision 7, B4a). `a_patch_is_checked_by_what_it_does`. |
| `PATCH`, creating | `Sink` | The container checks of a creating `PUT`, then the patch's own modes on the target | Only an insert-only patch with no `where` can create; one with deletes or a `where` on a missing resource is `409` (nothing to match). |
| `DELETE` | `Delete` | Write on the target and Write on its container | WAC 1.0: "`acl:Write` access privilege on the resource and the containing container". A non-empty container is `409`; the pod root and its ACL are `405`, and `DELETE` is left out of their `Allow`. The resource's ACL document goes in the same write (below). |
| any verb on an ACL document | as above | Control on its **subject**, never Read or Write | Below, "The ACL document". `an_acl_document_needs_control_on_its_subject`. |

The intermediate containers' mode: each missing one is a resource created as a member, empty, so
it is checked for Append, as WAC's creation clause says ("as needed by the operation"). None of
them can have an ACL document (they do not exist, and deleting a resource deletes its ACL), so
they share the governing region of the nearest ACL above them.

Status mapping follows ikigai-http's consistency research: `Denied` is `401` without a verified
WebID and `403` with one; `NotFound` is `404`; a conflict is `409`; an unprocessable patch or ACL
is `422`; over quota is `507`. Error bodies are words first (ACCESSIBILITY.md): the first words
say the kind of failure, and the body names what it is about, for example
`refused: the access-control document for https://pod.example/alice/ uses acl:origin, which this
host cannot enforce`.

### A container is a composition

A container's representation is two things joined at read time:

- **its own triples**, an atom: whatever a client put on the container (a title, a type), stored
  as the document at the container's own path, possibly empty. Its existence is what makes the
  container exist.
- **its containment**, a view: one `ldp:contains` triple per direct member, computed from the
  names the store holds one level below the path. It is never stored, so it cannot drift from
  the members, and a client can never write it (Protocol: "MUST NOT allow HTTP PUT or PATCH on a
  container to update its containment triples").

The containment view depends on a golden thread named after the container,
`urn:solid:containment:pod:{pod}:path:{path}`. A `Sink` that creates a member and a `Delete` that
removes one cut it explicitly (the kernel's own automatic cut covers only the member's name). An
update to an existing member does not cut it, so a container listing stays cached while its
documents change.

**Intermediate containers** ("MUST create intermediate containers ... derived from the URI path
component of PUT and PATCH requests") are created by writing each missing container's own
triples as an empty atom, under the same pod write lock as the document, and cutting each
parent's containment thread. Nothing else is stored for them.

### Content negotiation

RDF documents are stored as one named graph each and served in `text/turtle` and
`application/ld+json` (the two the Protocol requires) through the existing transreptors
(ikigai-linkeddata's `ikigai-rdf` for Turtle and N-Triples, ikigai-jsonld for JSON-LD), so the
face is the kernel's ordinary `as=` selection and each face is cached once. Non-RDF documents
(images, PDFs) are stored as bytes in the content store and served only as the type they were
stored with. `Vary: Accept` on every negotiated answer; `406` names the faces served.

### PATCH

**Modes.** The Protocol states them (section 5.3.1), and the door checks every one that applies:

- "When `?conditions` is non-empty, servers MUST treat the request as a Read operation."
- "When `?insertions` is non-empty, servers MUST (also) treat the request as an Append operation."
- "When `?deletions` is non-empty, servers MUST treat the request as a Read and Write operation."

So an insert-only patch needs Append; a patch with deletes needs Read **and** Write (a Write-only
agent is refused: it could otherwise learn a triple's presence from whether its delete
succeeded); a non-empty `where` needs Read. A patch that does nothing at all is checked as an
Append, so an empty patch never needs less than an insert. The prototype pins this with an agent
holding Write and no Read on `shared/`: an insert passes, a deleting patch and a conditional one
are refused on the Read scope.

**N3 Patch** is parsed with oxttl's N3 parser, which already reads formulas (as blank-node graph
names) and variables (`oxttl` 0.2, `N3Parser`, `N3Term::Variable`). The Protocol's rules apply
as written: exactly one `solid:InsertDeletePatch`, at most one each of `solid:where`,
`solid:inserts`, `solid:deletes`, no blank nodes and no variables in inserts or deletes that the
`where` does not bind (else `422`); the `where` must match exactly one mapping (else `409`); every
triple to delete must be present (else `409`). It is applied in the Solid mount under the pod's
write lock: read the graph, evaluate the `where` against it, check, compute, write the whole
graph back, with `If-Match` honored against the graph's `ETag`. Bound: the patch body (64 KiB),
the `where` (32 triple patterns), the document it applies to (the per-document size bound,
section 5).

**Relation to the N3 reasoning spike (ledger #5029).** None needed. An N3 Patch is pattern
matching with one solution, with no rules, no `=>` and no inference, so it needs an N3 *parser*
and a basic graph pattern matcher, not a reasoner. If ledger #5029 adopts eyeron, nothing here
changes; the only shared piece is N3 syntax, and oxttl parses it today.

**SPARQL Update** (`application/sparql-update`) follows version one (decision 7, B4a). SolidOS prefers it when offered, and
ikigai-store already applies it to one named graph with per-graph scopes. Offered, it is
restricted to `INSERT DATA`, `DELETE DATA` and one `DELETE {…} INSERT {…} WHERE {…}` on the
target document's graph alone; anything naming another graph is refused `422`. Its modes are the
N3 Patch modes by the same reading: `INSERT DATA` (and a non-empty `INSERT` template) is
insertions, so Append; `DELETE DATA` (and a non-empty `DELETE` template) is deletions, so Read and
Write; a non-empty `WHERE` is conditions, so Read. ikigai-store's own rule agrees on the store
side: "anything with a `WHERE`" needs the graph's read scope as well as its write scope.

---

## 2. Authorization: ACLs as grants

### The rule

ikigai has one authority model: capabilities, narrowed and never widened, under a ceiling the
host holds. A WAC document is **read as a declaration** of what its controller asks the host to
grant, and becomes scopes in the capability a request runs under. It is never consulted as a
second authority at enforcement time. The flow at the door, for each request:

1. Verify the caller (section 3): a WebID, or nobody.
2. Read the grant composition for that caller,
   `urn:solid:grant:pod:{pod}:agent:{webid}` (or `…:agent:public`): every ACL document in the pod
   translated for that agent. It is cached and depends on the golden thread
   `urn:solid:acl:pod:{pod}`, which every ACL write and every deletion of an ACL cuts.
3. The request runs under `ceiling.attenuate(translated)`, plus the owner's Control if the caller
   is the pod's owner (below), with the WebID as principal (`with_principal`). `attenuate` keeps
   only what the pod's ceiling holds, so no ACL grants beyond it.
4. The Solid mount computes the (resource, mode) pairs the request needs (section 1), checks the
   exact scope for each on its resource's governing region, and computes `WAC-Allow` from the
   same capability with the same function.

### Scopes keyed by the governing region

WAC is not a union of grants. The effective ACL of a resource is its own ACL if it has one, else
the nearest ancestor container's, and from a container's ACL only its `acl:default`
authorizations pass down. A parent's grants stop at a child that has its own ACL. A
prefix-shaped scope (`urn:cap:fs:read:<dir>` covers the subtree) would reach past that child, and
an exclusion would not help: exclusions are sticky and win a tie, so they would also block what
the child's own ACL grants.

So a scope names the **region an ACL governs**, never a path prefix:

```text
urn:cap:solid:{mode}:own:{resource}          acl:accessTo in the resource's own ACL
urn:cap:solid:{mode}:inherited:{container}   acl:default in the container's ACL
```

`{mode}` is `read`, `append`, `write` or `control`. The mount finds the governing region of a
target (its own ACL, or the nearest ancestor container with one; the pod root always has one)
and checks that one exact scope with `Capability::allows`. Every scope is a positive grant; none
is deny-shaped (`is_deny_scope` is false for all of them, since the third segment starts with
`own:` or `inherited:`). Write includes Append, as WAC says; Control includes nothing else.

The region map (which paths have an ACL) is a view over the pod, depending on
`urn:solid:acl:pod:{pod}`. The ceiling is finite: per ACL document, one region (two for a
container) times the modes the operator allows.

The prototype pins this: `the_nearest_acl_governs_never_a_union` (a public read at the pod root
does not reach `private/` or `notes/`, which have their own ACLs; alice's inherited Write at the
root does not reach `private/`, whose ACL gives her Read only; no exclusion held).

### The ACL document

WAC 1.0: "When an operation requests to read and write an ACL resource, the server MUST match an
Authorization allowing the `acl:Control` access privilege on the resource", and "When the target
of the HTTP request is the ACL resource, the operation can only be allowed with the `acl:Control`
access mode." So:

- **`GET`, `HEAD`, `PUT`, `PATCH` and `DELETE` on an ACL document all need Control on its
  subject** (the resource it governs, checked on the subject's governing region), and never Read
  or Write: an agent who may read or write a resource gains nothing on its ACL from that, and
  Control gives no Read or Write on the resource itself.
- **Nothing but a request to the ACL document's own URL creates it.** The name map sends every
  `….acl` URL to the ACL space (section 1), so an ordinary `PUT` to such a URL is an ACL write
  (Control on the subject), never a document create. `POST` to an ACL URL is `405`. A minted
  `POST` name is a base32 id, which never ends in `.acl`, and a `Slug` ending in `.acl` (or naming
  a taken name) is ignored and a name minted instead. An ACL document for a subject that does not
  exist is `409`: create the resource first.
- **An ACL that does not parse.** Written through the door: `422`, naming the line and the
  error, and nothing is stored. Arriving another way (an imported pod, a store restored from
  backup): the pod's translation fails closed, exactly as for a refused feature (below), and the
  storage description names the document and the parse error for the owner.
- **Deleting a resource deletes its ACL document in the same write** (Protocol section 5.4: "When
  a contained resource is deleted, the server MUST also delete the associated auxiliary
  resources"), and cuts `urn:solid:acl:pod:{pod}`, so every cached grant composition is
  recomputed. Without this, a resource created again at the same name would be governed by its
  predecessor's ACL. Build item B3; pinned by
  `deleting_a_resource_deletes_its_acl_and_cuts_the_acl_thread`.

The prototype pins the first two points in `an_acl_document_needs_control_on_its_subject`: an
agent with Read on `notes/` and one with Write on `shared/` are both refused every verb on those
ACL documents, and `Slug` values `today.ttl.acl` and `.acl` are not honored.

### The owner, and recovering from an ACL that fails translation

WAC requires the root's ACL to give Control to someone ("The ACL resource of the root container
MUST include an Authorization allowing the `acl:Control` access privilege"), and the Protocol
requires the server to track at least one owner. Here the **owner's Control is not an ACL grant**:
the door mints Control on **every region of the pod** for the storage record's owner, after
attenuation, whatever the ACLs say and whether they translate or not. So:

- a bad root ACL cannot lock the owner out;
- **any** ACL that fails translation, anywhere in the pod (a refused feature, a parse error), can
  be read, replaced or removed by the owner, who holds Control on its subject's region; and
- nobody else gains anything while the pod fails closed: the owner's own Read and Write come from
  ACLs and are gone too until the document is fixed, so the owner's repair goes through the ACL
  documents alone.

Pinned by `the_owner_can_repair_any_acl_that_fails_translation`: a document deep in `notes/`
gets an ACL that does not parse; the friend's read and the owner's own read both stop; the owner
can still `GET`, `PUT` and `DELETE` that ACL and `private/`'s; once it is removed the friend's
read is back.

### Declared equals enforced

- The mount's description declares the families `urn:cap:solid:read:*`,
  `urn:cap:solid:append:*`, `urn:cap:solid:write:*`, `urn:cap:solid:control:*` per verb, so the
  kernel's floor refuses a caller with no grant of the family before dispatch, and
  `urn:kernel:actions` shows the verb as unavailable to them. The mount enforces the exact
  region scope, the declared-family, enforced-exactly shape ikigai-fs and ikigai-store already use.
- `WAC-Allow` (`user="…"`, `public="…"`, which WAC requires on `GET` and `HEAD`) is computed from
  the request's capability, and `public` from the anonymous capability, by the function that
  enforces. It never reads the ACL. So an ACL that grants Control under a ceiling without Control
  shows no `control` and enforces none (`a_grant_never_leaves_the_ceiling`).
- `what_is_advertised_is_what_is_enforced` compares both against a table written out by hand:
  for four callers (anonymous, the owner, a group member, a signed-in stranger) and five targets,
  the exact modes advertised, and through a real `Kernel`, that each expected Read is served and
  each other read is `Denied`. A wrong `permits` therefore fails against the table rather than
  agreeing with itself.

### Which WAC features translate, and what the host refuses

| WAC feature | Translation |
|---|---|
| `acl:agent <webid>` | matches the verified WebID exactly, string for string |
| `acl:agentClass foaf:Agent` | matches everyone, signed in or not: the anonymous capability holds it |
| `acl:agentClass acl:AuthenticatedAgent` | matches any verified WebID |
| `acl:agentGroup` with a group document **in the same pod** | the group document is read as a sub-request; its name joins the grant composition's dependencies, so an edit to the group cuts it |
| `acl:accessTo`, `acl:default` naming the governed resource | `own:` and `inherited:` regions |
| `acl:Read`, `acl:Append`, `acl:Write`, `acl:Control` | the four modes; Write includes Append |
| An authorization **without** `acl:origin` | honored for requests from **every** web origin, and for requests with no `Origin` (below) |
| An `acl:mode` outside the four | **ignored**, as WAC 1.0 section 7.2 requires ("MUST continue processing the access modes as if those properties were not present", and they "MUST NOT cause increased access"). Not refused, since ignoring a grant can only narrow. The storage description lists each ignored mode by document for the owner. `an_unknown_mode_grants_nothing_and_fails_nothing`. |
| `acl:condition` with `acl:ClientCondition` or `acl:IssuerCondition` (WAC 1.1 draft) | honored (decision 18): the app is the verified token's client and the provider is its issuer. Every condition on an authorization must hold. |
| `acl:condition` of a type this host does not know | **refused**, `422` on writing and fail closed on import. The draft tells a server to ignore it, which grants more than the author meant. |
| `acl:origin` | **refused.** A capability does not carry the requesting web origin, and any non-browser client can claim one, so honoring it would mean trusting a header. Ignoring it would widen access. |
| `acl:agentGroup` with a group document **in another origin** | **refused.** Membership would be fetched from a party the pod does not control, at request time, and a fetch failure would have to decide access. Deferred (below). |
| `acl:accessTo` or `acl:default` naming any other resource | **refused**, rather than silently ignored |
| A document that does not parse | **refused** (above) |
| A deny of any kind | none exists in WAC; nothing to refuse |
| ACP (`acp:` policies, matchers, `acp:client`, `acp:issuer`, `acp:vc`, deny modes) | **not served.** No `Link rel="acl"` to an ACR; ACP is deferred (below) |

**Origins.** WAC 1.0 section 5.3 takes `acl:origin` into account "only when the HTTP request
includes the `Origin` header", and section 5.3.2 then asks, for a mode not open to all agents,
for an authorization whose `acl:origin` matches; a note allows "Implementations might implicitly
allow a list of origins". This host trusts every origin implicitly: an authorization without
`acl:origin` is honored whatever `Origin` the request carries, or none. Why: the capability a
request runs under carries no origin, so an origin rule would be a second authority read from a
header; a non-browser client sets any `Origin` it likes, so the rule would bind browsers only;
and Solid-OIDC already binds the token to the client that signed in (`azp`) and to that client's
DPoP key, so a page on another origin cannot use a token it does not hold. Following section
5.3.2 literally would refuse every non-public browser request, since neither target app writes
`acl:origin` in the sharing calls listed above. The cost is stated plainly: an agent who signs
in to a hostile app gives that app their access, unless the owner limits the app with a client
condition (decision 18). That is decision 3.

**Refused means refused by name, at two points.** A `PUT` or `PATCH` of an ACL document that
uses a refused feature is answered `422`, naming each authorization and feature, so a stored ACL
never means something other than what is enforced. An ACL that arrives another way (an imported
pod) and uses one fails the whole pod's translation closed: nobody gets a grant from it until it
is fixed (the owner keeps Control to fix it), and the storage description says why. Pinned by
`what_cannot_be_honored_is_refused_by_name`.

**Control.** WAC lets a holder of Control on a resource rewrite its ACL, and so grant anyone
anything there. Under this design that is still bounded by the pod's ceiling, which the operator
sets and an ACL cannot change.

---

## 3. Identity: Solid-OIDC, DPoP, WebIDs and passkeys

### The host as a resource server

A request carries `Authorization: DPoP <token>` and one `DPoP` proof header. The door checks, in
this order, and refuses with `401` and `WWW-Authenticate: DPoP algs="ES256 PS256 EdDSA"` (with
`error="invalid_dpop_proof"` or `error="invalid_token"`) at the first failure. Steps 1 and 2 make
no outbound request.

1. **The DPoP proof**, per RFC 9449 section 4.3, every check:
   - exactly one `DPoP` header, a well-formed JWS;
   - `typ` is `dpop+jwt`;
   - `alg` is asymmetric, on the allowlist (ES256, PS256, EdDSA), and not `none`; no MAC
     algorithm exists in the verifier, so a public key can never be used as a MAC secret;
   - `jwk` is a public key (no private members) whose type and curve match `alg`;
   - the **signature verifies** with that `jwk`;
   - `htm` equals the request method and `htu` equals the request URL without query and fragment;
   - `iat` is within 60 seconds of the host's clock;
   - **`ath`** equals the base64url SHA-256 of the access token presented;
   - the `jwk`'s RFC 7638 thumbprint equals the token's `cnf.jkt`;
   - `jti` has not been seen in the window: the replay cache holds each `jti` with its `iat` for
     the window and is bounded (100,000 entries). **A full cache refuses, it never evicts**: a
     proof that arrives when no room is left gets `503` with `Retry-After: 60` and a sentence
     saying the host is refusing sign-ins it cannot check for replay, because evicting a live
     `jti` would let that proof be replayed;
   - **the nonce** (RFC 9449 section 8): the host issues a `DPoP-Nonce`, rotated every 5 minutes,
     the current and previous values accepted. It requires one (answering `401` with
     `error="use_dpop_nonce"` and a fresh `DPoP-Nonce`) whenever the replay cache is over half
     full, and always for a proof whose `iat` is more than 5 seconds old; a proof that carries a
     nonce must carry a current one. A nonce shortens the window a captured proof is good for, so
     it keeps the cache from filling.
2. **The token**, a JWT: `alg` on the same asymmetric allowlist; `iss` known to the issuer
   policy (below) before any key is fetched; signed by a key in that issuer's `jwks_uri` set; `aud`
   includes `solid`; `exp` not past and `iat` not in the future (60 seconds of leeway); a `webid`
   claim; an `azp` (the client); a `cnf.jkt`. Claims are checked with an explicit algorithm list,
   `iss`, `aud` and required claims set, never a library's defaults.
3. **The WebID profile** is read and must state `<webid> solid:oidcIssuer <iss>`. A profile
   hosted in this host's own pods is a sub-request, not a fetch. Any other is an outbound fetch
   under the rules below.
4. **The principal**: the WebID, minted verbatim (`with_principal`). A WebID the kernel refuses is
   refused sign-in with a sentence naming why.

**None of this is our own cryptographic code.** The libraries are the ones ikigai-rs/ikigai-http
pull request 61 (`docs/research/http-security-libraries.md`) recommends for Rust: `jsonwebtoken`
(12.0.0) verifies the access token and its claims, with our `iss`, `aud`, algorithm list and
required claims; `openidconnect` (4.1.0) reads the issuer's discovery document and key set.
**The Rust DPoP library is still an open decision there** (its candidate is new, with one owner,
and awaits acceptance), so this note does not choose one: build item B6 depends on that decision,
and whatever it picks must do every check in step 1. What stays ours is policy: the issuer list,
the bounds, the order of checks, and the refusal sentences.

**`Authorization: Bearer` is refused** (`401` with `WWW-Authenticate: DPoP`). Solid-OIDC binds
the token to a key; a bearer token is exactly what the ecosystem's credential rule forbids, and
this is what answers ledger #5025's objection.

**Where this departs from Solid-OIDC 0.1.0.** Section 9 of Solid-OIDC describes an authorization
server in front of the resource: "the Resource Server MUST respond with the HTTP `401` status
code, and a `WWW-Authenticate` HTTP header", which "MUST include an `as_uri` parameter unless the
authentication scheme requires a different mechanism", and that authorization server "MUST be
capable of exchanging a valid Solid-OIDC ID Token [...] for an OAuth 2.0 Access Token" (UMA 2.0).
This design has **no authorization server and no `as_uri`**: the resource server accepts the
DPoP-bound token the OpenID Provider issued (the section 8.1 claims: `webid`, `aud` with `solid`,
`azp`, `cnf`) presented directly, with its proof, and the `401` names the `DPoP` scheme, which the
spec's "unless" clause allows. No ID Token is exchanged. This is the presentation the
Community Solid Server accepts and Inrupt's client libraries (which solid-cockpit uses) perform
**(verify against their current releases in B6)**; a client that insists on discovering an
`as_uri` will not sign in, and that is a deferral (below) with a trigger.

### Outbound fetches: WebID profiles, issuer discovery, `jwks_uri`

Every one of these fetches goes to a host named by someone else, and the first two can be
started by a request that has not yet proved anything. So:

- **Public addresses only, on the resolved address.** The door resolves the name itself and
  refuses every address that is not public: loopback, private (RFC 1918, `fc00::/7`), link-local
  (`169.254.0.0/16`, `fe80::/10`), unspecified, multicast, broadcast, shared address space
  (`100.64.0.0/10`), documentation and benchmarking ranges, IPv4-mapped and IPv4-compatible IPv6
  forms of any of these, and this host's own addresses. A name that resolves to any refused
  address is refused whole.
- **Connect to the address that was checked**, never resolve again for the connection, so a DNS
  answer that changes between check and connect cannot move the request.
- **Redirects** are followed by the door, not the client library, at most 3, each one
  `https`, and each new name resolved and checked again as above.
- **Only `https`**, port 443 unless the issuer policy names another, 256 KiB and 5 seconds per
  fetch, no cookies, no credentials sent.
- **Fetches started by unauthenticated requests are limited.** Before a token has verified, the
  only fetch it can cause is its issuer's discovery and key set, and only for an issuer the
  policy admits (below); at most 4 such fetches at once host-wide, at most 1 per issuer at a
  time (others wait on the same result), and a failed issuer is remembered as failed for 60
  seconds. A WebID profile is fetched only after the token's signature has verified.
- **Cache lifetime is capped**: profiles at the lesser of their HTTP expiry and 10 minutes,
  discovery and key sets at the lesser of their expiry and 1 hour (a token signed by an unknown
  `kid` refetches the key set at most once a minute), failures at 60 seconds.

**What authority the door uses.** Not a `urn:cap:net:` grant: that grammar is
`urn:cap:net:<host>[:<port>][/<path-prefix>]`, with no scheme and no any-host form ("A bare
`urn:cap:net:` scope (no host) grants **nothing**"), so no ikigai-http grant can say "any public
`https` host", and ikigai-http's client does no address check of its own. The fetcher is the
door's own component, built on a maintained HTTP client with a resolver that returns only checked
addresses; it holds no kernel capability, and the operator's issuer policy is its whole
authority. Build item B6a. When ikigai-http offers a public-addresses-only transport, the fetcher
moves onto it (a deferral with a trigger, below).

### Which identity providers the host trusts

Solid's trust anchor is the WebID profile: whoever controls the profile names the issuers that
may speak for it. Three positions:

- **Open (Solid's model):** accept any `https` issuer the WebID profile names. Interoperates with
  every Solid app and identity provider, but any unauthenticated request can name an issuer and
  so make the host fetch from a host of the requester's choosing.
- **Allowlist:** accept only issuers on the operator's list, which the profile must also name.
  An unknown `iss` is refused before any fetch.
- **Own only:** accept only the host's own issuer (below).

Recommended (decision 5, revised in light of the fetch rules): **allowlist by default**, the
operator's list starting with the issuers the pod owners use; **open as an operator opt-in**,
with the fetch limits above and a denylist. The first version of this note recommended open by
default; the unauthenticated fetch surface is why it changed.

### How a WebID maps to a principal

Verbatim: the WebID IRI is the principal IRI, nothing derived. Two consequences, both already in
the kernel and named in [principal-capability.md](principal-capability.md): the cache partitions
by WebID at every depth (a public read should be issued without the principal, with
`issue_attenuated`, so anonymous and public reads share one partition); and one WebID is one
principal, so a person with two WebIDs is two principals unless the operator links them, which
this design does not do. A WebID hosted on this host is a document in the owner's pod
(`/profile/card`), so it is an ordinary resource; `solid:oidcIssuer` is a protected triple a
client may not change (WebID Profile 1.0: `409`).

**Inside a resource name** (decision 9), the WebID is one keyed segment, percent-encoded: every
byte outside RFC 3986's unreserved set (`A-Z a-z 0-9 - . _ ~`) is written `%XX` in uppercase, so
`:`, `/` and `#` cannot split the name or start a fragment, and the encoding is reversible and
has one spelling per WebID:

```text
urn:solid:grant:pod:alice:agent:https%3A%2F%2Falice.example%2Fprofile%2Fcard%23me
```

An encoded WebID always contains `%3A`, so it can never equal the anonymous key `public`. The
WebID is at most `MAX_PRINCIPAL_LEN` (512) bytes, so the segment is at most 1,536.

### Passkeys behind it

Yes, but only as the host's **own** identity provider, later. Solid apps never see a passkey;
they see an OIDC issuer. The host would serve an issuer (discovery, authorization endpoint with
PKCE, token endpoint, JWKS, Client ID Documents) whose sign-in is a passkey ceremony (the
`webauthn-rs` relying party ikigai-cms-web already runs, and gonk's passkey door), issuing
DPoP-bound tokens with the pod owner's WebID. This is substantial (build item B11) and not needed
to run Solid apps: owners can use an existing Solid identity provider meanwhile. Decision 6.

### Tokens

Every credential the design issues or accepts:

- **Solid-OIDC tokens, accepted:** holder-bound (DPoP, the key's thumbprint in `cnf.jkt`, the
  proof bound to the token by `ath`).
- **Refresh tokens, if the host's own issuer (B11) issues them:** holder-bound; RFC 9449 section 5
  binds a public client's refresh token to its DPoP key, and the issuer refuses to issue an
  unbound one.
- **Authorization codes (B11):** a bearer value in a redirect URL. It authorizes one exchange
  for tokens, by the client that started the flow. It cannot be bound to a key the browser
  holds, because it travels in a redirect the browser follows. Limits: single use, 60 s
  lifetime, bound to the PKCE verifier and the `redirect_uri`, hashed at rest, accepted only on
  the token endpoint over TLS.
- **The WebSocket notification URL (section 4, WebSocketChannel2023 only):** a bearer value in a
  `wss:` URL. It authorizes receiving the notifications of one channel, a read-only stream about
  one topic, already checked against the subscriber's Read when the channel was made. It cannot
  be bound to a key because a browser's `WebSocket` API cannot set a header on the upgrade, so no
  DPoP proof can ride it. Limits: one channel, one connection (the first upgrade consumes it), 5
  minutes to connect, the channel's own expiry (at most 24 hours), hashed at rest, accepted only
  on the `wss:` upgrade over TLS. **Revocation reaches a live socket** the way it reaches every
  channel (section 4): before each delivery the subscriber's grant is translated again, and when
  it differs from the one the channel was made under, the channel closes and its listener is
  revoked, so an ACL edit stops delivery on an open socket without any new request from the
  holder.
- **DPoP nonces:** not credentials; a nonce authorizes nothing and only narrows when a proof may
  be used.

---

## 4. Notifications

### The model: a cut says when to look, the state says what happened

A cut is an invalidation hint: it over-reports (a failed write cuts), under-names (only cached
dependents are listed), and is lossy with the loss counted ([events-and-resources.md](events-and-resources.md)
section 2.1). A Solid notification is an Activity Streams activity (`Create`, `Update`, `Delete`,
`Add`, `Remove`) with an optional `state` (the resource's ETag). So no notification is ever made
from a cut. A cut only tells a channel when to look, and the channel decides level-triggered:

- On a cut of a watched document's name, the channel re-reads the document under the
  **subscriber's** capability. A changed ETag is `Update` with the new `state`; absent where it
  was present is `Delete`; present where it was absent is `Create`; the same ETag sends nothing
  (this is what absorbs a cut from a failed or no-op write).
- On a cut of a container's containment thread, the channel re-reads the containment view and
  sends `Add` or `Remove` per member that differs from what it last sent.
- A read the subscriber is no longer allowed is not an event: the channel closes, since a
  `Delete` would disclose a change they can no longer see.
- A listener queue overflow, a restart or a lost connection closes the channel. Solid has no
  "resynchronize" message, so a closed channel is the signal; the client subscribes again and
  re-reads. Nothing promises exactly-once delivery or replay.

### Revocation: a captured capability does not notice an ACL edit

A channel captures the subscriber's capability when it is made. Its scopes name regions, not
documents, so after an ACL edit that removes the subscriber's Read, the captured capability still
passes `allows` for the old region scope, and re-reading under it would still succeed. A re-read
alone therefore cannot see revocation. So every channel:

1. **depends on `urn:solid:acl:pod:{pod}`** as well as its topic: it registers for that thread's
   cuts, so any ACL write, ACL deletion or group edit wakes it;
2. **translates the grant again before each delivery**: the door reads the subscriber's grant
   composition (cached, and recomputed only after an ACL cut) and attenuates it under the ceiling,
   exactly as for a new request;
3. **closes when it changed**: if the resulting scope set differs from the captured one in any
   way, the channel sends nothing more, closes, and its listener is revoked. The client
   subscribes again and is checked afresh. A grant that only grew also closes the channel; that
   is rare and keeps the rule simple.

**How the listener is held and revoked.** Main now has listener resources
(`urn:kernel:listener:id:{id}`, `crates/ikigai-core/src/listener.rs`) and
`Kernel::revoke_listeners(&capability)`, which "stop[s] every listener resource created under
`capability`'s scope set: each stops hearing at once, a wait in progress wakes and is refused".
The Solid door runs in the host's process, so it uses the in-process `Kernel::listen`, which
gives a `CutListener` the channel owns; closing the channel drops it, which unregisters it. If a
channel's listening is ever driven by name through another door, it uses listener resources
instead, and closing calls `Kernel::revoke_listeners` with the captured capability. That call
stops every listener with an equal scope set, which here means every channel the same agent holds
in the same pod under the same grant: all of them rest on the grant that changed, so all of them
must close.

**Who holds `urn:cap:kernel:listen`.** Only the door's channel worker. When it makes a channel it
mints the channel capability as the subscriber's translated capability **plus**
`urn:cap:kernel:listen`, registers the listener with it, and issues the channel's re-reads with
that same capability, since a non-root listener hears only cuts of threads its own cached reads
rest on, keyed by the whole scope set. No ACL translates to `urn:cap:kernel:listen` (it is not a
`urn:cap:solid:` scope, and the ceiling holds none other), and the name map has no route to
`urn:kernel:listener`, so a Solid client can neither hold it nor reach a listener by name.

This is a subscription in [push.md](push.md)'s sense: one per channel, under the exact capability
of the subscriber, with a view key per watched topic and a bounded queue, and the same disclosure
rule (deliver only what that capability read). The kernel's `CutListener` today hears a non-root
cut only when a cache entry under the same capability depends on it, so the channel's own read
installs that entry; push.md's delivered-answer record is what makes that sound without relying
on residency, and it is a dependency of build item B9. The listener module states the same
limit as "the lost-change window", with the same remedy: re-read after every drain.

### Channels

| Channel type | Plan | Why |
|---|---|---|
| StreamingHTTPChannel2023 (Draft CG Report 0.1, 2026-08-04) | **first** | The client `GET`s a stream with its ordinary DPoP-bound request: holder-bound, no outbound connection, no new token. Closest to ikigai's push stream. |
| WebSocketChannel2023 (Editor's Draft) | second | What most existing apps subscribe with. Needs the bearer URL in the Tokens section above. |
| WebhookChannel2023, LDNChannel2023 | deferred | The host makes outbound `POST`s to a URL the subscriber chose: a request-forgery surface and a delivery queue to bound. |

Discovery: the storage description lists one subscription service per offered channel type
(`notify:subscription`, `notify:channelType`, `notify:feature` `notify:endAt` and
`notify:state`). Subscribing is a `POST` checked for Read on the topic. Bounds: 32 channels per
agent per pod, 1,024 per pod, `endAt` at most 24 hours ahead, 256 queued notifications per
channel (then close).

---

## 5. Pods as spaces

**A pod is a personal space corridor over a store.** The pod's documents live in ikigai-store
(one named graph per RDF document, named by its `urn:solid:document:` name) and in the content
store (the bytes of non-RDF documents). The door resolves each request in a corridor for the pod:
a space that serves `urn:solid:document:pod:{pod}:…`, `urn:solid:containment:…`,
`urn:solid:acl:…` and `urn:solid:grant:…` for that pod alone and holds the pod's write lock.
Every name carries the pod as a keyed partition, so a cached answer never depends on which
corridor served it, and two pods can never share an entry by accident. The corridor is what the
operator attaches the pod's ceiling, quota and write lock to.

**The store's authority: what works today.** `Kernel::with_grants` cannot carry it. Its rules
(`crates/ikigai-core/src/kernel.rs`, "Delegate fixed authority to the endpoints bound under each
prefix"): the table is **static** ("fixed when the kernel is built"), "no scope is a pattern or a
template", and each prefix selects the root's own **exact** bindings, so "a template or fallback
pattern" gets no grant. A pod's documents are templated names, and their graphs are created at
run time, each needing its own exact `urn:cap:store:write:graph:<iri>`, which no static table can
list. So:

- **Today (recommended, decision 13):** the Solid mount **owns its store as a library value**.
  It constructs ikigai-store's store type itself, over a directory of its own, and calls it
  directly from its endpoints; the pod graphs are never bound in the host's kernel namespace, so
  no other module can name them and no kernel grant is needed. The mount's authority over them is
  ownership, bounded by the corridor's pod partition and the per-request WAC check above. The
  cost: the store's SPARQL endpoints are not available over the pods (an operator query goes
  through the mount or not at all), and the store's own scopes do no work here.
- **The gap, as a dependency:** for the mount to reach a **shared** store through the kernel, core
  would need a delegation that covers templated names and run-time graphs: a grant scoped to a
  graph-name prefix (`urn:cap:store:write:graph:urn:solid:document:pod:alice:` covering every graph
  under it), which both `with_grants` and ikigai-store refuse today by design. That is its own
  decision for core and for ikigai-store (decision 13's alternative), not something this host
  should assume.

**One store per pod** (decision 19). Each pod has its own directory and store, opened when it is
asked for and closed when it has been idle, so copying, restoring, moving or deleting one person's
data is a file operation, and damage reaches one person. Measured with ikigai-store 0.7.3 on one
Mac: 0.6 to 0.8 MB of disk and 4.3 MB of memory while open, 5 to 8 ms to open. ikigai-store leaves
an old log behind on each opening (ledger #5439); that is fixed before stores open on demand.

**The storage record** is an atom, `urn:solid:storage:pod:{pod}`: the owner's WebID (Solid: "MUST
keep track of at least one owner"), the root URL, the machine and store that hold the pod, the quota, and the operator's ceiling (which
modes ACLs may grant). It is written by the operator, never through the Solid door.

**The storage description** (Protocol: a `Link rel="http://www.w3.org/ns/solid/terms#storageDescription"`
on every response in the storage) is a view, `urn:solid:storage-description:pod:{pod}`: the
notification subscription services, the owner (also linked from the root with
`rel="http://www.w3.org/ns/solid/terms#owner"`), and the quota. For the owner only, it also names
any ACL document that fails translation (and why) and any unknown mode an ACL uses. The root
container carries `Link rel="type"` to `http://www.w3.org/ns/pim/space#Storage`.

**Quotas.** Solid defines none. Each pod has a bound in bytes (content store) and in quads (store),
both from the storage record; usage is a view, `urn:solid:quota:pod:{pod}`, over the store's
per-graph sizes and the content store's sizes, cut by every write. A write that would pass the
bound is refused before it is applied: `507 Insufficient Storage`, with a body naming the pod, its
bound and the write's size. Per-document bounds apply regardless: 16 MiB for an RDF document,
256 MiB for bytes, 64 ACL documents per pod, 128 authorizations per ACL document, 1,024 members
per group document.

---

## The resource map

Names singular, type first under the module's own prefix (decision 9), every partition by a
named key.

| Resource | Name | Kind |
|---|---|---|
| The pods the caller may see | `urn:solid:storage` | set |
| One pod's record: owner, root, quota, ceiling, format version | `urn:solid:storage:pod:{pod}` | atom, mutable, operator-written |
| One document (RDF graph or bytes; a container's own triples at a path ending in `/`) | `urn:solid:document:pod:{pod}:path:{path}` | atom, mutable: the only Solid state |
| A container's member list | `urn:solid:containment:pod:{pod}:path:{path}` | view over the names under the path; its golden thread of the same name is cut by member create and delete |
| A container as served | the container's document, joined with its containment | composition, cached |
| One ACL document | `urn:solid:acl:pod:{pod}:path:{path}` | atom, mutable, written with Control on its subject, validated (`422`), deleted with its subject |
| Which pod a host name serves | `urn:solid:storage:host:{host}` | atom, operator-written |
| Which paths have an ACL | `urn:solid:acl:pod:{pod}` | view; also the golden thread every ACL write and ACL deletion cuts |
| What one agent is granted in a pod, through one app and one provider | `urn:solid:grant:pod:{pod}:agent:{webid}:client:{client}:issuer:{issuer}` (each percent-encoded, section 3), `…:agent:public` | composition over the pod's ACLs and local groups, under the ceiling |
| The storage description | `urn:solid:storage-description:pod:{pod}` | view |
| Usage against the quota | `urn:solid:quota:pod:{pod}` | view |
| One notification channel | `urn:solid:channel:pod:{pod}:id:{id}` | atom, in memory: subscriber, topic, type, expiry, captured scope set |
| The caller's channels in a pod | `urn:solid:channel:pod:{pod}` | set |
| One trusted or denied issuer (operator configuration) | `urn:solid:issuer:id:{digest}` | atom |
| The issuer policy | `urn:solid:issuer` | set |

The HTTP faces are the door's, not resources: `https://{host of the pod}/{path}` maps to the
document or container; `{path}.acl` to the ACL document (WAC's `Link rel="acl"`); the storage
description and channels at fixed paths under the pod root.

---

## Upgrade from older versions

This is a new host, so there is no older version yet; what follows is what the first version
persists and how a later one reads it, so the first release does not paint itself in.

**Persisted (declarations only):**

| What | Where | Format |
|---|---|---|
| RDF documents | one store graph each, named by its `urn:solid:document:` name | the store's own |
| Non-RDF documents | content-store bytes by digest, and a name-to-digest-and-type record per document | the content store's own, and a small record |
| ACL documents | their **Turtle source text, as written**, byte for byte | Turtle |
| Storage records | one per pod | a versioned record with `format: 1` |
| Issuer policy | one record per issuer | a versioned record with `format: 1` |

**Never persisted (always recomputed):** grant compositions, the region map, containment,
quota usage, the storage description, the replay cache, nonces, and channels (a restart closes
every channel, section 4).

**How a later version reads it.**

- It reads `format` from every storage record before serving that pod. A version that knows the
  format serves it; one that finds a newer format refuses to serve that pod, with a sentence
  naming both formats, rather than guess; one that finds an older format migrates the pod under
  its write lock, writes the new `format` last, and keeps going.
- Because ACLs are stored as written and grants are recomputed, a later version's translation
  applies to every ACL at its first read. If the later version refuses **less** (it learned to
  honor something this one refuses), a pod that failed closed starts granting: it reports, in the
  storage description, every ACL whose translation changed, and the release notes say so. If it
  refuses **more**, the pod fails closed by the rules above and the owner repairs it.
- A change of the name scheme (decision 9, or a new `{path}` encoding) is a format bump with a
  migration that renames graphs and records in one pass per pod, under the write lock.

---

## 6. Standards status, and which target

**Linked Web Storage.** The W3C Linked Web Storage Working Group is standardizing Solid's
successor. It was rechartered on 2026-12-11, to 2028-12-13. Its Protocol 1.0 is a Working Draft
(2026-12-15); the OpenID Connect, SAML and Controlled Identifier authentication suites are Working
Drafts; the OAuth profile, access requests and grants, an ODRL access profile, webhook
notifications and the index service are Editor's Drafts. The charter targets Candidate
Recommendation in Q2 2027 and Recommendation in Q2 2028.

How it differs from Solid 0.11, and what that means here:

| LWS Protocol 1.0 (WD 2026-12-15) and OAuth profile (ED) | Consequence for this design |
|---|---|
| No LDP; containment from metadata (`up` links, an `items` list), and clients "SHOULD NOT" read containment from the URI | The containment view is already a composition; an LWS face is another representation of the same view |
| Container format: JSON-LD with the LWS profile | One more face |
| PATCH: JSON Patch (RFC 6902) required; no N3 Patch | A second patch format in the mount |
| Metadata as a linkset (RFC 9264) and a Turtle description resource | A view per document |
| Storage description as a Controlled Identifier document | A second face of the storage description |
| Authentication: a `401` with `resource_metadata`, then token exchange (RFC 8693); the token is presented "using the `Authorization` header with an authentication scheme as defined in [RFC 6750]", and the examples use `Bearer`. The **informative** security considerations (changed 2026-12-15) describe DPoP-bound tokens ("limits use of a stolen token to the holder of that key") and the RFC 9728 metadata `dpop_bound_access_tokens_required` and `dpop_signing_alg_values_supported`, by which a resource server says it requires them; the normative text does not mention DPoP | **Not adoptable as written**: the normative presentation is the bearer scheme. The informative text already points at the mechanism this host needs (a resource server that publishes `dpop_bound_access_tokens_required: true` and refuses `Bearer`); it becomes adoptable when the normative text lets a conforming resource server require that and conforming clients honor it |
| Authorization: no WAC, no ACP; a baseline of private, restricted, public | The region-keyed scopes cover the baseline; WAC stays a Solid-door feature |
| Notifications: Activity Streams envelopes, webhook delivery only so far | The level-triggered derivation (section 4) is the same; webhooks are deferred here too |

**Recommendation (decision 1).** Build against Solid Protocol 0.11.0, WAC 1.0.0, Solid-OIDC 0.1.0
(with the departure in section 3) and Notifications 0.3.0 now: they are what the apps the item
names speak, and no server the target apps use ships LWS (the Community Solid Server has no LWS
branch: none of its 16 branches has `lws` in its name, `git ls-remote`, 2026-12-23). Keep the
resource map format-neutral so LWS is a second door over the same resources, not a rewrite.
**Move** (add the LWS door, and stop adding Solid-only features) when LWS Protocol 1.0 reaches
Candidate Recommendation **and** the OAuth profile's normative text lets a resource server require
DPoP-bound access tokens (today only its security considerations describe them). Check by
2027-07-01.

**Conformance.** The Solid conformance test harness
(<https://github.com/solid-contrib/conformance-test-harness>, image
`solidproject/conformance-test-harness`, release 1.2.2) runs the manifests in
<https://github.com/solid-contrib/specification-tests> for the Protocol and WAC. The older
`solid-crud-tests` and `web-access-control-tests` are dormant (last commits 2023-09-07 and
2022-06-30). A CI job (build item B10) would:

1. Start, in Docker Compose, the host under test with a self-signed certificate, and a Community
   Solid Server used only as the identity provider and WebID host for two test users, alice and
   bob, registered with client credentials (the harness's CI option). Running it as the
   identity provider until B11 exists is the one third-party server in the job. Its issuer is on
   the host's allowlist, and the job's network is the only place the public-address rule is
   relaxed, by a test-only setting the release build does not have.
2. Seed alice's test container on the host under test with a root ACL that gives alice Control.
3. Run the harness pinned to `1.2.2`:
   `docker run --rm -v "$PWD/config:/app/config" -v "$PWD/reports:/reports" --env-file ci.env
   solidproject/conformance-test-harness:1.2.2 --output=/reports --target=<subject IRI>`,
   with `USERS_ALICE_WEBID`, `USERS_BOB_WEBID`, `USERS_ALICE_CLIENTID`, `USERS_ALICE_CLIENTSECRET`
   (and bob's), `SOLID_IDENTITY_PROVIDER`, `TEST_CONTAINER` and `ALLOW_SELF_SIGNED_CERTS=true` in
   `ci.env`, from CI secrets for the client credentials.
4. Report, and do not gate (decision 21): `--ignore-failures`, the report uploaded as an artifact
   and published with the harness version, the date and the counts. Each failure names its deferral
   below or its bug. The gate is this repository's own tests, each quoting the rule it checks. The
   harness becomes a gate again when it has a maintained release; look again by 2027-07-01.

The LWS test suite (<https://github.com/lws-contrib/lws-test-suite>) is the conformance oracle
for the LWS door when it comes.

---

## 7. Where it lives

Two shapes were weighed. **A mount any host adds** (the Solid endpoints and the HTTP door
adapter as a crate) is the reusable part. **A thin host binary** is still needed, because Solid
owns an origin outright: the root, CORS for every path, the `/.well-known` paths an issuer needs,
and TLS. Mounting it under a prefix of gonk's or the notebook's origin would make every Solid
app's assumptions about the root wrong.

**Recommendation (decision 10): one new repository, `ikigai-solid`, holding both**: an
`ikigai-solid` library crate (the mount: names, documents, containment, PATCH, the WAC
translation, Solid-OIDC verification, the outbound fetcher, channels) and an `ikigai-solid`
binary that, as the notebook host does, mounts modules and adds almost nothing: ikigai-store
(graphs, owned by the mount, section 5), the content store or ikigai-fs (bytes),
ikigai-linkeddata and ikigai-jsonld (faces), ikigai-secret (TLS and, with B11, the issuer's
signing key), ikigai-ui (an operator's status page). ikigai-sign is not needed for v1. Creating
the repository is the maintainer's call.

Nothing moves into ikigai-core. The only core work this design might ask for is push.md's
delivered-answer record (B9 depends on it), which is already its own proposal, and, only if
decision 13 takes the alternative, a prefix-scoped delegation.

---

## Build items

Each is one pull request with its own tests, in order. Sizes are rough.

| # | Item | Bound and done-when |
|---|---|---|
| B1 | The name map: the request's host to a pod, then the `https` URL to `urn:solid:document:` and `urn:solid:acl:` and back | A pure function over the host table with vectors (host letter case and port, a person's own domain, the one-owner setting, an unknown host refused, percent-encoding, trailing `/`, the pod root, every `….acl` URL to the ACL space, refusal of `..` and empty segments, the WebID key encoding). Small. |
| B2 | Documents: `Source`, `Sink`, `Delete` over the mount's own store graphs and content-store bytes, Turtle and JSON-LD faces, ETag, `If-Match` and `If-None-Match` | Round-trip tests per face; per-document size bounds enforced. Medium. |
| B3 | Containers: the containment view, the composition, intermediate containers, `POST` minting and `Slug`, `409` on containment writes and non-empty deletes; **`DELETE` removes the resource's ACL document in the same write and cuts `urn:solid:acl:pod:{pod}`** | Tests on a nested pod; the containment thread is cut by create and delete and not by update; a resource deleted and created again at the same name is not governed by its predecessor's ACL (the prototype's `deleting_a_resource_deletes_its_acl_and_cuts_the_acl_thread`, against real storage). Medium. |
| B4 | N3 Patch | The Protocol's `409` and `422` cases as tests; the mode table per patch shape (a Write-only agent refused a deleting patch); bounds on body, `where` and document. Medium. |
| B4a | The SPARQL Update subset, first after version one (B1 to B10) | `Accept-Patch` lists it; the mode table per operation, the same as N3 Patch's; anything naming another graph refused `422`; bounds on body, `WHERE` and time. Small to medium. |
| B5 | WAC translation and the per-request check: the prototype made real, reading Turtle with oxttl; the ACL `Sink` that refuses with `422` (including a parse failure); Control-on-subject for every verb on an ACL document; the owner's Control; the grant composition and its golden thread | The prototype's twelve tests moved over and passing against Turtle input; bounds on ACL count, authorizations and group size. Medium. |
| B6 | Solid-OIDC resource server: the DPoP proof (every section 3 check, the replay cache that refuses when full, nonces), the token, issuer discovery and keys, WebID profile check, issuer policy | Tests with a fixed key and clock, one per check; `Bearer` refused; each bound tested. **Depends on** the Rust DPoP library decision in ikigai-rs/ikigai-http pull request 61. Medium. |
| B6a | The outbound fetcher: public addresses only on the resolved address, connect to the checked address, redirects rechecked, limits for unauthenticated starts, capped cache lifetimes | Tests with a stub resolver: each refused range, a name resolving to one public and one private address, a redirect to a private address, a DNS answer that changes between two lookups, the concurrency and failure limits. Small to medium. |
| B7 | The HTTP door: `Link`, `WAC-Allow`, `Accept-Patch`, `Accept-Post`, `Accept-Put`, `Allow`, CORS, status mapping, error bodies in words | Request-in, response-out tests per header. Medium. |
| B8 | Storage record (with `format`), storage description, quotas (`507`) | Tests for each bound, for the description's links, and for refusing a newer `format`. Small. |
| B9 | Notifications: StreamingHTTPChannel2023, then WebSocketChannel2023 with the Tokens limits; revocation by re-translation before each delivery | Level-triggered tests (a failed write sends nothing; an ACL edit that removes Read closes a live channel before its next delivery; overflow closes the channel). Needs push.md's record. Medium. |
| B10 | The conformance CI job | Report only, never a gate (decision 21). Small to medium. |
| B11 | The host's own identity provider with passkeys | Discovery, PKCE, DPoP-bound tokens and refresh tokens, Client ID Documents, a passkey ceremony, on a domain of its own. Large; after decision 6. |
| B12 | An identity at a name outside the pod (decision 17) | Sign-in works when the name redirects to the pod's profile and when the name's host serves a small identity document; moving a pod changes no access rule; `solid:oidcIssuer` is protected for the outside WebID too. Small to medium. |
| B13 | A new pod's first files, from a template (decision 20) | Profile, private preferences, public and private type index, root ACL, in one write; a failure part way leaves no pod. Small. |
| B14 | Export and import | One archive of ordinary files with ACLs and a manifest of digests; a changed or missing file is refused and nothing is written; the export is opened in one other Solid server. **Before anyone outside the project keeps data here.** Medium. |
| B15 | Delete a pod | Live channels closed, data and ACLs removed, the address refused and never given to someone else. Small. |
| B16 | A Solid client connector (proposed, not decided) | Another server's pod in a person's own space: that person only, read, bounded, never written to disk. Medium. |

---

## Deferrals

| Deferred | Why | Trigger to revisit | Check by |
|---|---|---|---|
| ACP | Neither target app writes ACP; one access model is enough to pass the Protocol | An app the host should run requires ACP, or the Solid CG publishes ACP beyond 0.9.0 | 2027-06-30 |
| `acl:origin` | A capability carries no origin, and a non-browser client sets any `Origin` | An app the host should run stores origin-restricted ACLs and cannot work without them | 2027-06-30 |
| Group documents in another origin | Access would depend on a fetch from a party the pod does not control | A user asks to share with a group hosted elsewhere | 2027-06-30 |
| Solid-OIDC section 9 (an authorization server, `as_uri`, the UMA ID Token exchange) | No target app's client needs it; the direct DPoP-bound presentation works with them | A client the host should run refuses to sign in without an `as_uri`, or a Solid-OIDC version after 0.1.0 makes direct presentation non-conforming | 2027-06-30 |
| Moving the outbound fetcher onto ikigai-http | ikigai-http has no public-addresses-only transport and no any-host grant | ikigai-http ships a transport that refuses non-public resolved addresses | 2027-03-31 |
| WebhookChannel2023, LDNChannel2023 | Outbound requests to subscriber-chosen URLs | An app the host should run subscribes only by webhook, or LWS's webhook suite reaches CR | 2027-07-01 |
| The LWS door | WD only; the OAuth profile's normative presentation is the bearer scheme, DPoP only informative | LWS Protocol 1.0 at CR and the OAuth profile's normative text lets a resource server require DPoP-bound tokens | 2027-07-01 |
| Own identity provider with passkeys (B11) | Large, and existing providers work meanwhile | A pod owner who should not need an outside identity provider, or decision 6 says now | 2027-03-31 |
| Linking several WebIDs to one person | One WebID is one principal; linking is an identity decision | A person with two WebIDs asks for one pod's access to follow both | 2027-06-30 |
| Memento for documents | The old trigger (ledger #5033 decided) has fired: ikigai-cli's `docs/design/memento.md` merged 2026-12-17. It pilots on published script source, and for a store graph it says "a later query or a file modification time cannot recover an earlier graph": captures must be retained first. Solid does not require Memento. **Decided: v1 serves no Memento headers and keeps no document history.** | The memento.md pilot ships, and either store graph captures exist or a pod owner asks for document history | 2027-06-30 |

---

## Accessibility

What this host adds that people read is its HTTP error bodies, its refusal sentences (an ACL it
will not store, a WebID it will not sign in, a quota it will not exceed, a pod format it will not
serve) and an operator's status page. They follow [ACCESSIBILITY.md](../../ACCESSIBILITY.md):
the first words say the kind of failure in words, the sentence names what it is about, and no
code or color stands alone. The pages the Solid apps draw are those apps' own, not this host's.

---

## Decisions for Brian

All fifteen recommendations were accepted on 2026-12-29, decision 7 with a change of order.

1. **Target.** Build against Solid Protocol 0.11.0, WAC 1.0.0, Solid-OIDC 0.1.0 and
   Notifications 0.3.0 now; add an LWS door when LWS Protocol 1.0 is at CR and its OAuth profile's
   normative text lets a resource server require DPoP-bound tokens, checked by 2027-07-01.
   *Recommended.*
2. **WAC only, not ACP**, for v1. *Recommended:* both target apps use WAC.
3. **Origins and what the host cannot honor.** `acl:origin`, a remote group, an authorization
   naming another resource, and a document that does not parse are refused, never ignored: `422`
   on writing; a pod whose ACLs arrive with one fails closed, and the owner keeps Control to
   repair it. Authorizations without `acl:origin` are honored for every web origin (an implicit
   trust of every origin, which WAC 1.0 allows; reasons in section 2). An unknown `acl:mode` is
   ignored, as WAC requires. *Recommended.* The alternative, refusing browser requests that do not
   match an `acl:origin`, would refuse every non-public request from the target apps.
4. **The ceiling caps ACLs; the owner's Control does not come from them.** The operator's storage
   record says which modes ACLs may grant in a pod; Control stays grantable by default
   (solid-cockpit's sharing writes ACLs). The owner holds Control on every region of the pod from
   the storage record. *Recommended.*
5. **Issuer trust:** an allowlist by default; open (any `https` issuer the WebID profile names) as
   an operator opt-in with the fetch limits and a denylist. *Recommended.* Open by default lets any
   unauthenticated request choose a host the server fetches from.
6. **Passkeys:** v1 relies on existing Solid identity providers; the host's own provider with
   passkeys is B11, later. *Recommended.* Building B11 first delays every app working.
7. **SPARQL Update beside N3 Patch:** offer the restricted subset, with the same mode rules.
   *Recommended:* SolidOS prefers it and the store already applies it. Saying no keeps one patch
   path and SolidOS still works through N3 Patch. **Accepted 2026-12-29, in this order:** version
   one serves N3 Patch only and does not offer SPARQL Update; B4a adds it straight after.
8. **Notification channels:** StreamingHTTPChannel2023 first, then WebSocketChannel2023 with the
   single-use, hashed, short-lived URL token in the Tokens section. *Recommended.* The alternative
   is no WebSocket channel, which some apps need.
9. **Names: the module prefix `urn:solid:`** (`urn:solid:document:pod:{pod}:path:{path}`, and
   `urn:solid:acl:`, `urn:solid:grant:`, `urn:solid:storage:`, `urn:solid:channel:`,
   `urn:solid:issuer:` likewise), with a WebID inside a name percent-encoded as one segment.
   *Recommended:* `document`, `grant` and `channel` are generic enough that another module will
   want them as top-level nouns, `urn:grant:` would sit next to the kernel's `urn:kernel:grant`,
   and ikigai-cli's Memento design took the module prefix (`urn:memento:…`) at review for the same
   reason. The alternative is top-level nouns (`urn:document:pod:…`).
10. **Where it lives:** one new repository, `ikigai-solid`, with the mount crate and a thin
    binary. *Recommended.* Creating it is yours.
11. **Quotas:** per pod, in bytes and in quads, refused with `507` before the write.
    *Recommended.*
12. **Conformance gate:** the harness job reports only until B7 lands, then gates on a
    checked-in tolerable-failures list whose every entry names a deferral. *Recommended.*
13. **The store's authority:** the Solid mount owns its store as a library value, with the pod
    graphs outside the host's kernel namespace, because `Kernel::with_grants` serves only static,
    exact bindings and cannot cover templated names or graphs made at run time. *Recommended.*
    The alternative, a shared store reached through the kernel, needs a prefix-scoped delegation
    in core and in ikigai-store first, its own decision.
14. **DPoP library:** none chosen here; B6 waits on the Rust DPoP decision in ikigai-http pull
    request 61, and takes `jsonwebtoken` and `openidconnect` as that note recommends.
    *Recommended:* decide it once, there, for every host.
15. **Direct token presentation** instead of Solid-OIDC section 9's authorization server and ID
    Token exchange. *Recommended:* it is what the target apps' clients do; the section 9 flow is
    deferred with a trigger.

### The second set, accepted 2026-12-29

These came from reading the rest of the Solid documents and measuring the store. Pages were read on
2026-12-29.

16. **Each pod has its own host name**, on a domain used only for pods or the person's own, with
    sign-in on a different domain. It needs a wildcard DNS record and a wildcard certificate.
    Section 1, "Names". Source: [Solid Security Considerations](https://solid.github.io/security-considerations/), 0.1.0, 2024-06-22.
17. **A person's permanent name may be their WebID**, on a host that is not the pod's. It answers
    with a redirect at first. From the first sign-in, that host serves a small identity document
    itself: the sign-in provider, the person's keys and the pod's address. Some Solid servers
    refuse a redirect during sign-in, and an app allowed to edit a profile in the pod could
    otherwise change who signs in as that person. The document states the full WebID, never a
    relative `#me`.
18. **An owner may limit what one app can reach**, with the client and issuer conditions of the
    [WAC 1.1 draft](https://solid.github.io/web-access-control-spec/). A condition of an unknown type
    is refused. *This departs from the draft on purpose* and changes decision 3. The grant's name
    carries the app and the provider, so two apps never share a grant, and `WAC-Allow` says what this
    app may do.
19. **One store per pod**, once ledger #5439 is fixed (section 5). This refines decision 13: the
    mount still owns its stores as library values.
20. **A new pod starts with [Type Indexes](https://solid.github.io/type-indexes/)**, a profile and
    preferences, so that apps can find each kind of data.
21. **Conformance is reported, not gated** (section 6), and no page says "conformant". This changes
    decision 12.
22. **Follow the Protocol's [0.12 editor's draft](https://solidproject.org/ED/protocol) on four
    points**, and 0.11 otherwise: `Last-Modified` on `GET` and `HEAD`; a creator, if the server
    states one, in the description resource and protected; blank nodes allowed in an N3 Patch's
    insertions and refused in its deletions; WAC required and ACP optional. This changes decision 1.
23. **Uploaded files cannot act as their reader.** HTML, SVG and XML are served with
    `Content-Security-Policy: sandbox` and `nosniff`, whatever type the client claimed.
24. **A pod can leave.** Export is built and tried against another Solid server before anyone
    outside the project keeps data here.

**Proposed, not decided:** a second check, by path, that only narrows a grant, so that a person can
lend an agent one folder that has no ACL of its own; and B16.
