# An ikigai Solid host: the Solid Protocol over ikigai resources, ACLs as grants, Solid-OIDC

**Status:** design spike (ledger #5032), 2026-12-16. Nothing here is built. The only code is a
test-only prototype of the authorization translation,
[`crates/ikigai-core/tests/solid_host.rs`](../../crates/ikigai-core/tests/solid_host.rs). No
`src/` change, no new crate, no repository. The decisions are at the end, for Brian.

**The question.** Can a host speak the Solid Protocol over ikigai resources well enough that
existing Solid apps (pod managers such as the KNoWS group's solid-cockpit, and SolidOS) run against
it, without a second authority model and without bearer credentials where a holder-bound one
works?

**The answer.** Yes, for the WAC side of Solid, if four things hold. The containment list is a
composition, never stored. A WAC document is read as a declaration and becomes positive scopes
keyed by the region it governs (the prototype shows nearest-ACL-wins needs no exclusion). Every
Solid-OIDC token is DPoP-bound. Notifications are derived from re-reading state after a cut,
never from the cut alone. Build against Solid Protocol 0.11 now. Linked Web Storage, the W3C
successor, is a Working Draft with bearer access tokens, so it is not a target until it reaches
Candidate Recommendation and allows a bound token. Ship it as one new repository holding a mount
crate and a thin host binary.

**Anchor types (existing):** `ikigai_core::{Capability, Kernel, Invocation, Description,
CutListener, ListenSpec, Error}`, `Capability::{attenuate, with_principal, allows, satisfies}`,
`is_deny_scope`, `MAX_PRINCIPAL_LEN`.
**Companions:** [principal-capability.md](principal-capability.md) (WebIDs as principals),
[sub-request-authority.md](sub-request-authority.md) (grants, attenuation),
[events-and-resources.md](events-and-resources.md) (a cut is a hint),
[push.md](push.md) (subscriptions to delivered answers),
[spaces-as-named-graphs.md](spaces-as-named-graphs.md) (the personal space),
[host-practices.md](host-practices.md).

---

## Sources

Every page below was read on 2026-12-16. The version and date are the ones the page shows.

| Source | Version, date on the page |
|---|---|
| Solid Protocol, <https://solidproject.org/TR/protocol> | 0.11.0, Draft Community Group Report, 2024-05-12 (the `/TR` index, dated 2026-10-17, still lists it as latest) |
| Solid-OIDC, <https://solidproject.org/TR/oidc> | 0.1.0, 2022-03-28 (cites the DPoP Internet-Draft; the RFC is [RFC 9449](https://www.rfc-editor.org/rfc/rfc9449), 2023-09) |
| Solid WebID Profile, <https://solid.github.io/webid-profile/> | 1.0.0, Draft Community Group Report, 2026-01-28 |
| Web Access Control, <https://solidproject.org/TR/wac> | 1.0.0, Draft Community Group Report, 2024-05-12 |
| Access Control Policy, <https://solidproject.org/TR/acp> | 0.9.0, Editor's Draft, 2022-05-18 |
| Solid Notifications Protocol, <https://solidproject.org/TR/notifications-protocol> | 0.3.0, Draft Community Group Report, 2024-05-12 |
| WebSocketChannel2023, <https://solid.github.io/notifications/websocket-channel-2023> | Editor's Draft, 2022-12-27 |
| StreamingHTTPChannel2023, <https://solid.github.io/notifications/streaming-http-channel-2023> | 0.1, Draft Community Group Report, 2026-08-04 |
| WebhookChannel2023, <https://solid.github.io/notifications/webhook-channel-2023> | 0.1, Draft Community Group Report, 2026-08-04 |
| W3C Linked Web Storage WG, <https://www.w3.org/groups/wg/lws/> and its active charter, <https://www.w3.org/groups/wg/lws/charters/active/> | chartered 2026-12-11 to 2028-12-13 |
| Linked Web Storage Protocol 1.0, <https://www.w3.org/TR/2026/WD-lws10-core-20261215/> | Working Draft, 2026-12-15 |
| LWS Authentication Suite: OpenID Connect, <https://www.w3.org/TR/lws10-authn-openid/> | Working Draft, 2026-12-03 |
| LWS OAuth Profile, Access Requests and Grants (Editor's Drafts in <https://github.com/w3c/lws-protocol>) | Editor's Drafts; last commits 2026-12-15 |
| LWS test suite, <https://github.com/lws-contrib/lws-test-suite> | last push 2026-10-19 |
| Conformance test harness, <https://github.com/solid-contrib/conformance-test-harness> | release v1.2.2 (2025-11-17), last push 2026-08-31, not archived; image `solidproject/conformance-test-harness:1.2.2` |
| Specification tests, <https://github.com/solid-contrib/specification-tests> | last commit 2025-12-01 |
| solid-cockpit, <https://github.com/KNowledgeOnWebScale/solid-cockpit> | v1.4.0, last commit 2026-10-22 |
| SolidOS rdflib.js `UpdateManager`, <https://github.com/linkeddata/rdflib.js/blob/main/src/update-manager.ts> | rdflib 2.4.2, 2026-12-07 |
| ikigai-http's HTTP consistency research, `docs/research/http-consistency.md` in ikigai-rs/ikigai-http | `ac88804`, 2026-11-24 |
| ikigai-ui's native sign-in study, `docs/security/native-auth.md` in ikigai-rs/ikigai-ui | read at `main`, 2026-12-16 |
| ikigai-store README, ikigai-rs/ikigai-store | read at `main`, 2026-12-16 |

---

## What was checked first

The item is a brief, and some of it is claims. Each was checked before designing.

- **"An earlier review (October 2026) rejected Solid-OIDC only because ikigai had no Solid
  peer."** Not found as stated. The ledger record that does exist is the evaluation of the KNoWS
  group's repositories, ledger #5025 (2026-12-16), which skipped "the Solid apps" with the reason
  "bearer tokens, dormant". Neither half holds for the app the item names: solid-cockpit's last
  commit is 2026-10-22, and it signs in through `@inrupt/solid-client-authn-browser`, which uses
  DPoP-bound tokens by default **(verify against that library's current release)**. So the
  credential objection is answered by requiring DPoP (§3), not by having a peer. No review of
  October 2026 was found in this repository or by the ledger's title search.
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
  (`urn:iki:store:graph-info`). A Solid RDF document fits one named graph.

---

## 1. Protocol mapping

### Names

Solid names a resource by an `https` URL with slash semantics; ikigai names it by a URN the
kernel resolves. The door rewrites one to the other, and nothing else does:

```text
https://{origin}/{pod}/{path}   <->   urn:document:pod:{pod}:path:{path}
```

`{pod}` is one path segment; `{path}` is the rest, verbatim (percent-encoding kept, never
decoded, so one URL has one name). A path ending in `/` names a container. The pod root is
`urn:document:pod:{pod}:path:` (an empty path). This is a pure function with its vectors as a
test (build item B1), and the inverse is the `Location` and `Link` headers the door writes.

### The verbs

| Solid | ikigai | Mode checked (WAC) | Notes |
|---|---|---|---|
| `GET` | `Source` | Read | Face by `Accept` (below). `ETag` is the representation's content digest, a strong validator per face. |
| `HEAD` | `Source`, body dropped | Read | Not `Exists`, as ikigai-web maps it: a Solid `HEAD` must carry the same `Link`, `WAC-Allow`, `ETag` and `Content-Type` as `GET`, which only the read computes. The cache makes it cheap. |
| `OPTIONS` | `Meta` | none | `Allow`, `Accept-Patch`, `Accept-Post`, `Accept-Put` come from the endpoint's description, so what is advertised is what the endpoint declares. The CORS preflight is answered at the door from the same description. |
| `PUT` | `Sink` | Write on the resource; to create, Append or Write on the parent container | Creates or replaces. Missing intermediate containers are not written (below). A `PUT` to a container may set only its own triples; containment in the body is refused `409`. |
| `POST` to a container | `Sink` on a minted name | Append on the container | The host mints `{container}{id}` (a random 128-bit id, base32) and answers `201` with `Location`. `Slug` is honored when it is one safe segment and free, as a hint only (Solid removed the requirement). |
| `PATCH` | `Sink` with the patch as its argument | Append when the patch only inserts; Write when it deletes; Read too when it has a `where` | N3 Patch, and SPARQL Update if decision 7 says so (below). |
| `DELETE` | `Delete` | Write on the resource and on its parent container | A non-empty container is `409`; the pod root and its ACL are `405`, and `DELETE` is left out of their `Allow`. |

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
`urn:containment:pod:{pod}:path:{path}`. A `Sink` that creates a member and a `Delete` that removes
one cut it explicitly (the kernel's own automatic cut covers only the member's name). An update to
an existing member does not cut it, so a container listing stays cached while its documents
change.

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

**N3 Patch** is parsed with oxttl's N3 parser, which already reads formulas (as blank-node graph
names) and variables (`oxttl` 0.2, `N3Parser`, `N3Term::Variable`). The Protocol's rules apply
as written: exactly one `solid:InsertDeletePatch`, at most one each of `solid:where`,
`solid:inserts`, `solid:deletes`, no blank nodes and no variables in inserts or deletes that the
`where` does not bind (else `422`); the `where` must match exactly one mapping (else `409`); every
triple to delete must be present (else `409`). It is applied in the Solid mount under the pod's
write lock: read the graph, evaluate the `where` against it, check, compute, write the whole
graph back, with `If-Match` honored against the graph's `ETag`. Bound: the patch body (64 KiB),
the `where` (32 triple patterns), the document it applies to (the per-document size bound, §5).

**Relation to the N3 reasoning spike (ledger #5029).** None needed. An N3 Patch is pattern
matching with one solution, with no rules, no `=>` and no inference, so it needs an N3 *parser*
and a basic graph pattern matcher, not a reasoner. If #5029 adopts eyeron, nothing here changes;
the only shared piece is N3 syntax, and oxttl parses it today.

**SPARQL Update** (`application/sparql-update`) is decision 7. SolidOS prefers it when offered, and
ikigai-store already applies it to one named graph with per-graph scopes. Offered, it is
restricted to `INSERT DATA`, `DELETE DATA` and one `DELETE {…} INSERT {…} WHERE {…}` on the
target document's graph alone; anything naming another graph is refused `422`, and the mode it
needs is computed as for N3 Patch.

---

## 2. Authorization: ACLs as grants

### The rule

ikigai has one authority model: capabilities, narrowed and never widened, under a ceiling the
host holds. A WAC document is **read as a declaration** of what its controller asks the host to
grant, and becomes scopes in the capability a request runs under. It is never consulted as a
second authority at enforcement time. The flow at the door, for each request:

1. Verify the caller (§3): a WebID, or nobody.
2. Read the grant composition for that caller,
   `urn:grant:pod:{pod}:agent:{webid}` (or `urn:grant:pod:{pod}:agent:public`): every ACL
   document in the pod translated for that agent. It is cached and depends on the golden thread
   `urn:acl:pod:{pod}`, which every ACL write cuts.
3. The request runs under `ceiling.attenuate(translated).with_principal(webid)`.
   `attenuate` keeps only what the pod's ceiling holds, so no ACL grants beyond it.
4. The Solid mount checks the exact scope for the verb's mode on the target's region, and
   computes `WAC-Allow` from the same capability with the same function.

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
`urn:acl:pod:{pod}`. The ceiling is finite: per ACL document, one region (two for a container)
times the modes the operator allows.

The prototype pins this: `the_nearest_acl_governs_never_a_union` (a public read at the pod root
does not reach `private/` or `notes/`, which have their own ACLs; alice's inherited Write at the
root does not reach `private/`, whose ACL gives her Read only; no exclusion held).

### Declared equals enforced

- The mount's description declares the families `urn:cap:solid:read:*`,
  `urn:cap:solid:append:*`, `urn:cap:solid:write:*`, `urn:cap:solid:control:*` per verb, so the
  kernel's floor refuses a caller with no grant of the family before dispatch, and
  `urn:kernel:actions` shows the verb as unavailable to them. The mount enforces the exact
  region scope, the declared-family, enforced-exactly shape ikigai-fs and ikigai-store already use.
- `WAC-Allow` (`user="…"`, `public="…"`, which WAC requires on `GET` and `HEAD`) is computed from
  the request's capability, and `public` from the anonymous capability, by the function that
  enforces. It never reads the ACL. So an ACL that grants Control under a ceiling without Control
  shows no `control` and enforces none. Pinned by `a_grant_never_leaves_the_ceiling` and by
  `what_is_advertised_is_what_is_enforced`, which drives the reads through a real `Kernel` and
  checks that each advertised Read is served and each unadvertised one is `Denied`.

### Which WAC features translate, and what the host refuses

| WAC feature | Translation |
|---|---|
| `acl:agent <webid>` | matches the verified WebID exactly, string for string |
| `acl:agentClass foaf:Agent` | matches everyone, signed in or not: the anonymous capability holds it |
| `acl:agentClass acl:AuthenticatedAgent` | matches any verified WebID |
| `acl:agentGroup` with a group document **in the same pod** | the group document is read as a sub-request; its name joins the grant composition's dependencies, so an edit to the group cuts it |
| `acl:accessTo`, `acl:default` naming the governed resource | `own:` and `inherited:` regions |
| `acl:Read`, `acl:Append`, `acl:Write`, `acl:Control` | the four modes; Write includes Append |
| `acl:origin` | **refused.** A capability does not carry the requesting web origin, and any non-browser client can claim one, so honoring it would mean trusting a header. Ignoring it would widen access. |
| `acl:agentGroup` with a group document **in another origin** | **refused.** Membership would be fetched from a party the pod does not control, at request time, and a fetch failure would have to decide access. Deferred (below). |
| `acl:accessTo` or `acl:default` naming any other resource | **refused**, rather than silently ignored |
| A deny of any kind | none exists in WAC; nothing to refuse |
| ACP (`acp:` policies, matchers, `acp:client`, `acp:issuer`, `acp:vc`, deny modes) | **not served.** No `Link rel="acl"` to an ACR; ACP is deferred (below) |

**Refused means refused by name, at two points.** A `PUT` or `PATCH` of an ACL document that
uses a refused feature is answered `422`, naming each authorization and feature, so a stored ACL
never means something other than what is enforced. An ACL that arrives another way (an imported
pod) and uses one fails the whole pod's translation closed: nobody gets a grant from it until it
is fixed, and the storage description says why. Pinned by `what_cannot_be_honored_is_refused_by_name`.

**Control.** WAC lets a holder of Control on a resource rewrite its ACL, and so grant anyone
anything there. Under this design that is still bounded by the pod's ceiling, which the operator
sets and an ACL cannot change. The pod owner's Control on the root ACL is not an ACL grant: the
door mints it from the storage record's owner, so a bad root ACL cannot lock the owner out
(Solid requires an owner to keep Control).

---

## 3. Identity: Solid-OIDC, DPoP, WebIDs and passkeys

### The host as a resource server

A request carries `Authorization: DPoP <token>` and a `DPoP` proof header. The door:

1. Verifies the proof (RFC 9449 §4.3): `htm` and `htu` match the request, `iat` within ±60 s,
   `jti` unseen in a replay cache bounded by that window (and by count, 100,000), the key's
   thumbprint equals the token's `cnf.jkt`.
2. Verifies the token: a JWT signed by the key its `iss` publishes (OIDC discovery, then
   `jwks_uri`, cached by expiry), `aud` includes `solid`, `exp` not past, a `webid` claim, an
   `azp` (the client).
3. Reads the WebID profile and checks `<webid> solid:oidcIssuer <iss>`. The profile is fetched
   through ikigai-http under a grant the door holds (`urn:cap:net:` for `https` only), bounded
   (256 KiB, 5 s), and cached by its HTTP expiry; a profile hosted in this host's own pods is a
   sub-request, not a fetch.
4. Mints the WebID as the principal (`with_principal`). A WebID the kernel refuses is refused
   sign-in with a sentence naming why.

**`Authorization: Bearer` is refused** (`401` with `WWW-Authenticate: DPoP`). Solid-OIDC binds
the token to a key; a bearer token is exactly what the ecosystem's credential rule forbids, and
this is what answers ledger #5025's objection.

### Which identity providers the host trusts

Solid's trust anchor is the WebID profile: whoever controls the profile names the issuers that
may speak for it. Three positions:

- **Open (Solid's model):** accept any `https` issuer the WebID profile names. Interoperates with
  every Solid app and identity provider.
- **Allowlist:** accept only issuers on the operator's list, also named by the profile.
  Right for a closed deployment.
- **Own only:** accept only the host's own issuer (below).

Recommended (decision 5): open by default, with an operator denylist and an allowlist mode; only
`https` issuers; the issuer's discovery and keys fetched under the same bounds as a profile.

### How a WebID maps to a principal

Verbatim: the WebID IRI is the principal IRI, nothing derived. Two consequences, both already in
the kernel and named in [principal-capability.md](principal-capability.md): the cache partitions
by WebID at every depth (a public read should be issued without the principal, with
`issue_attenuated`, so anonymous and public reads share one partition); and one WebID is one
principal, so a person with two WebIDs is two principals unless the operator links them, which
this design does not do. A WebID hosted on this host is a document in the owner's pod
(`/profile/card`), so it is an ordinary resource; `solid:oidcIssuer` is a protected triple a
client may not change (WebID Profile 1.0: `409`).

### Passkeys behind it

Yes, but only as the host's **own** identity provider, later. Solid apps never see a passkey;
they see an OIDC issuer. The host would serve an issuer (discovery, authorization endpoint with
PKCE, token endpoint, JWKS, Client ID Documents) whose sign-in is a passkey ceremony (the
`webauthn-rs` relying party ikigai-cms-web already runs, and gonk's passkey door), issuing
DPoP-bound tokens with the pod owner's WebID. This is substantial (build item B11) and not needed
to run Solid apps: owners can use an existing Solid identity provider meanwhile. Decision 6.

### Tokens

Every credential the design issues or accepts:

- **Solid-OIDC access tokens, accepted:** holder-bound (DPoP, the key's thumbprint in `cnf.jkt`).
- **Refresh tokens, if the host's own issuer (B11) issues them:** holder-bound; RFC 9449 §5
  binds a public client's refresh token to its DPoP key, and the issuer refuses to issue an
  unbound one.
- **Authorization codes (B11):** a bearer value in a redirect URL. It authorizes one exchange
  for tokens, by the client that started the flow. It cannot be bound to a key the browser
  holds, because it travels in a redirect the browser follows. Limits: single use, 60 s
  lifetime, bound to the PKCE verifier and the `redirect_uri`, hashed at rest, accepted only on
  the token endpoint over TLS.
- **The WebSocket notification URL (§4, WebSocketChannel2023 only):** a bearer value in a
  `wss:` URL. It authorizes receiving the notifications of one channel, a read-only stream about
  one topic, already checked against the subscriber's Read. It cannot be bound to a key because
  a browser's `WebSocket` API cannot set a header on the upgrade, so no DPoP proof can ride it.
  Limits: one channel, one connection (the first upgrade consumes it), 5 minutes to connect, the
  channel's own expiry (at most 24 hours), hashed at rest, accepted only on the `wss:` upgrade
  over TLS, and every delivery rechecks the subscriber's Read, so revoking access stops delivery
  even on a live socket.

---

## 4. Notifications

### The model: a cut says when to look, the state says what happened

A cut is an invalidation hint: it over-reports (a failed write cuts), under-names (only cached
dependents are listed), and is lossy with the loss counted ([events-and-resources.md](events-and-resources.md)
§2.1). A Solid notification is an Activity Streams activity (`Create`, `Update`, `Delete`, `Add`,
`Remove`) with an optional `state` (the resource's ETag). So no notification is ever made from a
cut. A cut only tells a channel when to look, and the channel decides level-triggered:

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

This is a subscription in [push.md](push.md)'s sense: one per channel, under the exact capability
of the subscriber, with a view key per watched topic and a bounded queue, and the same disclosure
rule (deliver only what that capability read). The kernel's `CutListener` today hears a non-root
cut only when a cache entry under the same capability depends on it, so the channel's own read
installs that entry; push.md's delivered-answer record is what makes that sound without relying
on residency, and it is a dependency of build item B9.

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
(one named graph per RDF document, named by its `urn:document:` name) and in the content store (the
bytes of non-RDF documents). The door resolves each request in a corridor for the pod: a space
that serves `urn:document:pod:{pod}:…`, `urn:containment:…`, `urn:acl:…` and `urn:grant:…` for
that pod alone, holds the pod's write lock, and issues the store's reads and writes through a
kernel grant (`Kernel::with_grants`) scoped to that pod's graphs. Every name carries the pod as a
keyed partition, so a cached answer never depends on which corridor served it, and two pods can
never share an entry by accident. The corridor is what the operator attaches the pod's ceiling,
quota and write lock to.

**The storage record** is an atom, `urn:storage:pod:{pod}`: the owner's WebID (Solid: "MUST keep
track of at least one owner"), the root URL, the quota, and the operator's ceiling (which modes
ACLs may grant). It is written by the operator, never through the Solid door.

**The storage description** (Protocol: a `Link rel="http://www.w3.org/ns/solid/terms#storageDescription"`
on every response in the storage) is a view, `urn:storage-description:pod:{pod}`: the
notification subscription services, the owner (also linked from the root with
`rel="http://www.w3.org/ns/solid/terms#owner"`), and the quota. The root container carries
`Link rel="type"` to `http://www.w3.org/ns/pim/space#Storage`.

**Quotas.** Solid defines none. Each pod has a bound in bytes (content store) and in quads (store),
both from the storage record; usage is a view, `urn:quota:pod:{pod}`, over
`urn:iki:store:graph-info` and the content store's sizes, cut by every write. A write that would
pass the bound is refused before it is applied: `507 Insufficient Storage`, with a body naming the
pod, its bound and the write's size. Per-document bounds apply regardless: 16 MiB for an RDF
document, 256 MiB for bytes, 64 ACL documents per pod, 128 authorizations per ACL document, 1,024
members per group document.

---

## The resource map

Names singular, type first, every partition by a named key. `urn:document:` and the other
top-level nouns are decision 9.

| Resource | Name | Kind |
|---|---|---|
| The pods the caller may see | `urn:storage` | set |
| One pod's record: owner, root, quota, ceiling | `urn:storage:pod:{pod}` | atom, mutable, operator-written |
| One document (RDF graph or bytes; a container's own triples at a path ending in `/`) | `urn:document:pod:{pod}:path:{path}` | atom, mutable: the only Solid state |
| A container's member list | `urn:containment:pod:{pod}:path:{path}` | view over the names under the path; its golden thread of the same name is cut by member create and delete |
| A container as served | the container's document, joined with its containment | composition, cached |
| One ACL document | `urn:acl:pod:{pod}:path:{path}` | atom, mutable, written with Control, validated (`422`) |
| Which paths have an ACL | `urn:acl:pod:{pod}` | view; also the golden thread every ACL write cuts |
| What one agent is granted in a pod | `urn:grant:pod:{pod}:agent:{webid}`, `…:agent:public` | composition over the pod's ACLs and local groups, under the ceiling |
| The storage description | `urn:storage-description:pod:{pod}` | view |
| Usage against the quota | `urn:quota:pod:{pod}` | view |
| One notification channel | `urn:channel:pod:{pod}:id:{id}` | atom: subscriber, topic, type, expiry |
| The caller's channels in a pod | `urn:channel:pod:{pod}` | set |
| One trusted or denied issuer (operator configuration) | `urn:issuer:id:{digest}` | atom |
| The issuer policy | `urn:issuer` | set |

The HTTP faces are the door's, not resources: `https://{origin}/{pod}/{path}` maps to the
document or container; `{path}.acl` to the ACL document (WAC's `Link rel="acl"`); the storage
description and channels at fixed paths under the pod root.

---

## 6. Standards status, and which target

**Linked Web Storage.** The W3C Linked Web Storage Working Group is standardizing Solid's
successor. It was rechartered on 2026-12-11, to 2028-12-13. Its Protocol 1.0 is a Working Draft
(2026-12-15); the OpenID Connect, SAML and Controlled Identifier authentication suites are Working
Drafts; the OAuth profile, access requests and grants, an ODRL access profile, webhook
notifications and the index service are Editor's Drafts. The charter targets Candidate
Recommendation in Q2 2027 and Recommendation in Q2 2028.

How it differs from Solid 0.11, and what that means here:

| LWS Protocol 1.0 (WD 2026-12-15) | Consequence for this design |
|---|---|
| No LDP; containment from metadata (`up` links, an `items` list), and clients "SHOULD NOT" read containment from the URI | The containment view is already a composition; an LWS face is another representation of the same view |
| Container format: JSON-LD with the LWS profile | One more face |
| PATCH: JSON Patch (RFC 6902) required; no N3 Patch | A second patch format in the mount |
| Metadata as a linkset (RFC 9264) and a Turtle description resource | A view per document |
| Storage description as a Controlled Identifier document | A second face of the storage description |
| Authentication: token exchange (RFC 8693) to an access token presented as `Authorization: Bearer`; DPoP not mentioned | **Conflicts with the credential rule.** Not adoptable until the OAuth profile allows a holder-bound token |
| Authorization: no WAC, no ACP; a baseline of private, restricted, public | The region-keyed scopes cover the baseline; WAC stays a Solid-door feature |
| Notifications: Activity Streams envelopes, webhook delivery only so far | The level-triggered derivation (§4) is the same; webhooks are deferred here too |

**Recommendation (decision 1).** Build against Solid Protocol 0.11.0, WAC 1.0.0, Solid-OIDC 0.1.0
and Notifications 0.3.0 now: they are what the apps the item names speak, and nothing ships LWS
yet except branches (Community Solid Server has a `feat/lws` branch). Keep the resource map
format-neutral so LWS is a second door over the same resources, not a rewrite. **Move** (add the
LWS door, and stop adding Solid-only features) when LWS Protocol 1.0 reaches Candidate
Recommendation **and** its OAuth profile admits a DPoP-bound access token. Check by 2027-07-01.

**Conformance.** The Solid conformance test harness
(<https://github.com/solid-contrib/conformance-test-harness>, image
`solidproject/conformance-test-harness`, release 1.2.2) runs the manifests in
<https://github.com/solid-contrib/specification-tests> for the Protocol and WAC. The older
`solid-crud-tests` and `web-access-control-tests` are dormant (last commits 2023-09-07 and
2022-06-30). A CI job (build item B10) would:

1. Start, in Docker Compose, the host under test with a self-signed certificate, and a Community
   Solid Server used only as the identity provider and WebID host for two test users, alice and
   bob, registered with client credentials (the harness's CI option). Running it as the
   identity provider until B11 exists is the one third-party server in the job.
2. Seed alice's test container on the host under test with a root ACL that gives alice Control.
3. Run the harness pinned to `1.2.2`:
   `docker run --rm -v "$PWD/config:/app/config" -v "$PWD/reports:/reports" --env-file ci.env
   solidproject/conformance-test-harness:1.2.2 --output=/reports --target=<subject IRI>`,
   with `USERS_ALICE_WEBID`, `USERS_BOB_WEBID`, `USERS_ALICE_CLIENTID`, `USERS_ALICE_CLIENTSECRET`
   (and bob's), `SOLID_IDENTITY_PROVIDER`, `TEST_CONTAINER` and `ALLOW_SELF_SIGNED_CERTS=true` in
   `ci.env`, from CI secrets for the client credentials.
4. Report only at first (`--ignore-failures`, the report uploaded as an artifact), then gate:
   the job fails on any failure not listed in a checked-in tolerable-failures file, and each
   listed failure names its deferral below.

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
translation, Solid-OIDC verification, channels) and an `ikigai-solid` binary that, as the
notebook host does, mounts modules and adds almost nothing: ikigai-store (graphs), the content
store or ikigai-fs (bytes), ikigai-linkeddata and ikigai-jsonld (faces), ikigai-http (profiles
and issuer keys), ikigai-secret (TLS and, with B11, the issuer's signing key), ikigai-ui (an
operator's status page). ikigai-sign is not needed for v1. Creating the repository is Brian's call.

Nothing moves into ikigai-core. The only core work this design might ask for is push.md's
delivered-answer record (B9 depends on it), which is already its own proposal.

---

## Build items

Each is one pull request with its own tests, in order. Sizes are rough.

| # | Item | Bound and done-when |
|---|---|---|
| B1 | The name map: `https` URL to `urn:document:` and back | A pure function with vectors (percent-encoding, trailing `/`, the pod root, refusal of `..` and empty segments). Small. |
| B2 | Documents: `Source`, `Sink`, `Delete` over store graphs and content-store bytes, Turtle and JSON-LD faces, ETag, `If-Match` and `If-None-Match` | Round-trip tests per face; per-document size bounds enforced. Medium. |
| B3 | Containers: the containment view, the composition, intermediate containers, `POST` minting, `409` on containment writes and non-empty deletes | Tests on a nested pod; the containment thread is cut by create and delete and not by update. Medium. |
| B4 | N3 Patch (and the SPARQL Update subset if decision 7 says yes) | The Protocol's `409` and `422` cases as tests; bounds on body, `where` and document. Medium. |
| B5 | WAC translation: the prototype made real, reading Turtle with oxttl; the ACL `Sink` that refuses with `422`; the grant composition and its golden thread | The prototype's six tests moved over and passing against Turtle input; bounds on ACL count, authorizations and group size. Medium. |
| B6 | Solid-OIDC resource server: DPoP proof, token, issuer discovery and keys, WebID profile check, replay cache, issuer policy | Tests with a fixed key and clock; `Bearer` refused; each bound tested. Medium. |
| B7 | The HTTP door: `Link`, `WAC-Allow`, `Accept-Patch`, `Accept-Post`, `Accept-Put`, `Allow`, CORS, status mapping, error bodies in words | Request-in, response-out tests per header. Medium. |
| B8 | Storage record, storage description, quotas (`507`) | Tests for each bound and for the description's links. Small. |
| B9 | Notifications: StreamingHTTPChannel2023, then WebSocketChannel2023 with the Tokens limits | Level-triggered tests (a failed write sends nothing; revocation closes the channel; overflow closes the channel). Needs push.md's record. Medium. |
| B10 | The conformance CI job | Report-only first, then gated with a tolerable-failures file. Small to medium. |
| B11 | The host's own identity provider with passkeys | Discovery, PKCE, DPoP-bound tokens and refresh tokens, Client ID Documents, a passkey ceremony. Large; after decision 6. |

---

## Deferrals

| Deferred | Why | Trigger to revisit | Check by |
|---|---|---|---|
| ACP | Neither target app writes ACP; one access model is enough to pass the Protocol | An app the host should run requires ACP, or the Solid CG publishes ACP beyond 0.9.0 | 2027-06-30 |
| `acl:origin` | A capability carries no origin, and a non-browser client sets any `Origin` | An app the host should run stores origin-restricted ACLs and cannot work without them | 2027-06-30 |
| Group documents in another origin | Access would depend on a fetch from a party the pod does not control | A user asks to share with a group hosted elsewhere | 2027-06-30 |
| WebhookChannel2023, LDNChannel2023 | Outbound requests to subscriber-chosen URLs | An app the host should run subscribes only by webhook, or LWS's webhook suite reaches CR | 2027-07-01 |
| The LWS door | WD only; bearer access tokens | LWS Protocol 1.0 at CR and its OAuth profile admits a DPoP-bound token | 2027-07-01 |
| Own identity provider with passkeys (B11) | Large, and existing providers work meanwhile | A pod owner who should not need an outside identity provider, or decision 6 says now | 2027-03-31 |
| Linking several WebIDs to one person | One WebID is one principal; linking is an identity decision | A person with two WebIDs asks for one pod's access to follow both | 2027-06-30 |
| Memento for documents | ledger #5033 designs datetime negotiation separately | #5033 decided | when #5033 closes |

---

## Accessibility

What this host adds that people read is its HTTP error bodies, its refusal sentences (an ACL it
will not store, a WebID it will not sign in, a quota it will not exceed) and an operator's status
page. They follow [ACCESSIBILITY.md](../../ACCESSIBILITY.md): the first words say the kind of
failure in words, the sentence names what it is about, and no code or color stands alone. The
pages the Solid apps draw are those apps' own, not this host's.

---

## Decisions for Brian

Each has a recommendation. None is taken.

1. **Target.** Build against Solid Protocol 0.11.0, WAC 1.0.0, Solid-OIDC 0.1.0 and
   Notifications 0.3.0 now; add an LWS door when LWS Protocol 1.0 is at CR and allows a bound
   token, checked by 2027-07-01. *Recommended.*
2. **WAC only, not ACP**, for v1. *Recommended:* both target apps use WAC.
3. **What the host cannot honor is refused, never ignored:** `422` on writing an ACL that uses
   `acl:origin`, a remote group, or names another resource; a pod whose ACLs arrive with one fails
   closed. *Recommended.*
4. **The ceiling caps ACLs.** The operator's storage record says which modes ACLs may grant in a
   pod; Control stays grantable by default (solid-cockpit's sharing writes ACLs), and the owner's
   Control on the root comes from the storage record, not the ACL. *Recommended.*
5. **Issuer trust:** open (any `https` issuer the WebID profile names), with a denylist and an
   allowlist mode. *Recommended.* The alternative is allowlist by default.
6. **Passkeys:** v1 relies on existing Solid identity providers; the host's own provider with
   passkeys is B11, later. *Recommended.* Building B11 first delays every app working.
7. **SPARQL Update beside N3 Patch:** offer the restricted subset. *Recommended:* SolidOS
   prefers it and the store already applies it. Saying no keeps one patch path and SolidOS still
   works through N3 Patch.
8. **Notification channels:** StreamingHTTPChannel2023 first, then WebSocketChannel2023 with the
   single-use, hashed, short-lived URL token in the Tokens section. *Recommended.* The alternative
   is no WebSocket channel, which some apps need.
9. **Names.** `urn:document:`, `urn:containment:`, `urn:acl:`, `urn:grant:`, `urn:storage:`,
   `urn:channel:` and `urn:issuer:` as top-level nouns, type first, against a `urn:solid:` prefix
   (`urn:solid:document:pod:{pod}:path:{path}`). No recommendation: the house rule says type
   first, but `document`, `grant` and `channel` are generic enough that another module may want
   them, and `urn:grant:` sits close to the kernel's `urn:kernel:grant`.
10. **Where it lives:** one new repository, `ikigai-solid`, with the mount crate and a thin
    binary. *Recommended.* Creating it is yours.
11. **Quotas:** per pod, in bytes and in quads, refused with `507` before the write.
    *Recommended.*
12. **Conformance gate:** the harness job reports only until B7 lands, then gates on a
    checked-in tolerable-failures list whose every entry names a deferral. *Recommended.*
