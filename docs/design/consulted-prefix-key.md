# A cache key on the consulted prefix of the chain

Status: **stage 1 built behind a switch** (ledger #4984, stage 1 of
[#548](http://localhost:1062/l/default/item/548); a leaf hit's report and the trace notes,
ledger #4991), off by default:
`Kernel::with_prefix_shadow(true)`. Stage 1 records and measures; it changes nothing that is
served. Whether a later stage serves from a prefix key is decided from the numbers it
produces. Brian, 2026-12-15: "record and measure first; serving must not change."

## What the key is today, and what it over-partitions

A kept answer is keyed on the request id after every rewrite, the capability's fingerprint,
and the fingerprint of the **whole** resolution chain (`Scope::fingerprint`). That is exact
and coarse: two chains that differ only in members the computation never consulted hold two
entries for one answer. [Resolution context](resolution-context.md) calls this "sound and
over-partitioned" and leaves the fix to ledger #548.

A key on the consulted **prefix** of the chain would share those entries. This note states
the rules a prefix must follow to be sound, how stage 1 records it without serving it, and how
a serving stage would look up.

## The consulted order is the walk's order, not the injection order

`Scope::consulted` is the one walk resolution and selection share: the host's corridors
innermost first, then the level stack innermost first, then the confined corridors, then the
root unless the chain is severed. A request is answered by the FIRST member of that walk that
hits, after every member before it missed. So what an answer is a function of is a prefix of
the walk, and the walk's order is the one the prefix must be counted in.

The injection order is a different order. The level stack sits between the host's corridors
and the confined ones although a level is never injected; a confined corridor is consulted
after the levels although it was placed after the host's corridors; and the most recently
injected corridor is consulted first. A prefix counted in injection order would cover members
the walk never reached and miss members it did. `Scope::member_ids` lists the members in walk
order, and `resolve_observed` reports positions in that same order. Three copies of the order
exist (`consulted`, `Scope::members` and `member_ids`), so each is pinned against the walk:
`chain_members_follow_the_consulted_order` pins `members`, and
`member_ids_follow_the_positions_the_walk_reports` pins `member_ids` on a chain of named and
anonymous host corridors, two levels and a confined corridor, and on the same chain open to
the root: the member a name is bound in is the `member_ids` entry at the position the walk
reports its hit at.

## The rules

### R per resolution

For one resolution, `R` is the position (one-based, in consulted order) of the member that
answered. A miss runs off the end of the chain: every member was asked, so the answer to a
miss is a function of the whole chain and is **EXACT**. An exact key covers the whole chain,
never a prefix: a corridor added anywhere could bind the name.

The walk already knows the position. Normal resolution passes a no-op observer to
`resolve_observed`; with the shadow on, the kernel takes the walk through
`resolve_noting_confined`, which now also returns the position of the hit. One walk, as
before: the shadow adds no second traversal.

A stream builtin is answered from the kernel's own space ahead of the chain, so its `R` is
`0`.

### Composition, re-based

A kept answer's `R` is the greatest of its own resolution's `R` and each sub-request's `R`
**re-based** onto the parent's chain. A sub-request runs in the parent's *resolved* scope:
the level stack is replaced by the levels the parent's endpoint was found in
(`Scope::descend`), and a confinement replaces the confined corridors and severs the root.
So the sub-request's positions are not the parent's positions.

Re-basing tags every member of the child's prefix with its position in the requesting chain,
and takes the greatest tag. Members are compared by identity (`MemberId`): a corridor by the
identity it was injected under and whether the host or a confinement placed it, a level by
its name, the root as the root. A member the parent's chain does not have (a level the
parent's endpoint was found in, a corridor the parent's endpoint confined itself to)
contributes nothing: it was reached through the member that answered the parent, which the
parent's own `R` already covers. A member on the chain twice (a level that recurs, not
consecutively) is tagged with its later position, so the result is never short. EXACT is the
OR over the answer and its children.

Why re-basing is needed, the item's example (`a_sub_answer_is_rebased_onto_the_chain_that_issued_it`):
`p` in ⟨N1, N2, C3a⟩ (two levels and a confined corridor) is answered at N2, position 2. Its
endpoint was found in N2, so its sub-request runs in ⟨N2, C3a⟩, and is answered by C3a, the
child's position 2. That is p's position 3. A raw `R` of 2 would key p's answer on the
prefix ⟨N1, N2⟩, which ⟨N1, N2, C3b⟩ shares, and there a fresh evaluation differs (C3b
binds the child's name to something else). Re-based, p's `R` is 3 and the two never share.

### A cache hit contributes the `R` stored with its entry

A sub-request served from the cache contributes the `R` recorded when its entry was kept,
re-based the same way. Never a re-traversal (the hit does not re-run the computation, so it
cannot observe its sub-requests), and never a mark counted from the chain's **tail**. An
entry's key holds its whole chain's fingerprint, so a hit is always in the very chain the
entry was kept in, and a count from the head names the same members it named then. A count
from the **tail** ("all but the last k members") names members only relative to a chain's
length, and re-basing hands the count to a chain of another length: the item's example is an
entry kept in ⟨A, X, Z⟩ with `R` 2, hit as a child in ⟨A, X⟩, which must give the parent
`R` 3, not 2. Stage 1 stores `R` counted from the head, with the entry's key, and re-bases
the members it names. Pinned by
`a_hit_reports_the_prefix_stored_with_its_entry`: the second parent's child is a hit, and the
parent records exactly the `R` the first parent's computation did. Its child's `R` equals the
child's chain length, so two more tests take a child `R` SHORTER than its chain:
`a_hit_is_rebased_from_the_head_of_its_entry_chain` (an entry `x` kept in ⟨A, X⟩ with `R` 2,
then `p` in ⟨N, A, X⟩ answered at A with `x` a hit: `p`'s `R` is 3, not the raw 2) and
`a_hit_is_never_counted_from_the_tail` (an entry kept in ⟨H, root⟩ with `R` 1, then a parent
in ⟨H, L, root⟩ answered at H with the entry a hit: `R` 1, where the tail mark, one member
left, read against the parent's chain of three would say 2).

### Answers that need the whole chain stay EXACT

- `Meta`: its description and any transreption of it read the resolved scope, and it states
  the grant the endpoint would run under (`a_meta_is_exact`).
- Selection: `select_transreptor`, `select_transreptor_with` and `select_action` walk every
  member of the chain (`Scope::view`), so an invocation that called one is EXACT.
- Kernel operations: one whose subject includes the chain (`kernel_ops::depends_on_chain`) is
  EXACT. Stage 1 also reports every kernel operation a sub-request reaches as EXACT, which is
  conservative for the ones keyed with no chain at all.
- A failure, a sub-request whose issuer is not this kernel, and an entry the shadow did
  not record report no prefix, and a parent counts that as EXACT. (A leaf hit did too until
  ledger #4991; it now reports its own resolution's position, below.)

### A leaf hit reports its own resolution's position

A hit on a leaf entry (ledger #4844) reports `Reached { r: consulted_at, exact: false }`:
the position plus one of the member that answered the request's OWN resolution in the
chain it was issued in, read as members of that chain and re-based by the parent like any
sub-answer. Resolution runs in `prepare`, before the cache lookup, so the position is known
on a hit. A leaf entry is kept only for a run that issued no sub-request (leafness is
observed per request), so its `R` is exactly its own resolution's. A stream builtin reports
`0`, as when computed. A resolution with no position (none reaches a hit today) stays EXACT.

Why that is sound, in two parts.

**What the leaf key holds, and what no other member can change.** The leaf key
(`crate::leaf`) holds the settled request identity (canonical target, verb, every argument
by content), the capability fingerprint, the endpoint instance's identity (a token never
reused, with the generation `endpoint_reloaded` rotates), the grammar bindings the endpoint
reads, the threads of any session space on the route, and, behind the marker, the values of
the context the run READ (`ContextReads`: the innermost temporal corridor, the grant). Of the
requesting chain, the answer is then a function only of what made the request reach THIS
instance with THESE bindings, which is the walk up to the member that answered: every member
before it missed (and a dynamic one that missed hangs the answer from its thread), and the
member that answered supplied the instance. A member after it is never asked: the walk stops
at the first hit, and the run issued no sub-request and made no selection that could reach
it (either would have made the run a composite, stored under the chain's key). The temporal
corridor is the one context read that can sit anywhere in the chain; the prefix fingerprint
already hashes the chain's pinned instant wherever its corridor sits, so a parent keyed on a
prefix keeps what the leaf varied on. Pinned by
`a_composite_over_a_leaf_hit_reports_the_leaf_position` (⟨A, X, Z, root⟩, `p` at A over a
leaf at X: `R` 2 of 4, the same with the leaf key off, where the leaf is computed, as on,
where it is a leaf hit) and `a_leaf_hit_is_rebased_onto_the_chain_that_issued_it` (the
re-basing example above, with the child a leaf hit: `R` 3, not the raw 2).

**The grants case.** A leaf's authority can depend on a fact beyond `R`: an endpoint
answering from a level runs with the host's grant only on a chain with no confinement, and
the confined corridors are walked after the levels. The leaf report carries members only,
and needs nothing more, for the reason the section on grants gives for any sub-answer: the
leaf's sub-request runs in the parent's resolved scope, which inherits the confinement
(`descend` keeps it), so the bit that decided the leaf's grant is the same bit the parent's
prefix fingerprint hashes whenever grants are declared. A confinement the parent's endpoint
added itself is the parent's computation, which its own `R` covers. So the leaf report is
not kept EXACT when grants are declared. When the leaf IS the top request, its hit is not
recorded at all (the shadow records kept answers); its kept computation was recorded with
the bit as any answer is. Pinned by
`a_leaf_hit_under_a_confinement_beyond_r_splits_when_grants_are_declared`: `p` over a leaf
hit that reads its grant, in ⟨A, L, C⟩ (no grant, answers `none`) and ⟨A, L, root⟩ (the
grant, answers `granted`), each `R` 2: with grants declared the two never share; with none
declared they answer alike and share.

### Time

A run reads the chain's clock without resolving anything (`Invocation::now`,
`clock_pinned`). The prefix fingerprint therefore hashes the chain's pinned instant (and
whether its clock is fixed) whenever the chain carries one, wherever its temporal corridor
sits. That keeps exactly what the whole key keeps of time.

### The names of the contexts that cross

A run reads the names of the chain's corridors marked as crossing a mount without resolving
anything either (`Invocation::crossing_contexts`, ledger #5659). It is a second case of the
rule for the clock: the prefix fingerprint hashes those names, in stacking order, whenever the
chain marks one, wherever the marked corridor sits. Two chains that differ only in an outer
marked corridor therefore never share a prefix key. A chain that marks none hashes what it
hashed before.

### Grants: whether the chain is confined

Whether an endpoint runs with the host's grant (ledger #3769) is decided by more than the
member that answered. `Scope::resolve_noting_confined` withholds the grant from an endpoint
found anywhere but the host's corridors on a chain that carries a confinement: the confined
corridor itself, and also every level, since a confinement empties the level stack. The
confined corridors are consulted AFTER the levels, so for an answer from a level that fact
lies beyond `R`. ⟨host A, level L, confined C⟩ (no grant) and ⟨host A, level L, root⟩ (the
grant) are both answered at L, position 2, yet the endpoint at L runs with different
authority there, and a prefix key on ⟨A, L⟩ alone would share answers that differ (review of
PR 451).

So when the kernel declares grants, the prefix fingerprint also hashes one bit: whether the
chain carries a confinement, whatever `R` is. Of the two ways to cover the fact, this one was
chosen over extending `R` to the first confined member:

- It is what decides the grant. With grants declared, the grant of an endpoint answering
  at a level or the root depends on that bit and on nothing else past `R`; the confined
  corridor's identity is irrelevant to it. Extending `R` would also hash the corridor's
  identity and every member between, splitting chains a grant cannot tell apart.
- It also covers the sub-requests. A sub-request runs in a scope that inherits the
  confinement (`descend` keeps it), so a child's grant is decided by the same bit, also
  beyond the parent's `R`. One bit on the parent's key covers every descendant's grant
  decision that the parent's chain makes; a confinement a child adds itself is the child's
  computation, which the parent's own `R` covers.
- It is cheap and changes nothing when grants are not declared: then no endpoint receives a
  grant, the bit decides nothing, and it is not hashed, so a confined and an open chain that
  agree on the prefix still share.

The bit is coarser than the per-resolution `chosen` flag (a hit in a host corridor of a
confined chain gets the grant like one in an open chain, yet the two no longer share), and
that is the price of covering the sub-requests: `chosen` describes only the request's own
resolution. Grants cannot change once the kernel has served a request (ledger #4959 refuses
it), so the bit is stable for a kernel's life. Pinned by
`a_confinement_beyond_r_splits_the_prefix_when_grants_are_declared`: with a grant declared,
the two chains above keep two prefix keys and share nothing; without one, they share.

## Stage 1: the shadow

With `Kernel::with_prefix_shadow(true)`:

1. The kernel records each request's own `R` from the walk.
2. Each invocation folds in what its sub-answers report (`Dependencies::consulted`, beside
   `reach` and `clean` on the channel a sub-answer already reports through), as members of
   the chain the sub-request was issued in. A selection marks it EXACT.
3. When the answer is computed, the kernel re-bases the children's members onto the
   request's chain and takes the greatest of them and its own `R`.
4. For every answer it keeps, it computes the prefix fingerprint `fp(R)`
   (`Scope::prefix_fingerprint`) beside the real key and records `(request, capability,
   fp(R))` against the whole key. A later hit on that entry reads its `R` from there.
5. It counts, and exposes on `Kernel::prefix_shadow_counts` and the `urn:kernel:cache` text
   face (a `prefix shadow` line, printed only with the switch on):
   - `kept`, and of those `exact`;
   - `shared` (*would share*): kept answers whose prefix key was already recorded under
     another whole-chain key whose entry the cache would still serve, the answers a prefix
     key would have shared (ledger #5171). The check is `Cache::probe`, so an earlier entry
     that a cut invalidated, that expired by time, or that was evicted for capacity stops a
     share;
   - `consulted_members` against `chain_members`: per kept answer, the consulted closure's
     size against the chain's length, summed;
   - `whole_keys` against `prefix_keys`: the entries a prefix key would not have held;
   - `untracked`: kept answers past the table's bound (`SHADOW_KEYS`, 65,536 whole keys),
     whose later hits count as EXACT.

No lookup, no store and no answer changes. Pinned by
`the_shadow_changes_nothing_that_is_served`, and by the whole test suite run with the shadow
forced on (the pull request reports that run). The trace gains two notes, below, and nothing
else.

### What one request recorded: three trace notes

The trace is the kernel's public per-request face, so the shadow reports there, and only
with the switch on (ledger #4991). On every answer's span, computed or served, under the
chain's key or the leaf key:

- `PREFIX_NOTE` (`"prefix"`): `R` and the chain's length, `R/length` (`2/4`), or
  `exact/length` (`exact/4`; ledger #5008, before which it was the bare word `exact`). The
  length is the same in both forms. A computed answer prints the `R` it computed; a
  chain-key hit the `R` kept with its entry (`exact/length` when the shadow did not record
  it); a leaf hit its own resolution's.
- `ENTERED_NOTE` (`"entered"`): the members the request's OWN walk entered, in walk order,
  by the labels the `scope` note uses (a named corridor's IRI, `_:{n}`, `@` and a level's
  name, `root`), up to and including the member that answered, without a member a sealed
  name was walked past; `none` for a stream builtin. This request's walk only: `prefix` is
  the whole closure, sub-requests included.
- `KEPT_NOTE` (`"kept"`, ledger #5008): on a computed answer's span only, when the kernel
  kept the answer, which is the event the shadow records: `chain` when it was kept under the
  chain's key, `leaf` under the leaf key. A served answer never carries it (the span that
  computed it did), nor does an answer the kernel did not keep (that span carries
  `uncached`), nor a failure.

An example, from `the_trace_says_what_each_answer_consulted_and_entered` (⟨A, X, Z, root⟩,
A binding `p` over `urn:leaf` and `f`, which catches a miss; X binding the leaf; the leaf
key on, the leaf already seen twice), one row per span as `target [hit]: prefix, entered, kept`:

```text
urn:leaf [hit]  prefix 2/4      entered urn:ctx:a urn:ctx:x               (a leaf hit, under p)
urn:p           prefix 2/4      entered urn:ctx:a            kept chain   (computed)
urn:p    [hit]  prefix 2/4      entered urn:ctx:a                         (a chain-key hit)
urn:absent      (a failure: no note)
urn:f           prefix exact/4  entered urn:ctx:a            kept chain   (EXACT: the miss needed every member)
```

A failure's span and a kernel operation's carry none of them: a failure reports no prefix
to its parent (EXACT), and a kernel operation is answered ahead of the chain. `R` stays
crate-private (`Reached`, `Kernel::prefix_reached` under `cfg(test)`): the note is the
public face, so a harness reads each request's record from its span rather than by
differencing `prefix_shadow_counts` around every sub-request. With the shadow off no note
is added and the events are otherwise identical, pinned by
`the_trace_notes_appear_only_with_the_shadow_on`.

With the switch off the kernel holds `None`, and the hit path pays one branch on it; the walk
is the one it always was unless grants are declared.

## A serving stage, if the numbers justify one

**Two requirements stage 1 pins, which serving must keep** (ledger #5008). First, on a hit
`R` is taken from the record stored with the entry and re-based onto the issuer's chain; it
is never re-derived from the hitting request's own position, and never counted from the
chain's tail (`a_hit_reports_the_prefix_stored_with_its_entry`,
`a_hit_is_rebased_from_the_head_of_its_entry_chain`, `a_hit_is_never_counted_from_the_tail`).
Second, an EXACT entry matches only a chain of the same length: an answer whose resolution
ran off the end of its chain consulted every member and the end itself, so a longer chain
that agrees on every member it has may still answer differently
(`an_exact_entry_is_never_shared_with_a_longer_chain`, where ⟨A, X⟩ and ⟨A, X, Y⟩ share
their first two members' fingerprint). The shadow keeps the second by keying an EXACT
answer on its whole chain's fingerprint; a serving stage that keyed it on a prefix instead
would serve the short chain's fallback to the long one.

The lookup would follow the leaf key's two-stage lookup (ledger #4855), its precedent: a
**marker** under `(request, capability)` lists the `R` values seen for that request and
capability, at most a few, and the lookup makes at most that many probes, one per `R`, each
under `(request, capability, fp(R))` computed from the requesting chain. A probe that hits is
served. An EXACT answer is stored under its whole key and found by the probe the marker lists
for it. The marker only grows, as the leaf marker does, and its bound is the number of
distinct `R` values a request is answered at, which is small: the chain is short.

The store keeps the whole key's answer under the prefix key instead, so the number of
entries falls by exactly the `whole_keys - prefix_keys` stage 1 counts.

**The cone.** Cone validity (ledger #4681) builds its sets for the chain's key, and today
it refuses every key that is not the chain's: the leaf key is off whenever the cone decides
validity. A serving stage must do the same (prefix key off under the cone), or build the
cone's sets for the prefix key. Stage 1 serves nothing, so it runs under the cone unchanged.

## "Same name, same doors"

A prefix key shares an answer between two chains that agree on the members the answer
consulted, by **name**: a corridor's claimed identity, a level's name. It relies on the claim
every name in the chain already makes (`Scope` docs, "A corridor's name is a claim"): two
members under one name have the same doors. The whole-chain fingerprint relies on that claim
too; the prefix key relies on it for fewer members.

The claim is safe for an **immutable** space that carries no thread: its doors never change,
so the same name names the same doors for as long as the name lives. A mutable space hangs
its answers from its thread (`Threaded`, `dynamic::MissRecord`): a swap cuts the thread and
every answer that consulted it, under any key. The prefix adds one case to think through: a
member *after* the prefix that later binds the name changes nothing, because the walk stops
at the member that answered and never reaches it.

## What stage 1 measured

Release build, 16 cores, 2026-12-15, the median of each bench's own repetitions.

**The switch off costs nothing measurable.** `examples/hot_path.rs`, ns per request,
before this change (main at `b89eecf`) and after it with the switch off (two runs), and with
`HOT_PATH_PREFIX_SHADOW=1` (two runs):

| point | before | off | on |
|---|---:|---:|---:|
| chain 64, not stored | 2223 | 2204, 2176 | 2304, 2295 |
| chain 64, stored | 3009 | 3010, 2970 | 3444, 3492 |
| chain 1000, stored | 3184 | 3143, 2972 | 3451, 3499 |
| hit at depth 1 | 979 | 925, 851 | 960, 963 |
| hit at depth 32 | 981 | 925, 873 | 974, 962 |
| Ackermann A(3,10) | 4103 | 4043, 3902 | 4385, 4399 |

On, a stored answer pays about 450 ns (the member list, the prefix hash and the table's
lock), a hit about 50 to 100 ns (its stored `R` and the member list it reports). That is a
measurement's cost, paid only by a host that asks for the numbers.

**On the existing benches a prefix key would share nothing.** `examples/leaf_key.rs` with
`LEAF_KEY_PREFIX_SHADOW=1` runs its edit stream (leaves read in the empty chain and inside one
of four rotating corridors, composites over them, an edit between passes) with the shadow on:

```text
prefix shadow  kept 1208, exact 0, would share 0; consulted 2056 of 2056 chain members; 85 whole keys, 85 prefix keys
```

With the leaf key on as well (ledger #4991; the example now runs that case too), 2026-12-16:

```text
prefix shadow  kept 361, exact 0, would share 0; consulted 362 of 362 chain members; 26 whole keys, 26 prefix keys
```

Before a leaf hit reported its position, the same run said `exact 145`: every composite over
a leaf hit. The leaf-key-off line is unchanged, byte for byte.

Every answer consulted its whole chain. That is the walk's order at work, not a defect: the
host's corridors are consulted FIRST, so an answer the root gives is a function of every
corridor ahead of it, each of which missed. A prefix shares only where the member that
answered sits ahead of the members two chains differ in: an inner corridor that answers
ahead of differing outer ones (the `with_prefix_shadow` example), or a level that answers ahead
of corridors placed after it, or of a confinement when the host declares no grants. The hot path's kernels resolve in the empty
chain, where the prefix is the root and nothing can differ.

So the decision on a serving stage waits on the same counts from a real host (gonk, the cli),
where levels and corridors are in use: the shape that would pay is many chains sharing their
inner members and differing behind the member that answers. If a host's corridors are mostly
"miss, then the root", the counts will say so, and a prefix key is not worth building.

## A notebook-shaped workload

In this synthetic run, 420 composite candidates could share after cuts, even with the leaf
key on. The shadow reports 560/968 with the leaf key off and 421/829 with it on, but
those totals also include leaf candidates, as broken down below.

The public `ikigai-notebook` design puts each notebook's corpus in a corridor and each
person's workspaces, trail and private overlay in a person space. The person space is a
view under the viewer's authority, not an authority grant; a corridor only clamps. A
person must not shadow a corpus or sealed name. Person names occupy their own namespace.
With person first, a person space could intercept both corpus and sealed names, including
source declarations and the citation check. With corpus first, it can answer corpus names
before the person is consulted; a person can still answer its own names, and could shadow
any unsealed root or level name that the corpus misses. The host must enforce the namespace
restriction on the person space, including names absent from the corpus: ordering alone is
not a security boundary. Host-injected corridors can stand in for host-sealed names, so
sealing alone does not constrain an untrusted injected person space either.

For these independent reasons, this spike recommends that the notebook put the corpus
ahead of the person. The example builds named corridors with
`Scope::empty().with_named(person_id, person).with_named(corpus_id, corpus)`; an
anonymous corridor created with `with` on a space that claims no id never shares. This
spike recommends placing sealed verdicts, source declarations, citation check, node kinds
and roots in the corpus corridor, ahead of the person, rather than in a level behind it.
The host must control that corridor and its bindings, enforce the person namespace and
ensure a missing sealed name cannot fall through to the person. A page cannot widen a
source's reads. Visibility selects the named graph for a note; the store must never be given
a graph name the caller lacks authority to read. The synthetic example measures the order;
it does not implement or validate these security controls.

This spike recommends granting the caller a role's graph-read scopes (reader, editor, or the named anonymous role),
and carry identity in the host-selected person corridor. This keeps grant lists bounded by
roles and allows revoking a person's session or role assignment without changing every other
person's capability; audit records still need the authenticated person and role, not merely
the shared capability. Revocation requires the host to reject or expire existing sessions;
changing an assignment does not retract an already issued capability by itself. Different
visibility grants require different capabilities and cannot share. A per-person principal in
the capability also splits the fingerprint. The model does not authorize reading another
person's overlay by possessing the role.

`cargo run --release -p ikigai-core --example notebook_prefix`, Linux x86-64, rustc
1.100.1, 2026-12-18, one run. Eight person corridors issue four views for each of 20
passes. The page reads a passage; the entity reads a neighborhood which reads the passage.
The other two views also read the current person's trail. A corpus edit cuts the passage's
thread between passes. All requests use the same reader capability and live clock, and the
host grants switch is set both ways. No chain is confined and no endpoint uses its grant,
so the grants-on case cannot differ here. The role is a synthetic scope, not a real store
authorization check. Each composition performs 100 BLAKE3 rounds as synthetic compute;
this is not a measurement of notebook rendering or graph queries.

```text
leaf false, grants false: prefix shadow  kept 968, exact 0, would share 560; consulted 1296 of 2904 chain members; 56 whole keys, 28 prefix keys; untracked 0
leaf false, grants true: prefix shadow  kept 968, exact 0, would share 560; consulted 1296 of 2904 chain members; 56 whole keys, 28 prefix keys; untracked 0
leaf true, grants false: prefix shadow  kept 829, exact 0, would share 421; consulted 1157 of 2487 chain members; 50 whole keys, 28 prefix keys; untracked 0
leaf true, grants true: prefix shadow  kept 829, exact 0, would share 421; consulted 1157 of 2487 chain members; 50 whole keys, 28 prefix keys; untracked 0
```

The shadow's 560/968 (57.9%) with the leaf key off breaks down into 420 composite
candidates (page, entity and neighborhood: three kinds × seven later people × 20 passes)
and 140 passage leaf candidates. The leaf key already covers the passage. With the leaf key
on, 421/829 (50.8%) breaks down into the same 420 composites and one passage leaf. The
remaining passage is the first after the first cut; later passages hit the leaf cache before
the shadow records them.

Stale records are no longer counted (ledger #5171). Before, the shadow reported 636/968 and
497/829, which included 76 shares that were first recomputations after edits (four kinds ×
person 0 × 19 cuts): each matched a prefix record from before the cut, and a serving cache
would have dropped that answer on the cut. The shadow now asks the cache whether the entry
under each earlier whole-chain key would still be served (`Cache::probe`), and counts a
share only against one that would. A cut, or the lazy eviction that follows it, makes the
record stale; because the check is the cache's own probe, an earlier entry that expired by
time or was evicted for capacity also stops a share, not only a cut. The fix removes the 76
in both configurations (636 to 560, 497 to 421). These are shadow counts, not measured
serving hits.

The staleness check costs one cache probe per earlier whole-chain key under the same prefix,
paid only when another chain records under that prefix, so it is timed on this workload,
where the prefixes are shared. `NOTEBOOK_PREFIX_TIME=1 cargo run --release -p ikigai-core
--example notebook_prefix` runs the whole workload with the shadow off and on, alternating,
21 times each, and reports the difference of the medians over the kept answers. Seven runs
each of the example built on main before the fix and after it, alternating, on an Intel Core
i7-11800H, Linux x86-64, rustc 1.100.1, 2026-12-20; the medians of the seven, in ns per kept
answer:

| leaf key, grants | before | after | change |
|---|---:|---:|---:|
| off, off | 652 | 735 | +83 |
| off, on | 678 | 742 | +64 |
| on, off | 706 | 816 | +110 |
| on, on | 667 | 785 | +118 |

That is a regression of 64–118 ns per kept answer (9–18%) in the shadow's own overhead.
The run-to-run spread is 633–780 ns before and 650–871 ns after, and every configuration's
slowest run before is faster than its median after. The shadow is off by default, so a host
that does not ask for the numbers pays nothing.

For a conservative estimate, count only the seven later persons' pure page and entity
views: 140 of each over the 20 passes. These candidates are counted by the example's loop
(`p > 0 && i < 2`), not read from the shadow. The first person recomputes each after a
cut. The example times each composition's own work after its subrequests finish; the mean
page and entity times were respectively 5.56 and 5.48 µs (leaf off, grants off), 4.97 and
4.94 µs (off, on), 4.92 and 4.93 µs (on, off), and 4.90 and 4.91 µs (on, on). The
estimated exclusive compute avoided is respectively 1546.0, 1387.7, 1379.1 and 1373.5 µs.
The neighborhood averaged 4.90–5.56 µs per computation, but adding its potential savings
to the top-level estimate would require modeling which nested lookups a serving cache
actually avoids. The estimate excludes subrequest and lookup costs; it is not a measured
end-to-end speedup. The work is synthetic and timings vary.

PR 464 estimated stage-2 costs before measuring the individual operations. As an
illustration, suppose each kept answer triggers a lookup and only valid shadow candidates
hit: with leaf off, 968 − 420 − 140 = 408 misses; with it on, 829 − 420 − 1 = 408
misses. Assume one marker read and up to `k = 3` probes per miss, each probe requiring a
prefix hash and table lookup, and assume 0.1–1 µs for each marker read or probe. That
illustrative range is roughly 408 × (0.2–4) µs, or 82–1632 µs, against the roughly
1374–1546 µs of top-level composite compute above. The measurements below replace the assumed prices.
The 408 misses remain hypothetical. Serving can change the lookup stream, `k`, and the
leaf-key interaction. The shadow's approximately 450 ns per stored
answer is its own overhead, not a measurement of a stage-2 miss.

Pure pages, entities and neighborhoods have a corpus-only consulted closure and can share;
the trail-bearing page and entity reach the varying person corridor and cannot. The leaf
key already shares the passage and changes the counts, but the pure composites still have
sharing opportunities. Different person-specific capability fingerprints or pinned instants
would prevent sharing even for a pure composition; this run does not measure those variants.
Recommendation for ledger #4986: **keep deferring** serving until an actual notebook workload
measures composite cost, invalidation, role distribution, pinned instants, and stage-2 miss
cost. This spike establishes a plausible shape, including with the leaf key enabled, but
neither builds the host nor measures a serving implementation.

### Measured cost of a consulted-prefix miss

**The measured miss cost alone would not erase the estimated saving.** For PR 464's
one to three probes, the whole-miss medians below give 408 × 170.4–636.8 ns, or
about **70–260 µs** across table sizes. Even the slowest three-probe batch averaged
639.4 ns per miss, or 261 µs for 408. Compare that with the original 1374–1546 µs
of avoidable compute, or 1776–2711 µs from one run of `notebook_prefix` in the same
build as these measurements. The five-probe stress case reaches 571 µs at the largest
table's median. These figures leave out hits, synchronization, validity checks and
invalidation. They do not establish an end-to-end speedup.

Run `cargo run --release -p ikigai-core --example prefix_miss`. Measured 2026-12-20
on an Apple M5 Pro, macOS 27.2.1 arm64, rustc 1.100.1 (20ddd0171). Each cell gives
**median nanoseconds per operation (minimum–maximum)** across 11 batches of 32,768
operations after one warm-up batch. Column headings give entries in each table.

| Operation | 100 | 10,000 | 1,000,000 |
|---|---:|---:|---:|
| Marker read | 24.0 (24.0–24.5) | 14.1 (13.9–14.8) | 53.1 (52.8–54.6) |
| Probe at length 1 | 166.9 (158.5–225.4) | 151.5 (149.4–152.0) | 155.8 (153.2–161.4) |
| Probe at length 2 | 178.3 (175.5–181.1) | 168.9 (167.1–169.9) | 173.6 (170.9–174.9) |
| Probe at length 3 | 177.2 (175.9–180.3) | 173.1 (170.5–174.7) | 179.4 (177.5–230.8) |
| Probe at length 4 | 282.2 (279.9–284.7) | 278.8 (269.6–284.9) | 282.5 (279.8–283.8) |
| Probe at length 5 | 288.1 (285.7–290.8) | 278.2 (272.7–281.6) | 286.9 (284.5–288.5) |
| Miss with 1 probe | 176.5 (174.5–178.1) | 170.4 (169.4–172.9) | 280.6 (277.7–290.1) |
| Miss with 2 probes | 359.7 (358.0–362.9) | 344.3 (341.3–346.3) | 456.7 (453.2–477.4) |
| Miss with 3 probes | 542.1 (539.1–544.6) | 523.0 (520.7–531.3) | 636.8 (631.6–639.4) |
| Miss with 5 probes | 1274.7 (1270.2–1320.9) | 1243.1 (1237.9–1317.0) | 1399.0 (1389.2–1425.8) |

The example reads two private `HashMap`s. A marker maps a request ID and capability
fingerprint to candidate lengths. The prefix table adds the fingerprint produced by
the same `Scope::prefix_fingerprint` that `Kernel::with_prefix_shadow(true)` uses.
Request IDs and a fixed capability fingerprint are ready before timing. Each target
has a marker and a stored prefix for a different corpus. A standalone marker read
checks presence. Each standalone probe hashes the first `r` members and checks the
prefix table. A whole miss reads the marker and tries lengths 1 through `k` in order.
It is timed directly, so separate operation medians need not add up.

The chain has a named corpus, a named person and the root, with grants off and no
pinned instant. Lengths four and five and the entire five-probe miss use two more
outer corridors. Chain length matters even for short prefixes because the fingerprint
routine collects all member IDs before taking the first `r`. These are single-threaded
batch averages with no answers stored or served.
