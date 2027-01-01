# Changelog

## Unreleased: needs a patch release (0.5.20)

### Added

- **A request started at a depth, the path it carries, and an error for a loop** (ledger #5606,
  build item 4 of the mount-crossing design). `IssueContext::with_depth(n)` starts a run as a
  sub-request of an issuer at depth `n`, what a server reads from a forwarded call: the request
  runs at `n + 1` and `Invocation::depth` reads that back, so the kernel's nesting budget holds
  across hosts. Past the budget it is refused with `DepthExceeded` before anything resolves, and
  never stored; at `u32::MAX` it is refused with `depth: u32::MAX`, never wrapped, and an
  invocation's sub-request depth saturates instead of overflowing.
  `IssueContext::with_path(value)` carries a host's opaque path value, which the kernel never
  reads and every sub-request inherits unchanged; `IssueContext::path::<T>()` and
  `Invocation::path::<T>()` read it back. New `Error::Looped { target, hosts, through }` with
  `LoopMount`: class `Permanent`, kind word `looped`, never stored by the failure store even
  under a stated failure expiry, and its display is the design's sentence word for word
  (`loop: the request for urn:shared:x came back to a host it had already passed, 2 hosts
  later. …`). Its JSON face carries `target`, `hosts` and `through` (`prefix`, `origin`); its
  Turtle face adds the count `ik:hostsPassed` (new in the vocabulary). The shared failure
  vectors gain two `looped` rows, wire tag 15 and HTTP status 508. A host that sets neither
  seam runs exactly as before (`tests/mount_path.rs`). A request that arrives at a depth is
  still the outermost request of the run: validated and retried under `with_cut_retries`, and it
  spends no unit of its own request limit (`with_request_limit`, `with_max_requests`). Its
  refusal at `u32::MAX` records the same trace event as every other depth refusal, and a cached
  answer served near `u32::MAX` reports its reach saturated instead of overflowing. Once the
  run is admitted, `IssueContext::depth` is `None`: `Invocation::issue_context` carries the
  path and not the depth, so an endpoint that forwards to another kernel adds
  `.with_depth(inv.depth())`.
- `Invocation::failure_is_own_bound` lets an endpoint cache an `OverBudget` refusal
  for its own repeatable count or size limit when it also states a failure expiry
  (ledger #5677). Run limits and elapsed time do not qualify.
- **`Narrow`: a mounted space runs under only the scopes given to it** (ledger #5674; way D of
  the grant-for-each-source design in `ikigai-hearth`). `Narrow::new(scopes, space)` runs every
  endpoint found under `space` with the caller's capability attenuated to `scopes`, inside the
  one request: contexts, deadline, depth, trace and dependencies go on as they are. The kernel
  narrows right after resolution and before the declared-capability floor, so a scope the space
  was not given is refused with the floor's usual sentence and `Denial` scopes before the endpoint
  runs. An endpoint that requires nothing still runs under an empty list, and a held exclusion
  still satisfies a family floor. The caller's principal and exclusions are kept, a scope the
  caller does not hold is never added, and a principal scope on the list is dropped when the
  `Narrow` is built, so a root caller takes on no principal; nested `Narrow`s allow only the
  scopes all of them name. A sibling that an endpoint inside a `Level` asks for is narrowed by
  every `Narrow` around the level, as the asking endpoint is, and the narrowing a level was
  found under is part of the key of the scope an endpoint inside it runs in, so one level
  mounted at two doors narrowed differently never shares a sibling's cached answer between
  them (the chain's trace text does not name the narrowing). What the endpoint
  asks for runs under the narrowed capability, also for a name outside the `Narrow`, and a host
  grant it acts under (`issue_granted`) is narrowed too. Answers are cached under the narrowed
  capability, so two callers share one only when they narrow to the same scopes, and
  `Kernel::is_cached` keys a narrowed name the same way. `urn:kernel:actions`,
  `Kernel::select_actions*`, `urn:kernel:validate` and `urn:kernel:explain` judge a door under a
  `Narrow` by the narrowed capability, as dispatch does, and `urn:kernel:validate` with `action=`
  refuses as ambiguous, naming the match IRIs, when the doors a contract or an id names run under
  different scopes; `Meta`, `Exists` and every verb follow
  the same floor. Without a `Narrow` on the path nothing changes: the same cache keys, and one
  empty-list check per request. The topology reports it as the new `SpaceKind::Narrow { scopes }`
  (`ik:Narrow` with one `ik:narrowsTo` per scope, new in the vocabulary), and a declaration
  builds it back. Measured in release on a cached read: about 1.2 µs without, 2.6 µs with
  (`tests/narrow.rs`, `measure_a_request_with_and_without_the_wrapper`).
- **A corridor marked as one that crosses, and its names readable by an endpoint** (ledger
  #5659, build item 16 of the contexts design). `Scope::with_crossing(name, space)` injects a
  named corridor exactly as `with_named` does, and marks it. `Scope::crossing()` and
  `Invocation::crossing_contexts()` give the marked corridors' **names**, in stacking order
  (outermost first), and never a space or the name of an unmarked corridor. An answer computed
  in a chain with a marked corridor hangs from the thread named for it, whether or not the
  corridor bound the name, so `Kernel::cut(name)` drops it; such an answer is keyed by the chain
  and never takes the leaf key. Marking is part of the chain's fingerprint only when a corridor
  is marked: a chain with none keeps its cache key byte for byte (pinned in
  `tests/crossing_contexts.rs`). A `Meta` (rendered or transrepted) and the four kernel
  operations whose subject is the chain (`topology`, `explain`, `validate`, `clock`) hang from
  the marked corridors' threads too, so a redefinition under the same name is never answered
  from the old one. The consulted-prefix shadow hashes the marked names, as it hashes the
  pinned instant. The chain's text (the trace's `scope` note and `explain`'s `chain` line)
  prefixes a marked corridor with `+`; an unmarked chain prints as before.
- **An action can refuse arguments it does not declare** (ledger #5328, step 1 of
  `docs/design/undeclared-arguments.md`). `ActionSpec::refuses_undeclared()` (JSON
  `"undeclared": "refused"`, omitted when not set; `ik:refusesUndeclared true` on the contract
  node) opts one action in. The kernel then refuses a request that gives a name the action does
  not accept with one `InvalidArgument` naming every such name and what the action takes (at most
  12, then "and N more"), after the capability floor (a caller without the authority still gets
  `Denied`) and before the endpoint is entered or the cache is read. The refusal is never cached.
  Accepted beside the declared inputs: every name for an `Open` set, `as` on every verb, a blank
  `content` on `Sink` and `Delete`, and a host's registered transport names. A non-blank `content`
  the action does not declare is refused. Actions that do not opt in behave as before.
- **`ActionSpec::undeclared`**, the one rule: `ActionSpec::check` reports it as `Unknown`,
  `urn:kernel:validate` renders it, and dispatch refuses by it. Linear in the names given: each
  is looked up in a set (and the declared inputs in one when there are more than 16), so 60,000
  undeclared names are refused in about as long as main takes to ignore them, not 2 seconds.
  **`ActionSpec::undeclared_on(verb, ...)`** judges a request whose verb differs from the
  action's: an `Exists` on an endpoint that declares only `Source` is judged by `Source`'s inputs
  but accepts the names registered for `Exists`, and the refusal says "Exists on ...".
- **The refusal's sentence is bounded and safe to print**: it lists at most 12 undeclared names,
  then "and N more", as it does for the names the action takes, and shows a control character in
  a name escaped (`\u{1b}`, `\n`); the error's `name` field stays exact.
- **`urn:kernel:validate` with `verb=exists`** on an endpoint that declares only `Source` now
  reports against `Source`'s contract, as dispatch judges it, instead of answering "declares no
  Exists action". It tells an accepted name from a refused one by name, not by comparing the
  violation's message text.
- **`TransportArguments` and `Kernel::with_transport_arguments`**: the names a host's doors add
  (`TransportArguments::new(owner).on_writes([...])`, `.on_every_verb([...])`), registered once
  per kernel. A registered name is accepted and still handed to the endpoint.
  `urn:kernel:validate` reports such a name, and `as` or a blank `content`, as accepted in an
  `rdfs:comment` naming who accepts it, not as a violation. `Invocation::transport_arguments()`
  (through the new `Issuer::transport_arguments`, default `None`) lets an endpoint read the
  registry.
- **A warning mode that names each argument the kernel would refuse** (ledger #5329, step 2 of
  `docs/design/undeclared-arguments.md`). `Kernel::with_undeclared_arguments(Undeclared::Warn)`
  runs every request as before. Each request whose action does not accept an argument also
  gets the trace note `UNDECLARED_NOTE`, for example `undeclared = if_digst,priorty`. It names
  every such argument, in name order, with control characters escaped, through the mechanism `defaulted` and `collected`
  use, and a cached answer carries it too. The rule is the one the opt-in refusal uses
  (`ActionSpec::undeclared_on` with the kernel's transport names), applied to every action whose
  set is not `Open`. So a declared input, `as`, a blank `content` on a write and a registered
  transport name are never named, and a note is written exactly when a refusing action would
  refuse. Nothing is noted for an endpoint that declares no action, an undeclared verb (except
  an `Exists`, judged by `Source`), a `Meta`, or an endpoint its peer checks. An action that
  opted in still refuses. `Undeclared::Ignore` stays the default and adds nothing;
  `Kernel::undeclared_arguments()` reads the setting.
- **`urn:kernel:explain` takes `arguments`**, the names the explained request would carry
  (`name`, or `name=value`; `content=` is a blank content). Its text face then adds an
  `undeclared` line that names the arguments the action does not accept and says what this
  kernel would do with them: refuse them, note them, or ignore them. It uses the selection and
  rule dispatch uses and invokes nothing. With no `arguments`, the answer is unchanged. The
  Turtle face is unchanged.
- **`Endpoint::checks_arguments_remotely()`**, default `false`: a mount answers `true`, and this
  kernel then does not check its arguments; the peer does. Every core wrapper (`Confine`,
  `Threaded`'s hit, a dynamic space's hit, a forwarder's projection, reference settling,
  revalidation) passes it through.
- **A space can say why a listed door has no description** (ledger #4299, steps 1 to 3 of
  `docs/design/describe-outcomes.md`). `Endpoint::describe_outcome` answers `Described`,
  `Unresolved` (a timeout, another classified failure, or a template no probe can identify) or
  `Absent`, each with how long it may stand; the default wraps `describe()`. `Space::enumerate`
  answers the entries and the gaps in them; the default reads `entries()`, and a space that
  cannot list is one gap. No existing `Endpoint` or `Space` needs a change.
- **A template that refuses the probe name is "could not tell"**, not "not there": a grammar
  that accepts only digits, say, leaves the walk incomplete, whether it is bound here or at a
  peer. An exact name that is missed is "not there", and the walk stays complete. Match the
  shape in `Grammar::match_iri` and validate in the endpoint, and the door is listed.
- **A view onto a name its peer says is missing keeps its row**, as a view onto a name missing
  here does: its own contract, saying that the target resolves to nothing, for as long as the
  peer's answer stands. A view onto a door whose description FAILED still has no row.
- **`select_actions_walk`** (a function, and a `Kernel` method) answers the matches of
  `select_actions` with `complete` and the walk's cache bound. `describe_entry_outcome` is
  `describe_entry` with the reason. The text of `urn:kernel:catalog` and `urn:kernel:actions`
  does not change: neither says yet that it is incomplete (ledger #4300).
- **A failed description is not kept.** Both faces are uncacheable while a door's description
  or a listing fails for a passing reason, so the door is back on the next read. An adapter
  that answers a stand-in from `describe()` without overriding `describe_outcome` must keep
  marking it `contract_volatile`.
- **If you wrap a space or an endpoint:** forward `enumerate` beside `entries`, and
  `describe_outcome` beside `describe`. A wrapper that does not still works, but hides the
  inner failure. `assert_enumerate_forwarded` is the test for a space.

### Changed

- **A door whose description could not be obtained is no longer floored, described or
  rendered from a stand-in** (ledger #5554, step 5 of `docs/design/describe-outcomes.md`).
  The capability floor now reads `Endpoint::describe_outcome`. It never remembers an
  `Unresolved` door, and keeps an `Absent` one no longer than its `Persistence`, so a timeout
  is no longer remembered as "requires nothing" until the bindings change. For such a door:
  - **A door on a mount** (`Endpoint::checks_arguments_remotely`) is let through, and the
    peer applies its own check. This host's floor, declared defaults, undeclared-argument
    check and cache share are skipped for that request only; nothing is remembered.
  - **Any other door is refused before it runs.** An unresolved door answers the classified
    error, for example ``timeout: the contract of urn:… could not be obtained in time, so
    nothing was run``, with no text from a peer. An absent door answers as a name bound
    nowhere.
  - **`Meta`** answers the classified error for an unresolved door, mounted or not, and the
    error is not cached. An absent door answers as an unbound name. A view onto an
    unresolved target answers the error; a view onto an absent target keeps its own
    contract. A door hidden from the caller (a limiter, or an existence-sensitive floor
    already remembered) answers as before.
  - **`Kernel::describe`** answers `None`, and the new **`Kernel::describe_outcome`** says
    why. **`Unresolved::error`** gives the classified error for a target.

  A floor already remembered for a healthy door stays valid as before. Nothing persisted
  changes. An adapter that answers a stand-in from `describe()` and does not override
  `describe_outcome` behaves as before.
- **`Kernel::shared_actions` answers `None` for any partial walk** (ledger #4299): a member that
  cannot enumerate beside one that can, or a door whose description could not be obtained.
  Before, only a root that could not enumerate at all did, so the list could leave out an
  action that shares.
- **`urn:kernel:listener` refuses by its declared contract.** Its hand-written allow-list is
  gone; its actions opt in, so their contract IRIs change, and an unknown name is refused with the
  kernel's sentence (``Sink on urn:kernel:listener does not take `x`, so nothing was run. …``)
  instead of ``x is not accepted by sink on …``. A binding name (`id`) given as an argument is
  now accepted and ignored, as `check` always counted it.

### Fixed

- **Cache probes recognize reads shared by scope set** (ledger #5492). `is_cached` and
  `is_cached_in` now choose the same partition as serving, including the floor for the
  arguments given. A served name's probe still resolves and invokes nothing and does not
  change cache counters. Forwarding names retain their own per-capability partition.

- **A cached answer that made a selection is dropped when the bindings change** (ledger #5409).
  An invocation that calls `Invocation::select_transreptor`, `select_transreptor_with` or
  `select_action` now hangs its answer from `urn:kernel:bindings` (`BINDINGS_THREAD`), as
  every `Meta` answer already does. A `NotFound` or `Unresolved` it answers after selecting
  carries the thread to the composite that catches it, so a fallback cached over "no plan" is
  dropped too. Before, such an answer recorded no dependency for the selection: when a
  transreptor or action arrived in a space no request of its resolution had reached (a
  `Swappable` consulted after the one that answered), the kernel kept serving the answer
  computed from the old selection, and neither `Kernel::bindings_changed` nor a cut of the new
  binding's name dropped it. An answer whose run made no selection is unchanged.
- **What a host will see:** answers that selected are recomputed after every binding change
  (`Swappable::swap`, a dynamic space's install, `Kernel::bindings_changed`, a cut of
  `urn:kernel:bindings`), wherever in the chain the change was.

### Contract identity

- The opt-in puts an action in the v2 form and feeds the tail byte `10` after the input scopes'
  `8` (the design said `9`, which the sharing level took first). Every contract that does not
  opt in keeps its IRI: `contract_vectors.json` gains two cases and no existing line changes.
  Python and TypeScript must add the field to their `uses_v2` and feed the byte, then recopy the
  vectors. `ik:refusesUndeclared` needs an ikigai-vocab release and a redeploy of
  `ikigai-rs.dev/ns`.

## 0.5.19

### Added

- **An action may share its answer by scope set** (ledger #5016, design
  `docs/design/shared-answers-by-scope.md` in `ikigai-gonk`). `ActionSpec::sharing:
  Option<Sharing>` declares, per action, how widely a cached answer may be shared; today's one
  level, `Sharing::ScopeSet` (builder `ActionSpec::shared_by_scope_set()`, JSON `"sharing":
  "scope-set"`), says a `Source` answer does not depend on who asks. `None`, the default, keeps
  today's key: one entry per capability. For a declaring action the kernel keys the answer by the
  caller's WHOLE remaining scope set without the `urn:cap:principal:…` scopes, under a tag of its
  own, and invokes the endpoint under that capability: below it `principal()` is `None` and
  `acts_as` fails for every name. The kernel honors the level PER REQUEST: a request is shared
  only when that principal-free capability itself passes the action's floor, with the same given
  inputs (the action's `requires` and a given input's, in any spelling); otherwise it keeps the
  per-capability key and runs under the caller's own capability, as an undeclared action does.
  So every holder of a shared entry's scope set, with any principal or none, passes the floor for
  that request, and a listener that hears a cut can read what was cut. The declared `requires`
  are still judged against the caller's full capability before any lookup.
  `Description::validate` refuses a shared `Source` whose `requires`, or an Argument input's,
  names a scope under `urn:cap:principal:`, as the author's early warning: the level takes no
  effect for a request that gives such an input, and never for an action whose own `requires`
  names the principal. The kernel's own trace events for the request (a cache hit included) and
  a hit's budget charge stay under the caller's own capability; only the endpoint's invocation
  and its sub-requests run without the principal. A failure of a declared action is never stored
  under that key. `Kernel::listen` under a non-root capability also hears the cuts of the shared
  entries of its own scope set. `Kernel::shared_actions()` lists every `Source` declaration the
  kernel can honor for some request, with its level (`None` when the root cannot enumerate), for
  a conformance check: it may list an action that shares nothing, never leave out one that
  shares. A
  forwarder (a view or a named request) over a shared target does not repeat the level in its
  own description: the forwarder is keyed per capability, and the target's entry is the shared
  one. A root caller is not narrowed and shares with no one. The cache-status probe does not yet
  report a declared answer. The family's wider, capability-independent level in
  `docs/design/capability-independent-cache.md` is not built. The contract IRI of a `Source`
  action that declares a level changes; one that does not keeps its IRI. Nothing persisted
  changes: the cache is in memory.

- **Fitted-only action selection** (ledger #4808). Pass `match=fitted` to
  `urn:kernel:actions` with at least one class in `types` to omit actions
  that take no inputs, on both the plain-text and Turtle faces. In Rust,
  set `ActionQuery::fitted_only`; with no present classes it returns no
  matches. The default keeps the existing selection behavior. Nothing is
  persisted or needs migration. When an older kernel's engine routes
  `match=fitted`, it refuses with its ordinary “declares no argument” message.

- **Wait for a change instead of polling: listener resources** (ledger #4112, design note
  `docs/design/events-and-resources.md` sections 8.3 and 9.1). `sink urn:kernel:listener
  exact=… prefix=…` creates a cut listener under the caller's capability and answers its IRI,
  `urn:kernel:listener:id:{id}`; `source` on that IRI drains it, and `wait={s}` (at most 60)
  waits for a cut and answers `cuts 0` if the wait elapses. Use decimal seconds without
  a sign or leading zeroes, with optional surrounding whitespace. If the run's own deadline
  ends the wait, the drain answers a `timeout:` error and keeps the cuts. `delete` removes
  the listener. Create and delete accept blank `content` and `as=text/plain`. The listener
  refuses undeclared arguments, unsupported faces, and by-reference values. The catalog
  describes the keyed operations under `kernel-listener-id`. Every verb needs `urn:cap:kernel:listen`. The id
  is not a bearer token: a drain or delete is allowed only to a caller whose scope set equals the
  creator's, so every caller with an equal scope set (every root caller, two sessions of one
  role) shares the listener, the per-capability bound and its revocation. The grant is checked
  again at every drain, on each wake and each re-arm. `Kernel::revoke_listeners` stops the
  listeners of a revoked scope set and wakes their waits, which are refused. A non-root listener
  hears a cut only while a cache entry of its partition is resident, so a cut during the
  caller's re-read is not heard: re-read after every drain, a `cuts 0` deadline included.
  Delivery is at most once. Listeners do not survive a kernel restart. Ids use RFC 3986
  unreserved characters, at most 128 (`is_listener_id`). At most 16 listeners per scope set, 1024 in the kernel and 64 names per listener, at most 4096 bytes per name;
  a revoked listener is reclaimed at the next create, and on a kernel with a `Clock` one not
  drained for 600 seconds is reclaimed at the next create. `source urn:kernel:listener` lists the caller's own.
  A wait needs a host timer, `Kernel::with_timer` (the new `Timer` trait); without one a
  non-zero wait is refused. A wake is a hint, never proof: read again. This is a patch-level
  addition.

### Changed

- **A prefix matches on a segment boundary** (ledger #5175). `Mount`, a prefix `Limit` and
  an alias prefix rule (`AliasTable::prefix`, `prefix_at_root`) matched a name with a raw
  `starts_with`, so a prefix written without a trailing separator also took sibling names:
  `Mount::new("urn:notebook:person:alice", …)` answered `urn:notebook:person:alicex:notes`,
  and a `Limit` on that prefix carved it out. A name is now under a prefix when it equals
  the prefix or continues it after a `:`, `/`, `#` or `?` (the prefix's last character or
  the next one of the name). So a hash namespace such as `http://ex.org/ns#` still covers
  `http://ex.org/ns#Thing`, and `urn:a` covers its fragment and query forms `urn:a#x` and
  `urn:a?x`. A prefix that ends in one of these four characters matches exactly as before,
  and so does the empty prefix. Delegation grants keep their own rule, `:` and `/` only:
  they decide authority, and their reach does not change.
  Outside this repository, a code search of `ikigai-rs` found literal prefixes without a
  separator in one test file only (`ikigai-throttle`). A level mounted under a
  prefix may seal only names under it on the same boundary; otherwise the kernel refuses it
  with `SealError::OutsideNamespace`. The vocabulary's `ik:Mount` and `ik:prefix` comments
  say so.

  **Upgrade from older versions.** A host whose prefix ends in `:`, `/`, `#` or `?` sees no
  change. A host with a prefix such as `urn:a` keeps `urn:a`, `urn:a:…`, `urn:a/…`,
  `urn:a#…` and `urn:a?…`, but a name such as `urn:ab:…` no longer reaches the mount, is
  no longer limited, and is no longer rewritten by the alias rule. A later member of the arrangement answers it, or it is
  unresolved. If a host relied on the old reach, it binds that sibling itself, for example
  with a second `Mount` at `urn:ab`. A level that sealed a sibling of its mount's prefix is
  refused when the kernel is built. Nothing persisted changes.

### Fixed

- **The prefix shadow no longer counts a share against an entry the cache would not serve**
  (ledger #5171). With `Kernel::with_prefix_shadow(true)`, `PrefixShadowCounts::shared`
  counted a kept answer as *would share* against an earlier whole-chain key even after a
  cut had invalidated that entry. It now asks the cache (`Cache::probe`), so an earlier
  entry that was cut, expired by time or evicted for capacity stops a share. The `shared`
  count, and the `would share` figure on the `urn:kernel:cache` text face, can drop: the
  `notebook_prefix` example goes from 636 to 560 with the leaf key off and from 497 to 421
  with it on. Nothing is served differently. With the shadow on, each kept answer costs
  about 64–118 ns more on that workload; with it off (the default), nothing changes.

## 0.5.18

### Added

- **The consulted-prefix shadow says when an answer was kept** (ledger #5008). With
  `Kernel::with_prefix_shadow(true)`, a computed answer's span carries `KEPT_NOTE` (`"kept"`:
  `chain` or `leaf`, the key it was kept under) whenever the kernel kept it, the same event
  the shadow records. A served answer, an answer not kept and a failure never carry it. With
  the shadow off no note is added. Nothing persisted changes.

### Changed

- **`PREFIX_NOTE`'s EXACT form carries the chain's length** (ledger #5008): `exact/3` where it
  was `exact`; a reader that matched the bare word now matches the `exact/` prefix.

## 0.5.17

### Added

- **The pinned clock and the grant as kernel resources** (ledger #4856, design
  `docs/design/context-reads.md`, "The facts as resources"). `urn:kernel:clock` answers the
  innermost temporal corridor of the chain it is asked in (name, pinned instant, `fixed` or
  `ticking`), or `live`; it is keyed by the chain and cached only under a fixed corridor.
  `urn:kernel:grant` answers the grant of the endpoint that issued the request, or "no grant"; it
  is cached under a key that includes the grant's prefix and capability, so two issuers with
  different grants never share an answer. Both have a text and a Turtle face, take no argument
  naming an endpoint, and appear in the catalog. The Turtle faces add `ik:ClockReading`,
  `ik:clockKind`, `ik:corridor`, `ik:pinnedMillis`, `ik:GrantReading` and `ik:granted`: the
  JSON-LD context is regenerated and needs a vocab publish and a `/ns` deploy. Nothing
  persisted changes.
- **The consulted-prefix shadow says what each request recorded** (ledger #4991, design
  `docs/design/consulted-prefix-key.md`). With `Kernel::with_prefix_shadow(true)`, every
  answer's trace span carries `PREFIX_NOTE` (`"prefix"`: `R/length`, e.g. `2/4`, or `exact`)
  and `ENTERED_NOTE` (`"entered"`: the members the request's own resolution entered, in walk
  order, by the labels the `scope` note uses), computed or served, under the chain's key or
  the leaf key. With the shadow off no note is added. Nothing persisted changes.

### Changed

- **A leaf hit reports its own resolution's position to the shadow** (ledger #4991). With the
  leaf key and the shadow both on, a hit on a leaf entry used to report no prefix, which made
  every composite above it EXACT and left the two keys together unmeasurable; it now reports
  `R` as the position of the member that answered it in the current chain, re-based by its
  parent like any sub-answer. The design note states why that is sound, the grants case
  included. Only the shadow's counts change; nothing served does, and counts with the leaf key
  off are unchanged.

## 0.5.16

### Changed

- **Resolution trees now have a request limit** (ledger #4985). By default a root issue
  may issue 1,000,000 sub-requests. Each costs one unit, including a cache hit.
  A warm cache can answer where a cold one is refused, never with a different answer;
  clean reuse makes the same trade for depth. Further requests return `OverBudget`.
  Hosts can set `Kernel::with_max_requests` and narrow a run with
  `IssueContext::with_request_limit`. Cut retries share the pool. If a retry exhausts
  it, the kernel returns the last completed answer marked as having crossed a cut.
  The bound restarts where the run context is dropped, including the `Issuer` methods
  `issue_at_depth`, `issue_recording`, `issue_in_scope`, `issue_scoped` and
  `issue_with_parent`, and wrappers using the default `issue_in_context`.
  Remote kernels have their own limits. **Upgrade** requires no persisted state changes.
  The API is additive and patch-level. The default changes behavior for larger trees.

## 0.5.15

### Added

- **The consulted-prefix shadow** (ledger #4984, stage 1 of ledger #548, design
  `docs/design/consulted-prefix-key.md`). `Kernel::with_prefix_shadow(true)` records, for every
  kept answer, the prefix of its resolution chain the answer was a function of (`R` members in
  consulted order: its own resolution's answering member and each sub-answer's prefix, re-based
  onto its chain; a cache hit reports the `R` kept with its entry; a miss, a selection or a
  `Meta` is EXACT; with host grants declared the prefix also holds whether the chain is
  confined, which decides an endpoint's grant beyond `R`), and counts what a key on that
  prefix would have shared: `Kernel::prefix_shadow_counts` (`PrefixShadowCounts`) and a `prefix shadow` line on the
  `urn:kernel:cache` text face. A measurement only: no lookup, store, answer or trace changes,
  and the table is bounded (`SHADOW_KEYS`). Off by default, and off nothing changes. Additive:
  a patch. Nothing persisted changes.

## 0.5.14

### Changed

- **A kernel's grants are fixed once it has served a request** (ledger #4959).
  `Kernel::try_with_grants` returns the new `GrantError::AfterServing`, and `with_grants`
  panics with it, once the kernel has served any request, internal and failed ones
  included. Before this, grants could be added to a kernel that had served requests (it
  is taken by value, so only before it is shared) with nothing flushed: a composite that
  caught a refusal kept its cached answer, keyed without the grant table, and served it
  under the new authority. Grants declared before the first request, and repeated calls
  before it, work as before. `GrantError` is `#[non_exhaustive]`, so this is additive.


## 0.5.13

### Added

- **Leaf key: the pinned-clock and grant reads are recorded, and an answer varies on what its
  run read** (ledger #4855, design `docs/design/context-reads.md`). Only with
  `Kernel::with_leaf_key(true)`; off, nothing changes. `Invocation::pinned_now`, `clock_pinned`,
  `now` (on a fixed corridor's instant) and `grant` are recorded as `ContextReads`; `grant` no
  longer makes a run reach out. The temporal corridor leaves the base leaf key, so a leaf that
  never reads the time is shared across corridors and live, and a leaf that reads its grant is
  shared between chains with an equal grant. A run that read a set stores a marker under the
  base key and its answer under a secondary key of the set and its values. `urn:kernel:cache`
  shows `varies` and marker rows; traces carry `LEAF_VARIES_NOTE`. The Turtle face adds
  `ik:variesOnClock`, `ik:variesOnGrant` and `ik:leafMarker`: the JSON-LD context is
  regenerated and needs a vocab publish and a `/ns` deploy. Nothing persisted changes.

### Fixed

- **A hidden refusal now depends on what a miss depends on** (ledger #4795). Since ledger
  #2176, an existence-sensitive endpoint answers a caller it refuses with the same error
  and trace as a name that is not bound. The dependency set still differed. A composite
  that caught a real miss inside a `Threaded` or dynamic space depended on that space's
  thread. A composite that caught a hidden refusal did not. `Representation::threads`,
  `urn:kernel:explain` and `urn:kernel:dependents` showed the difference. A hidden refusal
  now records the thread of every changeable space its walk reached, as a miss does, so
  the two dependency sets differ only in the name asked. Each `Threaded`, dynamic or
  framed space notes its thread on a hit as it does on a miss, so a space that decorates
  its hits with an endpoint type of its own (an interception or naming overlay) hides no
  thread beneath it. Known limit: a miss also walks the spaces after the one holding the
  door (a later `Fallback` member, an outer chain layer), and a changeable one there is
  in the miss's set only. A test pins this. This also changes what a cut
  reaches: a composite that cached "not there" over a hidden door is now recomputed when
  that space's thread is cut, for example by a swap that changes its bindings. A change of
  grant is a change of cache key, as before. This is a patch-level change. **Upgrade:**
  nothing to do; nothing persisted changes.

## 0.5.12

### Changed

- **The leaf key's per-request identity costs less** (ledger #4854). With
  `Kernel::with_leaf_key(true)`, a request now computes the capability fingerprint once and
  uses it for both keys. Each instance's thread is named once, when the instance is
  registered, not on every request. The route hops are peeled by borrowing, not cloning.
  No partition, answer, sharing or `CacheCounts` value changes. Measured with
  `--example leaf_key` (Linux x86_64, 16 cores): the switch's cost on a leaf hit fell from
  about 215 ns to about 130 ns. On a new edit-stream point (cheap leaves probed between
  edits), the cost per probed lookup fell from about +150 ns to about +50 ns. This is a
  patch-level change. **Upgrade:** nothing to do; the cache is in memory.

## 0.5.11

### Added

- **An opt-in leaf key: an answer computed without a sub-request is shared across scopes and
  survives a route cut** (ledger #4844, design `docs/design/leaf-cache-across-arrangements.md`).
  `Kernel::with_leaf_key(true)`, off by default; off, no answer, entry, count, trace note or
  readout line changes. On, a successful cacheable `Source` answer whose run issued no
  sub-request, read no chain through selection and did not read its grant is keyed by the
  settled request, the capability, the endpoint INSTANCE (a token the kernel assigns, never
  reused, and a generation `Kernel::endpoint_reloaded` rotates), its grammar bindings, the
  session threads on its route and the innermost temporal corridor (or live), and nothing
  else of the chain. Leafness is observed per request, never declared: an endpoint can be a
  leaf for one argument and a composite for another. The route's threads (a `Threaded`
  space's, a missed space's, a frame's) hang from each delivery, never from the stored entry,
  so a composite over a leaf is still cut when its route changes while the leaf's answer
  survives; a session's thread is also recorded on the entry, so the session's end-cut drops
  it. A run that reached out is stored under the chain's key as before, and so is an
  instance seen for the first time (sharing starts at its second sighting) or one only its
  own resolution holds (a wrapper built per resolution, discounting the copy the kernel keeps
  when grants are declared): for those the switch does no worse than off. Every answer an
  identified instance computes, under either key, hangs from the instance's own thread,
  which `endpoint_reloaded` cuts, so a reload reaches first sightings, runs that reached out
  and composites over them; off, nothing records it and `endpoint_reloaded` does nothing.
  The instance registry is bounded at 4,096; a sweep that drops a LIVE instance cuts its
  thread too, so nothing it computed outlives its identity (a recompute, paid only past
  about 3,000 live instances).
  One request counts once across its two lookups. Readouts: `urn:kernel:cache`
  marks leaf entries (`ik:leafEndpoint`, `ik:leafToken`, `ik:leafGeneration` in the Turtle
  face, which omits `ik:chain` for them), counts leaf hits and stores apart
  (`CacheCounts::leaf_hits`, `leaf_stores`, read by the new `Kernel::cache_counts`), and a
  traced leaf step carries `LEAF_NOTE`. `Invocation::grant` and `Invocation::issue_granted`
  now mark the run as reaching out (observable only with the switch on). Measured
  (`--example leaf_key`, Apple M5 Max): every eligible hit on a returning instance pays
  about 145 to 155 ns with the switch on, and a computed run about 240 ns.

  **Upgrade:** nothing persisted changes: the cache is in memory. `CacheCounts` and
  `CacheRow` gained fields and are `#[non_exhaustive]`, so no consumer can have built one
  with a literal. The vocabulary gained three properties, so the published vocabulary and
  the namespace deploy move with the release (a patch).

- Trace spans record their verb in a `verb` note (ledger #4773).
  With `Tracer::wants_dependencies`, a tracer opts in to one `depends-on` note
  per name in the answer's dependency set, up to 32, plus a `depends-on-more`
  count if any were omitted. Cache hits use the stored set.
  `Invocation::trace_note` drops the reserved keys `verb`, `depends-on`, and
  `depends-on-more`. The `TraceEvent` fields and wire layout are unchanged.

- `urn:kernel:uncached` now offers a live Turtle face for the bounded uncached
  computation log and its cached failure footer (ledger #4782). The text face
  is unchanged. This is a patch-level addition.

- **`ArgSpec::requires`: the capabilities an argument adds** (ledger #4814, steps 1 to 5 of
  `docs/design/argument-capabilities.md`). An input that needs more authority than its action
  declares it: `ArgSpec::new("attach").optional().requires("urn:cap:email:attach")`. The floor
  adds the scopes of each GIVEN input to the action's, before the cache and before dispatch, so
  a holder of the action's scope alone is `Denied` for the input and the endpoint is never
  entered. The sentence is ``denied: capability does not grant `urn:cap:email:attach` (declared
  by `urn:email:send` for the input `attach`)``; `Error::lacking` lists the action's scopes,
  then the inputs'. The action-level sentence is unchanged. `urn:kernel:validate` refuses the
  same call at the input's `sh:resultPath`; `urn:kernel:actions` still offers the action and
  says `ik:unavailableInput` (with `ik:lacks`) for an input the caller cannot use. `ActionMatch`
  gains `unavailable: Vec<(String, Vec<String>)>`; `Description::required_scopes_for` and
  `unsatisfied_scopes_for` take the given inputs.
  An input present on every call cannot add authority, so `requires` is refused on one that
  has a `default`, is `required`, is fixed, or is a binding: every request for that verb, and
  for every verb the description does not declare, fails with `InvalidArgument` naming the
  endpoint, the input and the rule (`Meta` is still answered), and `Description::validate`
  refuses it. Declare such a scope on the action. A named request that fixes a gated input, or
  declares one it always gives (`required`, a `default`), lifts its scopes onto its own action;
  a name that declares an input the target gates keeps the target's scopes on it.
  New term `ik:unavailableInput`; `ik:requires` and `ik:lacks` gain input-node readings. A
  contract with no input `requires` keeps its JSON, Turtle and contract IRI. A patch (0.5.11).
  **Upgrade:** nothing persisted changes shape. An endpoint that adopts the field keeps its own
  run-time check for one release, because an older kernel ignores the field and would admit the
  call; its contract IRI changes once, because the input node gains `ik:requires`, so a host that
  pins contract IRIs re-reads them. `ArgSpecWire` does not deny unknown fields, so an older
  kernel still deserializes a newer peer's JSON and drops `requires`: the limit is old kernel,
  new peer. A host that builds `ActionMatch` by literal adds `unavailable: Vec::new()`.

- **A swappable space for host-built doors, with every swap reported** (ledger #4813).
  `Swappable` holds a space a host builds in Rust while it runs (gonk's browse roots, a
  reloaded module, a discovered peer), which `DynamicSpace` cannot, since it builds from a
  declaration against a registry. `Swappable::swap(&kernel, next)` replaces the inner space,
  cuts the space's thread and calls `Kernel::bindings_changed`, in that order, and returns
  the old space; there is no public way to do one step without the others. Its name and
  thread are `urn:iki:space:swappable:{name}`. `Swappable::with_initial` sets the first
  doors, `Swappable::frame` wraps a named level or confinement so an answer resolved inside
  it is cut by a swap, and `Swappable::status` returns a `SwapStatus` (name, swap count,
  time of the last swap by `with_clock`, else the kernel's clock). A host installs one
  observer per kernel with `Kernel::set_swap_observer`; it receives a `SwapEvent` for every
  `Swappable` swap and every successful `DynamicSpace` bind through that kernel, after the
  cut, outside every lock. `DynamicSpace` is now built on `Swappable`; its behavior is
  unchanged. Topology gains `SpaceKind::Swappable` and `ik:SwappableSpace`; `build` refuses
  an `ik:SwappableSpace` node by name with `DeclarationError::Swappable`.

  **Upgrade:** nothing persisted changes. `SpaceKind` and `DeclarationError` are
  `#[non_exhaustive]`, so a consumer's wildcard arm receives the new variants. The
  vocabulary gained a class, so the published vocabulary and the namespace deploy move
  with the release (0.5.11, a patch).

- The `decaying-cost-aware` cache policy is opt-in; `half_life_requests` is
  positive, defaults to 4096, and can be set per partition. All defaults remain
  unchanged (ledger #4764). This is a patch-level addition.

- **Overlapping cache misses, off by default** (ledger #4751).
  `Kernel::with_overlap_counting(true)` enables `CacheCounts::miss_overlapping` and its
  `urn:kernel:cache` readout. When enabled, a miss updates an active-key map under the
  lookup lock, then takes the lock again to release the key on completion, failure, or
  cancellation. When off, the cache does not initialize the map or register misses.
  Hits never touch this tracking, and computations are not coalesced. This is a
  patch-level addition.

### Changed

- Cache bound enforcement builds resident facts once per call without copying resident strings,
  preserving policy ordering and victim choices (ledger #4752). This is a patch-level change.

### Fixed

- **`declare` builds for browsers with a fresh dependency resolution** (ledger #4850).
  Enable the `wasm_js` backend for getrandom 0.4 as well as 0.3 on
  `wasm32-unknown-unknown`. This is a patch.

  **Upgrade:** once consumers require this release, they may drop their own getrandom 0.4
  `wasm_js` workaround for `declare`.

- Requests made from a self-delegating mapper and directly from the same level now share
  a cache entry when the mapper's found path differs only by consecutive copies of that
  level (ledger #4766). This is a patch-level change.

- **A debug build fits the default nesting budget on a 2 MiB thread again** (ledger #4672,
  follow-up of ledger #4670). `Kernel::issue_answer` keeps only its awaits in its async body: its
  synchronous head (`prepare`), the cache lookup (`cached_answer`), the invocation it builds
  (`invocation_for`), what it makes of an answer (`invoked`), its failure arm
  (`invoke_failed`) and its store and trace tail (`store_computed`) moved out of line, as
  `settling` was. Its debug frame went from 17,824 bytes (0.5.10) to 9,328, so the deepest
  nesting that fits a 2 MiB thread went from 58 to 79 levels in debug (above
  `DEFAULT_MAX_DEPTH`, 64) and from 355 to 406 in release.
  `tests/nesting_stack.rs` now pins the debug floor at `DEFAULT_MAX_DEPTH`. No behavior change.
  **Release cost, measured with `examples/hot_path.rs`** (macOS aarch64, medians of three
  runs of 21, main and this change run alternately; the cache lookup `cached_answer` is not
  forced out of line, so release may inline it): a cache hit costs about 15 ns more (+2.8% at
  depth 1, 527 to 542 ns; +2.8% at depth 32), a 1,000-deep chain about 10 ns more (+0.8 to
  +1.0%), memoized Ackermann A(3,10) +0.2% (1,835 to 1,839 ns), and a 64-deep chain about
  80 ns more (+6.5 to +7.1%, 1,145 to 1,226 ns not stored; the least steady point, its runs
  spread by about 3%).

### Documentation

- Measured [fixed and per-entry thread cut costs](docs/design/cut-cost.md) at depths 1, 3, and 6 with the cone off and on (ledger #4765).

## 0.5.10

### Added

- **Validate at the top, and retry, opt-in** (ledger #4724, `docs/design/validate-and-retry.md`).
  `Kernel::with_cut_retries(n)` brackets the kernel's own changes (a `Sink` or `Delete` opens
  its target's thread before its endpoint runs; a `DynamicSpace` bind opens both its own thread
  and `urn:kernel:bindings` right before the swap, so the catalog, the manifold and every
  description are covered too; each closes once its cut has propagated) and checks the answer
  to each outermost
  `Source`, `Exists` or `Meta` request. An answer computed across a change it depends on is
  computed again, up to `n` more times, and otherwise returned marked:
  `Representation::crossed_cut()`, with `urn:kernel:uncached` saying
  `cut-in-flight after N attempts`. `Kernel::changing(thread)` brackets a change a host makes
  outside the kernel. A store now declines an answer that carries a thread with a change open.
  Both checks read the changes open when they run, not when the computation started, so a
  change that opens mid-computation stops the answer too. `tests/concurrency_cases.rs` shows
  what each safeguard is for, with a negative control where one can be built.
  A kernel that does not opt in behaves as before. Nothing persisted changes.

## 0.5.9

### Added

- **Cache hit and miss totals by cause** (ledger #4740). `ReprCache::counts()` returns
  `CacheCounts`: kernel-wide hits, and misses split into never cached, expired,
  invalidated by a cut thread, evicted by the bound, and valid-but-unusable for the
  request. `urn:kernel:cache` prints them as two lines after `evictions`. They are plain
  counters bumped under the lock a lookup already holds; reading them changes nothing and
  makes nothing uncacheable. "Evicted" is remembered for the last 4096 evicted keys; an
  older eviction reads as never cached. A cached failure served is counted in none. No
  persisted data changes.

### Fixed

- **Cache probes retain the current binding's defaults** (ledger #4695). A request
  resolved before a binding change can no longer restore its old defaults to the
  cache-status probe after the binding change clears them. This corrects `is_cached`;
  served answers are unchanged. No persisted data changes.

### Changed

- **Live clock reads are cache dependencies** (ledger #4680). This is a behavior change.
  When an endpoint reads world time through `Invocation::now()` from a clock not fixed
  at the keyed corridor instant, it and any composite built on its answer are recomputed
  on every read, even if the endpoint declares the result cacheable. The uncached trace
  note and `urn:kernel:uncached` say "read the live clock". Use `pinned_now()` for cacheable
  as-of data and `operational_now()` for timeouts, budgets, and expiry. An attached clock,
  even a fixed one, is not covered by the key. Readings from a `FixedClock` corridor can
  still be cached. No persisted data changes.

### Internal

- **Swap and cache race schedules are pinned** (ledger #4695). Tests cover a composite
  straddling a dynamic bind, concurrent misses for one key, and host-managed swaps
  before their thread cut. These tests preserve today's behavior.

- **The cone's shadow compares cuts and dependents, and the cone is measured** (ledger #4681,
  Steps 3 and 4). `Kernel::with_cone_validity` is still off by default, so nothing a host
  caches changes. With the doc-hidden shadow on, each cut now compares the entries and cached
  failures each path says it reached, then every entry's validity. `urn:kernel:dependents` and
  the listeners' dependents are compared the same way. Hits and stores were compared already.
  The oracle composition in `tests/thread_sets.rs` now also runs with the cone on, with cuts
  landing inside evaluations, and with clean reuse set explicitly on and off. A kernel-level
  test pins that a set another kernel admitted is flattened, so cuts stay per cache. A test
  counts the sets alive after every entry is evicted. A cone's index rows and stamps are now
  pruned on an amortized schedule, so dead registrations stay bounded. The benchmark examples
  take `IKIGAI_CONE=1` to measure with the switch on, and the doc-hidden
  `Representation::cone_shape`, `Kernel::cone_census` and `Kernel::cone_sets_alive` read
  what a set holds. No public API or persisted data change.

- **The cone's structure, not yet consulted** (ledger #4681, design §8.2.6). A crate-private
  `cone` module holds dependency sets that point at their children's sets, per-cache stamps,
  a thread index, and a cut that walks its cone. Tests pin conditions 1, 3 and 4 and C4
  eviction on the structure. No kernel builds these sets and no cache decision reads them,
  so nothing a host caches changes. No public API or persisted data change.

### Documentation

- **Validate at the top and retry when a cut landed mid-computation, designed** (ledger #4696).
  `docs/design/validate-and-retry.md` settles where the retry sits (the kernel's public entry
  points only), which verbs (Source, Exists, Meta; a Source declared `resend_unsafe`, or one
  whose computation wrote, is not retried), the bound (`with_cut_retries`, off by default,
  2 recommended) and how a caller sees an answer marked as computed across a change. It
  states the guarantee and its premises. A reader that runs entirely inside a write sees half
  of it and passes today's check, because a write's cut lands after its endpoint returns, so
  the design brackets changes. Measured: the check costs about 70 ns when nothing was cut and
  about 11.5 ns per cut since the snapshot, up to about 47 µs for the whole cut log. A new
  table in `thread_cone_baseline` has these numbers, and a new example, `retry_storm`, shows
  that retries settle sparse cuts and only multiply the work when cuts are dense.
  `tests/validate_and_retry.rs` pins today's behavior. Design, a test and benchmarks only; no
  behavior change.

- **Time-bucketed answers** (ledger #4698). Document the exception allowing an
  answer to compute its current period from `operational_now()` outside a pinned
  corridor when it expires at the end of that period. A doctest verifies caching
  within a minute and recomputation at its boundary. No behavior or persisted data change.

- **The witnesses' reach, measured, as the cone's baseline** (ledger #4681). A union whose
  basis is more than six set operations back is not known to any witness and walks, linear in
  the set: at 16,000 threads, 585 µs a request seven operations back against 49.5 µs six back
  (1.00 ms against 41.9 µs when each step also declares a thread). Two new benchmark examples,
  `thread_basis_reach` (that cliff) and `thread_cone_baseline` (a hit, a cut and how long it
  holds the cache lock, heap per entry, a cut storm, and three host shapes), record today's
  numbers for the cone of `docs/design/golden-thread-cost.md` §8.2.6, and a unit test in
  `thread_set.rs` pins the cliff. Benchmarks and a test only; no behavior change.

- **What catching a depth refusal does** (ledger #4679). `Invocation::issue` now says that a
  depth refusal means "not computed within the budget", never "absent" or "false", and what an
  endpoint that catches one and answers gets: the answer is never cached and never clean, and
  with clean reuse on (the default since 0.5.7) the same request at the same depth can answer
  differently depending on what is cached, either the cold answer at this budget or the one with
  enough depth, never a stale or wrong value. Where "could not be computed" must not read as a
  negative, propagate the error. The comments in `tests/clean_reuse.rs` that still said clean
  reuse is off by default now say 0.5.7. No behavior change.

- **The stack a nested resolution needs, measured and pinned** (ledger #4670, found moving
  ikigai-ui to 0.5.7). On a 2 MiB thread, the deepest chain of nested sub-requests that fits
  is 419 levels in a release build of 0.4.3 and 372 in 0.5.7 and 0.5.8; in a debug build, 68
  and 62. A debug build therefore does not fit `DEFAULT_MAX_DEPTH` (64) on a tokio worker's
  default stack, and a stack overflow aborts the process. `Kernel::with_max_depth` now states
  the stack a host must give its workers (about 5.6 KiB a level in release, about 33 KiB in
  debug, plus the endpoints' own frames). `tests/nesting_stack.rs` probes the chain in a child
  process on a 2 MiB thread and pins a floor: 256 levels in release, 48 in debug. No behavior
  change.

- **A cacheable answer computes from `Invocation::pinned_now()`, never `now()`** (ledger #4551,
  found building `ikigai-store` PR 116, ledger #4286). Under a temporal corridor whose clock
  ticks, `now()` (through `Scope::now()`) reads that clock again on every call, while
  `pinned_now()` stays at the instant the corridor read at injection, the one the cache key
  covers; a clock attached with `Invocation::with_clock` wins over both in `now()`. An answer
  computed from a `now()` that has moved is cached under a key that does not name the time it
  holds. `pinned_now()` now says so with a doctest over a ticking corridor clock, `now()`,
  `Scope::now()` and `clock_pinned()` point to it, and `clock_pinned()`'s example computes from
  `pinned_now()`. `tests/pinned_now.rs` pins the cache consequence. No behavior change: a
  corridor's `now()` still ticks with its clock, and with a `FixedClock` corridor (every one the
  engine's `as-of=` builds) the two agree. The stale-cache behavior documented here
  was superseded by ledger #4680 above.

## 0.5.8 (unreleased)

### Documentation

- Document how a host changes a `Threaded` space's bindings (ledger #4619). Swap the
  bindings, cut the space's thread to invalidate cached reads, then call
  `Kernel::bindings_changed` to refresh the manifold and catalog. The doctest
  shows a fall-through answer and a composite that caught an unresolved error
  both recomputing. No behavior change.

## 0.5.7 (unreleased)

### Changed

- **Clean reuse is on by default** (ledger #4598; the switch is ledger #4581). A cached answer
  whose computation met no depth refusal anywhere is now served at any depth within the
  nesting budget, so a warm cache answers a chain a cold evaluation at the same budget would
  refuse, and the budget a chain needs drops to the depth of what is not yet cached. An
  answer that is not clean is served only at the depth it was computed at, and the budget
  check still comes first. What a reused answer is never changes: it is the answer a fresh
  evaluation gives once it has enough depth. ⚠ An endpoint that CATCHES a depth refusal (a
  template fallback, a Lisp handler, any code that turns an `Err` into an answer) can now
  answer differently depending on what is cached: never stale and never a wrong value, but
  not always the cold answer at the same budget. Such an answer is never stored.
  `Kernel::with_clean_reuse(false)` restores the old rule (served at depth `n` only where
  `n + δ ≤ max_depth`). No API, wire, cache-key or persisted change.

## 0.5.6 (2026-11-30)

### Added

- Source actions can declare append-only history in their description; Meta and the catalog
  expose the commitment (ledger #4589). Absent and false mean not established. No persisted
  data changes; existing descriptions remain unestablished.

### Changed

- **An accumulator's thread-set union is no longer quadratic** (ledger #4591,
  `docs/design/golden-thread-cost.md` §8.2.5). The root of a set made by a union or an insertion
  now carries a containment witness: up to six sets it is known to contain and up to six sets it
  is exactly a small delta (at most sixteen threads) over. A union asks the witnesses before it
  walks, so an answer that reads a set whose threads it already holds, but none of whose nodes
  it shares, costs the delta rather than the set. In `thread_fan_in` the accumulator is flat at
  about 8 µs a request (269 µs at 8,000 steps before) and building 16,000 steps takes 130 ms.
  Every set has exactly the members and the shape it had before; the witness is never read for
  membership, iteration, the readout, the race check or the cut log. No public shape, wire or
  cache-key change; nothing persisted changes.

### Fixed

- **A `Threaded` space now records its misses, as `DynamicSpace` does** (ledger #4593). A host
  that swaps the space's inner bindings and cuts its thread now also drops an answer that fell
  through the space to a later one, and a composite that caught the `Unresolved` for a name the
  swap now binds; before, both stayed cached and stale. Ending a session (a cut of a session
  space's thread) now also drops that session's fall-through answers, within its own cache
  partition only. No public shape change; nothing persisted changes.

## 0.5.5 (2026-11-29)

A patch release: additive descriptions of fixed delegation grants in Meta and the catalog.
A kernel with no grants serves the same descriptions as before.

### Added

- **A module's fixed grant is stated where the module is described** (ledger #4163). A `Meta`
  answer (Turtle, JSON and text faces) states the grant the asked door acts under, by the rule
  dispatch uses, and `urn:kernel:catalog` states every door of an endpoint that was given one.
  New `Description::delegations` field (a `Vec<Delegation>`: `door`, `prefix`, `scopes`), written
  only by the kernel: whatever an endpoint's `describe()` puts there is replaced. Omitted from
  JSON when empty, so a kernel with no grants serves the same bytes as before. A struct literal
  of `Description` that does not end in `..Default::default()` needs the new field.
- **Vocabulary** (`ikigai-vocab`): `ik:Delegation`, `ik:actsUnder`, `ik:delegatedAt`,
  `ik:delegationPrefix` and `ik:replacesCallerCapability`; scopes reuse `ik:scope`. The Turtle
  face writes one `ik:Delegation` node per door, `urn:ikigai:endpoint:{id}:delegation:{door}`.
  Needs a vocabulary publish and an `/ns` deploy.

## 0.5.4 (2026-11-29)

A patch release: how the kernel carries golden threads changes, and what they mean does not, and
one additive builder. No public shape, wire or cache-key change, and no behavior change unless a
host turns the new builder on.

### Added

- **`Kernel::with_clean_reuse(bool)`, off by default** (ledger #4581). Each cache entry (and each
  cached failure) now records whether its computation was **clean** (no `DepthExceeded` anywhere
  in it, a hit counting its entry's bit, a caught refusal counting too) and the depth it was
  computed at. With the switch on, a clean entry is served at any depth within the nesting budget,
  not only where `n + δ ≤ max_depth`, and one that is not clean only at its own depth; the budget
  check still comes first. A chain of any height then builds under a small budget, one level per
  request over a clean hit: on the chain benchmark, 32,000 levels under a budget of 8, at the same
  per-request cost. Off, the rule is exactly today's. Two facts the switch rests on, pinned in
  `tests/clean_reuse.rs`: every stored entry is clean today (a composite that catches a refusal
  is uncacheable, R4.5), and with the switch on an answer that catches a refusal can depend on
  what is cached, which is why it is off by default.

### Changed

- **Golden-thread sets are shared, not copied** (ledger #4581; `docs/design/golden-thread-cost.md`
  §3.A). A cacheable answer carries the full closure of the threads beneath it, as before, but as
  a persistent set of interned thread names behind an `Arc`: a composite over one sub-request
  holds its child's set and adds its own name in O(log S) instead of copying all S. Names are
  interned process-wide to never-reused 64-bit ids held by reference-counted handles, and the
  table forgets a name only when nothing holds it, so a set outside the cache (an in-flight
  request's, a held representation's) can never carry an id the table has forgotten. On the chain
  benchmark (`examples/thread_chain.rs`) a stored miss at depth 8,000 goes from 1.52 ms to 41 µs.
  `Representation::threads()` keeps its signature and meaning, built from the shared set the first
  time it is asked for.
- **A cache hit with nothing cut since its store is one comparison** (ledger #4581, the second
  half of §3.A). An entry no longer pins one generation per thread: it records the cut sequence
  it is valid at, and the generations table becomes each thread's last cut. A hit compares the
  sequence; after cuts, it checks the cheaper of the cuts logged since (each a membership test)
  and its own threads (each a lookup), then moves its sequence forward so the next hit is one
  comparison again. A store no longer copies its threads into edges. On the chain benchmark a
  stored miss is flat with depth (about 3.8 µs from 1,000 to 32,000 levels), and so is a hit after
  a cut (about 0.6 µs, from 47 µs at 8,000). The cut log and the last-cut table hold each cut thread weakly,
  and the sweep forgets a thread's last cut once no set holds it, a pass over the table instead of
  over every entry's threads, never held up by another kernel in the process cutting the same
  names. `urn:kernel:threads` still reports how many times each thread was cut.

## 0.5.3 (2026-11-29)

A patch release: one additive module in `ikigai-vocab`. No wire, cache-key or behavior change.

### Added

- **A renderer for a host's practices** (ledger #4562; `docs/design/host-practices.md`).
  `ikigai_vocab::practices` builds a `PracticeSet` of statements and checks and renders it to
  `text/turtle` (`to_turtle`, linking the version's signature with `ik:practiceSignature`),
  `application/ld+json` (`to_json_ld`, the same graph under an inline context copied from the
  bundled one) and `text/plain` (`to_text`, one line per statement in words, each result a
  word), or by media type with `render`. Every node is named by the `practice_*_iri` builders,
  never a blank node. Every face refuses, with a `PracticeError`, a statement with no check or a
  check with no result, a Pass or Fail without a summary and a date, a Blocked without why, and
  host text holding a control character. It signs nothing: a host composes `urn:sign:sign`.
  Additive: nothing persisted or emitted before changes.

## 0.5.2 (2026-11-28)

A patch release: the delegation API below is additive public API on `Kernel` and
`Invocation`. No wire, cache-key or behavior change for a kernel with no grants.

### Added

- **A host's published practices, as vocabulary** (ledger #4561;
  `docs/design/host-practices.md`). `ik:PracticeSet`, `ik:PracticeStatement`, `ik:PracticeCheck`,
  their properties, the `ik:PracticeArea`, `ik:CheckMethod` and `ik:CheckResult` schemes,
  `ik:practice` (from a host in `urn:kernel:topology`) and `ik:practiceSignature`, with
  `urn:ikigai:shape:practice-*` shapes that refuse a blank node and a statement whose check has
  no result. `ikigai_vocab::PRACTICE_REQUEST` reserves `urn:host:practice`, and
  `PRACTICE_PREFIX` with `practice_iri` and its siblings the `urn:iki:practice:host:{host}`
  family. Additive: no existing term, shape or name changes. Public at `/ns` only after a
  vocab publish and a `/ns` deploy.

- **`Invocation::nothing_written()`** (ledger #4064, from the Sink idempotency research). A
  dispatched `Sink` or `Delete` cuts its target's thread even when it changed nothing, so a
  replayed answer invalidated every cached read of the target. An endpoint that knows the
  invocation wrote nothing (a recorded replay) says so, and the kernel skips the cut of that
  invocation's own target. Sub-requests do not inherit it; a failure with no assertion still
  cuts. Call it at the point the endpoint returns the replay, never earlier: it cannot be
  withdrawn, so a later partial write would go uncut.
- **Sub-request delegation for statically enumerated grants** (ledger #3769;
  `docs/design/sub-request-authority.md`, Part B). A host declares at construction which of its
  endpoints may act under which fixed scopes: `Kernel::with_grants(&host, [(prefix, scopes)])`
  (or `try_with_grants`, returning a `GrantError`). The prefix only selects, when the table is
  built, the root's exact bindings under it; each is resolved then, and the grant is given to
  that name and the endpoint that answered it. At dispatch the grant applies only when the
  answering endpoint is that same endpoint at that name. A template or fallback binding under
  the prefix, a mounted peer, a space that builds a fresh endpoint per resolution, and a door
  swapped in after construction get no grant, and their delegated hop is `Denied`. A prefix
  covers a name only on a segment boundary (`urn:dash` covers `urn:dash:prices` and
  `urn:dash/raw`, never `urn:dashboard-other:x`), and two prefixes overlap on the same rule.
  Such an endpoint issues a sub-request under exactly its grant with `Invocation::issue_granted`
  / `source_granted`, instead of its caller's capability; `grant()` shows it. Each grant is the
  host's capability attenuated, so none exceeds what the host holds; prefixes are disjoint; no
  scope is request-derived; an endpoint a confinement answered gets no grant, nor does one found
  in a level on a confined chain; a rewrite a space reports cannot move an endpoint into a grant
  (the asked and the reported name must fall under the same one; the kernel's own alias table
  still routes into a grant); the grant replaces the caller's for one hop and is never
  inherited; the floor stays the caller's; with no grant bound it is `Denied`, never a fallback.
  The delegated hop's trace event carries the grant as its capability with `GRANTED_NOTE` and
  `GRANTED_FOR_NOTE`, and its cache entry is keyed under the grant's fingerprint.
  `Kernel::grants` lists the table and `grant_for` gives the grant beside an enumerated door.
  Additive: a kernel with no grants behaves exactly as before.

### Fixed

- **Meta runs its transreption steps the way an `Invocation` does** (ikigai-rs/ikigai-core PR 360).
  A Meta answer that needed a transreptor ran the step under Meta's own span, and
  `Kernel::issue_body` returned a collected buffer instead of the step's one-shot body. Meta now
  uses `Invocation::transrept` in the described endpoint's resolved scope, so each step takes the
  ordinary sub-request path for authority, trace, depth and body handling, and a streamed final
  step reaches a body caller uncollected (byte callers still collect it under their run budget).
  Renderer-first selection, the canonical Turtle fallback, lossy consent and Meta's caching of
  buffered answers are unchanged.
- **The generation sweep no longer rescans on every store when pinned threads exceed its
  watermark** (ledger #707). The sweep forgets thread generations no entry pins once the map
  passes `max(2 × max_entries, 1024)`. When the pinned threads alone were above that, no sweep
  could get the map under it, so every store repeated a pass over every resident edge under the
  cache lock. Measured in release at 4096 entries each pinning 8 cut threads: 1.85 ms a store,
  against 0.3 µs. The next sweep now waits until the map holds twice what the last one kept. What
  a sweep forgets is unchanged, and the map stays within twice its pinned threads or the base
  watermark, whichever is larger.

## 0.5.1 (2026-11-25)

### Added

- **Optional inline readers: `Invocation::optional_arg` and `Invocation::optional_str`**
  (ledger #4370, `docs/design/optional-arguments.md`). `inv.inline_str(name).ok()` and
  `.unwrap_or(default)` discard every error, so invalid UTF-8, a reference or a body where an
  inline value was expected silently read as "absent" and selected the default. The new
  readers answer `Ok(None)` for a missing argument alone and `Ok(Some(..))` for a present
  inline value, an empty one included; text requires UTF-8, bytes accept anything. A
  `Reference` or `Content` argument (an attached or stored body) is an `InvalidArgument`
  naming it, and is neither resolved nor fetched nor consumed. Every other error propagates
  unchanged, and a test pins that only `MissingArgument` is translated. Write
  `inv.optional_str("format")?.unwrap_or("text")`. A declared by-value default is injected
  before dispatch, so it reads as present. Additive; `tests/optional_arguments.rs` replaces
  the test-only prototype.

### Upgrade

No persisted state changes; nothing to migrate.

## 0.5.0 (2026-11-24)

`Invocation::time_left` changes what it measures (below), a deliberate behavior change, so the
next release is a minor.

### Changed (behavior)

- **`Invocation::time_left` is measured on operational time** (ledger #1916,
  `docs/design/time.md`). The run's deadline (`not_after`) is an instant on the kernel's
  clock, but `time_left` subtracted `Invocation::now()`, which reads a temporal corridor's
  pinned instant first: under a corridor pinned in the past a 500 ms deadline read as
  10,499 ms left, and under one pinned in the future as 0 (`tests/operational_time.rs`
  reproduces both). It now subtracts the new `Invocation::operational_now()`, so neither a
  corridor nor a world clock attached with `Invocation::with_clock` moves it. A detached
  test that measured `time_left` against a clock attached with `with_clock` now reads
  `None`: attach it with `with_operational_clock` instead. `time_left` is still `None` with
  no deadline and on a kernel with no clock; the docs now say so.

### Added

- **Operational time, readable and enforceable** (ledger #1916). `Kernel::now()` and
  `Kernel::clock()` report the clock installed with `with_clock`, and nothing else: `None`
  on a clockless kernel, never the system's clock or a corridor's. `Invocation::operational_now()`
  reads the issuer's clock; `Invocation::with_operational_clock` is a detached test seam,
  read only when there is no issuer, so it cannot move a kernel-issued run's deadline.
  `Invocation::time_left_checked()` tells no deadline (`Ok(None)`) from no clock to measure
  one (`Unsupported { verb: None, .. }`), for code that must enforce the deadline.
  `Kernel::deadline_in(left)` rebuilds a deadline from a remaining duration on the kernel's
  own clock and refuses with `Unsupported { verb: None, .. }` without one: what a wire door
  does with a peer's `time_left_ms`, instead of adding it to `SystemClock`.
- **`Invocation::pinned_now`: the pinned instant on its own** (ledger #4285). `now()`
  merges a clock attached with `with_clock`, a temporal corridor's and the kernel's, and an
  endpoint holds no `Scope`, so it could not tell an as-of instant from a live one. New:
  `Invocation::pinned_now() -> Option<Time>`, the instant the chain's innermost temporal
  corridor read at injection (`Scope::with_named_at`), and `None` when no corridor pinned
  time, whatever clock the kernel or the caller has. It is the instant the chain's
  fingerprint hashes, so an answer computed from it is covered by the cache key, as
  `clock_pinned` is. For the SPARQL `NOW()` rewrite in `ikigai-store`
  (`docs/design/sparql-now-clock.md` there), which may then cache under a pinned corridor.
  Additive.
- **A `Delete` can say it is not idempotent** (ledger #4063). `Verb::is_idempotent` says
  every `Delete` is, and `ikigai-throttle`'s `Retry` sends one again on a transient
  failure, but an intray take with no selector pops the NEXT tuple on a repeat: one call
  behind `Retry` consumed two tuples and handed the first to nobody
  (`docs/research/sink-idempotency/repro-delete/` reproduces it against the published
  `ikigai-intray` 0.7.1 and `ikigai-throttle` 0.6.2). New: `Resend::Unsafe` (JSON
  `"resend": "unsafe"`, `ik:resendSafe false`, fed into the contract digest as the byte `5`
  then `2`), the builder `ActionSpec::resend_unsafe`, and `ActionSpec::may_resend` /
  `Description::may_resend`, the one question a retrying overlay asks: the declaration when
  there is one, the verb's default when there is not. A `Delete` that declares nothing, and
  every existing contract, is unchanged; validation refuses `resend_unsafe` on a read.
  `Resend` is `#[non_exhaustive]`, so the new variant breaks no match outside core. Throttle
  still asks the verb alone until it adopts `may_resend`.
- **`urn:kernel:constraint over=start`: the totals since the kernel started** (ledger
  #4096; `docs/design/constraint-history.md`, build step 3). One row per endpoint and target
  shape: computed count, of which stored and of which failed, cache hits, uncached and
  failed milliseconds (inclusive of sub-requests), and a count per reason an answer was not
  stored, in the kinds `urn:kernel:uncached` names (`declared`, `dependency`, `policy`, …).
  Per kernel, the start time on its clock and the total resolutions recorded. Every count
  only grows, so a host's sampler subtracts two readings and loses nothing; a different
  start time is a restart. A row is found by the endpoint that computed the answer and named
  once by its `describe().id` and the target's shape, the IRI with each captured template
  value replaced by `{name}` (`urn:file:{path}`): no argument or template value is
  recorded. A cache hit credits the row that computed the entry, which each entry now
  carries (one `u32`). At most 256 rows; past that, new endpoints are counted in one
  `(other)` row, and nothing is evicted. Updated under the window's lock, with no second
  lock. Same capability (`urn:cap:kernel:inspect`), both faces, every row listed,
  uncacheable. `over=window` is the default, and the window's answer is unchanged.
  Vocabulary: `ik:ConstraintTotals`, `ik:totalResolutions`, `ik:kernelStartedMillis`,
  `ik:totalsRow`, `ik:endpointId`, `ik:targetShape`, `ik:storedCallCount`, `ik:notStored`,
  `ik:reasonKind`, `ik:count`, `ik:foldedEndpointCount`, and for the samples a host writes,
  `ik:ConstraintSample`, `ik:sampledHost`, `ik:sampleSource`, `ik:kernelStarted`,
  `ik:sampleSince`, `ik:sampleUntil`, `ik:sampleResolutions`, `ik:sampleRow` and
  `ik:meanUncachedMillis`; `context.jsonld` regenerated.

### Fixed

- `urn:kernel:constraint` now records a resolution that failed (ledger #4095). The
  invocation's error arm returned before the window recorded anything, so an endpoint that
  spent 30 s timing out was invisible to the constraint while the trace showed it. A failed
  resolution now counts as uncached, and its time ranks with computed time, since both
  spent capacity. `ik:uncachedCallCount` and `ik:uncachedMillis` include failures, and
  each row states the failed part: `ik:failedCallCount`, and `ik:failedMillis` on a
  kernel with a clock. The text face appends `· N failed (Mms)` to a row with failures.
  Each sample now keeps the end time `elapsed_since` already read (8 bytes, no extra clock
  read), and both faces state the window's span: `· samples from …ms to …ms on the
  kernel's clock` after the text face's header, on the same line, and `ik:windowFirstSampleMillis` and `ik:windowLastSampleMillis` in the
  Turtle face. Every existing line and term is unchanged in form. Vocabulary: four new
  terms in `vocabulary.ttl`, with `context.jsonld` regenerated.

- Media type comparison now reads complete quoted parameter values, including escaped
  characters, and checks every occurrence of shared parameter names in either order.
  `ReprType` prints parameter values with quoting and escaping when needed, folds ASCII case
  for the essence, parameter names, and charset, and replaces builder parameters by
  case-insensitive name. Representation content IDs follow the corrected canonical spelling.

## 0.4.2 (2026-11-22)

### Added

- **An idempotency-key toolkit for `Sink` endpoints** (ledger #4056, from the research note
  `docs/research/sink-idempotency.md`, section 5.5). A new public module
  `ikigai_core::idempotency`:
  - `IdempotencyKey` (also at the crate root): the `idempotency-key=` token, parsed with the
    ledger key's alphabet (ASCII letters, digits, `-._~:`, 1 to 256 characters), with
    `from_request`, `mismatch` (an `InvalidArgument` saying the key "was used for a different
    request") and `in_flight` (a `RetryAfter`).
  - `Request::fingerprint_without(arg)`: the request's id with one argument left out, equal to
    the id of the same request without it, and independent of argument order.
  - `Replay`, `ReplayScope` and `ReplayOutcome`: the record an endpoint stores in the same store
    update as its write (scope per endpoint, principal and token; fingerprint; media type;
    bytes; outcome; recorded at), with a stable, versioned byte encoding (`to_bytes` /
    `from_bytes`) that a test pins. Only a success and a post-decision `Conflict`, `NotFound`
    or `Gone` are recorded.
  - `ActionSpec::resend_window(Duration)` and the field `resend_window_secs` (JSON
    `resend_window`), projected on the catalog's contract node as `ik:resendWindow`, an
    `xsd:duration`. Validation refuses a window without `Resend::Key` or under 24 hours. Fed
    into the contract digest only when declared (tail byte `6`), so every existing contract
    keeps its IRI.
  - The vocabulary term `ik:resendWindow`, and the JSON-LD context regenerated. `/ns` needs a
    redeploy after the vocabulary release.

  Core stores nothing, and no default behavior changes.
- **`Endpoint::meta_failure`, so a `Meta` can answer an error instead of its description**
  (ledger #4079, the core half of #4050). Through 0.4.1 the kernel answered every `Meta` from
  `Endpoint::describe()`, which cannot fail, so a mount whose peer was unreachable could only
  describe itself as a placeholder that declares no arguments, as a success, and nothing could
  retry it. A defaulted method, `fn meta_failure(&self) -> Option<Error> { None }`: an endpoint
  that knows at resolve time it cannot state its contract answers `Some(error)` (typically
  `Unavailable`), and that is the `Meta`'s answer. The kernel asks it after the limiter and the
  capability floor (so an existence-sensitive endpoint still answers a caller it hides from as a
  miss) and before the representation cache, so the failure is never cached and a description
  cached earlier is not served while it is answered. It is traced like a failed invocation
  (`FAILED_NOTE` with the error's kind). `Kernel::describe`, the catalog, `urn:kernel:actions`
  and `urn:kernel:validate` keep reading `describe()`, so the placeholder row stays in those
  lists. Core's wrappers of one endpoint (`Confine`, a `Threaded` or dynamic space's hit, and
  the kernel's internal reference-settling, revalidation and projection wrappers) forward it;
  an overlay outside core must forward it too, as it forwards `describe`. Tests in
  `tests/meta_failure.rs`. No endpoint that leaves the method alone changes behavior.

### Pinned (no behavior change)

- **A result built on an admission refusal is never cached, at any depth** (ledger #3917).
  A composite that catches a sub-request's `DepthExceeded`, `OverBudget` or `Timeout` and
  returns a cacheable fallback is not stored, and neither is any frame above it. Three tests
  in `tests/admission_refusal.rs` hold this: a self-requesting counting endpoint read at
  depth 0 and at depth 1, a byte budget run out on a sub-request, and a deadline run out on a
  sub-request. The guarantee is stated beside the admission-only rule (#3869) in
  `docs/formalism/README.md`. No API change.

## 0.4.1 (2026-11-21)

### Changed (behavior)

- **A dynamic space's swap drops the answers that fell through it** (ledger #3916). Through
  0.4.0 a successful swap cut only the answers the space SERVED. A read that missed the space
  and was answered by a space consulted after it was cached without the space's thread, so an
  edit that added a door for that name left the outer answer in the cache: the next read was
  served the outer answer although an uncached resolution reaches the new door. Now a
  resolution that reaches a dynamic space and misses it hangs its answer from the space's
  thread too, so a swap drops every cached entry whose resolution reached the space, hit or
  miss. The answer stays cacheable: a read through an unchanged dynamic space is still served
  from the cache, and only a successful swap drops it. No API change.
- **…and the answers resolved inside a frame it built, and a fallback over a total miss**
  (ledger #3916, round 2). Three more cases of the same gap:
  - A level that a declaration mounts keeps its name across a swap that changes its doors.
    Resolution inside a level consults the level's own space directly, never the dynamic
    space around it, and a sub-request resolved there is keyed by the level's name. So the
    old door's answer was served after the swap. A confinement's corridor had the same gap.
    Now every level and corridor a dynamic space builds carries the space's thread, so what
    is resolved inside it, hit or miss, is dropped by the next swap. A level or corridor
    built anywhere else is unchanged.
  - A composite that caught a sub-request's `Unresolved` and cached a fallback did not hang
    from the dynamic spaces the miss had reached. A swap that bound the name left the
    fallback in the cache. Now the recorded threads ride the `Unresolved` to the composite
    that catches it. The composite stays cacheable.

  No API change.

## Unreleased: needs a minor bump (0.4.0)

This minor release carries the nested confinement below (ledger #3825), the missing scopes on a
capability-floor refusal (ledger #3840), two corrections pinned with three other kernel behaviors
(ledger #3867), and scope opacity, which removes `Invocation::scope` from the endpoint API
(ledger #3866).

### Added

- **A layer declares its kind** (ledger #3881). `ikigai-vocab` adds the property
  `ik:layerKind` (range `skos:Concept`, no domain) and the concept scheme `ik:LayerKinds`
  with five concepts: `ik:TalkKind`, `ik:TaskKind`, `ik:FeedKind`, `ik:InquiryKind` and
  `ik:JoinKind`. Each carries `skos:prefLabel` (the tab a UI groups the layer under: Talk,
  Tasks, Feed, Inquiries, Join), `skos:definition`, `skos:notation` (the key a layer's
  configuration names it by: `talk`, `task`, `feed`, `inquiry`, `join`) and `skos:inScheme`.
  The JSON-LD context coerces `layerKind` to `@id`: `context.gen.py` now reads a
  `skos:Concept` range as IRI-valued.
  The collection `ik:LayerKindOrder` (a `skos:OrderedCollection`) lists the five kinds in the
  order a UI shows its tabs, so a reader orders kinds by its `skos:memberList` instead of
  hard-coding kind names. Its list is written as named cells (`ik:LayerKindOrder:member:{n}`,
  one-based), as `ik:layers` writes its cells, never as blank nodes.
- **A declared-floor refusal carries the scopes the caller lacked** (ledger #3840).
  `Error::lacking()` returns every scope an endpoint declares for the verb that the
  capability does not satisfy, in declaration order and spelled as declared (a family keeps
  its trailing `*`), when the kernel's floor refused the request before dispatch. It is
  empty for every other error, including a `Denied` an endpoint raises itself at run time. A
  host's door reads it to log which capability a refused request needed (an access log's
  `needs=` column) without parsing the sentence; a nested sub-request's floor refusal
  carries its own scope, and an endpoint that propagates it with `?` passes it on. The
  sentence is unchanged byte for byte and still names the first missing scope, as does the
  trace's `denied` note. The kind (`denied`), class (`Denied`), wire tag (4) and HTTP status
  (403) are unchanged. The JSON face (`Error::to_json`, `Error::from_json`) carries the
  list as `lacking` when it is not empty. The shared failure-class vectors gain a
  `denied-by-the-floor` row that pins it, and the plain `denied` row is unchanged.

### Changed (breaking)

- **An endpoint uses its scope only by issuing requests into it: `Invocation::scope` is gone
  from the endpoint API** (ledger #3866). The kernel's semantics require it: the cache keys an
  answer on the request chain's fingerprint, so an endpoint that could read more of its scope
  than the key covers could return a cacheable answer the kernel serves to another scope that
  shares the key. Removed from public API:
  - `Invocation::scope()`, now crate-private. An endpoint never receives a `Scope`.
  - `Scope::spaces()` and `Scope::levels()`, now crate-private. `spaces` handed out live corridor
    spaces, which also let an endpoint invoke a corridor door past its capability floor (the
    scope-hypothesis audit's B3, now closed).

  Kept: `Invocation::now()`, unchanged. Added: `Invocation::clock_pinned()`, whether that time is
  a temporal corridor's, covered by the cache key through the corridor's name. A host's own
  readers on a chain it built stay (`Scope::fingerprint`, `is_severed`, `is_empty`, `clock`,
  `now`, `Display`). Migrating:
  - `inv.scope().clock().is_some()` becomes `inv.clock_pinned()`.
  - `inv.scope().now()` becomes `inv.now()`, which already prefers the chain's clock.
  - Printing `inv.scope()` in a message has no replacement: name the resource or the condition
    instead.
  - A test that probes the chain an endpoint ran in uses `ikigai_core::testkit::{scope, spaces,
    levels}` behind the new `testkit` feature. It is NOT API and carries no semver promise.

- **`Error::Denied` holds a `Denial`, not a `String`** (ledger #3840). A `Denial` is the
  message and the missing scopes. It dereferences to `str` and displays as its message, so
  matching `Error::Denied(m)` and reading `m` (`m.contains(…)`, `format!("{m}")`) still
  compiles, and `Error::Denied("…".into())` still builds one. Building one from a `String`
  needs `.into()`: `Error::Denied(format!(…).into())`. Where a `String` is needed, use
  `denial.into_message()` or `denial.to_string()`. To reword a refusal and keep its scopes,
  use `Denial::reworded`.

### Changed (behavior)

- **A confinement inside a confinement drops the outer confined corridor** (ledger #3825).
  `Scope::confined`, `Invocation::confine` and `Confine` keep only the host's corridors:
  confining removes every earlier confinement, then puts the new corridor behind the host's
  corridors and severs the root. Through 0.3.5 a nested confinement ran in
  `⟨host corridors…, T₁, T₂⟩`: the inner endpoint could still reach the outer confined
  corridor `T₁`, and `T₁`, consulted first, shadowed `T₂`'s own door for a shared name. Now it
  runs in `⟨host corridors…, T₂⟩`, exactly the chain a fresh confinement builds. `Scope::stack`
  follows the same rule: an inner chain's confinement replaces the outer one's. This only
  narrows: dropping `T₁` removes reach and grants nothing. The chain fingerprint follows the
  chain, so a result cached in the old nested chain is not reused.
- **`Meta` of a view inside a `Level` describes the target a `Source` through it reaches**
  (ledger #3867). A view's invocation resolves its target in the view's resolved scope, its own
  level first. `Meta` resolved the target in the request's chain instead, so where a level
  shadowed the target's name, `Meta` described the root's binding while `Source` reached the
  level's. `Meta` now resolves it where the invocation does, and so does each further forward
  it follows. Only a view inside a level whose target name the level also binds sees a
  different description.
- **A cut of an alias's logical name cuts its canonical thread too** (ledger #3867).
  `Kernel::cut` and `urn:kernel:cut` canonicalize the name through the kernel's alias table, as
  a request's target is, and cut the canonical thread after the name as given. Before, a cut of
  the logical name invalidated no read, since every read hangs from the canonical name. The
  name as given is still cut, so a dependency registered under it still invalidates; a name no
  rule matches is cut once, as before. `urn:kernel:cut`'s answer still names the thread as given.

### Pinned (no change)

- **Five kernel behaviors gain tests** (ledger #3867, `tests/view_cut_alias_pins.rs`): a `Sink`
  or `Delete` through a plain view writes the target and cuts both the target's thread and the
  view's name; the two corrections above; the kernel's alias table rewrites a name before
  resolution inside a severed or confined chain too, so the rewritten name is what resolves
  there; and a cycle through a view in one table and an alias in the kernel's table is stopped
  only by the nesting budget (`DepthExceeded`), which is load-bearing for it.
