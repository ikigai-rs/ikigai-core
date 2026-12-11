# Deletion records: an approved, attributed record before bytes are removed

**Status:** proposed (ledger #4925). This is a design note only; nothing in `src/` changes. The
decisions for Brian are at the end.

**Source.** The RecordWeb drafts: before a record's bytes are removed, a finalized
deletion record states who approved the removal, when, and on what basis. It also says which
regime applies. A deleted name then resolves to that record, not to nothing.

Links into ikigai-ledger are pinned to
[`e936e73`](https://github.com/ikigai-rs/ikigai-ledger/tree/e936e73bdaf4e8e31f51e1146d930c80df701f92),
abbreviated `L` below. Links into this repository are relative.

## What exists today

The ledger already records deletions, and this design extends that record rather than adding a
second one.

- **Delete** (`urn:iki:ledger:{ledger}:item:{id}`, the `ActionSpec::new(Verb::Delete)` in
  [L `src/endpoints.rs:3269`](https://github.com/ikigai-rs/ikigai-ledger/blob/e936e73bdaf4e8e31f51e1146d930c80df701f92/src/endpoints.rs#L3269),
  capability `urn:cap:ledger:delete:*`). It moves the item's quads, its comments and the edges
  pointing at it to the graveyard graph `urn:iki:ledger:graph:{ledger}:deleted`. It writes a
  tombstone at `urn:iki:ledger:{ledger}:tombstone:{id}`
  ([L `src/ledger.rs:282`](https://github.com/ikigai-rs/ikigai-ledger/blob/e936e73bdaf4e8e31f51e1146d930c80df701f92/src/ledger.rs#L282)),
  typed `ledger:Tombstone`. The tombstone carries:
  - the item (`ledger:deletedItem`) and its number;
  - the time, as `prov:invalidatedAtTime`;
  - `ledger:recoverable true`;
  - the quad count, and the sha256 of exactly the rows removed (`sign:contentHash`);
  - the free-text reason, if one was given;
  - the committer and the author (the attribution in `src/attribution.rs`);
  - the item's key, if it had one.

  The graveyard is written first and the live graph last, so the live graph is the commit
  point ([L `src/endpoints.rs:3786`](https://github.com/ikigai-rs/ikigai-ledger/blob/e936e73bdaf4e8e31f51e1146d930c80df701f92/src/endpoints.rs#L3786)).
- **Purge** (`urn:iki:ledger:{ledger}:purge`, Delete, capability `urn:cap:ledger:purge:*`, the
  narrowest grant in the module). It destroys the content in both graphs, whether the item is
  live or was deleted earlier, and keeps the tombstone. On the tombstone it sets `recoverable`
  to false and adds `ledger:purgedAt`, plus `ledger:purgeReason` and `ledger:purgedBy` when
  given ([L `src/endpoints.rs:4164`](https://github.com/ikigai-rs/ikigai-ledger/blob/e936e73bdaf4e8e31f51e1146d930c80df701f92/src/endpoints.rs#L4164)).
  A deleted item is named by its number, its opaque id or its IRI, and it is found through the
  tombstone.
- **Reading a deleted item** answers `Error::NotFound("no ledger item at …")` (`require_item`,
  [L `src/endpoints.rs:1174`](https://github.com/ikigai-rs/ikigai-ledger/blob/e936e73bdaf4e8e31f51e1146d930c80df701f92/src/endpoints.rs#L1174)).
  This is the same answer as a name that never existed. The tombstone is data, but no resource
  serves it.
- **The store** writes no record of a removal that this note found. Its removals are SPARQL
  updates through its update doors.

The tombstone already answers *what* was removed, *when*, *by whom* and *how much*. The
RecordWeb drafts add four things it lacks:

1. a **regime**;
2. a **controlled basis** rather than free text alone;
3. an **approver**, distinct from the requester and from the principal who ran the delete;
4. **finalization**: approval comes before any bytes are destroyed, and is not added after.

## The record

A **deletion record** is the module's existing tombstone, extended. The core vocabulary adds a
class, `ik:DeletionRecord`, and the ledger's tombstone is typed both `ledger:Tombstone` and
`ik:DeletionRecord`. There is no second resource and no second copy of who did what.

### Its name, and how a reader finds it

There is no `;` path grammar (`;` is parsed only in media types), so the record gets an
ordinary name. The name is singular and type-first, with keyed partitions:

- **In the ledger**, the existing `urn:iki:ledger:{ledger}:tombstone:{id}`. It is already
  type-first and keyed by the item's opaque id, it is already in stored data, and keyed
  appends already point at it. Renaming it would mean migrating every tombstone for no gain.
  The design binds a Source to it, which does not exist today.
- **In a module without a tombstone** (the store first):
  `{module-prefix}:deletion-record:subject:{key}`, where `{key}` is the same opaque key the
  subject's own name ends in. For example, `urn:iki:store:deletion-record:subject:{graph-key}`.

A reader of the deleted name finds the record in two ways. Neither needs a core change:

1. **By derivation.** The record's name is a pure function of the subject's name in the
   module's grammar. In the ledger, `item:{id}` maps to `tombstone:{id}`. The module's
   description states the mapping, so a client never guesses it.
2. **From the answer.** The deleted name answers `Error::Gone`, and its message names the
   record's IRI (see below).

### Fields

The record changes state, append-only. Each field is written at most once and never changed or
removed afterward. There are two exceptions: `ledger:recoverable`, described in the table, and
the field removal that a `RecordRemoved` purge makes in its own update. Approvals are separate nodes, each written once.

On the record (the tombstone):

| Field | Exists today? | Meaning |
| --- | --- | --- |
| `ledger:deletedItem` (generic: `ik:subject`) | yes | The removed name. It is never the content. |
| `ledger:number`, `ledger:key` | yes | The item's number and key. They are names, but `record-removed` drops them (see below). |
| `prov:invalidatedAtTime` | yes | When the subject left the live graph. |
| `ledger:committer`, `ledger:author` | yes | Who ran the delete, and for whom. This is the deleter, not the approver. |
| `ledger:reason` | yes | The delete's free text. |
| `ledger:quadCount`, `sign:contentHash` | yes | How much was removed, and its digest. |
| `ledger:recoverable` | yes | `true` after Delete, and `false` after purge. This is the one existing field that is rewritten. It stays as it is, as state derived from `purgedAt`, and it is the only exception to append-only. |
| `ledger:purgedAt`, `ledger:purgedBy`, `ledger:purgeReason` | yes | The purge's outcome. |
| `ik:approval` | **new** | Links to each approval node, in order. |
| `ik:archived` | **new** | `retained` when the graveyard holds the payload, which is set by Delete. Absent when it never did, as for a purge of a live item. |
| `ik:archiveRemovedAt` | **new** | When the graveyard copy was destroyed. Purge writes it. |

On each approval, at `urn:iki:ledger:{ledger}:tombstone:{id}:approval:{n}`, written once in the
update that finalizes it:

| Field | Meaning |
| --- | --- |
| `ik:regime` | One of `ik:PayloadRemoved`, `ik:RecordRemoved` or `ik:Exempt`. |
| `ik:basis` | A controlled term: `ik:ErasureRequest`, `ik:RetentionExpired`, `ik:CourtOrder`, `ik:OperatorError`, `ik:LegalHold`, `ik:RetentionDuty` or `ik:OtherBasis`. |
| `ik:basisReference` | Optional. A reference to the legal instrument (a ticket, an order number). This is the only free text on an approval. |
| `ik:approvedBy` | The kernel's resolved principal at the approving request (`inv.capability.principal()`). It is never taken from an argument. |
| `ik:approvedAt` | From the kernel's clock, so a pinned clock (`time.md`) is honored. |
| `ik:requestedBy` | Optional. Who asked, when that differs from the approver, as an IRI. It may name someone outside the system, such as a data subject. |

### Lifecycle

1. **Delete** (exists). It moves the payload to the graveyard and writes the tombstone with
   `ik:archived retained`. No bytes are destroyed, so no approval is needed yet.
2. **Approve** (new). This is a Sink on `urn:iki:ledger:{ledger}:tombstone:{id}` that writes
   approval `n` and links it, in one update. A written approval is final. It is refused while
   the item is still live: a delete must come first, so a payload always has a record before
   any of its bytes go.
3. **Purge** (exists, now gated). It requires the latest approval to be `PayloadRemoved` or
   `RecordRemoved`, and otherwise refuses with `Conflict`, naming the record. It then:
   - destroys the graveyard copy and writes `ik:archiveRemovedAt`;
   - writes `purgedAt` and `purgedBy`;
   - for `RecordRemoved`, also removes the fields listed below.

   Its existing order (graveyard first, live graph second) and its retry stay unchanged.
4. **Exempt** is an approval that refuses removal. Purge refuses while it is the latest
   approval. A later approval may follow it, and both stay on the record.

A crash after step 2 leaves an approved record and an intact graveyard, so the purge can
simply run again. A crash inside step 3 is the purge's existing re-runnable state.

### The three regimes

- **`PayloadRemoved`.** The payload is destroyed in both graphs. The record keeps every field
  above.
- **`RecordRemoved`.** The payload is destroyed, and so is the identifying metadata on the
  record. The record then keeps **exactly** these fields:
  - its IRI and types;
  - `ledger:deletedItem` (the opaque item IRI);
  - `prov:invalidatedAtTime`;
  - `ledger:committer` and `ledger:author`;
  - `ledger:recoverable false`;
  - `ledger:purgedAt` and `ledger:purgedBy`;
  - `ik:archived` and `ik:archiveRemovedAt`;
  - `ik:approval` and its approval nodes.

  It drops these fields:
  - `ledger:number` and `ledger:key`;
  - `ledger:reason` and `ledger:purgeReason`, since free text may quote the content;
  - `ledger:quadCount` and `sign:contentHash`, since a digest can confirm a guessed text.

  There are two consequences:
  - `#12` no longer finds the record; only the opaque id does.
  - A keyed append that is replayed afterward files a new item, where today it answers the
    deleted one.
- **`Exempt`.** Nothing is destroyed. The approval states why, using `LegalHold` or
  `RetentionDuty`, so a refusal is as attributable as a removal.

## How a deleted name resolves

`Error::Gone(String)` (`crates/ikigai-core/src/error.rs`) carries a message only. Its JSON face
(`Error::to_json`) is `{"kind":"gone","message":…}`. Across the wire, a remote caller receives it
as `Endpoint`, carrying the displayed message, until the wire taxonomy gains a tag for it. The
message survives either way. It is never cached unless the endpoint calls
`Invocation::failure_expires_at`, which the kernel clamps to its failure ceiling (five minutes
by default). It cannot carry the record. So:

- **Proposed (no core change).** When a tombstone exists, a read of a deleted ledger item
  answers `Gone` instead of today's `NotFound`. The message names the record:
  `gone: urn:iki:ledger:default:item:… was deleted; its record is
  urn:iki:ledger:default:tombstone:…`. A reader that wants the record sources that name, or
  derives it as described above. `Exists` on the item still answers false (`exists.md`). A
  name that never existed still answers `NotFound`. Only the ledger changes here: `require_item`
  checks for a tombstone before it answers.
- **Alternative (core API change).** Give `Gone` a structured record link: a new variant
  `Error::GoneWithRecord { message, record: Iri }`, or a field on a struct-shaped `Gone`. The
  wire body gains `"record"`, and the decoder accepts it. Changing the shape of `Gone` breaks
  every `Error::Gone(m)` pattern downstream, so it would be a major version; a new variant is
  additive only for callers with a wildcard arm. This needs a wire note.
- **Rejected.** A success answer that reports the deletion. A caller that treats success as
  the content would read the record as the item.

### Caching, in kernel terms

- **The old name.** Delete through the item's canonical name cuts that name's dependency
  thread (`exists.md`, "Caching and invalidation"). This evicts every cached Source and Exists
  answer of the item, and every composite that inherited the thread. Aliases (the number, a
  key) must converge on the canonical name for that cut to reach them.

  Purge is issued at `urn:iki:ledger:{ledger}:purge`, not at the item's name, so it must cut
  the item's thread and the record's thread as additional declared threads.
- **The `Gone` answer.** It is not cached: the ledger does not call `failure_expires_at` for
  it. Reads of deleted names are rare, and the answer stays correct without a cut if a record
  is ever restored.
- **The record's answer.** It is cacheable. It depends on the record's own thread. Each write to
  the record cuts that thread: approve is a Sink on the record's name, and purge cuts it
  explicitly as above. Because the record is append-only, a stale cached copy can only lack
  later fields; it is never wrong about an earlier one.

## Capabilities

Each new capability sits next to the existing ones, with the ledger name last, because core
matches a wildcard only as a trailing `*`:

| Action | Declared | Granted for one ledger |
| --- | --- | --- |
| Delete (exists) | `urn:cap:ledger:delete:*` | `urn:cap:ledger:delete:{ledger}` |
| Purge (exists) | `urn:cap:ledger:purge:*` | `urn:cap:ledger:purge:{ledger}` |
| Approve `PayloadRemoved` | `urn:cap:ledger:approve:payload-removed:*` | `urn:cap:ledger:approve:payload-removed:{ledger}` |
| Approve `RecordRemoved` | `urn:cap:ledger:approve:record-removed:*` | `urn:cap:ledger:approve:record-removed:{ledger}` |
| Approve `Exempt` | `urn:cap:ledger:approve:exempt:*` | `urn:cap:ledger:approve:exempt:{ledger}` |

Approve is one resource, with the regime as an argument. Because an argument cannot carry a
capability (see the module's own "Why `purge` is a resource"), the action declares all three
families. The endpoint then enforces the exact token for the regime it is given, as `ledger_for`
already does for the ledger name. A grant of `urn:cap:ledger:approve:*` covers all three
regimes. The approver and the purger may be the same principal, but a host that wants
separation of duties grants them apart.

## Relation to PROV-O and ikigai-log

- **PROV-O.** The tombstone already uses `prov:invalidatedAtTime`, and that stays. The proposed
  vocabulary declares `ik:DeletionRecord rdfs:subClassOf prov:Invalidation`, so a PROV reader
  sees an invalidation and when it happened. The ledger does not write
  `<item> prov:wasInvalidatedBy <activity>`: the item's own triples are gone, and adding one
  back to the live graph would recreate the subject. `ledger:deletedItem` stays the link from
  the record to the subject.

  Approval gets `ik:` terms instead of PROV qualified associations. PROV has no notion of
  approval, and modeling approver and requester as `prov:qualifiedAssociation` nodes with
  `prov:hadRole` would add two nodes per approval only to say what `ik:approvedBy` and
  `ik:requestedBy` say directly.
- **ikigai-log.** A log entry is the time axis (a `prov:Activity` per line), not the record. A
  module that logs a deletion writes one entry naming the record (`record=<iri>`). It copies
  neither the approver nor the basis, so there is one record and the log points to it.
- **Vocabulary.** The terms are `ik:DeletionRecord` and the regime and basis individuals, plus
  these properties: `ik:approval`, `ik:regime`, `ik:basis`, `ik:basisReference`,
  `ik:approvedBy`, `ik:approvedAt`, `ik:requestedBy`, `ik:archived` and `ik:archiveRemovedAt`.
  Adding them changes `crates/ikigai-vocab/src/vocabulary.ttl` and regenerates the context. It
  then needs a vocab publish and a manual `/ns` deploy, which are Brian's.

## Which deletes it covers first

1. **The ledger's purge.** The tombstone, the graveyard and the separate purge authority already
   exist. This design adds the approval resource, the purge gate, the `Gone` answer and the
   Source on the tombstone.
2. **The store.** It has no tombstone, so it would mint
   `urn:iki:store:deletion-record:subject:{key}` with the same fields. This needs its own note
   covering which store removals count (a graph drop, a SPARQL delete).
3. **Other modules** follow by opting in. A module that does not opt in keeps its behavior
   exactly.

Core supplies the vocabulary, the principal and clock reads, and the `Gone` error. The modules
own the removal and the record. Core deletes nothing itself.

## Interaction with an archive

The ledger's `:deleted` graveyard is the archive case.

- A recoverable Delete is an archive: `ik:archived retained`, and no regime yet.
- A removal approval does not claim the bytes are gone. `ik:archiveRemovedAt` and
  `ledger:purgedAt` say that, written by the purge that destroyed them. So a record never states
  a removal that has not happened.
- Under `Exempt`, the graveyard copy stays, and purge refuses.
- A copy outside the module is not covered by the record and is not claimed. This includes a
  host backup and a store snapshot, and a reader is told so in the record's description. A
  future restore must check for a removal approval and refuse. Otherwise it must write a new,
  attributed approval with the regime `Exempt` and basis `OperatorError`, which explains why
  the name is back.

## What this does not do

- It does not decide which regime a law requires. The approving principal does.
- It does not make a record tamper-proof. The record has the store's integrity and the history
  that `constraint-history.md` gives.
- Recording who approved a removal is itself personal data. `ik:approvedBy` is a principal IRI,
  kept for the audit. The record's own retention is a decision below.

## Accessibility

A reader who meets the `Gone` answer gets the record's IRI in the message text, after the word
`gone:`, as `ACCESSIBILITY.md` requires. The record's text face names the regime and the basis in
words (for example, "payload removed, on an erasure request") and not by a code alone. Any
message built from this is reviewed against `ACCESSIBILITY.md` when it is implemented.

## Decisions for Brian

1. **How a deleted name points at its record.**
   - Options: (a) `Gone(String)` with the record's IRI in the message, plus a documented
     name derivation; (b) a new core variant with a structured `record` field, and a wire
     change; (c) a success answer.
   - Recommendation: **(a)**.
   - Argument: it needs no core or wire change. The derivation makes it machine-usable. (b)
     can follow later, additively, if clients need to parse the link; until then, (b) is a
     major version for nothing. (c) misleads every caller that treats success as content.
2. **The record's name.**
   - Options: (a) keep `…:tombstone:{id}` in the ledger, and use
     `{prefix}:deletion-record:subject:{key}` for new modules; (b) rename the ledger's records
     to `…:deletion-record:subject:{id}`.
   - Recommendation: **(a)**.
   - Argument: the tombstone IRI is already singular, type-first and keyed, and it is in
     stored data and keyed-append replay. A rename migrates every ledger, and readers gain
     nothing from it.
3. **Lifecycle.**
   - Options: (a) an append-only record with write-once approval nodes; (b) a write-once
     record, created at approval.
   - Recommendation: **(a)**.
   - Argument: the tombstone already gains fields at purge, and it exists before any approval.
     (b) would either duplicate it or delay it, and both contradict "one record".
4. **What `RecordRemoved` keeps.**
   - Options: (a) the list above, without number, key, free text or digest; (b) the same, but
     keeping the content digest for later proof that a copy is the removed one.
   - Recommendation: **(a)**.
   - Argument: a digest confirms a guessed text, which is exactly what record removal must
     prevent. `PayloadRemoved` keeps the digest for when proof is wanted.
5. **The purge gate.**
   - Options: (a) purge refuses without a removal approval; (b) purge without an approval
     writes one implicitly, from the purger.
   - Recommendation: **(a), opt-in per ledger for one release, then the default**.
   - Argument: (b) merges approver and executor and makes the approval meaningless. A release
     of opt-in lets existing purge callers (tests, gonk) add the approve step first.
6. **Capabilities.**
   - Options: (a) one approve resource declaring three regime families; (b) three approve
     resources.
   - Recommendation: **(a)**.
   - Argument: the regime is a property of one approval. Three resources triple the manifold
     but enforce nothing more, because the exact token is enforced per regime either way.
7. **Retention of the record itself.**
   - Options: (a) keep it indefinitely; (b) let the regime set a term.
   - Recommendation: **(a)**.
   - Argument: a record that expires leaves the same "never there" ambiguity this design
     removes. `RecordRemoved` already minimizes what it holds.
