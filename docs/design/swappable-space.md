# A swappable space for doors built in Rust

**Status:** decided by Brian on 2026-12-08; implemented in ledger #4813. The original
investigation is ledger [#4620](http://localhost:1062/l/default/item/4620). Related:
hot reload (#628), dynamic spaces (#2006), and the cut on a fall-through (#3916).

A host can build doors while it runs, for example gonk's browse roots, a reloaded
module, or a discovered peer. `DynamicSpace` builds from a declaration against a fixed
registry, so it cannot install those opaque Rust-built spaces. Previously hosts made
separate wrappers around `Threaded`, and their invalidation and binding reports differed.

## Decisions, 2026-12-08

- `Swappable` is the shared implementation used by `DynamicSpace`. A dynamic space
  retains its declaration, validation, fail-closed behavior, status door, threaded
  frames, and `urn:iki:space:dynamic:{name}` identity.
- `Swappable::new(name)` starts empty and is named and threaded
  `urn:iki:space:swappable:{name}`. It uses the same name rule as `DynamicSpace` and
  never forwards its inner space's identity. `with_initial` supplies initial doors.
- `swap(&kernel, next)` replaces the inner space, releases its lock, cuts its thread,
  and calls `bindings_changed`, in that order. It returns the old space. There is no
  public replacement that skips the cut or report. A request already resolved against
  the old space can finish, but an answer computed across the cut is not stored. Hits,
  fall-through answers, and fallbacks over an unresolved name are invalidated.
- The topology node is `SpaceKind::Swappable` / `ik:SwappableSpace`, with the current
  inner topology as its child. A declaration can read the node but cannot build it:
  the host supplies its doors.
- A swap reports to one kernel. If the same space is mounted in another kernel, the
  host must cut its thread and call `bindings_changed` in that kernel too.
- Hosts wrap a named level or confinement's inner space with `Swappable::frame` so
  answers resolved inside that frame depend on the same thread. `DynamicSpace` wraps
  frames it builds with the same mechanism.
- No capability is needed. Possession of the `Arc<Swappable>` grants authority to swap;
  nothing over the wire can swap it.
- `SwapStatus` records the name, count, and time from the optional host clock. A host
  installs a swap observer once per kernel. It receives those facts for each swap,
  including a declaration digest for a dynamic bind, after the cut and binding report,
  outside locks. The observer must not block or initiate another swap; its panic is
  caught and cannot poison the space. Core provides no logging dependency.

## Why the binding report matters

The three actions protect different things. Replacing changes future resolutions;
cutting drops answers dependent on the old doors, including misses and frames; and
`bindings_changed` refreshes the catalog, manifold, `Meta` and binding-derived caches.
The last call does not itself invalidate stored reads.

The original investigation reproduced a stale catalog on core 0.5.5+ (`a3fdf28`):
a `Threaded` wrapper over a mutable space initially bound `urn:t:old`. After replacing
it with `urn:t:new` and cutting only the wrapper's thread, the cached catalog still
listed old and omitted new. Calling `bindings_changed` made it list new and omit old.
The committed regression `swap_refreshes_the_catalog_without_another_call` turns that
reproduction around using `Swappable` and requires no separate notification.

The investigation found that gonk's browse roots cut their thread without calling
`bindings_changed`; this was a code-reading finding, not a run against gonk. The engine
and CLI test wrappers also make their own reports. Migrating those wrappers and gonk's
browse roots, an ikigai-log observer adapter and entry class, and drawing this node in
ikigai-diagram are follow-up work.
