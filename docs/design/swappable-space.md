# A swappable space for doors built in Rust

**Status:** decided by Brian on 2026-12-08; implemented in ledger [#4813](http://localhost:1062/l/default/item/4813). The original
investigation is ledger [#4620](http://localhost:1062/l/default/item/4620). Related: hot reload, [#628](http://localhost:1062/l/default/item/628); dynamic spaces, [#2006](http://localhost:1062/l/default/item/2006);
the cut on a fall-through, [#3916](http://localhost:1062/l/default/item/3916). The code is the spec where they differ.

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
- `SwapStatus` records the name, count, and time of the last swap: from the space's own
  clock, else the kernel's, else none. A host installs a swap observer once per kernel.
  It receives those facts for each swap, including a declaration digest for a dynamic
  bind, after the cut and binding report, outside locks. The observer must not block; a
  panic in it cannot fail the swap or poison the space (see §7). Core provides no logging
  dependency.

---

## The answers, in short

1. **Yes, add `Swappable`.** `DynamicSpace` cannot hold doors that are built while the
   process runs, and one production host (gonk's browse roots) already writes its own swap
   on top of `Threaded`.
2. **Yes, make the swap one call.** `Swappable::swap(&kernel, next)` replaces the space, cuts
   its thread and calls `bindings_changed`, in that order. There is no public way to replace
   the space without the other two steps. A host that does only some of them gets a stale
   catalog. That is what gonk does today (§3).
3. **Name and identity:** it always has a name, `urn:iki:space:swappable:{name}`, and its
   thread has the same name. This is the footing `DynamicSpace` stands on, and `Space::id`
   already allows it. A swap calls `bindings_changed` and does nothing more to it. That call
   still does not cut stored reads made outside the space.

## 1. Who swaps doors built in Rust today

The org's code was searched on 2026-12-01 (`gh search code` across `ikigai-rs`, and the files
below read on `main`):

| Host | What changes at run time | How it does it today | Fits `DynamicSpace`? |
|---|---|---|---|
| gonk, browse roots (`src/browse.rs` `CachedReads::replace`, `src/roots.rs` `LiveRoots::reload`, [#2154](http://localhost:1062/l/default/item/2154)) | A root is added or removed, so new endpoints are built for it (`Mount::new(roots)`) | An `Arc<RwLock<Arrangement>>` of `Threaded` spaces. It swaps two `Arc`s, cuts `urn:iki:gonk:browse:roots` and the removed roots' threads, and **does not call `bindings_changed`** | No. `roots.rs` says so, and asks core for an `install_space(Arc<dyn Space>)` |
| gonk, live mounts (`src/mount.rs` `LazyMount`) | The connection to the peer: dial, back off, redial | A `Mutex<State>` inside one fixed door | Not a swap. The doors stay the same and only the transport changes |
| cli, names layer (`ikigai-embedded/src/names.rs`) | Alias bindings read from a file | `DynamicSpace` with an empty `Registry` | Yes, and it uses it. The bindings are data |
| Module reload (`ikigai-module`) | No reload exists. `ModuleSpace` and `WasmModuleSpace` are built once | (none) | Not applicable yet. When it comes, the reloaded doors are Rust values, which is the same case as browse roots |
| Tests: core `tests/dynamic.rs` `SwappableMount`, engine `ikigai-resolve` `Swappable`, cli `terminal_resolver.rs` `Rebindable` | A whole inner space | Each defines its own `Mutex<…>` wrapper. Core's cuts and reports the change, the engine's reports only, and the cli's reports only | (tests) |

So today there is one production host and three test copies. Module reload and discovery are
the next likely hosts.

**Why `DynamicSpace` cannot cover them.** It builds its doors from a `Topology` against a
`Registry` that is fixed when the space is made, and finds endpoints by **name**. A door built
at run time (a root's endpoints, a reloaded module, a new peer's client) is not in that
registry, so no declaration can name it. Adding `install_space` to `DynamicSpace` (gonk's
suggestion) would mix two kinds of space under one name:

- its status reports a declaration digest, which a Rust-built space has none of;
- its topology node is `SpaceKind::Dynamic { declaration }`, which would then claim something false;
- its frames are threaded by `build_threaded`, which cannot reach inside an `Arc<dyn Space>`
  it did not build (§4).

A separate type keeps every one of `DynamicSpace`'s claims true.

## 2. The shape

```rust
pub struct Swappable { id: Iri, thread: Thread, inner: RwLock<Arc<dyn Space>> }

impl Swappable {
    /// Empty (an `EndpointSpace::new()`), named and threaded
    /// `urn:iki:space:swappable:{name}`. Panics on a bad name, as `DynamicSpace::new` does.
    pub fn new(name: &str) -> Self;
    pub fn with_initial(self, inner: Arc<dyn Space>) -> Self;   // builder, before sharing
    pub fn thread(&self) -> &Thread;
    /// Replace the space, cut what the old one served, tell the kernel. Returns the old space.
    pub fn swap(&self, kernel: &Kernel, next: Arc<dyn Space>) -> Arc<dyn Space>;
}
impl Space for Swappable { /* resolve/entries/topology through the current inner */ }
```

- **Resolution** works exactly like `DynamicSpace`'s: `thread_resolution(inner.resolve(..))`,
  then `answered(.., Some(id))`. A hit hangs from the thread. A miss is written to the
  `MissRecord`, so an answer that fell through, or a composite that caught the `Unresolved`,
  also hangs from the thread. [#3916](http://localhost:1062/l/default/item/3916) is inherited unchanged, so there are no new rules to pin.
- **The swap** writes the new space under the lock, then (with the lock released)
  `kernel.cut(thread)` and `kernel.bindings_changed()`. This is the same order and the same
  race behavior as `DynamicSpace::bind`. A request already running keeps the old space through
  its own `Arc`. The cache refuses to store an answer that was computed across the cut.
- **No validation and no status door.** The host built the space and is responsible for it.
  There is no declaration to refuse, and a `{id}:status` door would add a name the host never
  bound. `status()` and the observer (§7) are how a host reports.
- **`DynamicSpace` uses it inside** (validate, then swap). Its behavior is unchanged.

## 3. Why one call (the documentation gap)

`Threaded`'s documentation says *"a host can replace the inner space's bindings and cut the
thread"*, and stops there. Each of the three steps protects a different thing:

| Step | What goes stale without it |
|---|---|
| replace | nothing changes |
| cut the space's thread | answers the old doors served, answers that fell through them, and fallbacks over an `Unresolved` |
| `bindings_changed` | the catalog, the action manifold, validation, every `Meta` answer and the floor memo |

**Reproduced on 0.5.5+ (`a3fdf28`).** A kernel was rooted at a `Threaded` over an
`RwLock<Arc<dyn Space>>` binding `urn:t:old`, and its catalog was read. The space was swapped
to one binding `urn:t:new`, and only its thread was cut. The catalog then still listed `old`
and did not list `new`. After `bindings_changed()` it listed `new` and not `old`. The scratch
test that showed this is in the appendix. The committed regression `swap_refreshes_the_catalog_without_another_call` turns it around.

gonk's `CachedReads::replace` follows exactly that pattern. It cuts `ROOTS_THREAD` and the
removed roots' threads, and calls no `bindings_changed`. So after a root is added or removed,
gonk's catalog and `Meta` describe the old roots until something else cuts the bindings. No
call was found anywhere in gonk (code search, 2026-12-01). This report comes from reading the
code. It was not run against gonk.

With `swap` as the only public mutator, a host cannot skip a step. Extra cuts (gonk's
per-root threads) are still the host's job. `swap` does not get in their way. What `swap`
does NOT do is decided in §5.

`Threaded`'s documentation should then say: *to change what it wraps, use `Swappable`; a
`Threaded` over your own mutable space must also call `Kernel::bindings_changed`.* That
closes the gap even for hosts that keep their own wrapper.

## 4. Identity, topology and frames

- **`Space::id`: always named, fixed across swaps.** `Space::id`'s rule already allows this:
  *"a space whose doors change over time keeps ONE fixed name only if every answer it served
  under its old doors is invalidated when they change."* Every answer through the space hangs
  from the thread, and `swap` always cuts it. The inner space's id is never forwarded
  (`Threaded`'s rule): a name shared with the bare inner space would let a corridor be served
  an answer cached outside the thread. There is no anonymous form. An anonymous changing
  space is what `Threaded::new` already is, and the cache partition needs the name.
- **The thread's name is the id**, as with sessions and dynamic spaces, so `kernel.cut(id)`
  from a remote peer (`sink urn:kernel:cut`) does the same as a swap's cut.
- **Topology (decided):** a node named with the id, with the current inner topology as its
  child, of a new kind: `SpaceKind::Swappable` (`ik:SwappableSpace` in the vocabulary). A reader
  of `urn:kernel:topology` sees that this node can change, just as they see `Dynamic`. A
  declaration cannot rebuild one: `build` refuses the node by name
  (`DeclarationError::Swappable`).
- **Frames are the one hole.** `DynamicSpace` wraps every level and corridor it builds in
  `Framed`, because resolution inside a frame consults the frame directly and is keyed by the
  frame's **name**. `Swappable` receives a space that is already built and cannot reach inside
  it. If a host swaps in a `Level` or `Confine` that keeps its name but changes its doors, an
  answer resolved inside that frame survives the swap. Decided: `Swappable::frame(&self, Arc<dyn Space>) -> Arc<dyn Space>` public (it is `Framed::around`
  with the space's thread), document that a host wraps its named frames with it, and pin the
  case with a test like `a_swap_that_keeps_a_level_name_but_changes_its_door_drops_the_inner_answer`.
  None of the hosts in §1 builds a named frame inside what it swaps, so this does not block
  version one.

## 5. How it interacts with `Kernel::bindings_changed`

- `swap` calls it once for each swap. It is cheap: one generation bump and one map clear.
- That call keeps its decision from 0.1.74 and **does not cut stored reads.** `Swappable`
  doesn't need it to. Every read resolved through the space already hangs from the space's own
  thread, and the swap cuts that thread. Reads that never reached the space are not affected by
  the swap, so keeping them is correct.
- **A space mounted in more than one kernel (decided):** `swap` takes one `&Kernel`, as
  `DynamicSpace::bind` does. A host that mounts the space in a second kernel must also cut
  the space's thread and call `bindings_changed` there.
- No new capability. Whoever holds the `Arc<Swappable>` is the host. A peer cannot swap it,
  and it can only cut its thread, which costs cache entries but does not change the doors.
  Who may rebind a running kernel *over the wire* stays [#628](http://localhost:1062/l/default/item/628)'s question.

## 6. Decisions (2026-12-08)

1. `Swappable` is added beside `Threaded` in `dynamic.rs`, exported from the crate root, and
   `DynamicSpace` is built on it, so core has one swap implementation.
2. `swap` is the only mutator. It replaces, cuts and reports, in that order.
3. `SpaceKind::Swappable` and `ik:SwappableSpace` are added (§4).
4. A single kernel: `swap` takes one `&Kernel` (§5).
5. `Swappable::frame` is public, pinned by
   `a_swap_that_keeps_a_level_name_but_changes_its_door_drops_the_inner_answer` (§4).
6. No capability: whoever holds the `Arc<Swappable>` can swap; nothing over the wire can.
7. Always named, `urn:iki:space:swappable:{name}`, by `DynamicSpace::new`'s name rule.
8. Every swap is reported (§7).

Follow-ups, not done here: replace the engine's and the cli's test copies; move gonk's browse
roots onto `Swappable` (which fixes its stale catalog); an ikigai-log entry class and adapter
for the observer; draw the new kind in ikigai-diagram and teach ikigai-sexpr's arrangement
reader about it.

## 7. Every swap is reported (decision 8)

A swap needs no capability, so without a report it would leave no record. Core has no log
and must not depend on one: core reports and the host writes.

- **`SwapStatus`**, read from `Swappable::status()`: the space's name, how many swaps since
  it was made, and when the last one happened. The instant is from the space's own clock
  (`with_clock`) when it has one, else the clock of the kernel passed to `swap`; `None` when
  neither has one.
- **One observer per kernel**, `Kernel::set_swap_observer(Arc<dyn Fn(SwapEvent) + Send + Sync>)`,
  in the manner of `set_tracer`. Installing replaces the previous observer; there is no way
  to clear it. It is called once for every `Swappable::swap` and every successful
  `DynamicSpace` bind that goes through that kernel, after the cut and the bindings report,
  with every lock and the open change released. A refused dynamic bind is not reported; it
  stays in `DynamicStatus.refusal`.
- **`SwapEvent`** carries the `SwapStatus` (name, count, time) and, for a dynamic bind, the
  declaration digest.
- The observer cannot fail the swap, and a panic in it cannot poison the space (caught where
  panics unwind; on `wasm32-unknown-unknown` or `panic = "abort"` the process aborts). It
  should not block. Concurrent swaps may be reported out of count order, so order by `swaps`.
  `swap` is synchronous.

## Appendix: the scratch reproduction

This scratch test is not committed. It was run with `cargo test -p ikigai-core --test scratch_4620 -- --nocapture`
on `a3fdf28`. Output: `before: old=true`, `after cut only: old=true new=false`,
`after bindings_changed: old=false new=true`.

```rust
use std::sync::{Arc, RwLock};
use futures::executor::block_on;
use ikigai_core::*;

struct Swap(RwLock<Arc<dyn Space>>);
impl Space for Swap {
    fn resolve(&self, r: &Request, s: &Scope) -> Resolution { self.0.read().unwrap().clone().resolve(r, s) }
    fn entries(&self) -> Option<Vec<SpaceEntry>> { self.0.read().unwrap().clone().entries() }
}
fn doors(name: &'static str) -> Arc<dyn Space> {
    Arc::new(EndpointSpace::new().bind(Exact::new(format!("urn:t:{name}")), FnEndpoint::new(name, |_| {
        Ok(Representation::new(ReprType::new("text/plain"), b"x".to_vec()).cacheable())
    })))
}
struct Dbg;
impl MetaRenderer for Dbg {
    fn render(&self, d: &Description, _t: &ReprType) -> ikigai_core::Result<Representation> {
        Ok(Representation::new(ReprType::new("text/plain"), format!("{d:?}").into_bytes()).cacheable())
    }
}
#[test]
fn cut_without_bindings_changed_leaves_catalog_stale() {
    let swap = Arc::new(Swap(RwLock::new(doors("old"))));
    let kernel = Kernel::with_meta_renderer(Arc::new(Threaded::new(swap.clone(), "urn:t:roots")), Arc::new(Dbg));
    let cap = Capability::root();
    let cat = || String::from_utf8(block_on(kernel.issue(
        Request::new(Verb::Source, Iri::parse("urn:kernel:catalog").unwrap()), &cap)).unwrap().bytes).unwrap();
    eprintln!("before: old={}", cat().contains("id: \"old\""));
    *swap.0.write().unwrap() = doors("new");
    kernel.cut("urn:t:roots");
    let c = cat();
    eprintln!("after cut only: old={} new={}", c.contains("id: \"old\""), c.contains("id: \"new\""));
    kernel.bindings_changed();
    let c = cat();
    eprintln!("after bindings_changed: old={} new={}", c.contains("id: \"old\""), c.contains("id: \"new\""));
}
```
