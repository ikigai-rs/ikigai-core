# An application as one document, loaded live — design

**Status:** design spike, DECIDED by Brian 2026-12-09 (ledger #4776, arc 3 of the platform stories, ledger #4772). One note;
no implementation beyond `crates/ikigai-core/tests/application_document.rs`, which pins the worked
example below. It extends [`space-declarations.md`](space-declarations.md): that note makes ONE
space data; this one makes a whole application data. Names, vocabulary terms and bounds here are
proposals for review. Where this note speaks of ikigai-module, ikigai-sexpr, ikigai-script and
ikigai-ui, which live outside this repository, it states only what the ledger item says of them;
each such claim is marked **(verify)** for its owner.

## Decisions for the owner

Already decided by Brian, 2026-12-06, and designed within: **D-a** the stored form is Turtle and
an s-expression is a front end (ikigai-sexpr converts); **D-b** one format for every kind of
application, WebAssembly-component ones included; **D-c** the loader is a library in
`ikigai-module` that more than one host calls; **D-d** a document that arrives from elsewhere
lands as a DRAFT, only a person publishes it, nothing loads on arrival.

Decided by Brian, 2026-12-09: 1–12 as recommended, with 8 choosing the loader's principal; 13 as
(c); 14 and 15 as each states below. The recommendations stay as the reasoning.

1. **Embed the arrangement; do not fork it.** The document holds the existing topology Turtle
   unchanged, and the loader hands the subgraph reachable from `app:arrangement` to
   `Topology::from_turtle` as it is. `from_turtle` stays as strict as it is; core needs no change.
   *Recommend yes.* The alternative (a second file per application) loses "one document".
2. **No blank nodes; every node an IRI.** The topology renderer already skolemizes. With no blank
   nodes, the canonical form is a sort of lines, not RDFC graph canonicalization (whose
   worst cases are a cost to bound). *Recommend yes.*
3. **Identity is a `ContentId` (blake3, `b3:…`) over the canonical N-Triples of the document minus
   its signature and its status.** Same hash the content store and cache already use.
   *Recommend yes.*
4. **A signature covers the version digest, the application name and a domain string, and is
   detached.** It proves who wrote it. It never publishes, never grants, never skips draft.
   *Recommend yes; Ed25519.* Which key store holds trust roots is the host's, not the document's.
5. **Status is host state, not document content.** A document that states its own status is refused.
   *Recommend yes.*
6. **Needs are derived, then checked against stated.** The loader derives what the arrangement and
   the programs imply (every `ik:endpointName`, every program language, every seal) and unions it
   with explicit `app:Need`s. A document may omit a need it implies; it cannot hide one.
   *Recommend yes.*
7. **Declared authority absent means NONE, not inherited.** An application that declares no
   `app:authority` runs with nothing; a host that wants "the loader's" says so by a document that
   declares it. Clamping is silent for what is merely *declared* and a refusal for what is *needed*.
   *Recommend yes.*
8. **Whose principal do an application's programs run as?** `Capability::clamp` keeps the
   ceiling's principal ([`principal-capability.md`](principal-capability.md), ledger #879). Recommend the
   effective capability carries the LOADER's principal, so what a published application does is
   attributed to the person who published it. Needs an owner choice: the alternative is a
   principal of its own, `urn:app:application:id:{name}`, which needs a minting rule.
   **Decided: the loader's principal is carried.**
9. **The s-expression subset is deliberately tiny** (§7): no booleans, floats, vectors, quote forms
   or keywords. IRIs and text are strings. *Recommend yes;* widening later is additive.
10. **A live edit is a new draft, then a publish; the swap is atomic and the previous version
    stays running if the new one is refused.** *Recommend yes.*
11. **Vocabulary home.** `app:` = `<https://ikigai-rs.dev/ns/app#>`, a separate vocabulary from
    `ik:`, so core's vocabulary does not grow for hosts that never load an application. *Recommend
    yes;* it needs vocabulary review (`ikigai-vocab`) before anything ships. Its Turtle would live
    in this repository at `crates/ikigai-vocab/src/app.ttl`, beside `vocabulary.ttl` (path
    proposed); like `/ns` and `/ns/log`, `/ns/app` is published by hand, so deploying it is the
    owner's manual step, and it gets a row in the drift scan that compares each deployed
    vocabulary with the repository's.
12. **Draft eviction.** `MAX_VERSIONS_PER_APPLICATION` (§9) evicts rather than refuses, the one
    bound that does. *Recommend evict:* refusing would let anyone who can send a draft lock an
    application out of new arrivals, including its own author's fix. Only an unpublished,
    never-loaded draft is evicted, oldest arrival first; a published or loaded version never is.
    Each eviction is recorded on the application's status resource (who sent the evicted draft,
    when, and that the bound evicted it), and the arrival that caused it is answered with the
    eviction named, so both the sender and the application's publishers are told.
13. **What makes a publish a person's act.** This design does NOT yet establish it. §5 gates
    publish on a scope, and a program can hold a scope. Options: (a) a publish must arrive
    through a door that proves a holder-bound credential for a person (a principal of kind
    person, the credential bound to the presenting holder), and any other caller is refused;
    (b) the kernel never issues `urn:cap:application:publish` or `…:retire` into an application's
    effective authority, so no program can hold it whatever it declares; (c) both. *Recommend
    (c):* (b) alone stops an application's programs but not some other program a person
    delegated to; (a) alone depends on every door checking. Whichever is chosen, §5's rule below
    holds. **Decided: (c).**
14. **Are the per-version resources partitions or types?** **Decided: types, in an `app`
    namespace**, the shape of `urn:iki:ledger:item` beside `urn:iki:ledger:comment`. A partition
    of a set answers members of that set; a version's parts, needs, authority and status are not
    applications, and written as partitions of the application set they read as keys (`need`,
    `part`) partitioning applications, with nothing to tell a type from a key or stop a later key
    from colliding. So each is its own type after the namespace: `urn:app:application`,
    `urn:app:version`, `urn:app:part`, `urn:app:need`, `urn:app:authority`, `urn:app:status`
    (§8). The namespace matches the vocabulary prefix `app:` (decision 11).
15. **Should node IRIs name their keys?** **Decided: yes.** A request, program or screen is
    keyed by its name (`…:request:name:new-game`, `…:program:name:winner`,
    `…:screen:name:board`). A need is keyed by what it needs (`…:need:kind:{kind}:name:{name}`,
    the name last so it may itself be an IRI), never by position: `need:1` renames every need when
    two are reordered, which breaks diffing two versions and the stable IRIs decision 2 relies on.
    Where a need has no natural key, a content digest of the need (`…:need:digest:{digest}`).

## 1. What the document is

One Turtle graph, one root node `<urn:app:application:id:{name}> a app:Application`. It states:

| part | node kind | what it says |
|---|---|---|
| arrangement | `app:arrangement` → a topology root | the spaces, in `ik:` exactly as `urn:kernel:topology` renders them |
| requests | `app:Request` | a NAMED request: a name, a verb (`source`, `sink`, `exists`, `delete`, `meta`), a target IRI, optional arguments |
| programs | `app:Program` | a script resource: a language, the source text, its `b3:` content id, the door it answers (`app:answers`) |
| screens | `app:Screen` | an ikigai-ui screen: the screen's s-expression text and its content id **(verify)** |
| lenses | `app:Lens` | a lens: a name, the representation type it reads and the one it gives, and the program or door that does it |
| needs | `app:Need` | what the host must already hold (§2) |
| authority | `app:authority` | `urn:cap:` scopes the application asks for (§3) |

Any file with an `app:Application` root is an application document, whether or not it holds a
program: it takes this note's path, lands as a draft (§5), and its one identity is its `b3:`
version (§4) (decision 24, option (a), of ikigai-runtime's `docs/design/trust-set.md`).

The document **declares and arranges; it never creates an evaluator or a module.** An application
whose parts are WebAssembly components (D-b) is the same document: a `app:Program` whose
`app:language` is `urn:ikigai:lang:wasm-component`, whose source is a content id of a component
the host's module store already holds (or bytes carried in the document as base64, bounded as
text), and whose need list names the host's wasm evaluator. The host is a different host; the
format is the same.

## 2. What it may declare, and what it needs

A document may declare exactly what `space-declarations.md` allows for spaces, plus requests,
programs, screens and lenses. It may not declare an endpoint, an evaluator, a module, a seal
the host owns, a status, a signature that vouches for itself, or anything it does not name in the
vocabulary: unknown terms are REFUSED, never skipped (the rule of `space-declarations.md`).

It states what it needs as `app:Need` nodes, each with a kind and a name:

| `app:needKind` | `app:needName` | met when the host… |
|---|---|---|
| `endpoint` | an endpoint name | has registered it (`Registry::get`) |
| `evaluator` | a language IRI | holds an evaluator for it |
| `module` | a module name, with `app:needVersion` range | has loaded it, in range **(verify against ikigai-module)** |
| `capability` | a `urn:cap:` scope | has it inside the effective authority (§3) |
| `seal` | a prefix | has not sealed it to someone else (`Kernel::check_sealing`) |
| `vocabulary` | an `ik:` version | runs a core at least that new |

Derived needs (decision 6) are added by the loader: each door's `ik:endpointName`, each program's
`app:language` as an `evaluator`, each `ik:seals`.

**A load that cannot be met refuses, and names every missing piece, not the first.** The loader
checks all needs before building anything, collects every unmet one, and returns one refusal:

```text
cannot load application tic-tac-toe: 3 needs unmet
  endpoint ttt-board: no endpoint of that name is registered
  evaluator urn:ikigai:lang:scheme: the host holds no evaluator for it
  capability urn:cap:store:write: not inside the effective authority
```

Nothing is built, bound or cached by a refused load. The same check runs when a draft is
*inspected* (read-only: "would this load here?"), so a person sees the list before they publish.

## 3. Authority: the meet

```
effective  =  declared  ∧  loader  ∧  host ceiling        (∧ = Capability::clamp, narrowing only)
```

`declared` is the document's `app:authority` scopes, as a capability; `loader` is what the
capability presented to the loader holds at load time; the ceiling is the host's. Result: never
above its loader. It is the same shape as the rule scripts already follow: a script runs with
the meet of what the script declares, what its PUBLISHER held when it was published, and the
host's ceiling, never above its publisher. Here the loader stands where the publisher stands. Deny scopes (`urn:cap:fs:read:-/root/secret`) survive the
meet, as `clamp` already keeps them. Programs, screens and lenses run under `effective`, or
narrower where their own node declares less (`app:authority` on a part, again a meet).

- A *declared* scope outside the meet is silently dropped from `effective` and listed in the
  version's authority resource (§6), so nothing is hidden.
- A *needed* capability (an `app:Need` of kind `capability`) outside the meet REFUSES the load,
  listed with every other unmet need.
- The meet is taken at LOAD. It does not widen when the loader later holds more; a re-load does.
  It does narrow with the host ceiling at each request, because the ceiling is checked per request
  already.
- Publishing does not raise authority. A document signed by anyone, published by anyone, still
  loads with at most what the person who loads it holds.

## 4. Identity, versions, signing

- **Application id:** `urn:app:application:id:{name}`; the name is the document's `app:name`, one
  segment, no `:` (same grammar as other keys).
- **Version:** the `ContentId` (decision 3) of the canonical form: every triple as N-Triples with
  full IRIs, minus any triple whose predicate is `app:signature` or `app:status`, sorted bytewise,
  one per line, LF, UTF-8, a final LF. No blank nodes means no relabeling. Two documents that
  state the same things in any order or style have one version.
- **A part's identity:** a program's `b3:` id is the content id of its source bytes, the id
  ikigai-script gives its versions **(verify)**. The document states it, and the loader refuses a
  document whose stated id is not the hash of the text it carries (`ProgramDigestMismatch`).
  Because the digest is in the canonical form, editing a program text changes the application's
  version; the same text in two applications is one script version.
- **What is signed:** the bytes `"ikigai-application-v1\n" ‖ name ‖ "\n" ‖ version-digest`. Not the
  Turtle text (formatting would break the signature), not the status, not the arrival. The
  signature node (`app:Signature`: signer key id, algorithm `ed25519`, value) is detached: it is
  in the stored document for transport but outside its canonical form, so signing does not change
  the version. Its signer key id is the signer id of the host's trust set (ikigai-runtime's
  `docs/design/trust-set.md`), so `UnknownSigner` (§11) means the signer is not trusted for
  `application` and this source. Its `value` is the padded standard base64 (RFC 4648) of the
  64-byte Ed25519 signature, and its `algorithm` value `ed25519` is the one the trust check maps
  to ikigai-sign's `Ed25519`.
- **What a signature means:** the signer vouches for this exact content. It is never authority:
  a verified signature changes nothing about draft, publish or §3.

## 5. Draft, publish, load

Status is the host's record (decision 5): `draft` → `published` → `loaded`, and `retired`. 

- Arrival (a file, a peer, a paste, the debugger) always creates a `draft` of that version. Nothing
  parses beyond what inspection needs; nothing runs, binds or is cached.
- Only a person publishes (D-d): a sink on the status resource with a capability the loader holds
  (`urn:cap:application:publish`, name proposed), recording who and when. A peer or a signature
  cannot. A capability alone does not make the act a person's, since a program can hold one; what
  does is open decision 13, which this design does not yet settle.
- An application's programs can never publish or retire an application, their own included. The
  rule that enforces it: `urn:cap:application:publish` and `urn:cap:application:retire` are never
  inside any application's `effective` authority. The loader strips them from `declared` before
  the meet (§3), so a document that NEEDS either is refused as unmet (§2), and no program, screen
  or lens running under an application holds them, whatever the loader holds.
- `loaded` is the state of one version per application per host: the one the space is built from.

## 6. A live edit

An edit starts from a loaded version, produces a NEW draft (decision 10), and publishing it swaps.
The loader diffs the two versions by part and rebuilds only what changed:

| changed | rebuilt | cut |
|---|---|---|
| arrangement | `build(&topology, &registry)`, then one atomic swap of the root, as `DynamicSpace` rebuilds one space from its declaration (`dynamic.rs`) | the answers of every name whose resolution differs: a door, alias, mount or level added, removed or changed, plus their dependents (`urn:kernel:cut`'s thread cut) |
| a program | a new script version; the door that `app:answers` it is rebound | the program's resource and its dependents; the cache is keyed by content id, so an unchanged program is not cut |
| a request | the name table | nothing cached; named requests are not answers |
| a screen | recompiled | the screen's resource and its dependents |
| a lens | rebound | answers produced through it |
| needs, authority | re-checked, meet recomputed | if `effective` narrowed: answers cached under the wider capability are not reused for the narrower one (cache is capability-keyed already) |

If the new version's needs are unmet, its build fails, or a bound (§9) is exceeded, the swap does
not happen: the previous version keeps serving and the refusal is the answer of the publish.
Cut reuse across arrangement changes is the subject of
[`leaf-cache-across-arrangements.md`](leaf-cache-across-arrangements.md); this note only asks for
the diff to be handed to it.

## 7. The s-expression subset

The front end (ikigai-sexpr converts it to this Turtle; D-a) must read as the same data under a
Scheme (R7RS) reader and a Clojure reader. The intersection:

| allowed | notes |
|---|---|
| lists `( … )` | Clojure reads a list, Scheme a list |
| symbols `[a-z][a-z0-9-]*` | lowercase, kebab; no `.`, `/`, `:`, `#`, `|`, no leading digit or sign |
| strings `"…"` | only the escapes `\\`, `\"`, `\n`, `\t`; no `\x…;`, `\u…` |
| integers `0` or `-?[1-9][0-9]*` | no floats, ratios, hex, `N` suffix |
| comments `; …` to end of line | both |
| whitespace: space, tab, LF | NOT the comma (whitespace in Clojure, a symbol character in Scheme) |

Not allowed, because the two disagree: booleans (`#t` vs `true`), `nil`, keywords (`:a`), `[ ]`
vectors, `{ }` maps, `#(`, `'`, `` ` ``, `,`, `@`, `^`, `#_`, `#|…|#`, `.` pairs, `|sym|`. IRIs,
prefixed names and text are STRINGS. Shape: `(application "tic-tac-toe" (needs …) (space …))`,
head symbol, then positional data; the mapping to the Turtle terms is ikigai-sexpr's.
The conformance corpus is one file of accepted documents and one of rejected, read by both readers.

## 8. Resources

Singular, type first, every partition by a named key (names proposed; the house rule from
`events-and-resources.md`):

| resource | what | verbs |
|---|---|---|
| `urn:app:application` | the set: names, each with its loaded and newest versions | source |
| `urn:app:application:id:{name}` | one application | source (the loaded version's document), delete (retire all) |
| `urn:app:version:application:{name}` | the versions of one application | source |
| `urn:app:version:digest:{digest}` | one version's document, as Turtle (s-expression by negotiation) | source; sink creates a DRAFT of the posted document |
| `urn:app:part:kind:{kind}:version:digest:{digest}` | a version's parts of one kind (`space`, `request`, `program`, `screen`, `lens`) | source |
| `urn:app:need:version:digest:{digest}` | needs, stated and derived, each marked met or unmet on this host | source |
| `urn:app:authority:version:digest:{digest}` | declared, loader's, ceiling and the effective meet | source |
| `urn:app:status:application:{name}` | draft/published/loaded/retired per version, who and when | source; sink publishes or retires |

Versions are immutable, so their answers are cacheable forever; status and the set are not.

## 9. Bounds

The arrangement keeps `MAX_DECLARATION_DEPTH` (48), `MAX_DECLARATION_NODES` (65,536) and
`MAX_DECLARATION_TEXT` (16 MiB), applied to the subgraph the loader hands to `from_turtle`.
Added (proposed, each a public constant). Every one but the last is a refusal whole, never a
truncation; the last evicts, for the reason in decision 12:

| bound | limit | why |
|---|---|---|
| `MAX_APPLICATION_BYTES` | 32 MiB | the document before parsing, so no parser sees an unbounded stream |
| `MAX_APPLICATION_PARTS` | 4,096 | requests, programs, screens, lenses together |
| `MAX_APPLICATION_NEEDS` | 1,024 | stated plus derived: a check per need |
| `MAX_PROGRAM_BYTES` | 1 MiB | one program's source; a component is a content id, not carried bytes, above it |
| `MAX_SEXPR_DEPTH` | 64 | the s-expression front end recurses; a stack overflow aborts the process |
| `MAX_VERSIONS_PER_APPLICATION` | 256 drafts | arrivals must not fill the store. EVICTS, not refuses (decision 12): the oldest unpublished, never-loaded draft goes first, the eviction is recorded on the status resource and named in the answer to the arrival; a published or loaded version is never evicted |

## 10. Worked example: tic-tac-toe

Its arrangement (two doors and one alias, the real `to_turtle` rendering of the space the test
builds), one rule as a stored program (`winner`), its screen, and its needs. The program's `b3:`
id is the real hash of the text. The test reads this block from this file.

```turtle application
@prefix app: <https://ikigai-rs.dev/ns/app#> .
@prefix ik:  <https://ikigai-rs.dev/ns#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .

<urn:app:application:id:tic-tac-toe> a app:Application ;
    app:name "tic-tac-toe" ;
    app:format 1 ;
    app:arrangement <urn:ikigai:space:_:1> ;
    app:needs <urn:app:application:id:tic-tac-toe:need:kind:evaluator:name:urn:ikigai:lang:scheme> , <urn:app:application:id:tic-tac-toe:need:kind:capability:name:urn:cap:store:write> ;
    app:authority "urn:cap:store:read" , "urn:cap:store:write" ;
    app:requests <urn:app:application:id:tic-tac-toe:request:name:new-game> ;
    app:programs <urn:app:application:id:tic-tac-toe:program:name:winner> ;
    app:screens <urn:app:application:id:tic-tac-toe:screen:name:board> .

<urn:app:application:id:tic-tac-toe:need:kind:evaluator:name:urn:ikigai:lang:scheme> a app:Need ;
    app:needKind "evaluator" ;
    app:needName "urn:ikigai:lang:scheme" .

<urn:app:application:id:tic-tac-toe:need:kind:capability:name:urn:cap:store:write> a app:Need ;
    app:needKind "capability" ;
    app:needName "urn:cap:store:write" .

<urn:app:application:id:tic-tac-toe:request:name:new-game> a app:Request ;
    app:requestName "new-game" ;
    app:verb "sink" ;
    app:target "urn:ttt:board" .

<urn:app:application:id:tic-tac-toe:program:name:winner> a app:Program ;
    app:language "urn:ikigai:lang:scheme" ;
    app:answers "urn:ttt:winner" ;
    app:contentId "b3:15ec7e82111fa620f8ac4f8e576fc6f959c0aa129b96b3cdd62eb4fd0a22fd4a" ;
    app:source """(define (winner cells)
  (let ((a (car cells)) (b (cadr cells)) (c (caddr cells)))
    (if (and (not (equal? a "")) (equal? a b) (equal? b c)) a "")))""" .

<urn:app:application:id:tic-tac-toe:screen:name:board> a app:Screen ;
    app:screenName "board" ;
    app:source """(screen "board" (grid 3 3 (cell "urn:ttt:cell:{x}:{y}")) (text "urn:ttt:winner"))""" .

<urn:ikigai:space:_:1> a ik:Alias ;
    ik:maxHops 8 ;
    ik:rewrites <urn:ikigai:space:_:1:rule:1> ;
    ik:space <urn:ikigai:space:_:2> .

<urn:ikigai:space:_:1:rule:1> a ik:RewriteRule ;
    ik:ruleKind "exact" ;
    ik:logical "urn:ttt:row:0" ;
    ik:canonical "urn:ttt:cells:0.0,1.0,2.0" .

<urn:ikigai:space:_:2> a ik:EndpointSpace ;
    ik:pattern "urn:ttt:board" ;
    ik:pattern "urn:ttt:move:{x}:{y}" ;
    ik:doors <urn:ikigai:space:_:2:doors:1> .
<urn:ikigai:space:_:2:doors:1> rdf:first <urn:ikigai:space:_:2:door:1> ;
    rdf:rest <urn:ikigai:space:_:2:doors:2> .
<urn:ikigai:space:_:2:doors:2> rdf:first <urn:ikigai:space:_:2:door:2> ;
    rdf:rest rdf:nil .

<urn:ikigai:space:_:2:door:1> a ik:Door ;
    ik:pattern "urn:ttt:board" ;
    ik:matchKind "exact" ;
    ik:endpointName "ttt-board" .

<urn:ikigai:space:_:2:door:2> a ik:Door ;
    ik:pattern "urn:ttt:move:{x}:{y}" ;
    ik:matchKind "template" ;
    ik:endpointName "ttt-move" .
```

On a host holding `ttt-board`, `ttt-move` and a Scheme evaluator, and a loader with
`urn:cap:store:read` and `urn:cap:store:write`: derived needs are the two endpoints and the Scheme
evaluator (already stated); `effective` is both scopes; it loads as a draft's inspection says it
will. On a host without `ttt-board`, without Scheme, and a loader holding only `read`, the refusal
is §2's three lines. (The `winner` program answers `urn:ttt:winner`, a door the small arrangement does not
declare; a real application would, and the pinned example keeps the arrangement small.)

## 11. Refusals

All name the node or part, as `DeclarationError` does:

| refused | when |
|---|---|
| `Unmet { needs }` | any need not met; lists every one (§2) |
| `UnknownTerm { node }` | a predicate or class outside the vocabulary; nothing skipped |
| `BlankNode` | a blank node anywhere (decision 2) |
| `StatusClaimed` | the document states a status |
| `ProgramDigestMismatch { program }` | stated `b3:` id is not the hash of the carried text |
| `BadSignature` / `UnknownSigner` | verification fails, or the signer id is not trusted for `application` and this source (§4). NOT a refusal to hold a draft: an unsigned or unverifiable document is still a draft, flagged. Both reach the sender as one value, "a draft, not vouched for by a signer this host trusts"; they stay distinct only in the log and in the flag detail that needs `urn:cap:trust:read` |
| `Arrangement(DeclarationError)` | the embedded topology is refused by `from_turtle` or `build`, with its own message |
| `TooLarge { bound, limit, node }` | §9 |
| `NotPublished` | a request to load a draft |
| `Conflict` | a second `loaded` version for one application on one host, or one name two apps claim as a door the other holds |

## 12. Tests to write

1. **Pinned example** (here, now): the §10 block is valid Turtle; its arrangement subgraph reads
   by `from_turtle` and builds against a registry; the derived endpoint needs equal the
   registry's names; the program's id is the blake3 of its text.
2. **Round trip:** document → Turtle → document is a fixpoint; s-expression → Turtle → s-expression
   likewise (ikigai-sexpr).
3. **Identity:** reorder triples, change whitespace: same version. Change one program byte: new
   version. Add a signature: same version.
4. **Unmet needs:** a host missing three things refuses naming all three, and builds nothing.
5. **Authority:** a meet over declared, loader, ceiling; a declared scope above the loader is
   dropped and reported; a needed one refuses; a deny scope survives.
6. **Draft:** arrival from every door lands a draft and runs nothing; load of a draft is
   `NotPublished`; a valid signature does not publish.
7. **Live edit:** change one door: only its names cut; change one program byte: only that
   resource and its dependents cut; a refused new version leaves the old serving.
8. **Bounds:** each §9 bound at the limit builds, one over is `TooLarge`. The depth case runs in
   a CHILD PROCESS on a 2 MiB thread, which is what a door's worker has: a stack overflow aborts
   the process and cannot be caught in a test, so the parent asserts the child exited cleanly
   (the pattern in ikigai-jsonld's `tests/json_depth.rs` and ikigai-sexpr's `tests/depth.rs`).
   The 257th draft evicts the oldest unpublished one and never a published or loaded one.
9. **Readers:** the accepted corpus reads identically under a Scheme and a Clojure reader; the
   rejected corpus is refused by ikigai-sexpr.
10. **WebAssembly:** the same document with a component program loads on a wasm host unchanged.

## 13. Upgrade notes for hosts that use arrangement files today

- An arrangement file (`--arrangement`) is unchanged and still read by `Topology::from_turtle`.
  Nothing about it needs editing.
- It becomes a document by wrapping: one `app:Application` node whose `app:arrangement` is the old
  file's root, the file's triples appended. A host can adopt documents one application at a time.
- A host that already registers endpoints loses nothing: its registry is what needs are checked
  against. A host that registered nothing for a name its file uses already refuses, today.
- The loader is an addition in `ikigai-module`; hosts opt in by calling it. A host that never does
  keeps loading arrangement files directly.
- `DynamicSpace` stays the mechanism for one space; the loader uses it per application.

## 14. Recommendation

Accept decisions 1–12 as recommended, in this order: land the vocabulary (`app:`) and the document
reader in `ikigai-module` with needs, authority and the draft/publish status, since they carry
every refusal; then identity and signing; then the live edit, which depends on
[`leaf-cache-across-arrangements.md`](leaf-cache-across-arrangements.md) for how little it can cut.
The s-expression front end can come last: the stored form does not wait for it. Every decision
is now taken (2026-12-09): 8 carries the loader's principal, 4 stands as recommended, 13 is (c), and
the names follow 14 and 15.
