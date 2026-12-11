# Deletion records: an approved, attributed record before bytes are removed

**Status:** proposed (ledger #4925). A design note only; nothing in `src/` changes. The
decisions for Brian are at the end.

**Source.** The RecordWeb drafts: before a record's bytes are removed, a finalized
deletion record states who approved the removal, when, and on what basis, and says which
regime applies. A deleted name then resolves to that record, not to nothing.

## The problem

Today a delete is a verb that succeeds and leaves nothing a reader can resolve. The name
answers as absent, which is also how a name that never existed answers
(`exists.md`). A reader cannot tell "removed, lawfully, by whom" from "never there" or
"lost". An auditor cannot ask why a payload is gone. Callers that retry a delete cannot
tell an earlier success from a miss.

Two things are wanted and must stay separate: **the removal of bytes** (which may be legally
required) and **the fact that a removal happened** (which must itself be kept, minimally).

## The record

A **deletion record** is an ordinary resource, kept apart from the deleted one, written
**before** the bytes go and never edited afterward. Proposed name: `DeletionRecord`
(vocabulary class `ik:DeletionRecord`), minted under the deleted name's own space at the
sibling path `<name>;deleted` in the resolution grammar, so it needs no new addressing rule.

| Field | Meaning |
| --- | --- |
| `subject` | The name that was removed. Never the content, a hash of the content, or a field of it: a record that quotes what it removed has not removed it. A content digest is allowed only when the regime says so (see below). |
| `regime` | One of `payload-removed`, `record-removed`, `exempt`. |
| `approvedBy` | The principal that approved, taken from the kernel's resolved principal at the approving request, never from an argument. |
| `approvedAt` | The instant, from the kernel's clock (so a pinned clock in `time.md` is honored). |
| `basis` | Why: a short controlled term (`erasure-request`, `retention-expired`, `court-order`, `operator-error`, `other`) plus an optional reference to the instrument (a ticket, an order number). Free text is allowed only in the reference. |
| `requestedBy` | Who asked, when that differs from who approved. |
| `state` | `finalized`. A record is not visible as a deletion until finalized; see ordering. |

### The three regimes

- **`payload-removed`.** The body is gone; the name, its metadata and its place in the
  history remain. The name resolves to the record, plus the facts that were never
  personal (its kind, its time of creation).
- **`record-removed`.** The name and its metadata are gone too. What remains is the
  deletion record alone, holding only `subject`, `regime`, `approvedBy`, `approvedAt`
  and `basis`. Resolving the old name answers with the record.
- **`exempt`.** The request was reviewed and **nothing is removed**; the record states
  the basis for refusing (a legal hold, a retention duty). It is written so a refusal is
  as attributable as a removal. A later delete may supersede it with a new record; the
  old one stays.

## How a deleted name resolves

A name with a deletion record answers `Gone` (the verb's existing absent-after-removal
outcome), carrying the record as the answer's representation and a link to it. It does not
answer as plain absent. `exists` reports false for the payload and gives the record as
the reason. A name never created still answers as absent. This is the one visible
change to readers, and it is additive: an endpoint that does not know the record sees the
`Gone` it would see anyway.

The record is cacheable like any answer, and its identity does not depend on the removed
content, so a cache holding the old bytes is evicted by the removal (see
`cache-ejection.md`), not by the record.

## Ordering: record first, bytes second

1. Check the capability (a `delete` right on the subject, and a separate right to approve
   for the regime chosen; `record-removed` needs the stronger one).
2. Write the record in state `pending`, carrying everything above.
3. Finalize it (the approval point). Only a finalized record permits step 4.
4. Remove the bytes, in the same transaction when the store has one, otherwise as a
   fenced step that a retry can complete (the action is declared `resend`-safe under the
   key `subject` plus record id, per `action-consistency.md`).
5. Mark the record's outcome. A crash between 3 and 4 leaves a finalized record and bytes
   still present; the resolver treats the name as live until the removal lands, and a
   sweep completes it. A crash between 2 and 3 leaves a pending record and no removal.

The record is never written after the fact by a caller: the removal path writes it, so a
delete without a record is not expressible through that path.

## Which deletes it covers first

1. **The ledger's purge** (`ledger-purge`, the Delete in `action-consistency.md`). It
   is the clearest case: a purge removes an item's text for good, and today leaves no
   statement of why. It goes first, and with `payload-removed` as the default regime.
2. **The store's delete** (`record-removed` is the likely use here, since a store entry
   has no separate metadata worth keeping).
3. Module deletes after that, each by opting in; a module that does not opt in keeps its
   behavior exactly.

The kernel supplies the vocabulary, the principal and clock reads, and the `Gone`
resolution. The modules that own the data (the ledger, the store) own the actual removal
and the writing of the record. Core never deletes anything itself.

## Interaction with an archive

An archive (a copy kept for retention or audit) is the hazard: a deletion record that
claims `payload-removed` while an archive still holds the bytes is a false statement.

- The record has a field `archived`: `none`, `retained` (an archive holds the payload, with
  its own retention term), or `removed-too`. It is set by the same removal path, and a
  removal that touches an archive writes its own record in the archive's space.
- `payload-removed` with `archived: retained` is allowed only under an `exempt`-style basis
  that names the retention duty. Otherwise the removal must reach the archive, or it is
  refused.
- Restoring from an archive after a deletion record exists must **not** silently
  resurrect the name: a restore checks for a finalized record, and the restored content is
  either refused or the record is superseded by a new, attributed record.

## What this does not do

- It does not decide which regime applies to a given law; the principal approving does.
- It does not make a record tamper-proof. It is a resource under the store's own
  integrity, with the history `constraint-history.md` already gives.
- Recording who approved a deletion is itself personal data. `approvedBy` is a principal
  name, kept for the audit, and the record's own retention is a decision below.

## Accessibility

A reader meeting the `Gone` answer sees the regime and basis in plain words, in the
page's text and not in color or an icon alone, and the record's page uses the headings
and table form of the other readouts. Any message built from this is reviewed against
`ACCESSIBILITY.md` when it lands.

## Decisions for Brian

1. **Name.** `DeletionRecord` at `<name>;deleted`, as proposed, or a different word
   (`Erasure`, `Removal`)?
2. **Scope of the record when the regime is `record-removed`.** Keep only the five fields,
   as proposed, or also a digest of the removed content for later proof that a copy is
   the removed one?
3. **First modules.** Ledger purge, then store, as proposed.
4. **Archive.** Refuse a `payload-removed` that leaves an archive copy unless the retention
   duty is named, as proposed?
5. **Retention of the record itself.** Keep indefinitely (proposed), or let the regime
   set a term?
6. **Rollout.** Opt-in per module first; make it mandatory for the ledger's purge only after
   one release.
