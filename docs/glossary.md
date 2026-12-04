# Glossary: golden threads, dependencies and cuts

ikigai's prose used to call every dependency of a cached answer a "golden thread". The words below
keep two things apart that the kernel handles with one mechanism: what an application DECLARES an
answer depends on, and what the kernel RECORDS because resolution examined it. The convention
follows the formal model's distinction between declared and recorded dependencies.

These are words for prose: docs, design notes, comments and release notes. **No code identifier
changes with them.** `Thread`, `depends_on`, `cut` and `BINDINGS_THREAD` keep their names; a rename
would break every module and is a separate, deliberate decision. The table at the end says which
identifier carries each term today.

## The terms

**Golden thread.** A *virtual* resource: a name the application or the host computes ("the
`orders` table", "the key region `customer/7/*`", "all surnames beginning with R"), which answers
attach to by DECLARATION and which a writer cuts by an EXPLICIT request. It names a set of possible
facts, including ones that do not exist yet: an answer can depend on "every surname beginning with
R" before any such surname is stored, and the write that stores the first one cuts it. The kernel
neither invents nor cuts a golden thread on its own; the code that knows what the name means does
both.

**Dependency.** What the *kernel* records because resolution examined it, with no declaration from
the endpoint:

- the thread named after a request's canonical target, which every cacheable `Source` or `Exists`
  answer carries;
- the names a miss examined (a sub-request answered `NotFound` or `Unresolved` records the missing
  name, so the answer built on that absence is cut when the name appears);
- a space's own thread, when resolution passed through a space that has one (a threaded or session
  space, a dynamic space), cut when the host swaps what the space serves;
- `urn:kernel:bindings`, which every face derived from the bindings (the catalog, the action
  manifold, validation reports, `Meta` answers) carries, cut when the binding set changes.

A sub-request's dependencies and golden threads are inherited by the answer that issued it, so an
answer depends on everything beneath it.

**Dependency set.** What an answer carries: the full closure of golden threads and dependencies
beneath it, both kinds in one set. A cached entry is valid only while every member of its
dependency set still stands at the generation it was stored under.

**Cut.** The operation on either kind. Cutting a name makes every cached entry whose dependency set
holds it stale, so the next read recomputes. The mechanism is shared: the kernel does not know, and
does not need to know, whether a name it cuts was declared or recorded.

**Thread**, on its own. Only the shared mechanism: a name entries can hang from and that a cut moves
to a new generation. It is also the name of the `Thread` type. Prefer one of the words above when
the kind matters; "thread" is right when it does not (the cache's bookkeeping, a generation, the
last-cut map).

## The case in between: a write cuts its target

A `Sink` or a `Delete` the kernel dispatches cuts the thread named after its canonical target,
whether or not the endpoint asks. That thread is a **dependency** (nobody declared it), and the cut
is automatic rather than an explicit request. Call it a dependency that the kernel cuts when a write
goes through that name. A watcher that sees the same state change outside the kernel cuts the same
name explicitly, with `Kernel::cut`.

The case it is NOT: an endpoint that writes state other readers reach under a different name (a
table, a region) and cuts that name itself is cutting a golden thread.

## Which code carries each term today

| term | code identifiers |
|---|---|
| golden thread | declared with `Representation::depends_on` (on an answer) or `Invocation::depends_on` (on an invocation, which also rides a `NotFound` or `Unresolved` failure to the composite that catches it); cut with `Kernel::cut` or `sink urn:kernel:cut <name>` (`urn:cap:kernel:cut`); the name is a `Thread` |
| dependency | recorded by the kernel: the canonical target's thread (`Kernel::issue` for a cacheable `Source`/`Exists`); a missing name (the sub-request recording on `Invocation`); a space's own thread (`Threaded`, `Threaded::session`, `DynamicSpace`); `BINDINGS_THREAD` (`urn:kernel:bindings`), cut by `Kernel::bindings_changed` |
| dependency set | `Representation::threads()` (the public face, a `BTreeSet<Thread>`); inside the crate, `ThreadSet`, the shared persistent set an answer carries and the cache stores; the cone (`Kernel::with_cone_validity`) is another representation of the same set |
| cut | `Kernel::cut`, `urn:kernel:cut`, `Kernel::bindings_changed`, and the automatic cut after a `Sink` or `Delete`; heard through `Kernel::listen`, `ListenSpec`, `CutListener` and `CutEvent`; inspected through `urn:kernel:threads` (every name cut so far and its generation) and `urn:kernel:dependents` (what a cut of one name would make stale) |
| thread | the `Thread` type and its name (`Thread::as_str`); the `ik:GoldenThread` class and `ik:hangsFrom`, `ik:threadName` and `ik:cutCount` in the vocabulary, which today describe every member of a dependency set, both kinds |

`ik:GoldenThread` and the description strings of `urn:kernel:cut`, `urn:kernel:threads` and
`urn:kernel:dependents` still say "golden thread" for both kinds. They are published vocabulary and
user-facing text, so they move with a release of their own rather than with this glossary.
