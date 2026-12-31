# Refusing arguments an action does not declare

Status: design spike (ledger #5188). Decisions 1-4 and 6-8 accepted by the owner on
2026-12-27; decision 5 is out of scope. Step 1 is built (ledger #5328), and step 2 is built
(ledger #5329, see section 4). This note changes no code. Every claim about today's behavior cites ikigai-core at
[`2c6cf19`](https://github.com/ikigai-rs/ikigai-core/tree/2c6cf194f4683af84ddb4b129d4151e7cfd34091)
(relative links below) or another repository's `main` at the commit given in
[Sources](#sources). Types and methods marked *proposed* are sketches to decide on.

## Recommendation, in one paragraph

Refuse undeclared arguments in the kernel. The check runs on the issue path, after the capability
floor and before the endpoint is entered. It uses the same per-endpoint floor memo that already
holds each verb's declared inputs, so it never calls `describe()` per request. A name is
accepted when one of these holds:

- the action declares it;
- the action's argument set is open;
- core owns it: `as` on every verb, and a blank `content` on `Sink` and `Delete`;
- a transport the host registered on the kernel owns it, once, for every endpoint.

Anything else is `InvalidArgument`, and the refusal names every undeclared argument. The rule
covers only verbs with a declared action whose set is closed or an envelope. An endpoint that
declares no action, an undeclared verb, `Meta` and an open set are not checked. A request to a
mounted remote endpoint is checked by the peer, against its live contract, and not by the local
kernel against its copy. The mount drops its own host's transport names that the peer does not
declare, because the peer does not register them.

Roll it out in three steps:

1. **Opt-in.** An action states `refuses_undeclared` in its contract, so a client can see that
   a guard it sends is honored or refused, never dropped.
2. **Warn.** A kernel switch adds an `undeclared` trace note to every request that the default
   rule would refuse, so hosts and modules can find their callers through the tracer they already
   have.
3. **Default.** One minor release later, every closed action refuses. The kernel states this
   outside the contract digest, so no contract IRI changes.

The check is a few dozen string comparisons per request, with no allocation when it passes.
Its inputs are memoized, and a refusal is never cached.

## The claim, reproduced

**The claim is that an endpoint ignores an argument it does not declare. It holds.**
Reproduction: a throwaway test, run against `2c6cf19` and not committed (this note changes no
code). It binds a `Sink` that declares `content` and an optional `if_digest`. It then sends
`content` and the typo `if_digst`:

```rust
let request = Request::new(Verb::Sink, Iri::parse("urn:item").unwrap())
    .with_arg("content", ArgRef::Inline(b"new".to_vec()))
    .with_arg("if_digst", ArgRef::Inline(b"sha256:00".to_vec()));
// core's own checker knows the name is not in the contract …
let violations = spec.check(&ProposedArgs::from_request(&request));
assert_eq!(violations[0].kind, ViolationKind::Unknown);
// … and the kernel runs the write anyway, handing the endpoint the typo.
let answer = block_on(kernel.issue(request, &Capability::root())).unwrap();
assert_eq!(answer.bytes, b"written");
```

`cargo test` passed. The checker printed ``unknown argument `if_digst` — not in this action's
contract``. The endpoint ran once and saw `["content", "if_digst"]`. The guard it meant to
send was absent, so the write was unguarded.

Why, in the code:

- **The kernel checks before invocation, but not argument names.** Between resolution and
  dispatch the issue path runs these steps:
  1. the limiter;
  2. the floor-memo read (`FloorMemo::admit`, [`kernel.rs:7137`](../../crates/ikigai-core/src/kernel.rs#L7137));
  3. the existence-sensitive concealment;
  4. the declared-defaults prefill ([`kernel.rs:7203`](../../crates/ikigai-core/src/kernel.rs#L7203));
  5. the refusal of a malformed declaration ([`kernel.rs:7240`](../../crates/ikigai-core/src/kernel.rs#L7240));
  6. the capability floor's `Denied` ([`kernel.rs:7246`](../../crates/ikigai-core/src/kernel.rs#L7246)).

  None of them compares `request.args` with the declared inputs.
- **The contract already says what "closed" means.** `Arguments::Closed` is the default and is
  documented as "an undeclared name is a violation" ([`describe.rs:396`](../../crates/ikigai-core/src/describe.rs#L396)).
  `Open(summary)` admits any other name; `Envelope(carrier)` packs fields into the carrier.
- **In core, the rule is only reported.** `ActionSpec::check` is the single checker, and
  `urn:kernel:validate` renders it. Its `Unknown` rule exempts an open set and nothing else
  ([`check.rs:509`](../../crates/ikigai-core/src/check.rs#L509)). Outside core, MCP refuses on
  it before it issues (section 2). Nothing on the kernel's issue path calls it.
- **The kernel deliberately passes an undeclared argument through.** A reference passed as an
  argument that a closed contract does not declare is "handed over as it is, for the endpoint to
  read" ([`arg.rs:24`](../../crates/ikigai-core/src/arg.rs#L24)). The floor keeps
  `all_inputs` and `open_arguments` per verb for exactly that decision
  ([`kernel.rs:1306`](../../crates/ikigai-core/src/kernel.rs#L1306)-1315, used by
  `Floor::references`, [`kernel.rs:1754`](../../crates/ikigai-core/src/kernel.rs#L1754)).
- **One kernel resource already refuses undeclared names, by hand.** The listener keeps its own
  allow-list per verb and refuses anything else with ``InvalidArgument `x` is not accepted by …``
  ([`listener.rs:441`](../../crates/ikigai-core/src/listener.rs#L441)-462). It is the precedent
  for the refusal's shape, and a second copy of the rule that this design retires.

## 1. Where the check runs, and what it refuses with

**Placement.** The check goes in the issue path, at the point where the malformed-declaration
refusal and the floor's `Denied` are returned today
([`kernel.rs:7240`](../../crates/ikigai-core/src/kernel.rs#L7240)-7254). It comes after `Denied`:
a caller the floor refuses learns nothing it could not learn from `Meta`, and the order keeps
"no authority" as the first answer an unauthorized caller gets. Everything before it stays as
it is. That includes the limiter and the concealment, which must answer as a miss whatever the
arguments are ([`kernel.rs:7097`](../../crates/ikigai-core/src/kernel.rs#L7097),
[`kernel.rs:7156`](../../crates/ikigai-core/src/kernel.rs#L7156)). Placing it there gives:

- **The endpoint is never entered.** No partial write, no sub-request, and no `invoke` that the
  rule's own refusal must undo.
- **The prefill does not change the answer.** The check runs after the declared-defaults prefill
  ([`kernel.rs:7203`](../../crates/ikigai-core/src/kernel.rs#L7203)). The prefill adds only
  declared names, so every name it could refuse is one the caller sent.
- **It covers every route into an endpoint.** A top-level request, a sub-request
  (`Invocation::issue`), a scheduled branch and a forwarded view request all go through the same
  issue path. Each hop is checked against its own target's contract (see section 3).

**What it reads.** The normalized per-verb view, `Description::action_specs()`
([`describe.rs:2175`](../../crates/ikigai-core/src/describe.rs#L2175)). It is read once per bound
endpoint, by `Floor::of` ([`kernel.rs:1522`](../../crates/ikigai-core/src/kernel.rs#L1522)), and
memoized ([`kernel.rs:2085`](../../crates/ikigai-core/src/kernel.rs#L2085)). The floor already
keeps each declared verb's names (`all_inputs`) and whether its set is open (`open_arguments`). The
proposed addition is one more per-verb row: the accepted names, as a sorted `Arc<[String]>`,
and whether the verb is enforced. For an undeclared `Exists`, the row follows the floor's
table and uses `Source`'s row, the same rule `Floor::references` applies
([`kernel.rs:1754`](../../crates/ikigai-core/src/kernel.rs#L1754)).

**Which verbs are checked.**

| Request | Checked against |
|---|---|
| a declared verb whose set is `Closed` | its inputs (every source, bindings included, exactly as `check` counts them) |
| a declared verb whose set is `Envelope(carrier)` | the carrier and the fields, as `check` does today: fields as arguments are legal, and giving both is already a separate violation |
| a declared verb whose set is `Open(_)` | nothing (the contract says any name is meaningful) |
| `Exists`, undeclared, with `Source` declared | `Source`'s row |
| any other undeclared verb, or an endpoint with no action at all | nothing: there is no contract to hold it to (the default `describe()` declares no verb, [`endpoint.rs:3284`](../../crates/ikigai-core/src/endpoint.rs#L3284)) |
| `Meta` | nothing: the kernel answers it and never enters the endpoint; it reads `as` itself ([`kernel.rs:10378`](../../crates/ikigai-core/src/kernel.rs#L10378)) |

**The refusal.** `Error::InvalidArgument { name, detail }`
([`error.rs:121`](../../crates/ikigai-core/src/error.rs#L121)), the variant the listener and
named requests already use for "not yours to give". `name` is the first undeclared argument in
the request's order (`Request::args` is a `BTreeMap`, so that is name order,
[`request.rs:33`](../../crates/ikigai-core/src/request.rs#L33)). The detail names all of them,
says what the action takes, and gives the next step. It is one sentence in plain words, per
[ACCESSIBILITY.md](../../ACCESSIBILITY.md):

> ``Sink on urn:iki:ledger:default:item:12 does not take `if_digst` or `priorty`, so nothing
> was run. It takes `content`, `if_digest`, `priority`; check the spelling, or describe the
> resource to see what it accepts.``

The list of accepted names is capped at, say, 12 names followed by "and N more", so a large
contract does not produce a paragraph. A caller that wants a structured list uses
`urn:kernel:validate`. It already reports one `sh:ValidationResult` per unknown name
(`ViolationKind::Unknown`, [`check.rs:182`](../../crates/ikigai-core/src/check.rs#L182)).

**One rule, one implementation.** Proposed: factor the `Unknown` loop out of `ActionSpec::check`
into `ActionSpec::undeclared<'a>(&self, names, accepted: &AcceptedNames) -> Vec<&'a str>`. `check`
calls it with an empty `accepted`, which is today's behavior. The kernel and
`urn:kernel:validate` call it with the kernel's registry, so the pre-flight and the dispatch
never disagree. `check.rs` already exists to stop the rule from being written several times
([`check.rs:1`](../../crates/ikigai-core/src/check.rs#L1)-13). The listener's hand-written
allow-list ([`listener.rs:441`](../../crates/ikigai-core/src/listener.rs#L441)) is then deleted
in favor of its declared contract, and the kernel operations get the same check from
`kernel_ops::description` on their own paths, where that description already feeds the
defaults prefill: [`kernel.rs:6081`](../../crates/ikigai-core/src/kernel.rs#L6081) for the
operations and [`kernel.rs:6252`](../../crates/ikigai-core/src/kernel.rs#L6252) for the
listener.

**Out of scope.** Missing required inputs, `one_of` and datatype plausibility stay as they are.
Today an endpoint reports a missing input itself (`MissingArgument`), and declared defaults are
filled by the kernel. Enforcing the rest of `check` at dispatch is a separate decision, with a
larger blast radius.

## 2. Names a transport adds that no endpoint declares

Every door adds names of its own. A naive rule would refuse every web write. The survey (each
line cites its source):

| Name | Added by | When | Source |
|---|---|---|---|
| `as` | web door (cli) | any verb, when negotiation chose a face | [cli web `lib.rs:3600`][web-faces] |
| `as` | engine | reserved on every target ("the universal content-negotiation selector") | [ikigai-engine `engine.rs:3370`][engine-as] |
| `as` | Python, TypeScript and Clojure clients, ikigai-ui | `meta`/`children()` (`as=text/uri-list` on a Source), screens and lenses | [python `client.py:268`][py-as], [ui `view.rs:336`][ui-as] |
| `content` (may be empty) | engine | every top-level `sink`/`delete`, every pipeline `sink` stage | [engine `engine.rs:2163`][engine-content]-2202, [`:2472`][engine-content-pipe] |
| `content` | web door (cli) | every Sink: the body | [cli web `lib.rs:1945`][web-content]-1951 |
| `content` | cli HTTP front | every Sink, empty when there is no body | [cli `front.rs:277`][front-content] |
| `content-type` | web door (cli) | Sink, when the header is present | [cli web `lib.rs:1952`][web-content]-1954 |
| `received`, `client`, `principal` | web door (cli) | every mutating verb (`principal` when the host's hook names one) | [cli web `lib.rs:1966`][web-prov]-1977, reserved by `is_provenance` [`lib.rs:4226`][web-isprov] |
| `principal` | MCP, IPC and QUIC doors | every request, stamped (or removed) by `stamp_principal` | [ikigai-resolve `principal.rs:48`][resolve-principal] |
| `in` | engine | a piped value to a target with no contract, or with no Source inputs; when the engine cannot read a contract the kernel still holds, this becomes a refusal (section 6) | [engine `engine.rs:3244`][engine-in]-3274 |
| `idempotency-key` | none: it is **declared** | `replay::declare` adds it as an input of each keyed action | [ikigai-ledger `replay.rs:82`][ledger-replay] |
| (MCP's own) | none | MCP sends the client's JSON arguments and already refuses unknown names through `ActionSpec::check` | [ikigai-mcp `lib.rs:945`][mcp-check] |

Gonk already treats exactly six names as the door's: `content`, `content-type`, `received`,
`client`, `principal` (its access log never prints them, [gonk `access.rs:189`][gonk-unlogged]),
and `as` (its workspace Sink strips them, [gonk `workspace_page.rs:737`][gonk-door]).

**Two of these belong to core; the rest to the transports.**

- **`as` is core's.** It is the face selector. The kernel reads it on `Meta`
  ([`kernel.rs:10378`](../../crates/ikigai-core/src/kernel.rs#L10378)). The engine reserves it.
  A named request may not fix it ([`alias.rs:1799`](../../crates/ikigai-core/src/alias.rs#L1799)).
  Auto-invocation treats it as always available
  ([`select.rs:160`](../../crates/ikigai-core/src/select.rs#L160)-169). An endpoint that does not
  declare `as` has one face, and asking for it by name is not a contract error. Accept `as` on
  every verb. Whether an `as` naming a face the action does not produce should be refused is a
  separate question, and the doors already answer it with a 406
  ([cli web `lib.rs:3610`][web-faces]).
- **A blank `content` on `Sink` and `Delete` is core's.** The engine sends it on every write, empty
  when there is no body. `check` already treats a blank value as not given (`given`,
  [`check.rs:295`](../../crates/ikigai-core/src/check.rs#L295), ledger #1853). A **non-blank**
  `content` to a write that does not declare `content` is refused: a body nobody reads is the
  same silent loss as a dropped guard.
- **The rest are the transport's**, registered once on the kernel by the host that mounts the
  door. This is *proposed*:

  ```rust
  // ikigai-core: the registry, and the two names core owns.
  pub struct TransportArguments { /* names, each with its owner and verbs */ }
  impl Kernel {
      pub fn with_transport_arguments(self, names: TransportArguments) -> Self;
  }
  // ikigai-web: what the door stamps, exported beside `is_provenance`.
  pub fn transport_arguments() -> TransportArguments {
      TransportArguments::new("ikigai-web")
          .on_writes(["content-type", "received", "client", "principal"])
  }
  // ikigai-resolve (MCP, IPC, QUIC): `principal`, on every verb.
  ```

  A host that mounts the web door adds `ikigai_web::transport_arguments()` to its kernel builder.
  `ikigai-cli` and `ikigai-gonk` are the two hosts, and they are where the doors are wired today.
  No endpoint lists them.

**Why a kernel registry, and not a per-request mark.** A door could instead mark which names it
added on each request. That is more precise, because only that door's requests would carry the
exemption. But it changes `Request`, and `Request` feeds the request's identity and the cache key
(`Request::id`). It also has to survive a sub-request, which the door never sees. The registry
costs one builder call per host. The imprecision is that an engine caller may send `received=`
to any endpoint unrefused. That is today's behavior, and the web door already drops a
submitter's own copy at its edge ([cli web `lib.rs:2481`][web-forwarded]-2492), as `stamp_principal`
does for MCP, IPC and QUIC. The registered names are also served in `urn:kernel:validate`'s
report (accepted, attributed to their owner), so a client can tell "declared" from "accepted
because the door adds it".

**What the web door must still fix on its own.** Both web doors forward every query parameter
that is not reserved as an argument ([cli web `lib.rs:2481`][web-forwarded];
[ikigai-web `serve.rs:804`][web2-serve]-811). Under the rule, a tracking parameter
(`?utm_source=`) or a cache-buster (`?_=123`) on a page URL would become a 400. Today it is
already part of the cache key and the DELETE tombstone key, which is wrong too. That is the
door's decision, not the kernel's, and it belongs in the door's own rollout (section 6).

## 3. Endpoints with no inputs, or open-ended inputs

| Endpoint | Today | Under the rule |
|---|---|---|
| **An endpoint that declares no action** (the default `describe()`, [`endpoint.rs:3284`](../../crates/ikigai-core/src/endpoint.rs#L3284); a Python handler that cannot be introspected, [python `serve.py:437`][py-noinputs]) | undescribed | **Exempt.** There is no contract to hold it to, and the floor treats it as public for the same reason ([`kernel.rs:1253`](../../crates/ikigai-core/src/kernel.rs#L1253)-1276). |
| **An action that declares a verb and no inputs** (a closed set with nothing in it) | any argument ignored | **Checked.** "Takes nothing" is a contract. Its only accepted names are `as`, a blank `content` on a write, and the registered transport names. The engine's piped `in` to such a target is refused, where today it is dropped. |
| **A template's arguments** (`compose`: `open_arguments("each fills a {name} marker")`, [ikigai-fn `lib.rs:538`][fn-compose]) | open | **Exempt at its own hop.** `Open` is the opt-out, stated in the contract. The requests a marker issues are each checked against *their* targets. |
| **A view or named request** (`ViewEndpoint`) | describes itself as `open_arguments("an argument of the target, passed through unchanged")` ([`alias.rs:1682`](../../crates/ikigai-core/src/alias.rs#L1682)) | **Exempt at its own hop, checked at the target's.** The view forwards through `inv.issue` ([`alias.rs:1637`](../../crates/ikigai-core/src/alias.rs#L1637)), so the forwarded request is checked against the target's own contract. A caller's attempt to set a **fixed** argument is already refused ([`alias.rs:1571`](../../crates/ikigai-core/src/alias.rs#L1571)-1576). The *projected* contract (target inputs minus the fixed ones, [`forward.rs:173`](../../crates/ikigai-core/src/forward.rs#L173)-260) is what callers see, and it agrees with the check: a fixed name is refused by the view, and any other name is decided by the target. |
| **`forwards()`** in general | the kernel describes a forwarder by its target ([`endpoint.rs:3305`](../../crates/ikigai-core/src/endpoint.rs#L3305)-3317) | the same as a view: an overlay that forwards `forwards()` and `describe()` is checked at the target. One that does not is checked against what it describes about itself. |
| **A mounted remote endpoint** (ikigai-resolve's `ForwardingEndpoint`, [resolve `lib.rs:338`][resolve-fwd]) | `describe()` returns the peer's contract from the mount's own memo, fresh for `CONTRACT_TTL` (5 s, [resolve `lib.rs:934`][resolve-ttl]), or asks the peer ([resolve `lib.rs:625`][resolve-describe]-660). It does not answer `forwards()`, so the kernel treats it as a plain endpoint. `resolve` captures the whole resolved request, every argument included (`request: request.clone()`, [resolve `lib.rs:316`][resolve-capture]), and `invoke` sends that captured request to the peer through `wire_request` ([resolve `lib.rs:488`][resolve-wire]-506), under the caller's capability and run ([resolve `lib.rs:561`][resolve-invoke]-592). So the names the local door stamped reach the peer | **Checked at the peer's hop only.** The local kernel skips the check for a mount, and the peer's kernel runs it against its live contract. Before forwarding, the mount drops the local host's registered transport names that the peer's action does not declare (see "Transport names across a mount" below the table). The reasons are below the table. *Proposed:* `Endpoint::checks_arguments_remotely() -> bool`, default `false`; `ForwardingEndpoint` answers `true`, and the floor marks that endpoint's rows as not enforced. |
| **A mount whose peer is down** (the placeholder from `unavailable`, [resolve `lib.rs:742`][resolve-placeholder]-764) | `Description::new("remote")` with a title and a summary only | **Not checked.** It declares no verb, so it falls under "an endpoint that declares no action". The request then fails at the peer, or at the transport, as it does today. |
| **An envelope** (`ikigai-intake`'s form fields inside `content`) | `check` accepts the carrier or the fields | unchanged: both are declared names |
| **Kernel operations** (`urn:kernel:*`) | answered ahead of the chain ([`kernel.rs:6064`](../../crates/ikigai-core/src/kernel.rs#L6064)) | checked on their own path from `kernel_ops::description` ([`kernel_ops.rs:95`](../../crates/ikigai-core/src/kernel_ops.rs#L95)). The listener's hand list becomes its declaration. |

**Which hop checks a mounted request: the peer's.** A local check would read a copy of the peer's
contract, up to `CONTRACT_TTL` old. That copy goes stale in two ways, and both give a wrong
answer:

- **The peer adds an input.** Say the peer's module gains `if_digest` and its host restarts.
  For up to 5 seconds, or longer when the mount's TTL is raised, the local kernel refuses
  `if_digest` that the peer would accept. A new guard is exactly the case this design exists
  for, and the local copy would refuse it.
- **The peer drops an input.** The local check accepts the name, and the peer refuses it.

In both cases the peer runs the check anyway, from step 3, or for an action that opted in.
So a local check adds no protection, and it adds the first failure. The local hop leaves the
check to the peer, and the caller gets the peer's refusal back through the mount, worded by
the peer. A peer on an older core does not check, and the caller learns that from the
peer's own contract (section 4). The local copy is still used for routing, for the floor and
for `urn:kernel:validate`'s pre-flight, which is advisory. `checks_arguments_remotely()` is
deliberately narrower than `forwards()`: a view or an overlay forwards inside the same kernel,
where the target's contract is live and the target's own hop checks.

**Transport names across a mount.** Today the names a local door stamps cross the mount
unchanged:

- The local web door adds `content-type` to a Sink and `received`, `client` and `principal` to
  every mutating verb ([cli web `lib.rs:1952`][web-content]-1954,
  [`:1966`][web-prov]-1977).
- The mount captures that request with all its arguments when it resolves
  ([resolve `lib.rs:316`][resolve-capture]; `MountedRemote` clones it the same way,
  [resolve `lib.rs:1321`][resolve-mounted-clone]). `wire_request` forwards that captured request.
  It only inlines content ids and references ([resolve `lib.rs:488`][resolve-wire]-506).
- The peer's door (MCP, IPC or QUIC) rewrites only `principal`, through `stamp_principal`
  ([resolve `principal.rs:48`][resolve-principal]-56). `received`, `client` and `content-type`
  arrive as ordinary arguments.

Under this design, the peer's registry holds only the names of its own doors, and the local web
door is not one of them. So the peer would refuse a web-door write through a mount for `received`
and `client`, or `content-type` on a Sink, unless the action declares them. That starts at step 3
for every closed action, or immediately for an action that opted in (section 4). A
`principal` is not affected, because the peer's door replaces it with its own.

There are three possible answers:

- **The wire marks the names as registered, and the peer accepts them. Rejected.** The mark
  comes from whoever holds the connection, so any client of the peer could exempt any name,
  `if_digst` included. That is the check switched off by the caller. The peer cannot verify a
  name against another host's registry.
- **The peer registers every name any door in the organization adds. Rejected.** A peer would
  then accept `received` from any client, on any action, and would have to know every door that
  might mount it.
- **The mount drops the local host's registered names that the peer's action does not declare.
  Recommended.** In `wire_request`, the mount removes each argument that is a registered
  transport name of the local kernel, unless the peer's contract for this verb declares it or
  is `Open`. It reads that contract from the memo it already holds for `describe()`
  ([resolve `lib.rs:625`][resolve-describe]-660). With no contract held, it forwards the
  request as today, and the peer does not check an endpoint with no contract. *Proposed:*
  `Invocation::transport_arguments()`, so an endpoint can read the kernel's registry. The mount
  must strip, and not the kernel, because the mount forwards its own captured request, not
  `inv.request`.

This answer keeps what works today. A peer's intake action that declares `received` still gets
it, and a peer's file Sink that declares `content-type` still gets it. A name nobody on the peer
reads is dropped, which is what the peer does with it today. The stale-copy risk is small and
one-sided. The mount uses its copy only to decide on **its own host's** names, never on a
caller's. A peer that has just started declaring `received` can lose it for up to
`CONTRACT_TTL`. It is never refused. A caller's own argument is always forwarded, and the peer
decides on it. The local hop still does not refuse anything.

**An endpoint that reads a name it does not declare must declare it or open its set.** The
kernel would refuse the name before the endpoint could read it. The survey found these, besides
gonk's pages (section 6):

- `ikigai-ui`'s workspace screen declares only its `iri` binding
  ([ui `workspace.rs:1862`][ui-ws-decl]), yet reads `select.{role}`, `maximize`, `version` and
  `at-version` from every argument ([ui `workspace.rs:1780`][ui-ws-read]-1796). The page in gonk
  that wraps it declares `open_arguments` ([gonk `workspace_page.rs:722`][gonk-ws-open]). The
  screen itself needs `open_arguments("select.{role}, …")`, or declared inputs.
- The Clojure face hands a handler every given argument, declared or not
  ([clojure `serve.clj:400`][clj-merge]-411). Under the rule, a handler that relied on an
  undeclared name would stop receiving it. The face should open the set when the handler asks
  for the whole map.

## 4. Rollout

Three steps, each one a release of core (with the vocabulary for step 1).

**Step 1: opt-in per action.** *Proposed:* `ActionSpec::refuses_undeclared()`, a builder that
sets a field serialized as `"undeclared": "refused"`. It is omitted when not set, so every
existing JSON contract is unchanged. The vocabulary gets `ik:refusesUndeclared`. It is a
contract property and not a kernel setting, because its job is to let a **client** know, before
it relies on a new guard argument, that the host refuses rather than ignores a name it does not
take. It is the opposite of the ledger's older-host problem (ikigai-ledger
`guarded-edits.md` §5, [ledger `guarded-edits.md:388`][ledger-s5]). The field puts the action's
contract digest into the v2 form, like every other v2 addition (`uses_v2`,
[`contract.rs:119`](../../crates/ikigai-core/src/contract.rs#L119)-138). It is fed only when
set, after the last tail in use today, as a new tail byte `10`. Not `9`, which this note
first said, reading `8` as the last tail: the per-action sharing level (ledger #5016,
ikigai-core PR 457) had already taken `9`, fed only for a `Source` that declares a level
([`contract.rs:747`](../../crates/ikigai-core/src/contract.rs#L747)-760). `10` is no earlier
tail's byte, so the two never collide. So the contract IRI of
every action that does not opt in stays the same, and an action that opts in gets a new one.
That is correct, because the author changed the contract. The ledger's four guarded Sinks are
the first users. The kernel enforces exactly the opted-in actions.

**Step 2: warn, to find what would be refused.** *Proposed:* `Kernel::with_undeclared_arguments(Undeclared::Warn)`.
For every request that the step-3 default would refuse but this release does not, the kernel
adds a trace note:

```text
undeclared = if_digst,priorty
```

It uses the same mechanism as `defaulted` and `collected`
([`kernel.rs:890`](../../crates/ikigai-core/src/kernel.rs#L890)-898). The note reaches the
host's `Tracer` ([`kernel.rs:942`](../../crates/ikigai-core/src/kernel.rs#L942)) and
`urn:kernel:explain`, with the target, the verb and the span that issued it. The kernel has no
logging of its own; the tracer is its existing tracing. The opted-in actions still refuse in
this mode. A host turns it on, runs its suites and its traffic, and greps its trace for
`undeclared`. Gonk's access log can print the note without a change to its line format. A module
author runs their tests on a kernel built with `Warn` and gets the list for their own requests.

*As built (ledger #5329), checked against main at `290431f`:* `Undeclared::Ignore` and
`Undeclared::Warn` in `check.rs`, `Kernel::with_undeclared_arguments`, and the note key
`UNDECLARED_NOTE`. Step 1's per-verb row of opted-in actions became one row per action whose
set is not `Open` (`Floor::checked`). The refusal and the note read that one row and one call
to `ActionSpec::undeclared_on`, so they cannot disagree. Two claims above moved:

- **`urn:kernel:explain` showed no trace note**, `defaulted` included, and it never saw the
  explained request's arguments. It took only `target`, `verb` and `scopes`. So "the note
  reaches `urn:kernel:explain`" needed a new input. `explain` now takes `arguments` (`name` or
  `name=value`, where `content=` is a blank content). Its text face then gains an `undeclared`
  line, decided by the same row and rule. The Turtle face has no term for it yet and is
  unchanged.
- **The selection is per verb, not per action.** "Every request that the step-3 default would
  refuse" includes an undeclared `Exists` on an endpoint that declares `Source`, judged by
  `Source`'s row as the floor is. It excludes `Meta`, any other undeclared verb, and an
  endpoint whose `checks_arguments_remotely()` is true.

The line numbers above (`kernel.rs:890`-898, `:942`) still hold at `290431f`.

**Step 3: default.** One minor release after Warn ships, `Undeclared::Refuse` becomes the default:
every `Closed` or `Envelope` action refuses. `Undeclared::Warn` stays available, so a host
that cannot fix a caller in time can keep it for one more release. `Undeclared::Ignore` (today's
behavior) stays as an explicit setting for that same window, and is then removed. From step 3,
the kernel's `Meta` and catalog answers state `refuses-undeclared` on every action it enforces,
not only the opted-in ones. The kernel already composes a forwarder's `Meta` from its target's
contract ([`forward.rs:173`](../../crates/ikigai-core/src/forward.rs#L173)), so stating what it
enforces is the same kind of composition. A client therefore reads one field, whatever the host
version.

**The kernel's statement stays out of the contract digest. Recommended.** Contract IRIs are
content-addressed: the digest covers the id, the verb and every triple the catalog writes on
the contract node ([`contract.rs:15`](../../crates/ikigai-core/src/contract.rs#L15)-20). If
step 3 wrote `"undeclared": "refused"` into every enforced `ActionSpec`, every closed action
would enter the v2 form. Every contract IRI in the organization would then change on the day a
host upgrades. The same module would also have two IRIs, one on an old host and one on a new
host, although its author changed nothing. So the two statements are kept apart:

| Statement | Who makes it | Where it is written | In the digest |
|---|---|---|---|
| `refuses_undeclared` (step 1) | the action's author | the `ActionSpec`, as `"undeclared": "refused"`, and `ik:refusesUndeclared` on the contract node | **yes**, as tail byte `10` (`9` is the sharing level's) |
| "this kernel refuses" (step 3) | the host's kernel | *proposed:* a field on `Description` outside `actions[]`, written only by the kernel, as `delegations` is today: the kernel replaces whatever `describe()` put there, and omits it when empty, so an older host serves the same JSON ([`describe.rs:1694`](../../crates/ikigai-core/src/describe.rs#L1694)-1701, CHANGELOG 0.5.5); in RDF, `ik:refusesUndeclared true` on the `ik:ActionMatch` node (one door and verb, not content-addressed, [`contract.rs:11`](../../crates/ikigai-core/src/contract.rs#L11)-15). That node is written by the action manifold, `urn:kernel:actions` ([`kernel.rs:9147`](../../crates/ikigai-core/src/kernel.rs#L9147)-9176), so the manifold writes the triple. The catalog writes only endpoint and contract nodes ([vocab `lib.rs:713`](../../crates/ikigai-vocab/src/lib.rs#L713)-726). The catalog needs the statement too, because it is what a client walks. *Proposed:* it writes a per-door node, as it does for a delegation ([vocab `lib.rs:688`](../../crates/ikigai-vocab/src/lib.rs#L688)-697): `<{endpoint}:undeclared:{door}>`, holding `ik:refusesUndeclared true` and the door, linked from the endpoint. It is never written on the endpoint node itself, which every copy of an id shares ([vocab `lib.rs:717`](../../crates/ikigai-vocab/src/lib.rs#L717)-719): a local copy that refuses and a mounted copy that does not would merge there | **no**: `contract_id` reads only the `ActionSpec` and the endpoint id ([`contract.rs:612`](../../crates/ikigai-core/src/contract.rs#L612)-643) |

**Endpoints that answer `checks_arguments_remotely()` are the one exception to the replace
rule.** For a mount, the local kernel does not enforce (section 3). So it does not replace the
field. It passes the peer's field through as the peer served it, in `Meta`, in the catalog's
per-door node and on the manifold's match node. A client then reads both: the action refuses when its author opted in, or when the host states
that it refuses and the action's set is not `Open`. The rejected alternative is to accept the
change. Then every holder of a contract IRI would have to re-read it at step 3:

- the catalog's contract nodes and the inputs hung under them ([vocab `lib.rs:720`](../../crates/ikigai-vocab/src/lib.rs#L720));
- `urn:kernel:validate`'s report, whose focus node is the contract IRI ([`kernel.rs:9346`](../../crates/ikigai-core/src/kernel.rs#L9346));
- auto-invocation's `ActionMatch::action` ([`select.rs:819`](../../crates/ikigai-core/src/select.rs#L819));
- any client that saved an IRI to pass to `urn:kernel:validate` as `action=` ([`kernel.rs:3366`](../../crates/ikigai-core/src/kernel.rs#L3366));
- the shared vectors and every face pinned to them (section 6).

That cost buys nothing a host-level field does not already give.

| Setting | Opted-in actions | Every other closed action |
|---|---|---|
| `Ignore` (step 1 default) | refused | ignored, as today |
| `Warn` | refused | run, with the `undeclared` trace note |
| `Refuse` (step 3 default) | refused | refused |

## 5. Cost per request, and caching

**What it adds to a request that passes:**

- The accepted row is read from the floor memo the request already reads (one
  `FloorMemo::admit` call, [`kernel.rs:2136`](../../crates/ikigai-core/src/kernel.rs#L2136)), so
  there is no extra lock and no `describe()`.
- Then one lookup per argument name in a sorted slice. For the shapes seen in the survey (one to
  six arguments, two to twelve accepted names), that is at most a few dozen short string
  comparisons.
- Nothing is allocated unless a name is refused (or noted, under `Warn`).

This is the same order of work as the defaults filter that already runs on every request
([`kernel.rs:2160`](../../crates/ikigai-core/src/kernel.rs#L2160)-2165). A cache **hit** also
pays it, because admission precedes the lookup. That is intended: a cached answer is served only
to a request the contract admits. The build should measure it in the existing issue-path
benchmarks, and is not expected to find it.

**What is memoized:** the accepted names per verb, inside `Floor`. They live as long as the
floor does: until a cut of `urn:kernel:bindings`, or the description's `ContractCaching` bound
([`kernel.rs:1990`](../../crates/ikigai-core/src/kernel.rs#L1990)-2010, [`kernel.rs:2082`](../../crates/ikigai-core/src/kernel.rs#L2082)). A volatile contract is
re-read on every dispatch, as for the capability floor. The transport registry is fixed when the
kernel is built, so it can be merged into each row when the row is built.

**What is never cached is the refusal.** An `InvalidArgument` states no expiry, and a failure
with no stated expiry is never stored (ledger #2657, `tests/negative_caching.rs`). Nothing is
stored, so a corrected request is answered at once. A refused request was never entered, so
it records no dependency and starts no cut.

## 6. Upgrade from older versions

**Who would be refused at step 3.** This list comes from reading `main` of ikigai-cli, ikigai-gonk,
ikigai-engine, ikigai-ledger, ikigai-ui, ikigai-runtime, ikigai-http, ikigai-fn,
ikigai-module and the Python, TypeScript, Clojure, .NET and Emacs faces, at the commits in
[Sources](#sources). It is a static reading, not a trace. The Warn step exists to make it
complete.

| Caller | Sends | To | Why it would be refused | Fix |
|---|---|---|---|---|
| gonk's item and HTML pages | `theme`, `safe`, `comments` (page preferences from the query string) | gonk's own pages, which read them without declaring them ([gonk `render.rs:911`][gonk-theme], [`page_assets.rs:154`][gonk-safe], [`web.rs:5921`][gonk-comments]; the item page declares `ledger`, `id`, `as`, [`web.rs:4085`][gonk-item]) | undeclared on a closed action | gonk declares them once, in a shared page-inputs helper (`toolbox.rs` already declares `theme`) |
| ikigai-ui `ui-workspace-screen` | `select.{role}`, `maximize`, `version`, `at-version` ([ui `workspace.rs:2200`][ui-ws-send]-2211) | itself: it declares only `iri` ([ui `workspace.rs:1862`][ui-ws-decl]) | undeclared on a closed action | declare `open_arguments` (gonk's wrapping page already does, [gonk `workspace_page.rs:722`][gonk-ws-open]) |
| ikigai-runtime's wasi:http bridge | `content_type` whenever the guest's request has the header, including on a GET ([runtime `http.rs:75`][rt-http]-78) | `urn:http:*`, which declares `content_type` only on methods that send a body ([http `lib.rs:1261`][http-body]-1267) | undeclared on GET/HEAD | the bridge drops the header on a method that sends no body |
| engine pipe into a target with a contract and no Source inputs | `in` ([engine `engine.rs:3274`][engine-in]) | e.g. a `source` stage that takes nothing | undeclared; today the piped value is dropped | the engine refuses the pipe itself, with the kernel's sentence |
| both web doors | any stray query parameter (`?utm_source=`, `?_=…`) ([cli web `lib.rs:2481`][web-forwarded]; [ikigai-web `serve.rs:804`][web2-serve]) | the resource the page names | undeclared | the door decides: drop names the contract does not take on reads (and keep the 400 on writes), or answer 400 |
| ikigai-clojure handlers | whatever a caller gives, merged into the handler's map ([clojure `serve.clj:400`][clj-merge]) | a handler that reads an undeclared key | undeclared | the face opens the set when a handler takes the whole map |

**What survives unchanged**, because the names are declared, core's, or registered:

- every gonk call to a ledger Sink (append, comment, claim, close, defer, label, link,
  item state, items), checked name by name against the ledger's declarations at the commits in
  [Sources](#sources);
- `idempotency-key` (declared by `replay::declare`);
- `as` from the engine, ikigai-ui, ikigai-fn, the faces and Emacs (core's);
- `content` from the engine and the faces on writes (declared, or core's when blank);
- `principal` from gonk's form adapter (`gonk-act`, [gonk `web.rs:4275`][gonk-act]) and from the
  doors. The ledger's claim stamper reads it ([gonk `admit.rs:426`][gonk-claim]). It stays
  accepted because the host registers it, and it is still handed to the endpoint. The registry
  accepts a name; it never strips one.
- `content-type`, `received`, `client` from the web door (registered);
- gonk's SPARQL `budget` stamp ([gonk `budget.rs:355`][gonk-budget]), sent to the endpoints in
  `SPARQL_IDS` ([gonk `budget.rs:100`][gonk-sparql-ids]-115). Every one of them declares
  `budget`. The ten `store-*` ids are ikigai-store's: its `budget_arg()`
  ([store `endpoints.rs:2619`][store-budget]) is an input of the query forms, `store-select`
  through `store-graph-describe` ([store `endpoints.rs:910`][store-query]), of `store-update`
  ([`:2074`][store-update]) and of `store-graph-update` ([`:2298`][store-graph-update]). The
  four `sparql-*` ids are ikigai-sparql's (ikigai-linkeddata,
  [sparql `lib.rs:426`][sparql-ids]-429), and its `budget_arg` declares `budget` on each
  ([sparql `lib.rs:1226`][sparql-budget]-1227, used at [`:799`][sparql-budget-use]);
- every MCP tool call (MCP already refuses unknown names).

**A behavior change in the engine's pipe, even when nothing in the engine changes.** When the
engine cannot read the target's contract, for example because the kernel has no JSON Meta
renderer, it routes a piped value to `in` ([engine `engine.rs:3245`][engine-in-none]-3247).
The engine's own comment says this arm "fails OPEN". The kernel does not need the JSON face:
it reads `describe()` directly. So if the target's action is closed and does not declare `in`,
the kernel refuses the request from step 3, where today the endpoint never reads the value and
it is silently dropped. This is the intended result, because a dropped pipe is the same silent
loss as a dropped guard. Hosts should still know about it: a pipe that "worked" on a kernel
without a Meta renderer starts answering `InvalidArgument` naming `in`. The fix belongs to the
engine (read `describe()` through the kernel, or refuse the pipe itself), not to the target.

Two adapters already apply a version of this rule. Gonk's text commands refuse an undeclared
name, exempting `as` and an action with no inputs ([gonk `k.rs:207`][gonk-k]-235). Gonk's form
adapter refuses an undeclared form field ([gonk `web.rs:4283`][gonk-act]-4294). Once the kernel holds
the rule, both become redundant. They can stay as earlier, door-worded refusals.

**What a module author must do.**

1. **Declare what you read.** Every name your endpoint reads must be a declared input of the
   verb that reads it. If you take names you cannot list (a template's markers, a selection
   keyed by role), declare `open_arguments("what the others mean")`. A handler that reads
   `inv.request.args` as a whole map is the case to look for.
2. **Do not declare the door's names.** Do not declare `as`, `content-type`, `received`,
   `client` or `principal` only to get past the check: the host registers them. Declare one
   only if your endpoint reads it.
3. **Run your tests under `Warn`**, and fix each `undeclared` note: either the caller sends
   a name it should not, or your contract is missing an input.
4. **Opt in early** with `refuses_undeclared()` on any write that gains a guard argument, as the
   ledger's guarded Sinks do.

**What the contract identity and the faces need.** These steps follow from section 4, and are
listed with the release that needs them:

1. **Step 1: the opt-in field enters the digest.** `refuses_undeclared` puts an action in the
   v2 form, as tail byte `10` (the sharing level took `9`). Core adds a case that sets it to ikigai-vocab's
   `tests/vectors/contract_cases.json`, and regenerates `contract_vectors.json`
   (`cargo test -p ikigai-vocab --test contract_vectors -- --ignored`,
   [`contract_vectors.rs:11`](../../crates/ikigai-vocab/tests/contract_vectors.rs#L11)-14). The
   file is the one copy the faces pin against
   ([`contract.rs:40`](../../crates/ikigai-core/src/contract.rs#L40)-42).
2. **Each face mirrors the field and recopies the vectors.** The faces compute the digest by hand.
   Each must add the field to its own `uses_v2` and feed the tail, or it computes a wrong IRI for
   every action that opts in:
   - Python: `_uses_v2` ([python `contract.py:524`][py-usesv2]-544) and its v2 digest, then
     recopy `tests/vectors/contract_vectors.json`.
   - TypeScript: `usesV2` ([ts `contract.ts:372`][ts-usesv2]-384), then recopy
     `tests/contract_vectors.json`.
   - .NET: there is no code yet. The repository holds verbatim copies of the vectors, checked by
     `SHA256SUMS`, and plans the `Contract` mirror for its phase 2 ([dotnet `PLAN.md:17`][dotnet-plan]).
     It recopies the vector files and their sums, and the field is part of phase 2.
3. **Step 1: the vocabulary.** `ik:refusesUndeclared` is a new term in
   `crates/ikigai-vocab/src/vocabulary.ttl`, with its shape, and the regenerated `context.jsonld`.
   It needs an ikigai-vocab release and a deploy of `ikigai-rs.dev/ns`, both done by hand, as for
   every earlier term ([CHANGELOG.md:561](../../CHANGELOG.md#L561)). Until `/ns` is deployed, the
   catalog writes a term that a reader cannot look up.
4. **Step 3: nothing moves.** With the recommendation in section 4, the kernel's statement is
   outside the digest, so no contract IRI changes at step 3 and no vector is regenerated. The
   faces only learn to read the new `Description` field, the match node's
   `ik:refusesUndeclared` and the catalog's per-door node. A face that ignores them still computes every contract IRI
   correctly. It only cannot tell the caller that the host refuses.

**What a host must do:** register its doors' transport names on the kernel builder (section 2).
Turn on `Warn` for one release. Decide how its web door treats query parameters that are not
arguments. A host that mounts a peer needs an ikigai-resolve that drops its registered names
the peer does not declare (section 3), **before the peer reaches step 3**. Otherwise a web-door
write through the mount is refused for `received` or `client`. A mount to a peer that opted an
action in needs it as soon as that peer ships the opt-in.

**What a caller sees:** a typed `InvalidArgument` naming the argument, where today the write
silently ignores it. MCP clients see nothing new: MCP already refuses unknown names before it
issues ([ikigai-mcp `lib.rs:945`][mcp-check]). An older host keeps ignoring, and that cannot be
fixed after it has shipped. A client that depends on a guard checks `refuses-undeclared` (or
the guard's input) in `Meta` before it sends the write.

## Decisions for Brian

1. **Is the rule kernel-wide at step 3, or opt-in forever?** Recommended: kernel-wide, with `Warn`
   as the bridge.
2. **Should transport names be registered per kernel (recommended) or marked per request?**
3. **Is `as` always accepted (recommended), or refused when the action declares a face list
   that `as` is not in?**
4. **Does a non-blank `content` to a write that does not declare it get refused (recommended)?**
5. **Should the kernel later enforce the rest of `check` (missing, `one_of`, groups) at
   dispatch?** This is out of scope here.
6. **Does the kernel-wide statement at step 3 enter the contract digest?** Recommended: no. It
   is a kernel-written `Description` field and a match-node triple, so no contract IRI changes
   (section 4). Only the author's opt-in is digested.
7. **Which hop checks a mounted request?** Recommended: the peer only, through
   `checks_arguments_remotely()` on `ForwardingEndpoint` (section 3).
8. **What happens to the local door's names across a mount?** Recommended: the mount drops
   the local host's registered names that the peer's action does not declare, before it
   forwards. The peer never accepts a name because the wire says it is registered
   (section 3).

## Sources

Other repositories, at their `main` on 2026-12-22:

| Repository | Commit |
|---|---|
| ikigai-cli (web door, MCP, cli front) | `cdf03c82fb09c62542e858a787696664e9420f6c` |
| ikigai-engine (engine, ikigai-resolve) | `045da3428fd7f3a939ce9752b21572fa33e214a9` |
| ikigai-gonk | `832392423ade305f68699607a93ce2d8b5b1c280` |
| ikigai-ledger | `27a913484e248471c5d42127a650eb1e3984097b` |
| ikigai-web | `79f7027753a60d501e5fb6e4cbfdfae2e7c632bb` |
| ikigai-ui | `9b9cebcc242985c70efb11fdbfd9e91ab38e856a` |
| ikigai-runtime | `f2a8e6a88c097e7bef73a66781f5bf850dd8b498` |
| ikigai-http | `7f6da82a7fbc030341b9a172f95f542c3a468d31` |
| ikigai-fn | `b3ebabb0480f233804bd8523b51fe841a210832a` |
| ikigai-python | `01d81e32d9da6940ad70ba50cd9b332a15ae7a69` |
| ikigai-clojure | `2a9744ae0773c9ef23167cdd04ea8e37850b4d22` |
| ikigai-ts | `8c9adc09ff4b3d16d44959c853a1f69b2fe4a9e3` |
| ikigai-dotnet | `e6dafe8632151ec421271083a429ce8fc0531706` |
| ikigai-emacs | `cf865e7fa856bf684a509e52f6eddf91b04af748` |
| ikigai-module | `d3b24997e3f55697ec73384c3197ac6ad9542969` |
| ikigai-store | `ccb88c377c05ea158db98ef749a2c3c7f2ec0bea` |
| ikigai-linkeddata (ikigai-sparql) | `4eb82a7c637a891e7971000974137798d6435a8e` |

[web-faces]: https://github.com/ikigai-rs/ikigai-cli/blob/cdf03c82fb09c62542e858a787696664e9420f6c/crates/ikigai-web/src/lib.rs#L3585-L3611
[web-content]: https://github.com/ikigai-rs/ikigai-cli/blob/cdf03c82fb09c62542e858a787696664e9420f6c/crates/ikigai-web/src/lib.rs#L1943-L1955
[web-prov]: https://github.com/ikigai-rs/ikigai-cli/blob/cdf03c82fb09c62542e858a787696664e9420f6c/crates/ikigai-web/src/lib.rs#L1957-L1979
[web-isprov]: https://github.com/ikigai-rs/ikigai-cli/blob/cdf03c82fb09c62542e858a787696664e9420f6c/crates/ikigai-web/src/lib.rs#L4222-L4228
[web-forwarded]: https://github.com/ikigai-rs/ikigai-cli/blob/cdf03c82fb09c62542e858a787696664e9420f6c/crates/ikigai-web/src/lib.rs#L2473-L2492
[web2-serve]: https://github.com/ikigai-rs/ikigai-web/blob/79f7027753a60d501e5fb6e4cbfdfae2e7c632bb/src/serve.rs#L804-L811
[front-content]: https://github.com/ikigai-rs/ikigai-cli/blob/cdf03c82fb09c62542e858a787696664e9420f6c/crates/ikigai-cli/src/front.rs#L272-L279
[mcp-check]: https://github.com/ikigai-rs/ikigai-cli/blob/cdf03c82fb09c62542e858a787696664e9420f6c/crates/ikigai-mcp/src/lib.rs#L940-L950
[engine-as]: https://github.com/ikigai-rs/ikigai-engine/blob/045da3428fd7f3a939ce9752b21572fa33e214a9/crates/ikigai-engine/src/engine.rs#L3366-L3372
[engine-content]: https://github.com/ikigai-rs/ikigai-engine/blob/045da3428fd7f3a939ce9752b21572fa33e214a9/crates/ikigai-engine/src/engine.rs#L2163-L2202
[engine-content-pipe]: https://github.com/ikigai-rs/ikigai-engine/blob/045da3428fd7f3a939ce9752b21572fa33e214a9/crates/ikigai-engine/src/engine.rs#L2472-L2475
[engine-in]: https://github.com/ikigai-rs/ikigai-engine/blob/045da3428fd7f3a939ce9752b21572fa33e214a9/crates/ikigai-engine/src/engine.rs#L3239-L3274
[resolve-principal]: https://github.com/ikigai-rs/ikigai-engine/blob/045da3428fd7f3a939ce9752b21572fa33e214a9/crates/ikigai-resolve/src/principal.rs#L48-L56
[ledger-replay]: https://github.com/ikigai-rs/ikigai-ledger/blob/27a913484e248471c5d42127a650eb1e3984097b/src/endpoints/replay.rs#L82-L87
[ledger-s5]: https://github.com/ikigai-rs/ikigai-ledger/blob/27a913484e248471c5d42127a650eb1e3984097b/docs/design/guarded-edits.md#5-older-hosts
[gonk-unlogged]: https://github.com/ikigai-rs/ikigai-gonk/blob/832392423ade305f68699607a93ce2d8b5b1c280/src/access.rs#L186-L189
[gonk-door]: https://github.com/ikigai-rs/ikigai-gonk/blob/832392423ade305f68699607a93ce2d8b5b1c280/src/workspace_page.rs#L733-L739
[gonk-ws-open]: https://github.com/ikigai-rs/ikigai-gonk/blob/832392423ade305f68699607a93ce2d8b5b1c280/src/workspace_page.rs#L715-L723
[ui-as]: https://github.com/ikigai-rs/ikigai-ui/blob/9b9cebcc242985c70efb11fdbfd9e91ab38e856a/src/view.rs#L336-L340
[ui-ws-read]: https://github.com/ikigai-rs/ikigai-ui/blob/9b9cebcc242985c70efb11fdbfd9e91ab38e856a/src/workspace.rs#L1776-L1797
[ui-ws-decl]: https://github.com/ikigai-rs/ikigai-ui/blob/9b9cebcc242985c70efb11fdbfd9e91ab38e856a/src/workspace.rs#L1855-L1866
[py-as]: https://github.com/ikigai-rs/ikigai-python/blob/01d81e32d9da6940ad70ba50cd9b332a15ae7a69/src/ikigai/client.py#L268
[py-noinputs]: https://github.com/ikigai-rs/ikigai-python/blob/01d81e32d9da6940ad70ba50cd9b332a15ae7a69/src/ikigai/serve.py#L437-L438
[clj-merge]: https://github.com/ikigai-rs/ikigai-clojure/blob/2a9744ae0773c9ef23167cdd04ea8e37850b4d22/src/ikigai/serve.clj#L400-L411
[fn-compose]: https://github.com/ikigai-rs/ikigai-fn/blob/b3ebabb0480f233804bd8523b51fe841a210832a/src/lib.rs#L538
[gonk-theme]: https://github.com/ikigai-rs/ikigai-gonk/blob/832392423ade305f68699607a93ce2d8b5b1c280/src/render.rs#L908-L918
[gonk-safe]: https://github.com/ikigai-rs/ikigai-gonk/blob/832392423ade305f68699607a93ce2d8b5b1c280/src/page_assets.rs#L153-L157
[gonk-comments]: https://github.com/ikigai-rs/ikigai-gonk/blob/832392423ade305f68699607a93ce2d8b5b1c280/src/web.rs#L5918-L5926
[gonk-item]: https://github.com/ikigai-rs/ikigai-gonk/blob/832392423ade305f68699607a93ce2d8b5b1c280/src/web.rs#L4085-L4112
[gonk-act]: https://github.com/ikigai-rs/ikigai-gonk/blob/832392423ade305f68699607a93ce2d8b5b1c280/src/web.rs#L4268-L4296
[gonk-claim]: https://github.com/ikigai-rs/ikigai-gonk/blob/832392423ade305f68699607a93ce2d8b5b1c280/src/admit.rs#L420-L430
[gonk-k]: https://github.com/ikigai-rs/ikigai-gonk/blob/832392423ade305f68699607a93ce2d8b5b1c280/src/k.rs#L205-L236
[gonk-budget]: https://github.com/ikigai-rs/ikigai-gonk/blob/832392423ade305f68699607a93ce2d8b5b1c280/src/budget.rs#L355
[ui-ws-send]: https://github.com/ikigai-rs/ikigai-ui/blob/9b9cebcc242985c70efb11fdbfd9e91ab38e856a/src/workspace.rs#L2200-L2211
[rt-http]: https://github.com/ikigai-rs/ikigai-runtime/blob/f2a8e6a88c097e7bef73a66781f5bf850dd8b498/crates/ikigai-runtime-wasmtime/src/component/http.rs#L56-L94
[http-body]: https://github.com/ikigai-rs/ikigai-http/blob/7f6da82a7fbc030341b9a172f95f542c3a468d31/src/lib.rs#L1255-L1268
[gonk-sparql-ids]: https://github.com/ikigai-rs/ikigai-gonk/blob/832392423ade305f68699607a93ce2d8b5b1c280/src/budget.rs#L100-L115
[store-budget]: https://github.com/ikigai-rs/ikigai-store/blob/ccb88c377c05ea158db98ef749a2c3c7f2ec0bea/src/endpoints.rs#L2617-L2629
[store-query]: https://github.com/ikigai-rs/ikigai-store/blob/ccb88c377c05ea158db98ef749a2c3c7f2ec0bea/src/endpoints.rs#L860-L910
[store-update]: https://github.com/ikigai-rs/ikigai-store/blob/ccb88c377c05ea158db98ef749a2c3c7f2ec0bea/src/endpoints.rs#L2053-L2074
[store-graph-update]: https://github.com/ikigai-rs/ikigai-store/blob/ccb88c377c05ea158db98ef749a2c3c7f2ec0bea/src/endpoints.rs#L2249-L2298
[sparql-ids]: https://github.com/ikigai-rs/ikigai-linkeddata/blob/4eb82a7c637a891e7971000974137798d6435a8e/crates/ikigai-sparql/src/lib.rs#L426-L429
[sparql-budget]: https://github.com/ikigai-rs/ikigai-linkeddata/blob/4eb82a7c637a891e7971000974137798d6435a8e/crates/ikigai-sparql/src/lib.rs#L1225-L1236
[sparql-budget-use]: https://github.com/ikigai-rs/ikigai-linkeddata/blob/4eb82a7c637a891e7971000974137798d6435a8e/crates/ikigai-sparql/src/lib.rs#L799
[engine-in-none]: https://github.com/ikigai-rs/ikigai-engine/blob/045da3428fd7f3a939ce9752b21572fa33e214a9/crates/ikigai-engine/src/engine.rs#L3236-L3247
[resolve-capture]: https://github.com/ikigai-rs/ikigai-engine/blob/045da3428fd7f3a939ce9752b21572fa33e214a9/crates/ikigai-resolve/src/lib.rs#L296-L321
[resolve-mounted-clone]: https://github.com/ikigai-rs/ikigai-engine/blob/045da3428fd7f3a939ce9752b21572fa33e214a9/crates/ikigai-resolve/src/lib.rs#L1301-L1328
[resolve-wire]: https://github.com/ikigai-rs/ikigai-engine/blob/045da3428fd7f3a939ce9752b21572fa33e214a9/crates/ikigai-resolve/src/lib.rs#L488-L506
[resolve-fwd]: https://github.com/ikigai-rs/ikigai-engine/blob/045da3428fd7f3a939ce9752b21572fa33e214a9/crates/ikigai-resolve/src/lib.rs#L338
[resolve-ttl]: https://github.com/ikigai-rs/ikigai-engine/blob/045da3428fd7f3a939ce9752b21572fa33e214a9/crates/ikigai-resolve/src/lib.rs#L934
[resolve-describe]: https://github.com/ikigai-rs/ikigai-engine/blob/045da3428fd7f3a939ce9752b21572fa33e214a9/crates/ikigai-resolve/src/lib.rs#L625-L660
[resolve-invoke]: https://github.com/ikigai-rs/ikigai-engine/blob/045da3428fd7f3a939ce9752b21572fa33e214a9/crates/ikigai-resolve/src/lib.rs#L561-L592
[resolve-placeholder]: https://github.com/ikigai-rs/ikigai-engine/blob/045da3428fd7f3a939ce9752b21572fa33e214a9/crates/ikigai-resolve/src/lib.rs#L742-L764
[py-usesv2]: https://github.com/ikigai-rs/ikigai-python/blob/01d81e32d9da6940ad70ba50cd9b332a15ae7a69/src/ikigai/contract.py#L524-L544
[ts-usesv2]: https://github.com/ikigai-rs/ikigai-ts/blob/8c9adc09ff4b3d16d44959c853a1f69b2fe4a9e3/src/contract.ts#L371-L384
[dotnet-plan]: https://github.com/ikigai-rs/ikigai-dotnet/blob/e6dafe8632151ec421271083a429ce8fc0531706/PLAN.md#L17
