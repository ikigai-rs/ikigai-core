# Context reads, recorded: the pinned clock and the grant

Status: **built** (ledger #4855; see "Context reads" in the leaf note's "As built"). Applies only with the leaf key on (`Kernel::with_leaf_key`,
[leaf-cache-across-arrangements.md](leaf-cache-across-arrangements.md)); with it off nothing here changes.
Decided (Brian, 2026-12-10): build the recorded reads below now (ledger #4855, after #4854). The two
facts are also served as resources: **built** (ledger #4856, PR #447; decided Brian, 2026-12-10;
[The facts as resources](#the-facts-as-resources)).

## The problem

An endpoint can read two facts about its context from its `Invocation` without issuing a sub-request:

- **The temporal corridor**: `pinned_now`, `clock_pinned`, and `now` when it returns a fixed corridor's
  pinned instant.
- **The host's grant**: `grant`, the authority the host delegated to the binding that answered.

A third read came later and is not recorded here: `crossing_contexts`, the names of the corridors the
host marked as crossing a mount (ledger #5659). Reading it records nothing, because an answer computed
in a chain with a marked corridor never takes the leaf key: it is keyed by the chain, whose fingerprint
covers the marks, and hangs from each marked corridor's thread.

Neither read appears in what the kernel records, so the leaf key handles each by hand (the
"What a run can read" table in the leaf note):

- The innermost temporal corridor (name, instant, fixed or ticking, or live) is in **every** leaf key.
  That is sound, and it splits every leaf by corridor, including the many that never read the time.
- Reading `grant` marks the run as reaching out, so the answer **never** takes the leaf key. That is
  also sound, and it gives up sharing that would be correct: two chains that hand the endpoint the same
  grant would get the same answer.

The chain's key is not affected: its fingerprint covers both facts already.

## The principle

Whatever a run reads of its context is recorded, like a sub-request, and the cache keys the answer by
exactly what was read. Only reads of the world outside the kernel are declared (`depends_on`, an expiry).
Today the leaf key gets this right for sub-requests, which make a run a composite. This note extends it
to the two facts above.

## The design: an answer varies on what its run read

**Recording.** The invocation's `Recorded` gains one small set, `context_reads`, with two members:

| member | set by | its value, as the key uses it |
|---|---|---|
| `Temporal` | `pinned_now`, `clock_pinned`, and `now` when it returns the pinned instant of a fixed corridor | the innermost temporal corridor: its name, pinned instant and kind, or live (`Scope::temporal`) |
| `Grant` | `grant` | the grant's capability fingerprint and the prefix it was given for, or none |

`issue_granted` and `source_granted` keep marking the run as reaching out: they issue sub-requests.
A `now` that reads a live clock still makes the answer uncacheable, as today.

**The key varies, as an HTTP cache does with `Vary`.** The leaf key's partition drops the temporal
corridor and becomes the BASE key: the token and generation, the session threads on the route, and the
grammar bindings. Then:

- **Store.** A leaf run that read nothing stores its answer under the base key. A run that read a
  non-empty set R stores a **marker** under the base key that names R, and stores the answer under a
  SECONDARY key: the base key, R itself, and the values of the members of R for this request.
- **Lookup.** Probe the base key. An answer there is a hit. A marker there names a set M. The kernel then
  computes the values of M's members for this request (both are known after resolution and before the
  endpoint runs: `scope.temporal()`, and `grant_at(target, asked, answering)` with the confinement check
  that dispatch already makes) and probes the secondary key. Nothing found there is a miss, and the
  request takes the chain's key as today.
- **The marker only grows.** If a later run of the same identity reads a set R′ ≠ M, the marker becomes
  M ∪ R′, and the new answer is stored under R′. An entry stored under a set other than the marker's is
  never found again (the set is part of its key) and ages out. So an answer is served only to a request
  whose values agree with the run's on every fact that run read, whatever the marker says. An endpoint
  that reads the time only on some branches is handled by the same rule.

**Why this is sound.** It is sound exactly when every route by which an endpoint can learn the corridor
or the grant sets the bit. The leaf note's table already lists every public read of `Invocation`.
Building this re-checks every row, and a test fails when a public method of `Invocation` is missing from
the classification.

**What it buys.**

- A leaf that never reads the time is shared across corridors and with live reads. Today it is split by
  corridor.
- A leaf that reads its grant is shared between chains that give it the same grant. Today it is never a
  leaf. The confinement case that ledger #4844's review caught stays correct: a confined read gets no
  grant, so it keys differently from the root's and is never served the root's answer.
- The base key hashes less (no corridor), and a marker costs one more probe only for entries that vary.

**What it does not change.** Composites and the chain's key; failures; streams; eligibility; which
instances keep the chain's key; dependency propagation. The two reads are not threads: nothing cuts the
pinned instant of a corridor, and the grant table is fixed when the kernel is built. They are recorded
on the entry, not in its dependency set.

**Readouts.** `urn:kernel:cache` shows what a leaf entry varies on (text: `varies clock,grant` beside the
leaf identity; Turtle: one property per member) and shows a marker as a row of its own. A leaf hit
through a marker carries the trace note it carries today, plus the set. If the Turtle face uses new
terms, that is a vocabulary change: regenerate the context, publish the vocab crate and deploy `/ns`.

**Tests.**

1. A leaf that reads nothing is served under two different pinned corridors and live: one evaluation.
2. A leaf that reads `pinned_now` under corridor A is served again under A, and never under B or live.
3. A leaf that reads `grant` is served to a second chain with the same grant, and not after a confinement
   (no grant) or where the grant differs.
4. An endpoint whose read set depends on its own state (reads the time on one run and not the next) is
   never served an answer computed under a different read set or different values.
5. Every public method of `Invocation` appears in the classification, and every member's setters set it.
6. With the switch off, nothing observable differs (the leaf note's existing check).
7. `examples/leaf_key.rs` gains a point for a leaf that reads the pinned clock (the marker's extra probe)
   and one for a leaf that reads its grant.

**Order.** After ledger #4854, which makes the identity cheap, so each change is measured on its own.
The one-probe index (a bucket per served identity) would make the marker the bucket's head; it stays a
separate decision.

**Upgrade from older versions.** Nothing persisted changes: the cache is in memory. Additive, behind the
existing switch: a patch release, plus the vocab release if the readout adds terms.

## The facts as resources

Status: **built** (ledger #4856, PR #447). First proposed as a later step, built only when
something needed it: a remote peer that should read them, the catalog listing them, or keying
composites by what they reached rather than by the whole chain.

- `urn:kernel:clock`: a `Source` (plus `Meta`) whose answer is the innermost corridor's name,
  pinned instant and kind (`fixed` or `ticking`), or `live` with no instant. Text and Turtle
  (`ik:ClockReading`) faces. It joins `kernel_ops::depends_on_chain`, so it is keyed by the
  chain. Cached only under a fixed corridor; a ticking or live answer is never cached, the rule
  `Invocation::now` keeps.
- `urn:kernel:grant`: a `Source` (plus `Meta`) answering the grant of the endpoint that ISSUED the
  request, never anyone else's: its prefix and scopes, or "no grant" for a top-level request, an
  endpoint no grant covers, or one a confinement answered. Text and Turtle (`ik:GrantReading`)
  faces. No argument names an endpoint. The issuing invocation's own grant rides on the
  sub-request in a crate-private field of `IssueContext`, set by `Invocation` as it issues and
  dropped whenever a context is admitted into a new invocation, so neither a request nor an
  endpoint can set it.
- **Cache key of `urn:kernel:grant`.** The answer is cached, under a key whose capability
  fingerprint is the request's capability combined with the grant's identity (its prefix and its
  capability's fingerprint, or a tag for none). Two issuers with different grants, the same
  capability and the same chain never share an entry. Serving it under the grant AS the capability
  (as `issue_granted` does) was not chosen: two grants with equal scopes and different prefixes
  would share a capability fingerprint and answer different prefixes, and the issuer's own
  capability would no longer be in the key.
- Neither declares a capability: each states the asker's own context, as the accessors do.

A read through either is a sub-request: the run is a composite, the read sits in its dependencies
like any other, and with the leaf key on it takes the chain's key, which already covers the
recorded reads above. The accessors stay as the cheap form: the cost of the resource is one
sub-request per read, which the recorded reads avoid.
