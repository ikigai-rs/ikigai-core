# The ikigai realization

**An appendix-shaped companion to** Peter J. Rodgers, *Peter's Hotel: A Set-Theoretic
Formalism*, version 5.18 (25 September 2026). It has the shape of that paper's Appendix B,
"The NetKernel Realisation", and is offered beside it, not against the paper: the paper's <!-- spelling: quote (the paper's own title) -->
constructs, realized in `ikigai-core`, with the places where ikigai's mathematics is genuinely
an extension and the deviations that were deliberate, each argued.

**Status:** written 2026-09-25 against ikigai-core **0.1.72** (`2504ad5`, published). Outline:
ledger [#522](http://localhost:1062/l/default/item/522). The explainer in a different register
is [#523](http://localhost:1062/l/default/item/523); the book review is
[#521](http://localhost:1062/l/default/item/521). Revised 2026-09-26
([#525](http://localhost:1062/l/default/item/525)): the gate left the packaged crate (§11), four
doctests landed (the visibility halves of R2.2 and R7.5 as `compile_fail`, `Kernel::issue_in`,
`Invocation::confine`), and §7 cross-links the two sentences `resolution-scope.md` owed.
Revised again 2026-09-26 for **0.1.73** ([#512](http://localhost:1062/l/default/item/512),
[#513](http://localhost:1062/l/default/item/513)): R4.4 is unconditional (the kernel supplies
its precondition), R4.5 closes hole B, R5.3 is the nesting budget, and §10 carries the two
read measurements those cost. Revised 2026-09-26 for **0.1.74** ([#510](http://localhost:1062/l/default/item/510),
[#26](http://localhost:1062/l/default/item/26), [#22](http://localhost:1062/l/default/item/22)): `urn:kernel:bindings` is the binding-change thread every
self-description face hangs from, R3.2's binding row splits into a pinned half (derived faces)
and a decided half (stored reads), the capability floor memoizes `describe()` per endpoint, and
§10 carries that read; the path cache stays absent, its design written down. Revised 2026-09-26
for **0.1.75** ([#516](http://localhost:1062/l/default/item/516),
[#517](http://localhost:1062/l/default/item/517)): the chain reaches selection, the cache probe
and the pipe (R7.8, R7.9; R2.3's second qualification is discharged), and carries a clock derived
from the corridor that pins time, with validity kept on the kernel's clock (R7.10); §10 carries
that read. Revised 2026-09-26 for **0.1.76** ([#511](http://localhost:1062/l/default/item/511)):
the limiter is realized — `Limit`, a hit on a kernel-known ⊥ rather than a third `Resolution`
outcome — so §1's "Limiter (difference)" row is pinned, R2.3's first qualification gains the
subtraction, and the register loses its first absent construct. Revised 2026-09-28 for
**levels and sealed names** ([#563](http://localhost:1062/l/default/item/563)): the root's tree can now hold the paper's LEVELS
(`Level`) — an endpoint runs in the scope at the level where it was found — so §1.1 is
rewritten (the tree pushes, and the gatekeeper check follows the pushes), R7.1–R7.3 and R7.5
say what changed, and R7.11 (the resolved scope) and R7.12 (sealed names) are new.
**Companions in this repository:** `docs/design/resolution-scope.md` (the chain),
`docs/design/resolution-context.md` (levels, the resolved scope and sealed names),
`docs/design/sub-request-authority.md` (attenuation, and delegation for static grants),
`docs/design/cache-ejection.md` (what the cache key does not identify),
`docs/design/path-cache.md` (the resolution memo: parked, shape and triggers),
`docs/design/immutable-mounted-answers.md` (caching a mounted answer that cannot change: design only),
`docs/design/spaces-as-named-graphs.md` (where corridor identity goes next).
**The gate:** `crates/ikigai-core/tests/formalism_pins.rs`. Every pin in this document is
resolved against the source tree on every `cargo test`. A renamed or deleted test turns this
document red. A document with no pins cannot pass.

---

## How to read this document

A paper has no gate; a design document rots for the same reason. The rule that makes this
document different is that **every definition, theorem and claimed deviation names the test
that holds its precondition**, in a line the test suite can find, and a claim the code cannot
yet vouch for is marked so. The three forms, shown here inside a fence the gate does not read:

```text
pin: `module::tests::test_name` (crates/ikigai-core/src/module.rs)
doctest: `Type::item`
UNPINNED — what a test would assert, in one sentence
```

- `pin:` names a `#[test]` function (a unit test by its module path, an integration test by its
  file), and the file it lives in. The gate fails if the function is missing or is not a test,
  or if the file does not contain it.
- `doctest:` names an item whose `///` block carries a fenced example, which `cargo test`
  compiles and runs — or, for a `compile_fail` fence, compiles and requires to fail, which is
  how a visibility fact (an item that is *not* public) gets a pin. The only comment the
  compiler reads. ⚠ Stable rustdoc checks that a `compile_fail` fence fails, not the error
  code it names (measured on rustc 1.99.0: a fence naming the wrong code passes), so why it
  fails is held by the snippet's shape and a standalone compile recorded beside the fence.
- `UNPINNED` is **a finding, not a formatting choice**: the sentence after the dash says what a
  test would assert. The register in §9 collects every one of them; that list is the set of
  things this crate cannot yet vouch for.

Several pins under one claim are several lines. In a table, the pin column holds them separated
by `;`. A pin is a name the test can find, never prose.

**Numbering.** The paper's definitions, propositions, theorems and sections are cited as v5.18
numbers them (Def. 10, Prop. 4, Thm. 4(a), §9.4, B.2). Claims made here are numbered
R⟨section⟩.⟨n⟩, R for realization. **Every number cited carries its date and instrument**; they
are collected in §10.

**Vocabulary.** The paper writes *corridor* for the formal object and records that NetKernel
calls it a *space*. ikigai's trait is `Space`. Below, *corridor* is the paper's object and
`Space` the Rust trait; the *chain* is the paper's Γ, the *root* is the space a `Kernel` is
built over, and the *static tree* is that space's composition of `Mount`, `Fallback`, `Rewrite`
and `Alias` combinators. The paper's Σ* is written I.

**Conditional where the code is conditional.** No theorem below is conditional on a
precondition an endpoint has to discharge by hand. Two were, and the document said so: R4.4's
precondition (a cacheable read carries an edge on its own canonical target) was supplied by
hand in every pinned test until 0.1.73, when the kernel began supplying it; R2.2's structural
half was review until a `compile_fail` doctest held it. What remains conditional is R3.2, on
facts the kernel cannot *observe* (the binding behind a name — for a stored read; the derived
faces have hung from `urn:kernel:bindings` since 0.1.74 — and a corridor's name as a claim) —
the register in §9. That is the whole value of the document: it says exactly where ikigai is
weaker than its own story, and it shows the list getting shorter.

---

## 1. The construct map

Read with the paper's Appendix A (glossary) and Appendix B open. *Deviation* marks a place
where the realization differs from the definition on purpose; the argument is in §1.1–§1.5.
*Absent* marks a construct the paper has and ikigai does not, with the ledger item that
tracks it.

| Paper construct | Where | ikigai-core | Status | pin |
|---|---|---|---|---|
| Identifier, I = Σ* | §1.2 | `Iri` — a validated **absolute IRI**. The identifier space is the RFC 3987 subset of Σ*, not all of it; the empty string ε is not an identifier. | deviation, §1.5 | pin: `iri::tests::accepts_absolute_iris` (crates/ikigai-core/src/iri.rs); pin: `iri::tests::rejects_relative_or_malformed` (crates/ikigai-core/src/iri.rs) |
| Door (φ, F, Ω) | Def. 1 | a `(Grammar, Endpoint)` binding in an `EndpointSpace`: φ is `Grammar::match_iri`, which also returns the capture (the paper's "division into captured parts"); F is the set it accepts; Ω is `Endpoint::invoke`. Shipped grammars: `Exact` (a singleton family) and `UriTemplate` (RFC 6570 level 1, non-empty captures, adjacent variables refused at construction — so the capture function is a function of the identifier, as Thm. 4(a)(ii) and B.2 require). Regularity is a property of the shipped grammars, not of the trait: any decidable `Grammar` may be bound. | realized | pin: `grammar::tests::exact_matches_only_itself` (crates/ikigai-core/src/grammar.rs); pin: `grammar::tests::template_captures_trailing_var` (crates/ikigai-core/src/grammar.rs); pin: `grammar::tests::expand_is_inverse_of_match` (crates/ikigai-core/src/grammar.rs); pin: `grammar::tests::rejects_ambiguous_and_malformed` (crates/ikigai-core/src/grammar.rs) |
| Corridor, first-match; effective families (Def. 3, Prop. 1) | §2.2 | `EndpointSpace::resolve`: bindings in declaration order, the first grammar that matches wins. The partition of Prop. 1 is what `entries()` enumerates, in the same order. A shadowed binding is invisible to selection rather than misattributed. | realized | pin: `space::tests::endpoint_space_enumerates_its_bindings` (crates/ikigai-core/src/space.rs); pin: `resolution::grammar_bindings_flow_to_endpoint` (crates/ikigai-core/tests/resolution.rs); pin: `resolution::unresolved_target_misses` (crates/ikigai-core/tests/resolution.rs); pin: `select::tests::a_shadowed_probe_is_discarded_not_misattributed` (crates/ikigai-core/src/select.rs) |
| Context chain Γ, innermost first | §3 | Two things, and the difference is §1.1. **Per request:** `Scope` — ⟨injected corridors innermost first, level stack, root⟩, carried on the `Invocation` into every sub-request; the level stack is empty unless the endpoint that issued the request was found inside a `Level` (R7.11). **Static:** the root's tree, of which `Fallback` is the ordered first-hit member list — one corridor, except where a `Level` marks the scope an endpoint found below it runs in (since [#563](http://localhost:1062/l/default/item/563)). | realized, deviation §1.1 narrowed | pin: `levels::a_sub_request_falls_outward_through_the_enclosing_levels_to_the_root` (crates/ikigai-core/tests/levels.rs); pin: `scope::an_injected_corridor_shadows_a_root_door_for_the_request_and_for_its_sub_requests` (crates/ikigai-core/tests/scope.rs); pin: `resolution::fallback_tries_in_order` (crates/ikigai-core/tests/resolution.rs); pin: `space::tests::fallback_concatenates_enumerable_members_in_order` (crates/ikigai-core/src/space.rs); doctest: `Kernel::issue_in` |
| Level — an endpoint runs in the scope at the level where it was found | §3, B.2 | `Level::new(name, inner)`: opt-in and always named. A hit through one reports its **found path** (`Resolved::levels`, innermost first); the kernel hands the endpoint its **resolved scope** — the host's corridors, then that path (each level's own space, without the guard it was entered through), then the root — and its sub-requests resolve there. `Mount(prefix, Level(…))` guards the way in and not the module's own sub-requests: module-relative names, private internals (Cor. 2); privacy is admission only, and a door that overlaps the exposed prefix without being declared public is reported by `check_exposure` ([#3796](http://localhost:1062/l/default/item/3796)). Since [#563](http://localhost:1062/l/default/item/563); R7.11. **Deviation, deliberate:** the root stays whole at the end of the resolved scope, so a later module still reaches an earlier one through its guard (§1.1). | realized, deviation §1.1 | pin: `levels::an_endpoint_in_a_level_reaches_its_siblings_by_short_name_and_they_stay_private` (crates/ikigai-core/tests/levels.rs); pin: `levels::the_root_stays_whole_so_a_later_module_reaches_an_earlier_one_through_its_guard` (crates/ikigai-core/tests/levels.rs); pin: `levels::an_injected_corridor_still_stands_in_for_a_name_inside_a_level` (crates/ikigai-core/tests/levels.rs); pin: `exposure::the_check_flags_the_internal_door_under_the_prefix_and_not_the_one_outside_it` (crates/ikigai-core/tests/exposure.rs); pin: `levels::a_kernel_without_a_level_is_byte_identical_in_answers_cache_keys_and_traces` (crates/ikigai-core/tests/levels.rs); doctest: `Level`; doctest: `Resolved::levels` |
| Import (union) | Def. 4 | `Mount` — an import guarded by a prefix: the inner space's families, restricted to identifiers under the prefix, added to what resolution reaches at the mount's position. No rewrite; the inner patterns are already full identifiers. | realized | pin: `resolution::mount_gates_by_prefix` (crates/ikigai-core/tests/resolution.rs) |
| Mapper (preimage) | Def. 6 | `Rewrite` (a closure τ) and `Alias` (a table of exact and prefix rules, with counters). Both resolve τ(i) **once** in the enclosed space and **report** the rewrite on `Resolved::canonical`, which the kernel adopts before the cache key, the capability floor and the write-cut. **No outward fallback with τ(i)** — §1.2 and §5. | realized, deviation §1.2 | pin: `resolution::rewrite_remaps_target_before_resolution` (crates/ikigai-core/tests/resolution.rs); doctest: `Resolved::canonical`; pin: `alias::an_alias_can_never_launder_authority` (crates/ikigai-core/tests/alias.rs); pin: `alias::every_core_overlay_forwards_a_reported_canonical` (crates/ikigai-core/tests/alias.rs) |
| Transparent overlay | Def. 5 | the interception family: `Resolution::map_endpoint` decorates the endpoint of an inner resolution and forwards `entries()`, so the overlay's family is exactly the union of what it encloses — the paper's transparent family, by enumeration. Every governor in `ikigai-throttle` is this shape; core's own overlays forward a reported canonical through it. | realized | doctest: `Resolution::map_endpoint`; pin: `space::tests::a_governor_stacks_on_an_already_erased_space` (crates/ikigai-core/src/space.rs) |
| Opaque overlay | Def. 5 | `MountedRemote` in `ikigai-cli`: declares the remote's published patterns as its own family and hides the rest. Outside this crate. | realized elsewhere | UNPINNED — lives in ikigai-cli (`MountedRemote`), which a test in this crate cannot reach |
| Limiter (difference) | Def. 7 | `Limit::new(prefix)` / `Limit::matching(grammar)` — a door whose endpoint is the distinguished ⊥, exactly as Def. 7 has it: for a name in its family it **hits** a kernel-known endpoint (`Endpoint::is_limiter`, defaulted `false`, so no implementor changed), and the kernel answers `Unresolved` — the same variant, the same text — as for a name bound nowhere, right after canonical adoption and before the floor, the cache and dispatch. `Fallback([Limit("urn:personal:"), S])` is S minus the family; a `Limit` injected as a corridor is the limiter at a position. **Not a third `Resolution` outcome** — nine external match sites would each have been a flag day ([#511](http://localhost:1062/l/default/item/511)). `entries()` is `Some(vec![])` and every `entries → Meta → describe` walk drops a hit on ⊥ (`select::probe`): the manifold subtracts (R2.3). `Meta` on a limited name is unresolved (a trapdoor passes metadata; a limiter is a hole, and describing it would reveal it). A governor cannot decorate ⊥ away. Since 0.1.76. | realized | pin: `limiter::a_limiter_carves_a_family_out_of_the_chain_and_out_of_every_manifold` (crates/ikigai-core/tests/limiter.rs); pin: `limiter::a_limited_name_answers_exactly_as_an_unbound_name_does` (crates/ikigai-core/tests/limiter.rs); pin: `limiter::an_alias_into_a_limited_family_is_limited_under_the_canonical_and_one_out_of_it_resolves` (crates/ikigai-core/tests/limiter.rs); pin: `limiter::a_limiter_injected_as_a_corridor_limits_under_that_scope_only` (crates/ikigai-core/tests/limiter.rs); pin: `limiter::inside_a_confinement_a_limited_name_is_traced_as_limited_not_scope_unresolved` (crates/ikigai-core/tests/limiter.rs); pin: `limiter::a_governor_over_a_limited_family_still_limits_it` (crates/ikigai-core/tests/limiter.rs); pin: `space::tests::a_decorated_limiter_is_still_a_limiter` (crates/ikigai-core/src/space.rs); pin: `space::tests::a_limiter_is_enumerable_and_binds_nothing` (crates/ikigai-core/src/space.rs); pin: `select::tests::a_probe_that_lands_in_a_limited_family_is_subtracted_not_listed` (crates/ikigai-core/src/select.rs); doctest: `Limit` |
| Trapdoor (severs the chain) | Def. 10 | `Confine` (endpoint-side) and `Invocation::confine`: the inner endpoint's sub-requests resolve in ⟨host corridors…, S⟩ with no root; a root-bound name is `Unresolved`, never `Denied`, and the root endpoint is never entered. Two deviations from Def. 10, argued in §1.3. | realized, deviation §1.3 | doctest: `Confine`; doctest: `Invocation::confine`; pin: `scope::a_confined_sub_request_for_a_root_bound_iri_is_unresolved_and_the_root_endpoint_is_never_entered` (crates/ikigai-core/tests/scope.rs); pin: `scope::an_endpoint_can_only_narrow_its_chain` (crates/ikigai-core/tests/scope.rs); pin: `scope::fan_out_from_a_confined_endpoint_stays_confined` (crates/ikigai-core/tests/scope.rs); pin: `scope::confine_describes_and_names_as_its_inner_endpoint` (crates/ikigai-core/tests/scope.rs) |
| Gatekeeper | §9.5 | Not a construct. The kernel's **capability floor** is a gatekeeper on every door at once: the scopes a description `requires` for the verb are checked before dispatch and before the cache, and a refusal is recorded on the trace before it is returned. Who is asking is established at the transport (per-identity grants, `ikigai-cli`), outside this crate. This is the paper's *interception*: a decision, not structure (§9.6). | realized as the floor | pin: `kernel::tests::declared_requires_is_kernel_enforced_before_dispatch` (crates/ikigai-core/src/kernel.rs); pin: `kernel::tests::a_denied_bound_endpoint_reports_the_refusal` (crates/ikigai-core/src/kernel.rs) |
| Projection across a boundary (restricted union) | §9.6 | Two halves. The **authority** half is in core: a carried capability is clamped to the ceiling the channel authenticated (`Capability::clamp`). The **surface** half — only declared doors are visible to the far side — is the served kernel's choice of root per process (`ikigai-embedded`), outside this crate; since 0.1.76 it can be structure instead — the one root behind `Fallback([Limit(family), root])` — and the `Limit` doctest shows the two forms side by side. | realized, half here | pin: `capability::tests::clamp_bounds_a_carried_capability_to_the_ceiling` (crates/ikigai-core/src/capability.rs); pin: `capability::tests::clamp_keeps_the_ceilings_principal_and_never_the_carried_one` (crates/ikigai-core/src/capability.rs); UNPINNED — the served surface is chosen in ikigai-embedded, which a test in this crate cannot reach |
| Value corridors | §3 | **Not modeled.** Values travel on the `Request` as `ArgRef`s (inline bytes, a content address, or a by-reference IRI) and are part of the request's identity; they are never doors and can shadow nothing. A by-reference argument naming something outside the chain is `Unresolved` inside it — the trapdoor working. §1.4. | deviation §1.4 | pin: `request::tests::distinct_inputs_have_distinct_identity` (crates/ikigai-core/src/request.rs); UNPINNED — a test would confine an endpoint, hand it `ArgRef::Reference` to a root-bound IRI, and assert `Unresolved` on dereference |
| Sticky header (who is asking) | §3 | the **capability**: carried into every sub-request, and only ever narrowed (§2), with one exception the host alone can write: a **static delegation** (`Kernel::with_grants`, [#3769](http://localhost:1062/l/default/item/3769)). An endpoint the host's root bound at an exact name under a granted prefix, and resolved there when the table was built, may issue a sub-request under exactly that grant (`Invocation::issue_granted`), which REPLACES the caller's capability for that hop and is never inherited below it. Every grant is the host's own capability attenuated at kernel construction, so none exceeds what the host holds; a request cannot name or enlarge one; a prefix covers a name only on a segment boundary; any other endpoint answering under the prefix (a template or fallback binding, a mounted peer, a door swapped in later) gets none; an endpoint a confinement answered gets none, nor one found in a level on a confined chain, nor one a space's reported rewrite moved under a granted prefix; the capability floor stays the caller's. WHO it is for is a scope inside it, `urn:cap:principal:<iri>`, minted by the door that authenticated it (`Capability::with_principal`) and read back with `Capability::principal`; there is no principal field on the request ([#1077](http://localhost:1062/l/default/item/1077), `docs/design/principal-capability.md`). Narrowing can shed the name, never add or change it; a door's clamp keeps the ceiling's. Since 0.1.93. | realized as the capability | pin: `kernel::tests::each_event_records_the_capability_it_ran_under` (crates/ikigai-core/src/kernel.rs); pin: `capability::tests::property_narrowing_never_adds_or_changes_a_principal` (crates/ikigai-core/src/capability.rs); pin: `kernel::tests::cache_is_keyed_by_principal` (crates/ikigai-core/src/kernel.rs); doctest: `Capability::with_principal`; pin: `delegation::a_delegated_read_succeeds_under_the_grant_and_only_the_grant` (crates/ikigai-core/tests/delegation.rs); pin: `delegation::a_module_cannot_reach_a_grant_another_module_was_given` (crates/ikigai-core/tests/delegation.rs); pin: `delegation::a_grant_is_not_inherited_by_the_endpoint_a_delegated_request_reaches` (crates/ikigai-core/tests/delegation.rs); pin: `delegation::a_host_cannot_delegate_what_it_does_not_hold_and_grants_are_disjoint` (crates/ikigai-core/tests/delegation.rs); pin: `delegation::a_level_inside_a_modules_own_corridor_cannot_reach_another_modules_grant` (crates/ikigai-core/tests/delegation.rs); pin: `delegation::a_rewrite_a_space_reports_cannot_move_an_endpoint_into_a_grant` (crates/ikigai-core/tests/delegation.rs); pin: `delegation::a_door_swapped_in_after_construction_gets_no_grant` (crates/ikigai-core/tests/delegation.rs); pin: `delegation_review::a_template_binding_under_the_prefix_gets_the_dashboards_grant` (crates/ikigai-core/tests/delegation_review.rs); pin: `delegation_review::a_prefix_without_a_segment_boundary_covers_a_sibling_namespace` (crates/ikigai-core/tests/delegation_review.rs) |
| Continuation vs sub-request | §3 | A mapper's continuation is a nested `resolve` call inside one synchronous resolution, never a new request; every request an endpoint issues is a sub-request through `Invocation`. The two cannot be confused because only one of them exists as a request. | realized | pin: `with_bindings::a_sub_request_through_the_reborrow_reaches_the_kernel` (crates/ikigai-core/tests/with_bindings.rs) |
| Path cache γ_path | §5.1 | **Absent, measured, designed.** `resolve` runs on every request, before the representation-cache lookup, so that the declared-capability floor fences cached answers too. A cached read is ~0.6 µs end to end of which resolution is 7–330 ns (§10, [#510](http://localhost:1062/l/default/item/510)). Since 0.1.74 its validity predicate exists — `urn:kernel:bindings`, `BINDINGS_THREAD` — and the contract half of what it would hold is memoized per endpoint identity (the floor memo, `FloorMemo`, ~135 ns off a module-shaped read, §10). The route half stays absent; its key, value, bound and the triggers that would make it worth building are `docs/design/path-cache.md`. | absent, predicate realized | pin: `kernel::tests::declared_requires_is_kernel_enforced_before_dispatch` (crates/ikigai-core/src/kernel.rs); pin: `kernel::tests::the_floor_describes_an_endpoint_once_until_the_bindings_change` (crates/ikigai-core/src/kernel.rs); pin: `kernel::tests::a_swapped_endpoint_is_floored_on_its_own_contract` (crates/ikigai-core/src/kernel.rs); pin: `kernel::tests::a_per_resolution_wrapper_is_bounded_and_floored_correctly` (crates/ikigai-core/src/kernel.rs); UNPINNED — the measurement is a scratch bench, not a test (§10) |
| Representation cache γ_rep, keyed by identifier and context | §5.1 | `CacheKey { request: RequestId, capability: u64, scope: u64 }` — the content-addressed request (verb, canonical target, arguments including `as=`), the authority fingerprint, the chain fingerprint (covering the level stack by name when there is one — R7.2). §3 and §7. The depth a result's computation consumed, δ, is recorded with the entry, not in the key, and the entry is served at depth n only when n + δ ≤ `max_depth` (§1.3, R5.3; ledger #3792); with `Kernel::with_clean_reuse` on (off by default), a clean entry is served at any depth within the budget (ledger #4581). | realized, extended | pin: `levels::two_levels_binding_the_same_short_name_keep_separate_cache_entries` (crates/ikigai-core/tests/levels.rs); pin: `depth_reuse::a_deep_reuse_that_does_not_fit_is_not_served` (crates/ikigai-core/tests/depth_reuse.rs); pin: `depth_reuse::an_entry_that_exactly_fits_is_reused` (crates/ikigai-core/tests/depth_reuse.rs); pin: `kernel::tests::cache_is_keyed_by_capability` (crates/ikigai-core/src/kernel.rs); pin: `scope::the_empty_scope_is_the_status_quo` (crates/ikigai-core/tests/scope.rs); pin: `request::tests::identity_is_deterministic` (crates/ikigai-core/src/request.rs) |
| Validity predicate ν | §5.1 | `Expiry { Always, At(t), Never }` on the representation, plus dependency-set edges pinned to generations, plus the cut sequence that closes the lost-cut race. §4. | realized, extended | pin: `cache::tests::a_cut_after_the_snapshot_declines_the_store` (crates/ikigai-core/src/cache.rs); pin: `cache::tests::a_deadline_is_honored_and_a_clockless_kernel_assumes_the_worst` (crates/ikigai-core/src/cache.rs) |
| Dependency graph δ(r): golden threads and dependencies | §5.3, B.6 | `Representation::depends_on(thread)` declares a golden thread; sub-request results' dependency sets are inherited — the failed ones too, by error class (R4.5); every cacheable `Source`/`Exists` answer carries the thread named after its own canonical target, a dependency the kernel records whether or not the endpoint declared it (R4.4); a `Sink`/`Delete` cuts that thread; an external watcher cuts the same thread. §4. | realized | pin: `kernel::tests::a_thread_propagates_up_through_composition` (crates/ikigai-core/src/kernel.rs); pin: `kernel::tests::a_sink_invalidates_the_cached_source_of_its_target` (crates/ikigai-core/src/kernel.rs); pin: `kernel::tests::a_cacheable_read_hangs_from_its_own_canonical_target_without_declaring_it` (crates/ikigai-core/src/kernel.rs); pin: `kernel::tests::a_composite_over_a_not_found_name_recomputes_when_a_sink_creates_it` (crates/ikigai-core/src/kernel.rs) |
| Clocks may be read; results are then not cacheable | Hyp. H, §5.1 | `Expiry::Always` is the default (an endpoint opts in to caching); a deadline is `At`, judged against the kernel's injected `Clock`; a clockless kernel declines to cache a deadline at all. | realized | pin: `kernel::tests::a_clockless_kernel_declines_to_cache_a_deadline` (crates/ikigai-core/src/kernel.rs); pin: `kernel::tests::the_shipped_fixed_clock_drives_a_deadline_and_does_not_move` (crates/ikigai-core/src/kernel.rs); pin: `verb::tests::cacheability_matches_idempotency` (crates/ikigai-core/src/verb.rs) |
| Metadata verb, self-description (§8.2) | §3, §8.2 | `Verb::Meta` routed to a `MetaRenderer`; `urn:kernel:catalog` lists every binding; every kernel operation describes itself. **And the arrangement is a resource**, since 0.1.78 ([#515](http://localhost:1062/l/default/item/515)): a space claims an identity (`Space::id`, `.named(iri)` on every core combinator — a claim, *same name ⇒ same doors*, the one `Scope::with_named` and `Resolved::canonical` already make; `Scope::with` injects a self-named space under its own name, and renaming one at injection is refused), reports its structure (`Space::topology`, a `Topology` tree; a space that says nothing is `ik:OpaqueSpace`, where the graph honestly stops), and `urn:kernel:topology` renders the **chain** the request is resolved in — corridors innermost first, then the root unless severed — as Turtle over `ik:Chain` / `ik:Fallback` (ordered `ik:layers`) / `ik:Mount` / `ik:Limit` / `ik:EndpointSpace` / `ik:Alias` / `ik:Rewrite` / `ik:Level` (since [#563](http://localhost:1062/l/default/item/563), with its `ik:seals`), every node an IRI (no blank nodes; anonymous spaces skolemized `urn:ikigai:space:_:{n}`). Since 0.1.83 ([#608](http://localhost:1062/l/default/item/608)) each door names the endpoint that answers it: an `ik:EndpointSpace` lists its doors in order (`ik:doors`, each an `ik:Door` with `ik:pattern`, `ik:matchKind` and `ik:endpointName`, and `ik:confinedTo` when the endpoint is a `Confine`), an `ik:Limit` says whether its family is a prefix, an exact name or a template (`ik:matchKind`), and an `ik:Alias` states its hop bound (`ik:maxHops`) — so the graph says what to bind as well as where. **And it comes back IN** ([#633](http://localhost:1062/l/default/item/633)): `build(&Topology, &Registry)` turns the tree into a live space from a registry of endpoints the host provides, and `Topology::from_turtle` (the `declare` feature) reads the graph back; the round trip is a fixpoint and answers every sampled name as the original does, and what is not data (an opaque space, a closure rewrite, a custom grammar, an unregistered endpoint) is refused by name (`docs/design/space-declarations.md`). A hit reports which space answered (`Resolved::answered_by`, the innermost named space on the path or the named corridor; `ANSWERED_NOTE` on every traced event). Thm. 4(b) over the tree is then a query — §1.1, R7.3. | realized | pin: `kernel::tests::meta_is_routed_through_the_renderer` (crates/ikigai-core/src/kernel.rs); pin: `kernel::tests::catalog_enumerates_every_bound_endpoint_through_the_renderer` (crates/ikigai-core/src/kernel.rs); pin: `kernel::tests::every_kernel_operation_describes_itself` (crates/ikigai-core/src/kernel.rs); pin: `topology::a_space_that_names_itself_is_injected_under_its_own_name_and_shares_one_cache_entry` (crates/ikigai-core/tests/topology.rs); pin: `topology::renaming_a_self_named_space_at_injection_is_refused` (crates/ikigai-core/tests/topology.rs); pin: `topology::every_core_combinator_can_be_named_and_reports_its_name` (crates/ikigai-core/tests/topology.rs); pin: `topology::a_hit_reports_the_innermost_named_space_and_every_combinator_forwards_it` (crates/ikigai-core/tests/topology.rs); pin: `topology::a_named_corridor_answers_for_an_anonymous_space_and_every_traced_event_says_who` (crates/ikigai-core/tests/topology.rs); pin: `topology::the_topology_renders_the_chain_and_every_core_combinator_as_iris_with_ordered_layers` (crates/ikigai-core/tests/topology.rs); pin: `topology::a_confinement_reports_the_corridor_it_severs_into` (crates/ikigai-core/tests/topology.rs); pin: `topology::a_door_bound_to_a_confinement_reports_the_corridor_as_its_confined_to` (crates/ikigai-core/tests/topology.rs); pin: `topology::every_door_and_limiter_says_how_its_pattern_matches` (crates/ikigai-core/tests/topology.rs); pin: `declare::every_rebuildable_kind_round_trips_to_a_fixpoint_that_answers_every_name_the_same` (crates/ikigai-core/tests/declare.rs); pin: `declare::a_tic_tac_toe_shaped_space_round_trips` (crates/ikigai-core/tests/declare.rs); pin: `declare::what_is_not_data_is_refused_by_name_never_skipped` (crates/ikigai-core/tests/declare.rs); doctest: `build`; doctest: `EndpointSpace::named`; doctest: `Scope::with_named`; doctest: `Resolved::with_answered_by` |
| Verbs folded into identifiers | §3 | **Deviation, deliberate:** `Verb` is first-class and part of the request identity. §6. | deviation §6 | pin: `request::tests::distinct_inputs_have_distinct_identity` (crates/ikigai-core/src/request.rs) |
| `new` verb | §3 | Absent: `Sink` to an unbound-but-resolvable name makes it reifiable. `exists` is `Verb::Exists`, answered by the endpoint (the paper's decidable approximation of reifiability). | deviation §6 | pin: `verb::tests::cacheability_matches_idempotency` (crates/ikigai-core/src/verb.rs) |
| Hop bound (Cor. 3), nesting budget (B.7) | §10 | The hop counter is not needed (§5: resolution terminates by construction). The nesting budget is `Kernel::with_max_depth` (default 64): a request the host issues is at depth 0, each sub-request one deeper, and one past the bound is refused with `Error::DepthExceeded` before it resolves anything and recorded on the trace under `DEPTH_NOTE`. A cached result records with its entry the depth its computation consumed, δ (a sub-request served from the cache counting its entry's δ), and is reused only where n + δ ≤ `max_depth`, so a hit answers what a fresh evaluation would. With `Kernel::with_clean_reuse` on (off by default; ledger #4581), a clean entry, one whose computation met no refusal, is reused at any depth within the budget, and the budget check still runs first. Within one kernel only — R5.3. | realized, within one kernel | pin: `kernel::tests::a_self_issuing_endpoint_is_refused_at_the_bound_and_the_trace_says_where` (crates/ikigai-core/src/kernel.rs); pin: `depth_reuse::depth_consumed_propagates_through_a_hit_inside_a_computation` (crates/ikigai-core/tests/depth_reuse.rs); pin: `depth_reuse::cached_and_fresh_answers_always_agree` (crates/ikigai-core/tests/depth_reuse.rs); pin: `clean_reuse::a_clean_entry_is_served_where_its_depth_does_not_fit_only_with_the_switch_on` (crates/ikigai-core/tests/clean_reuse.rs); doctest: `Kernel::with_max_depth`; doctest: `Kernel::with_clean_reuse` |
| Hypothesis H | §3 | Holds **structurally** for wasm modules (the shim's only import is `issue`, in `ikigai-module`); for in-process Rust endpoints it is **review**, exactly as the paper says of NetKernel. | as the paper says | UNPINNED — the wasm half lives in ikigai-module; the in-process half is not a property a test can observe (`std::fs` is one line away) |

### 1.1 One corridor with internal structure — until a `Level` says otherwise

The paper's chain has levels; an endpoint runs *in the scope at the level where it was found*,
inner levels dropped, and its sub-requests resolve from there (§3, B.2). Until [#563](http://localhost:1062/l/default/item/563) ikigai
had that structure only in the per-request `Scope`: the chain was exactly ⟨injected
corridors…, root⟩, and the **root was one corridor**, however it was composed. It still is,
for every tree without a `Level` in it — and that is pinned byte for byte, against a transcript
main produced before levels existed. `Mount`, `Fallback`, `Rewrite`, `Alias` and `Limit` are
combinators over one `resolve` function, not levels of the chain. Consequences, for a tree
with no level:

- An endpoint found anywhere in the tree runs in the request's whole chain. Its sub-requests
  resolve from the **top** of the chain — the innermost injected corridor, then the root from
  its top — never from the mount that bound it. The chain's shadowing (§7) exists; per-level
  shadowing inside the arrangement does not.
- The paper's fallback edge — out of an owned corridor back into the corridor hosting the
  construct — does not exist, because there is no owned corridor to fall out of: a `Mount`
  or `Rewrite` that misses returns `Miss` to its parent combinator, which continues with the
  **original** request. §1.2 and §5 rest on this.

**A `Level` is the paper's level, made explicit and opt-in** (R7.11). An endpoint found inside
one runs in its **resolved scope**: the host's injected corridors, unchanged and whole; then
the level it was found in and each enclosing level outward, each as its own space — WITHOUT the
guard it was entered through; then the root. So the deviation narrows to exactly where it was a
choice: the host decides, per subtree, whether a module is one corridor with the rest of the
tree or a level of its own. Three differences from the paper remain, all deliberate: the host's
corridors stay AHEAD of the levels (a host can stand in for a module's internal name — the
tutorial's tic-tac-toe game corridor still answers `stored:{x}:{y}` under rules bound at
the root; NetKernel puts the module's own names first); a mapper still does not fall back
with τ(i) (§1.2) — a level is a place to resolve FROM, not an owned corridor to fall out of;
and **the root stays whole** at the end of the resolved scope, so an endpoint found in a later
member of the root still reaches the members AHEAD of it, where the paper drops the levels
ahead of the one found. The root's `Fallback` is a namespace of sibling modules, each behind
its own guard, not a stack of levels: what a later module reaches in an earlier one is that
module's public surface, its internal names stay private, and sealed names (R7.12) keep any
module from answering a name another owns. Decided 2026-11-17 (R7.11).

**For Thm. 4(b) the tree now pushes — boundedly.** Without a level the static tree contributes
no pushes, and gatekeeper completeness over it is a path query: is there a path from the
chain's entry to a door of the protected family that passes no limiter over that family
standing ahead of it? With levels, an endpoint's sub-requests start from its level, so
reachability must follow those pushes: a level whose doors an outside request can reach is
**entered**, and an entered level is **pushed** — its space and its enclosing levels' spaces
are walked again from the level, with no guard and only the walls the host's corridors put
ahead of everything. The pushes are the tree's own level paths, so the closure is bounded by
the level nesting, and the root is never walked again from a push (it is consulted after the
frames, behind at least the walls the entry walk met). That is the paper's pushdown
reachability with a stack no deeper than the level nesting. The test runs it as a walk over the
rendered graph (R7.3): the §12.5 arrangement is NO with the limiter and YES without it, as
before; a door behind a module's guard, walled at the root, is YES through the module's own
public endpoint — which the kernel confirms by serving it — and NO again when the limiter is a
host corridor, which the frames stand behind. The reduction holds for the FRAGMENT R7.3
states; a closure rewrite behind a wall, an opaque space and a template astride the family are
outside it, and the check answers "unknown" for those rather than "no"
([#552](http://localhost:1062/l/default/item/552)). The SPARQL form follows no pushes and says
so: its second question reports any `ik:Level` on a reachable path.

**Sealed names have exactly the reach they had without levels** (R7.12): a family the host
seals is never answered inside a level, and one a level seals only inside that level, so a
push can never reach a door of a host-sealed family, and the walk counts a sealed family's
doors only where its owner is.

Pinned by the sub-request half of the shadowing test, by the reborrow test, by the byte-for-byte
transcript, and by the check with and without pushes:

    pin: `scope::an_injected_corridor_shadows_a_root_door_for_the_request_and_for_its_sub_requests` (crates/ikigai-core/tests/scope.rs)
    pin: `with_bindings::a_sub_request_through_the_reborrow_reaches_the_kernel` (crates/ikigai-core/tests/with_bindings.rs)
    pin: `levels::a_kernel_without_a_level_is_byte_identical_in_answers_cache_keys_and_traces` (crates/ikigai-core/tests/levels.rs)
    pin: `topology::the_papers_12_5_check_is_a_walk_over_the_topology_no_with_the_limiter_and_yes_without` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::a_door_behind_a_modules_guard_is_reachable_through_the_modules_own_endpoint` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::a_limiter_injected_as_a_host_corridor_still_walls_the_push` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::the_push_goes_outward_through_the_enclosing_levels_and_is_bounded_by_their_nesting` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::a_host_sealed_family_has_exactly_the_reach_it_had_without_levels` (crates/ikigai-core/tests/topology.rs)

**A module's privacy is admission, and its hazard is checked statically**
([#3796](http://localhost:1062/l/default/item/3796); decided 2026-11-17). Nothing marks a door
public or private: `Mount(prefix, Level(name, inner))` keeps the module's other names private
only because the guard never admits them, so a door inside the level whose pattern matches an
admitted name SERVES it, whatever its author meant (`urn:mod:cache:{key}` under `urn:mod:` is
public). `check_exposure(&Topology, &Exposes)` reports every door inside a level whose pattern
overlaps the prefix the level is exposed under (every mount above the door, narrowed to one) and
which the host has not declared public. Exact, prefix and template doors are decided (a
template by its literal head, over-approximated when the prefix extends it); a custom grammar,
an opaque space, and a door behind a rewrite or an alias inside the level are reported UNDECIDED
by name, never clean. A `Limit` is not read, so a door a limiter walls off is still flagged:
a false alarm, never a miss. It reports and never refuses a binding. The declaration is passed to the
check, as the reachability walk is told the host's seals; carrying it in the graph (`ik:exposes`
on the level) adds a vocabulary term and is not done here.

    pin: `exposure::an_internal_helper_under_the_exposed_prefix_is_served_from_outside` (crates/ikigai-core/tests/exposure.rs)
    pin: `exposure::the_check_flags_the_internal_door_under_the_prefix_and_not_the_one_outside_it` (crates/ikigai-core/tests/exposure.rs)
    pin: `exposure::an_opaque_grammar_is_reported_undecided_by_name_never_clean` (crates/ikigai-core/tests/exposure.rs)
    doctest: `check_exposure`

### 1.2 The mapper does not fall back with τ(i)

Def. 6: if τ(i) is not resolved in the enclosed corridor, resolution continues outward *with
τ(i)*, from the mapper's own corridor, so the mapper can admit it again. ikigai's `Rewrite`
resolves τ(i) once in its inner space; a miss is a `Miss`, and the enclosing `Fallback`
continues with **i**. At the kernel, a rewrite that lands on nothing is `Unresolved` naming the
canonical target, recorded as a rewrite on the trace and counted per rule at
`urn:kernel:aliases`. Once mapped, the rewritten identifier is the identifier from then on
(cache key, floor, cut — R3.2), which is the half of Def. 6 ikigai keeps.

    pin: `alias::a_miss_after_a_rewrite_is_reported_as_a_rewrite` (crates/ikigai-core/tests/alias.rs)
    pin: `alias::the_two_names_key_the_same_cache_entry` (crates/ikigai-core/tests/alias.rs)

Why: the fallback edge is what makes one mapper Turing-complete (Prop. 5 and its corollary).
Without it, resolution over a static tree terminates by construction (R5.1), and the price is
the pattern the paper's §12.7 builds — a mapper that expects the *outer* corridor to serve some
of its rewritten names. ikigai says: put the door in the enclosed space, or do not rewrite.

### 1.3 The trapdoor is bound at one door, and keeps the host's corridors ahead of S

Def. 10 constructs Γ′ = ⟨S, V(Γ)⟩: the enclosed corridor innermost, the value corridors after it,
nothing else. `Confine` constructs ⟨host-injected corridors…, S⟩: the corridors the host injected
for the request stay **ahead**, S goes where the root was, and the root is cut off. Two
deviations, one argument each:

- **S is outermost, not innermost.** A confining endpoint is an endpoint; the only chain
  operation it may perform is one that cannot shadow a corridor the host put there. Placing S
  behind the host's corridors makes `confine` strictly narrowing — relative to the chain it
  started in, nothing resolves differently except what the root would have answered
  (`docs/design/resolution-scope.md`, decision 3). The paper puts injection and severing in
  different hands too (the arrangement injects, the trapdoor severs); ikigai makes the
  ordering enforce it. Recorded as open, not decided: whether `confine` should be allowed to
  drop the host's corridors as well. It does drop every **earlier confinement**: a confinement
  inside a confinement constructs ⟨host-injected corridors…, S₂⟩, not ⟨…, S₁, S₂⟩, so it is
  a fresh trapdoor, as Def. 10 has it, and still only narrows (ledger #3825).
- **Bound at one door, not transparent.** The paper's trapdoor is a transparent overlay: from
  outside it admits everything S serves, which is why §12.3 finds the model client reachable
  from the application corridor and prescribes wrapping the trapdoor in a mapper. `Confine`
  is an endpoint decorator bound at one door with the inner endpoint's own description and
  name; S is never exposed outward. It is the paper's trapdoor already wrapped in the mapper
  that exposes one identifier. Metadata passes through, as Prop. 4 allows: `Meta` never
  invokes, and `Confine::describe` is the inner endpoint's description.

Pinned by the chain the decorator reports and by nested confinement:

    pin: `scope::confine_describes_and_names_as_its_inner_endpoint` (crates/ikigai-core/tests/scope.rs)
    pin: `scope::an_endpoint_can_only_narrow_its_chain` (crates/ikigai-core/tests/scope.rs)
    pin: `scope::a_confinement_inside_a_confinement_drops_the_outer_confined_corridor` (crates/ikigai-core/tests/scope.rs)
    pin: `scope::a_nested_confinement_is_the_fresh_confinement_fingerprint_rendering_and_cache` (crates/ikigai-core/tests/scope.rs)
    pin: `scope_hypothesis::finding_an_endpoint_holding_the_kernel_leaves_the_confinement_its_door_reports` (crates/ikigai-core/tests/scope_hypothesis.rs)

**With levels, confinement leaves the level stack behind.** An endpoint found inside a `Level`
runs from its level outward; its levels are part of the arrangement — the side the root stands
on — so `confine` cuts them off with the root, and the confined chain is still ⟨host corridors…,
S⟩. A level INSIDE S is still a level: an endpoint found in it runs from its level, then S, and
no root — which is why a confined corridor is kept apart from an injected one in the chain (it
is consulted after the level stack, where the root was). "Confine to my own level" — a module
sandbox in one call — is a different operation and is not built (the brief's Q5, deferred).

    pin: `levels::a_confinement_inside_a_level_leaves_the_level_stack_behind` (crates/ikigai-core/tests/levels.rs)
    pin: `levels::a_level_inside_a_confinement_is_consulted_before_the_confined_corridor_it_sits_in` (crates/ikigai-core/tests/levels.rs)

The paper's depth-preserving empty corridors (§9.4) are unnecessary as corridors: the cache keys
on a fingerprint of the chain (§7). But the depth is not irrelevant to the cache, as this
paragraph once said. A result whose computation went δ levels deep, cached near the top, would
be wrong to serve to the same request issued at depth n with n + δ > `max_depth`: a fresh
evaluation there is refused with `DepthExceeded` (R5.3). So the kernel records δ with the cache
entry, not in the key (ledger #3792), and serves the entry only where n + δ ≤ `max_depth`: one
entry serves every depth it fits, and anywhere deeper is a miss that evaluates afresh, the rule
of the paper's remark on caching under a bound (v5.29, §5).

    pin: `depth_reuse::a_deep_reuse_that_does_not_fit_is_not_served` (crates/ikigai-core/tests/depth_reuse.rs)
    pin: `depth_reuse::an_entry_that_exactly_fits_is_reused` (crates/ikigai-core/tests/depth_reuse.rs)
    pin: `depth_reuse::depth_consumed_propagates_through_a_hit_inside_a_computation` (crates/ikigai-core/tests/depth_reuse.rs)
    pin: `depth_reuse::a_depth_refusal_is_still_never_cached` (crates/ikigai-core/tests/depth_reuse.rs)
    pin: `depth_reuse::cached_and_fresh_answers_always_agree` (crates/ikigai-core/tests/depth_reuse.rs)

### 1.4 Values are not corridors

The paper carries a request's values as transient corridors so that an endpoint can obtain a
value by resolving its identifier, notes that they accumulate down the chain, that a trapdoor
exposes all of them unless filtered, and that their identifiers must be unique across the chain.
In ikigai a value is an argument: `ArgRef::Inline` bytes, `ArgRef::Content` (a content address),
or `ArgRef::Reference` (an IRI, resolved in the chain like any other). Arguments are part of the
request's identity (R3.1) and travel with the request, not the chain; a sub-request carries its
own arguments and nothing of its parent's. So: no accumulation, nothing for a trapdoor to
filter, no uniqueness hypothesis, and a value can shadow nothing because it is not a door. What
is lost is the paper's uniform "everything is obtained by resolving an identifier"; what is
gained is that the trapdoor's boundary is exactly S plus the host's corridors, with no
value-corridor tail. The behavioral half — a by-reference argument outside the chain is
`Unresolved` inside a confinement — follows from R7.1 but has no test of its own.

    pin: `request::tests::distinct_inputs_have_distinct_identity` (crates/ikigai-core/src/request.rs)
    UNPINNED — a test would confine an endpoint, pass it `ArgRef::Reference` to a root-bound IRI, and assert `Unresolved` on `inv.source` of it

### 1.5 What is absent, and the empty identifier

- **Path cache** ([#510](http://localhost:1062/l/default/item/510)) is the one row above
  still absent and UNPINNED. Not a decision against the paper; core grows capabilities
  incrementally, and a gap is not a design until it is written down as one. Its validity
  predicate (`urn:kernel:bindings`) landed in 0.1.74 and its design is written down
  (`docs/design/path-cache.md`); the cache itself stays on this list until a trigger named
  there arrives. The others have left it, one release each: the **nesting budget**
  ([#513](http://localhost:1062/l/default/item/513)) in 0.1.73 (R5.3); the **limiter**
  ([#511](http://localhost:1062/l/default/item/511)) in 0.1.76, as a hit on a kernel-known
  ⊥ rather than the third `Resolution` outcome the item first sketched — the same
  construct, at no consumer's cost; the **lossless flag**
  ([#514](http://localhost:1062/l/default/item/514)) in 0.1.77; and **topology as a
  resource** ([#515](http://localhost:1062/l/default/item/515)) in 0.1.78 — identity on
  the space, the answering space on the resolution, and the chain as `urn:kernel:topology`
  (the §8.2 row, R7.3).
- **ε.** The paper's null identifier resolves entirely from context (§2.3, Cor. 1). An `Iri`
  is absolute, so ε is not an identifier here. The nearest thing is a short identifier bound
  by an injected corridor — `urn:time:now` under a temporal corridor — which is Cor. 2 (richer
  context, shorter identifier) rather than Cor. 1.

---

## 2. Authority is a lattice inside the algebra

The paper keeps refusal outside the algebra as a *decision* (§9.6: interception "is the one
point in the algebra where a decision, rather than structure, bounds what can be reached"). In
ikigai authority is a value that travels with the request and composes by a meet, so the
question "what can this request reach, and under what authority" has one answer computed by
one predicate. That is an extension; the constructs it rests on are the paper's.

**Definition R2.1 (the capability lattice).** Let S be the set of scope strings. A capability
is `Root` or `Scoped(t)` for t ⊆ S. Order: `Scoped(t) ≤ Scoped(u)` iff t ⊆ u, and
`Scoped(t) ≤ Root` for every t. Then `attenuate(c, s)` is the meet c ⊓ `Scoped(s)`:
`Root ⊓ s = Scoped(s)` and `Scoped(t) ⊓ s = Scoped(t ∩ s)`. `clamp(ceiling, carried)` is
`ceiling ⊓ carried` with `Root` as top: `ceiling.clamp(Root) = ceiling`, `Root.clamp(c) = c`,
otherwise the intersection. There is no join, by construction: no operation widens.

    pin: `capability::tests::attenuation_only_narrows_never_widens` (crates/ikigai-core/src/capability.rs)
    pin: `capability::tests::attenuating_root_yields_exactly_the_requested_scopes` (crates/ikigai-core/src/capability.rs)
    pin: `capability::tests::clamp_bounds_a_carried_capability_to_the_ceiling` (crates/ikigai-core/src/capability.rs)

**Refinement R2.1′ (exclusions are sticky).** S is not homogeneous. Modules spell an exclusion
("everything under this allow except that") as a scope of its own, and resolve allow against
exclusion by specificity: the scopes matching `urn:cap:<w>:-…` or `urn:cap:<w>:<w>:-…` for
words w (`is_deny_scope`) form D ⊆ S, the rest are the grants G = S ∖ D. Under the plain
intersection above, dropping an element of D is a narrowing of the SET and a WIDENING of what
the holder reaches (ledger [#858](http://localhost:1062/l/default/item/858)), so the order the
meet respects is not ⊆ on t but ⊆ on grants and ⊇ on exclusions:
`Scoped(t) ⊓ s = Scoped((t ∩ s ∩ G) ∪ (t ∩ D) ∪ (s ∩ D))`, and clamp is the same meet with
`Root` still the top. `Root ⊓ s = Scoped(s)` is unchanged. `allows` never answers yes for an
element of D, so no `requires` can be met by one except at `Root`. Under any rule where a
longer matching rule beats a shorter one and an exclusion wins a tie (ikigai-fs, ikigai-http),
fewer grants and more exclusions can only reach less, which is what "never widens" was always
meant to say.

    pin: `capability::tests::attenuate_and_clamp_keep_a_held_exclusion` (crates/ikigai-core/src/capability.rs)
    pin: `capability::tests::property_one_step_never_drops_an_exclusion_or_adds_a_grant` (crates/ikigai-core/src/capability.rs)
    pin: `capability::tests::property_no_chain_drops_an_exclusion_or_adds_a_grant` (crates/ikigai-core/src/capability.rs)
    pin: `capability::tests::property_a_narrowed_capability_reaches_nothing_its_parent_could_not` (crates/ikigai-core/src/capability.rs)
    pin: `capability::tests::an_exclusion_is_never_granted_by_exact_match` (crates/ikigai-core/src/capability.rs)
    doctest: `is_deny_scope`

**Theorem R2.2 (authority is a descending chain).** Let a host issue a request under c₀. Every
invocation in the tree of sub-requests it gives rise to runs under some cₖ with cₖ ≤ cₖ₋₁, and
cₖ ∈ {cₖ₋₁, cₖ₋₁ ⊓ s} for a set s the issuing endpoint named.

*Proof shape.* The ways an endpoint can issue a sub-request are `Invocation::issue` and
`source` (the invocation's capability, verbatim), `issue_attenuated` and `source_attenuated`
(the meet), `fan_out` (a clone of the invocation's capability per spawned request), and a
`SyncIssuer` bridge (served by the invocation that minted it). All route through the private
`issue_under(request, capability)`, and **no public path takes a capability**: `Capability::root`
and `Capability::scoped` are public, so any code can *construct* a strong capability, but an
endpoint has no way to hand one to an issuer — pinned as a `compile_fail` doctest on
`Invocation` that calls `issue_under` from outside the crate and is refused with E0624 (*method
`issue_under` is private*). Across a wire the receiver clamps a carried capability to the
session's ceiling (R2.1), so the chain descends across peers too.

    pin: `kernel::tests::an_attenuated_sub_request_drops_authority_the_caller_still_holds` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::attenuating_a_sub_request_cannot_widen_past_the_caller` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_sync_scope_cannot_widen_authority` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::an_attenuated_sub_request_is_still_recorded_as_a_dependency` (crates/ikigai-core/src/kernel.rs)
    doctest: `Invocation::issue_attenuated`
    doctest: `Invocation`

The wire half (a QUIC server resolving under `session.clamp(&carried)`) is in `ikigai-cli`:
the clamp is pinned above, the site that applies it is outside this crate. IPC deliberately
does not clamp (the peer is the peercred-verified owner), which holds while IPC has no
non-root principal (`docs/design/sub-request-authority.md`).

**Theorem R2.3 (the manifold is Reach(Γ) ∩ Offered(c), and Offered = Admitted).** Let
`requires(d, v)` be the scopes door d declares for verb v. `Offered(c)` is the set of (d, v)
with every declared scope satisfied by c under `cap_satisfies` (exact membership, or the
trailing-`*` family form: `urn:cap:net:*` is satisfied by any held grant under the prefix).
`urn:kernel:actions` without selection filters lists Reach(Γ) ∩ Offered(c) under c, where
Reach is computed by **enumeration** of `entries()`. With `types`, it applies class fitting
after the capability, verb, and output filters. By default it lists the fitted matches first,
then actions that take no inputs, and returns nothing when no fit survives. `match=fitted`
omits the input-free matches and requires at least one class in `types`; the library equivalent,
`ActionQuery::fitted_only`, returns no matches when there are no present classes. The kernel admits (d, v) for c iff the same predicate holds,
evaluated after resolution and before the cache lookup. Hence what the manifold offers is
exactly what the kernel admits, relative to the declarations — in both directions for the
kernel's own operations, which the test sweeps verb by verb, withholding each declared scope
in turn.

    pin: `kernel::tests::the_action_manifold_is_capability_scoped` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::declared_requires_is_kernel_enforced_before_dispatch` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::kernel_ops_declare_exactly_what_they_enforce` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::the_manifold_offers_exactly_the_kernel_ops_a_capability_admits` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::wildcard_requires_passes_any_grant_under_the_family` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::per_verb_action_specs_enforce_independently` (crates/ikigai-core/src/kernel.rs)

Three qualifications, each the difference between the theorem and the code:

1. **Reach by enumeration under-approximates — and, since 0.1.76, subtracts.** A space that
   cannot enumerate (`Rewrite`, a remote) contributes nothing; `Alias` lists the backing names
   once, not the logical preimage. The manifold may therefore omit a reachable door; it never
   offers an unreachable one on this account. Safe direction. With a limiter the other
   direction had to be closed too: `Fallback([Limit(F), S])` still *enumerates* S's patterns
   inside F (a pattern list cannot decide membership of a template in a grammar's family), so
   enumeration alone would OVER-approximate — offer a name the kernel refuses. The subtraction
   happens where reach is computed: every `entries → Meta → describe` walk resolves each
   pattern through one probe (`select::probe`, used by the catalog, the manifold, describe-by-IRI,
   selection and validation) and drops a hit on ⊥ as it drops a miss — for an exact row inside
   the family and for a template row whose probe expansion lands in it. Reach(Γ) is therefore
   computed by the same resolution the kernel performs, and `Kernel::entries()` — the raw
   pattern list, names and not content — is the one face that still lists what a limiter
   carved out.
2. **Selection is over the chain** (since 0.1.75, [#516](http://localhost:1062/l/default/item/516);
   R7.8). Before it selected over the root, so inside a confinement the manifold could offer
   an action the chain could not resolve — an over-offer, the unsafe direction, one layer up
   from the rule that prevents it at the door. Now Reach(Γ) is computed over Γ: an endpoint's
   `select_action` / `select_transreptor` run in its invocation's chain.
3. **Declared ⊆ enforced holds by construction; the converse is discipline.** An endpoint's own
   finer runtime gate (a path ACL) is its ceiling on top of the floor. An endpoint that gates
   at runtime on a scope it never declared makes the manifold lie; the conformance suite, not
   the kernel, is where that is checked.

    pin: `space::tests::rewrite_is_not_enumerable` (crates/ikigai-core/src/space.rs)
    pin: `kernel::tests::a_non_enumerable_root_still_reports_that_it_cannot_say` (crates/ikigai-core/src/kernel.rs)
    pin: `alias::the_catalog_lists_the_backing_name_once` (crates/ikigai-core/tests/alias.rs)
    pin: `temporal_corridor::a_confined_endpoints_manifold_never_lists_a_root_only_action_or_transreptor` (crates/ikigai-core/tests/temporal_corridor.rs)
    pin: `select::tests::a_probe_that_lands_in_a_limited_family_is_subtracted_not_listed` (crates/ikigai-core/src/select.rs)
    pin: `limiter::a_limiter_carves_a_family_out_of_the_chain_and_out_of_every_manifold` (crates/ikigai-core/tests/limiter.rs)

**The confused deputy, located.** In the paper's terms the deputy is confused where *effect*
authority departs from *caller* authority. By R2.2 they never depart: at every hop exactly one
authority is in effect and it is the caller's, or a meet of it. The cost is real and paid
elsewhere — a module built on a gated module makes its callers hold the underlying grant
(`ikigai-ledger` declares the store's scopes beside its own). Delegation — a module acting
under authority *it* holds, bound by the host — is designed and deliberately not built
(`docs/design/sub-request-authority.md`, Part B): the grant would have to enter the cache key,
the trace would record two authorities per hop, and the motivating case needs a
request-derived grant nobody has decided how to express safely.

    UNPINNED — by design: a test would hand a granted endpoint a hostile argument and assert the far-side door refuses it; there is no granted endpoint to test

**What the boundary reveals.** The paper's limiter leaves a requester unable to distinguish
"limited" from "matched by no door anywhere" (§9.6, remark). ikigai's capability floor is an
interception and reveals what a limiter would not: a bound-but-refused name is `Denied`, an
unbound one `Unresolved`, so any caller can learn whether a name is bound. The two
structural bounds reveal nothing: inside a confinement a root-bound name is `Unresolved`,
which is the reason `Confine` exists, and since 0.1.76 a limited name is `Unresolved`
anywhere — pinned as text, the error string of a limited name and of an unbound one differ
only in the name asked for, and the floor is never evaluated for ⊥ (a door behind the limiter
demanding a scope the caller lacks would otherwise leak a `Denied`). The one face that may know
is the trace (`LIMITED_NOTE`), the operator's face — and a limited miss is traced where a
plain miss is not, on the rule this crate already followed for aliased and confined misses:
trace the miss whose cause the response deliberately hides.

    pin: `kernel::tests::unresolved_target_errors` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::declared_requires_is_kernel_enforced_before_dispatch` (crates/ikigai-core/src/kernel.rs)
    pin: `scope::a_confined_sub_request_for_a_root_bound_iri_is_unresolved_and_the_root_endpoint_is_never_entered` (crates/ikigai-core/tests/scope.rs)
    pin: `limiter::a_limited_name_answers_exactly_as_an_unbound_name_does` (crates/ikigai-core/tests/limiter.rs)
    pin: `limiter::inside_a_confinement_a_limited_name_is_traced_as_limited_not_scope_unresolved` (crates/ikigai-core/tests/limiter.rs)

---

## 3. Content addressing makes the soundness condition checkable

§5.1's soundness condition: a cached representation may be served only if a fresh reification
would yield the same one, which holds when the representation is determined by the identifier,
the context, and the state of what it depended on. ikigai turns "determined by" into a **key
completeness** claim about a hash, which is what makes it checkable: list what is in the key,
list what is not, and pin each.

**Definition R3.1 (request identity).** `RequestId` = BLAKE3 over a version tag
(`ikigai.request.v0`), the verb's code, the target IRI, the argument count, and the arguments
in sorted name order, each value tagged by kind (reference IRI / inline bytes / content
address). Identity is deterministic, order-independent over arguments, equal for equal values,
and distinct for distinct verb, target, value or kind.

    pin: `request::tests::identity_is_deterministic` (crates/ikigai-core/src/request.rs)
    pin: `request::tests::argument_order_does_not_matter` (crates/ikigai-core/src/request.rs)
    pin: `request::tests::equal_values_share_identity` (crates/ikigai-core/src/request.rs)
    pin: `request::tests::distinct_inputs_have_distinct_identity` (crates/ikigai-core/src/request.rs)

**Theorem R3.2 (key completeness — conditional).** Let q be a request, c a capability, Γ a
chain, and q* the request with its target replaced by the canonical name every rewrite along
the resolution reported. The cache key is K = (id(q*), fp(c), fp(Γ)). Two issues with equal K
are served one representation. This is **sound** — a fresh reification would agree — provided
the representation is a function of exactly: (verb, canonical target, arguments including
`as=`) [in id(q*)], the authority [fp(c)], the corridors of the chain [fp(Γ)], and the state of
the resources it depended on [ν, §4]. Facts the key carries:

| Fact | Where in K | pin |
|---|---|---|
| verb, target, arguments, `as=` | `RequestId` | pin: `request::tests::distinct_inputs_have_distinct_identity` (crates/ikigai-core/src/request.rs) |
| the target **after** every rewrite — one entry for a logical name and its backing name, through a nested overlay too | `RequestId` of q* | pin: `alias::the_two_names_key_the_same_cache_entry` (crates/ikigai-core/tests/alias.rs); pin: `alias::a_nested_alias_gives_the_two_names_one_cache_entry` (crates/ikigai-core/tests/alias.rs) |
| the authority (BLAKE3 over the sorted scope set; root in its own namespace) | `capability` | pin: `kernel::tests::cache_is_keyed_by_capability` (crates/ikigai-core/src/kernel.rs) |
| the chain: corridor **names**, their order, and whether the root is present | `scope` | pin: `scope::a_result_computed_outside_confinement_is_not_served_inside_it` (crates/ikigai-core/tests/scope.rs); pin: `scope::a_result_computed_inside_confinement_is_not_served_outside_it` (crates/ikigai-core/tests/scope.rs); pin: `scope::two_requests_with_the_same_named_scope_share_one_cache_entry_and_different_names_do_not` (crates/ikigai-core/tests/scope.rs) |

Facts the key does **not** carry, and what covers each:

| Fact | Covered by | Status |
|---|---|---|
| the state of dependencies (files, store graphs, other resources) | ν: dependency-set edges, §4 | realized (R4.4, R4.5) |
| time | ν: `Expiry::At` against the kernel clock | realized |
| **the binding behind the canonical name, for a face DERIVED from the bindings** — the catalog, the manifold, a validation report, every `Meta` answer (canonical and transrepted), and the floor memo | ν: `urn:kernel:bindings` (`BINDINGS_THREAD`), since 0.1.74. Cut by the party that changed the root — `Kernel::bindings_changed`, or `sink urn:kernel:cut urn:kernel:bindings` — never by an ordinary write. The kernel cannot observe a rebind, so the theorem is conditional on the host reporting one: a condition of the same kind as ν itself. | pin: `kernel::tests::a_binding_change_recomputes_every_self_description_face` (crates/ikigai-core/src/kernel.rs); pin: `kernel::tests::a_transrepted_meta_face_hangs_from_the_bindings_thread_too` (crates/ikigai-core/src/kernel.rs); pin: `kernel::tests::the_resource_form_cuts_the_bindings_thread_and_the_floor_memo` (crates/ikigai-core/src/kernel.rs); pin: `kernel::tests::an_ordinary_sink_does_not_cut_the_bindings_thread` (crates/ikigai-core/src/kernel.rs); doctest: `Kernel::bindings_changed` |
| **the binding behind the canonical name, for a STORED READ of the resource** — which endpoint, which code version | nothing, by decision (below). The read hangs from the thread named after its target (R4.4) and its declared threads; a rebind does not cut it, because the target's NAME did not change — hole A's automatic thread cannot see a binding move. The host that rebinds cuts the names it moved. Across processes it is the normal case (`docs/design/cache-ejection.md` §3). | UNPINNED — by decision (0.1.74): a test would build a `Space` with a swappable binding, cache a `Never` read, swap, cut `urn:kernel:bindings`, and assert the entry is not served; today it is served, and the host cuts the moved name instead |
| **the doors of a dynamic space the resolution REACHED**: a hit, a miss, or a frame the space built. That covers an answer served by the space; an answer a space consulted after it found once the dynamic space missed (an added door would shadow it); a total miss a composite caught; and an answer resolved inside a level or a confinement's corridor that the space's declaration built, which is keyed by the frame's NAME and which a swap may keep | ν: the space's own thread (`DynamicSpace::thread`), cut by every successful swap. A hit hangs from it through the endpoint the space hands back. A miss is reported to the kernel's resolution record (`dynamic::MissRecord`), and the kernel hangs the answer found further out from the same thread. On a total miss the recorded threads ride the `Unresolved` to the composite that catches it. A frame the space built carries the thread itself (`dynamic::Framed`), because resolution inside the frame consults the frame's space directly and never the dynamic space. A miss only adds an edge, so the answer is as cacheable as before. The rule: an arrangement change drops every entry whose resolution reached the changed space: hit, miss, or a frame the space built (ledger [#3916](http://localhost:1062/l/default/item/3916)). | pin: `dynamic::no_cached_answer_survives_a_successful_swap` (crates/ikigai-core/tests/dynamic.rs); pin: `dynamic::an_added_door_shadows_a_cached_answer_that_fell_through_the_space` (crates/ikigai-core/tests/dynamic.rs); pin: `dynamic::a_read_through_an_unchanged_dynamic_space_stays_cached_until_a_swap` (crates/ikigai-core/tests/dynamic.rs); pin: `dynamic::a_swap_that_keeps_a_level_name_but_changes_its_door_drops_the_inner_answer` (crates/ikigai-core/tests/dynamic.rs); pin: `dynamic::a_swap_that_keeps_a_confinement_name_but_changes_its_door_drops_the_inner_answer` (crates/ikigai-core/tests/dynamic.rs); pin: `dynamic::a_cached_fallback_over_an_unresolved_name_is_dropped_by_the_swap_that_binds_it` (crates/ikigai-core/tests/dynamic.rs); pin: `dynamic::reads_inside_an_unchanged_level_stay_cached_until_a_swap` (crates/ikigai-core/tests/dynamic.rs) |
| a grant under delegation | not applicable: delegation is not built (§2) | n/a |

**Why the derived faces hang from `urn:kernel:bindings` and a stored read does not** (0.1.74).
The thread does not put the binding in the key — K is unchanged — it invalidates on change,
which is the honest statement of what a thread is. A description is a function of the
binding and of nothing else, so the binding-change thread is its *complete* validity predicate,
and the four faces plus the floor memo are exactly the representations with no other dependency.
A stored read differs in both directions. It is a function of the resource's STATE, which the
target thread and the declared threads already track; it depends on the binding only in that
different code might compute a different representation from the same state — rare, and known
to the host that changed the code, never to the kernel. Hanging every entry from the thread
would be *safe*: one more edge per entry, one more generation lookup per hit (§10: 0–10 ns once
the set is shared). It would also make the cache exactly as warm as the binding set is stable:
a discovery-driven root that gains and loses peers would empty every cached read in the process
on each event, including reads of resources whose binding never moved, and a module host
reloading one module would cold-start every other. *Cheap* wins: the host that rebinds knows
which names it moved and cuts those by name. What it cannot do today is cut a PREFIX — a swapped
`Mount` under `urn:file:` moves every name beneath it and `Kernel::cut` takes one — so it reads
them off `urn:kernel:cache` and cuts each; that is a gap recorded for the hub, not a reason to
charge the thread to every entry. The stored-read row stays UNPINNED by decision, and R3.2 stays
conditional on the host reporting a rebind, which is a condition of the same kind as ν.

Two of the facts the key *does* carry are **claims**, not observations, and the theorem is
conditional on them in the same way it is conditional on ν:

- **A corridor's name is a claim**: same name ⇒ same doors. Name two different corridors alike
  and one request is served the other's answer. This is exactly the contract a reported
  canonical makes, stated on the type with an example that produces one entry for two freshly
  built corridors under one name and a second entry under another.
- **A reported canonical is a name in this kernel's namespace.** A rewrite that crosses out of
  the kernel (a mount stripping its prefix into a wire address) must report nothing, or two
  unrelated resources fuse into one entry and one thread. Core's own overlays forward a
  reported canonical; the cross-kernel rule is stated on the field and honored in
  `ikigai-cli` by discipline.

    doctest: `Scope`
    doctest: `Resolved::canonical`
    pin: `alias::every_core_overlay_forwards_a_reported_canonical` (crates/ikigai-core/tests/alias.rs)

**Remark (why a hash and not a tuple).** The key holds a `u64` per fingerprint, never the
capability or the chain; the fingerprints are BLAKE3 prefixes with length-prefixed fields, so
scope boundaries cannot be forged by concatenation. Equal fingerprints do not mean equal
authority across hosts (scope strings are host-relative) — a bundle of another host's entries
must re-derive the capability half locally, which is why no import exists
(`docs/design/cache-ejection.md` §2).

---

## 4. Dependency sets give ν a shape

The paper's ν is a predicate on (key, time) with the soundness condition as its specification.
ikigai gives it a concrete form with three parts, and the third — the cut sequence — is a small
linearizability result the paper does not need to state because it does not model concurrent
invalidation.

**Definition R4.1 (validity).** An entry e stores its representation, its expiry x, and edges
{(T, g_T)}: for each thread T in the representation's dependency set, the generation T held when e
was stored. ν(e, t) holds iff every edge is current — gen(T) = g_T — and, if x = `At(d)`, the
kernel's clock reads t < d. A kernel without a clock treats a deadline as passed and declines to
store one. Threads are the representation's declared threads, plus — for a cacheable `Source`
or `Exists` — the thread named after its own canonical target (R4.4), plus those inherited from
every sub-request it resolved, failed ones included (R4.5), and from a piped input's provenance.

    pin: `cache::tests::a_cut_invalidates_and_the_lookup_evicts` (crates/ikigai-core/src/cache.rs)
    pin: `kernel::tests::cutting_a_thread_invalidates_the_entry_that_declared_it` (crates/ikigai-core/src/kernel.rs)
    pin: `cache::tests::a_deadline_is_honored_and_a_clockless_kernel_assumes_the_worst` (crates/ikigai-core/src/cache.rs)
    pin: `kernel::tests::time_based_entry_serves_until_its_deadline_then_recomputes` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::incoming_threads_are_inherited_so_cutting_the_source_invalidates` (crates/ikigai-core/src/kernel.rs)

**Theorem R4.2 (cuts are a total order, and no cut is lost).** Every cut takes the next number
from one monotonic counter and is appended to a bounded log. A request takes a snapshot s of the
counter **before it resolves anything**; the store of its result declines if any thread the
result depends on was cut at a number n > s, or if s predates the oldest retained cut (the log
can no longer answer, so it answers "yes"). Consequently, if e is stored, then for every T in
its edges no cut of T occurred between the snapshot and the store, and every observation the
invocation made of T-dependent state was made after s; so the pinned g_T is the generation
current for the whole of that window, and any later cut of T bumps gen(T) past g_T and ν fails
at the next lookup. The check is per thread — a cut to an unrelated thread does not decline —
and a thread-free entry cannot be raced at all.

    pin: `cache::tests::a_cut_after_the_snapshot_declines_the_store` (crates/ikigai-core/src/cache.rs)
    pin: `cache::tests::a_cut_to_an_unrelated_thread_still_stores` (crates/ikigai-core/src/cache.rs)
    pin: `cache::tests::a_snapshot_older_than_the_cut_log_declines` (crates/ikigai-core/src/cache.rs)
    pin: `cache::tests::a_thread_free_entry_is_never_raced` (crates/ikigai-core/src/cache.rs)
    pin: `kernel::tests::a_cut_during_an_in_flight_invocation_is_not_consumed_by_the_entry_it_invalidates` (crates/ikigai-core/src/kernel.rs)

The last pin is the race itself, end to end: an endpoint held open inside its invocation, the
thread its result depends on cut mid-flight, the pre-cut representation returned — and not
stored, and the next read recomputes. It is the test PR #108 (core 0.1.70) added when the
race was closed. The result is conservative in one direction only: a cut in (s, observation)
declines a result that may in fact be fresh. Not caching is never wrong.

**Proposition R4.3 (propagation is a meet; serving cost is the paper's).** A composite's
effective expiry is `most_restrictive` — the meet in the order Always < At(earlier) < At(later)
< Never — of its own expiry and every dependency's, and its thread set is the union. Hence a
composite is no fresher than its most volatile part, and cutting any member invalidates the
team but not its siblings. Readers never invalidate (a lookup bumps policy metadata only);
invalidation is lazy at the next lookup; an eviction policy bounds what is *kept* and can never
make a cut entry serve. Prop. 3 (N_reify ≤ min(N_chg, N_obs)) therefore applies verbatim.

    pin: `kernel::tests::most_restrictive_is_the_expiry_meet` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_thread_propagates_up_through_composition` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_deadline_propagates_through_composition` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::volatile_dependency_forbids_caching_the_composer` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::cutting_one_member_invalidates_the_team_but_not_its_siblings` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::cacheable_endpoint_runs_only_once` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::no_policy_can_make_a_cut_entry_serve` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::an_installed_cache_policy_bounds_what_the_kernel_keeps` (crates/ikigai-core/src/kernel.rs)

*Corollary (the least cacheable dependency).* Adding an `Always` source to a `Never` composite
makes the composite `Always` — a correctness no-op and a performance change with no type
signal. Measured 2026-08-13 in `ikigai-cms-web` (PR #71): joining an uncacheable overlay into a
cached books graph took a read from ~20 µs to ~1.0 s, every read, with 68 tests green (§10).

**Theorem R4.4 (the write-cut).** After a `Sink` or `Delete` on canonical target t that the
kernel dispatched to its endpoint — successful, or failed after it ran — the kernel cuts thread
t. Every entry with an edge on t is invalid thereafter. **And every
stored `Source` or `Exists` of t carries an edge on t**: when the kernel stores such an answer
it adds the thread named after the request's canonical target — the same name the cut fires on
— to the representation, whether or not the endpoint declared it. Hence a read after a write
through the kernel is never stale: for a read that declared nothing, under either name of an
aliased resource (the thread is canonical, so the logical and backing names stay one thread),
through a nested alias, and for a composite over such a read, which inherits the edge through
the dependency record and is cut by the same write.

A cut names a thread, not a scope, so it is **global across scopes**: a write in chain Y to t
drops chain X's stored read of t, though X and Y are different keys. And the thread is the
canonical name **in the chain the request resolved in**: where one logical name maps to m1 in X
and m2 in Y, X's read hangs from m1, so a write to m2 (directly, or through the logical name in Y)
leaves it and a write to m1 drops it (both pinned by ledger
[#3869](http://localhost:1062/l/default/item/3869)).

    pin: `admission_only::a_write_in_one_scope_drops_another_scopes_cached_read_of_the_same_name` (crates/ikigai-core/tests/admission_only.rs)
    pin: `admission_only::a_write_to_another_scopes_canonical_leaves_this_scopes_entry` (crates/ikigai-core/tests/admission_only.rs)

**A write that ran and failed cuts too** (ledger [#1105](http://localhost:1062/l/default/item/1105),
decided 2026-10-10). The cut fires when the kernel DISPATCHED the `Sink` or `Delete` — the
endpoint was entered — whether it returned `Ok` or `Err`, because an endpoint can change state
before it fails (ikigai-script's `:runs` records a run, then the run errors) and no endpoint can
cut a thread itself. Without it, a cached fallback over what the write recorded goes on
answering for the old state. A refusal the kernel answers BEFORE dispatch never cuts: the
limiter's `Unresolved`, the declared-capability floor's `Denied`, `DepthExceeded`, an
unresolved target, a kernel-namespace rewrite. So only a caller holding the endpoint's declared
capabilities can trigger a cut. The cost is over-invalidation when the failure changed nothing,
which is safe: a cut is never wrong, only a recompute.

    pin: `kernel::tests::a_failed_sink_that_ran_cuts_its_target` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_failed_delete_that_ran_cuts_its_target` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_successful_write_still_cuts_its_target` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_write_refused_before_dispatch_cuts_nothing` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_cacheable_read_hangs_from_its_own_canonical_target_without_declaring_it` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::an_exists_answer_hangs_from_its_target_too` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_composite_over_an_undeclared_read_is_cut_by_a_sink_to_the_read` (crates/ikigai-core/src/kernel.rs)
    pin: `alias::the_automatic_thread_is_the_canonical_target_so_a_sink_through_either_name_cuts_an_undeclared_read` (crates/ikigai-core/tests/alias.rs)
    pin: `kernel::tests::a_sink_invalidates_the_cached_source_of_its_target` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::cutting_a_thread_invalidates_the_entry_that_declared_it` (crates/ikigai-core/src/kernel.rs)
    pin: `alias::a_sink_through_one_name_invalidates_a_source_through_the_other` (crates/ikigai-core/tests/alias.rs)
    pin: `alias::a_sink_through_one_name_cuts_the_other_when_the_alias_is_nested` (crates/ikigai-core/tests/alias.rs)

**The precondition, and who supplies it.** Until 0.1.73 this theorem was stated conditional on
P: *a cacheable `Source` of t carries an edge on thread t*. Every pinned test supplied P by hand
(`Cell` declared `.depends_on(target)`; the file endpoint declared `.depends_on("urn:file:notes.txt")`;
`ikigai-fs` does the same), and every other cacheable endpoint fronting mutable state was one
forgotten line from serving stale bytes after a write through the same name — hole A of
[#512](http://localhost:1062/l/default/item/512), the declared-versus-enforced shape. The first
pin above is the old `cutting_a_thread_invalidates_the_entry_that_declared_it` with the manual
declaration removed; a declared thread still works (the sixth pin), it is merely no longer
load-bearing. What does **not** get the edge, by decision: `Meta`, which is served from
`describe()` and changes on a binding change, not a write (that thread is
[#510](http://localhost:1062/l/default/item/510)); and the `urn:kernel:*` intrinsics, which are
live state or the catalog. A pure function gains a thread nobody cuts; the cost was measured
twice (§10) and the second cut brought it to zero.

    pin: `kernel::tests::meta_gains_no_automatic_thread` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_pure_function_gains_a_thread_it_never_needs_and_it_is_harmless` (crates/ikigai-core/src/kernel.rs)

**A cut invalidates lookups, not open readers** (ledger [#2237](http://localhost:1062/l/default/item/2237),
streamed bodies). "Invalid thereafter" is about the cache: after the cut, no lookup is served
the entry. A body the kernel had already handed out before the cut is read to its end as the
version it opened. A `Replay` that cannot keep its bytes stable while a reader is open (a
file written in place) is asked by the trait's contract to fail the stream with `Conflict`
rather than hand out torn bytes; that is the implementer's discipline, not a kernel check. So a read that STARTS after a write
through the kernel is never stale; a read that was already open when the write landed sees the
version it opened, never a mix.

    pin: `body::a_cut_invalidates_lookups_not_open_readers` (crates/ikigai-core/tests/body.rs)

**Proposition R4.5 (a failed sub-request is a dependency).** Let an invocation issue a
sub-request for name n and receive an error. The kernel records, on the invocation: for
`Unresolved` and `NotFound`, an edge on the thread named after the missing resource — the
canonical name the kernel reports for `Unresolved`, the requested name for `NotFound`, which
carries no IRI of its own; for `Denied` and every other error, `Always`. Consequently a composite
that catches the failure and returns a cacheable fallback is stored with an edge on the missing
name (so a `Sink` that creates it, or a watcher that sees it appear, cuts the fallback), and a
composite built on a denial — or on a timeout, an outage, a depth refusal, a conflict — is not
stored at all. `Conflict` (the state refuses a well-formed, authorized request) is the one of
these a thread looks right for, since a change of state is what clears it; it does not get one,
because the state that refused is whatever the endpoint consulted, not the name that was
requested, and a thread on the requested name is one no write would cut. `fan_out` applies the same rule per branch. The rule is conservative in the direction that
is never wrong: a grant change has no thread, and the kernel cannot name what would make an
`Endpoint` error go away, so it declines to cache rather than guess.

**A miss also carries what the failed resolution depended on** (ledger #611, after 0.1.81). The
name alone is the right edge only when n is an ATOM. When n is a composite whose `NotFound` came
from something it read (the tutorial spreadsheet's `formula:{ref}`, `NotFound` because
`input:{ref}` is, or because what it holds is not a formula), the thread on n is one no write
cuts, and a fallback over it went silently stale when the atom was written. So a failed
resolution hands back, beside its error, the dependency set its own invocation recorded (the
union of its sub-requests' threads and the meet of their expiries) plus the thread named after
its canonical target (`Issuer::issue_recording`, `Dependencies`), and the issuing invocation folds
them in exactly as it would a success's. That also closes the residue this proposition used to
state: under an alias a `NotFound` recorded only the *logical* name while the write-cut fires on
the canonical one; the carried set names the canonical one. What remains: an issuer that forwards
over a wire or a module host bridge keeps `issue_recording`'s default, which carries nothing, so
across those seams a miss is recorded under the requested name only, as before.

**And an atom can name the thread its absence depends on** (ledger #1079, 0.1.93). An ATOM
whose `NotFound` is ANOTHER name's state (ikigai-script's `…:version:{digest}`, absent until a
publish that cuts the script's thread, never the version's) read nothing, so the carried set
held only its own name, which no write cuts. `Invocation::depends_on(t)` records t on the
invocation, so it rides a success (as `Representation::depends_on` does) and a failure alike.
It changes no rule above: an issuing invocation folds a failure's carried set in for a miss
only, so a thread attached to a `Denied`, a timeout, a depth refusal or any other error is
dropped and the composite stays unstored.

**And a failure can be cached for a stated time** (negative caching, ledger #2657, after 0.2.8).
The rule above made a composite that returns one failing branch as a value — a feed stream with
one feed down — recompute on every read for as long as that branch fails, though every other
branch still hit its cache. An endpoint may now answer a failure WITH an expiry
(`Invocation::failure_expires_at` / `failure_expires_in`: a 500's `Retry-After`, a bounded
default), and the kernel caches the failure until then, exactly as it would an `At` answer: keyed
like one, pinned to the threads the failed invocation hung from (its own canonical target's
among them, so a cut on it drops the cached failure), clamped to `now + ceiling`
(`Kernel::with_failure_ceiling`, `DEFAULT_FAILURE_CEILING` five minutes), never past what the
failure depended on, and never on a clock-free kernel. A refusal the run context decided is never
cached, whatever it states (ledger [#3869](http://localhost:1062/l/default/item/3869)):
`OverBudget`, `Timeout` and `GaveUp` are what a run with a larger budget, a later deadline or more
retries would not answer, and neither the run context nor depth is in the key, so serving one
would let an admission input decide what a later request is answered. The variant decides,
whoever produced it: an origin's 504 is a `Timeout` and is not cached either. A failure served from the cache hands
back `Dependencies::failure_until`, and an issuing invocation that catches it meets `At(that
time)` with the failure's carried set instead of `Always`: the composite is cached until the
earliest of its dependencies' expiries, and recomputes on schedule. Three things do not change.
A failure with no stated expiry is `Always`, as above. A `Denied` is never cached (a grant change
has no thread), nor is a miss, which already hangs a thread. And a failure that read something
volatile is not cached, since the meet with its carried expiry is `Always`. The readouts name
what is held: `urn:kernel:cache` and `urn:kernel:uncached` end with the cached failures, each
with its state, the time it is served until and its error's kind, and its trace event carries
`FAILURE_CACHED_NOTE` beside `FAILED_NOTE`.

    pin: `negative_caching::a_composite_catching_an_expiring_failure_is_cached_until_the_expiry_then_recomputes` (crates/ikigai-core/tests/negative_caching.rs)
    pin: `negative_caching::a_failure_with_no_stated_expiry_is_never_cached` (crates/ikigai-core/tests/negative_caching.rs)
    pin: `negative_caching::a_cut_on_the_failing_resource_drops_the_cached_failure` (crates/ikigai-core/tests/negative_caching.rs)
    pin: `negative_caching::the_ceiling_clamps_a_stated_expiry` (crates/ikigai-core/tests/negative_caching.rs)
    pin: `negative_caching::a_denial_a_miss_a_depth_refusal_or_a_clock_free_kernel_caches_no_failure` (crates/ikigai-core/tests/negative_caching.rs)
    pin: `admission_only::a_run_context_refusal_is_never_cached_even_with_a_stated_expiry` (crates/ikigai-core/tests/admission_only.rs)
    pin: `admission_only::a_later_run_with_a_longer_deadline_is_not_served_an_earlier_runs_timeout` (crates/ikigai-core/tests/admission_only.rs)
    doctest: `Invocation::failure_expires_at`

**A result built on an admission refusal is never cached, at any depth** (a guarantee, pinned
by ledger [#3917](http://localhost:1062/l/default/item/3917)). Two rules above combine into it:
a refusal the run context or the nesting budget decided (`DepthExceeded`, `OverBudget`,
`Timeout`, `GaveUp`) is never cached itself, and an invocation that catches it, as with any
failure but a miss, records `Always` (the `failed <iri>` clause of the uncached note). Every
frame above inherits that volatility through its dependency record. So a computation in which
any request was refused for admission is not kept at all, which is stricter than reused only
at its own depth and run context. A self-requesting endpoint that catches `DepthExceeded` one
level too deep and answers a cacheable count is computed afresh at every depth, and answers
each depth its own count. A composite that catches a sub-request's `OverBudget` or `Timeout`
and returns a cacheable fallback is recomputed on every read, and `urn:kernel:uncached` names
the failed sub-request.

    pin: `admission_refusal::a_counting_endpoint_that_caught_a_depth_refusal_is_never_cached_at_any_depth` (crates/ikigai-core/tests/admission_refusal.rs)
    pin: `admission_refusal::a_composite_that_caught_an_over_budget_sub_request_is_not_cached` (crates/ikigai-core/tests/admission_refusal.rs)
    pin: `admission_refusal::a_composite_that_caught_a_timed_out_sub_request_is_not_cached` (crates/ikigai-core/tests/admission_refusal.rs)
    pin: `depends_on::a_fallback_over_a_declared_absence_is_cut_by_the_publish` (crates/ikigai-core/tests/depends_on.rs)
    pin: `depends_on::every_other_error_stays_uncached_whatever_thread_is_attached` (crates/ikigai-core/tests/depends_on.rs)
    doctest: `Invocation::depends_on`
    pin: `kernel::tests::a_composite_over_an_unresolved_name_hangs_from_that_name` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_composite_over_a_not_found_name_recomputes_when_a_sink_creates_it` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_composite_built_on_a_denial_is_not_cached` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_composite_built_on_any_other_failure_is_not_cached` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_composite_built_on_a_conflict_is_not_cached` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_conflict_is_never_stored_and_a_change_of_state_clears_it` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::fan_out_records_failed_branches_by_the_same_rules` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_fallback_over_a_composites_propagated_not_found_hangs_from_the_atom` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_fallback_over_a_composites_own_not_found_hangs_from_what_it_read` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::an_atoms_own_not_found_is_still_a_dependency_under_its_name` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_failure_carries_the_canonical_name_under_an_alias` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_failure_built_on_a_volatile_read_makes_the_fallback_volatile` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_fan_out_branch_over_a_composites_not_found_hangs_from_the_atom` (crates/ikigai-core/src/kernel.rs)

*Corollary (the least cacheable dependency, again).* R4.5 is the corollary of R4.3 applied to
failures, and it has the same shape of consequence: a composite that swallowed a denial and was
cached `Never` before 0.1.73 is recomputed on every read after it. Measured in §10 — a cache hit
of ~335 ns became a ~880 ns recompute for the smallest such composite — and stated here so the
day a module adopts 0.1.73 is not the day it is discovered.

**Proposition R4.6 (the kernel says why it did not store).** The two corollaries above have no
type signal, so the kernel supplies a trace signal (NetKernel News 2.47). Every `Source`,
`Exists` or `Meta` the kernel computes and does not store carries a reason on its event under
`UNCACHED_NOTE`, and the last 64 such resources are remembered with it, with no tracer installed,
by `urn:kernel:uncached` (capability `urn:cap:kernel:inspect`). The reason is every cause, not
the first, in a fixed order: `declared` (the endpoint's own answer was `Always`); `dependency`,
`denied`, `failed` (the sub-requests that made R4.3's meet `Always` and R4.5's failures, by the
name the endpoint requested, at most eight named and the rest counted); `upstream` (a volatile
piped input); and, when the expiry allowed storing, the store's decline — `no-clock`, `expired`
(an `At` deadline already past on the kernel's clock, which R4.1's ν would never serve, so it is
no longer filed), `cut-in-flight` (R4.2's race check), `policy`. Only the immediate cause is
named; a chain of composites is read one row at a time. A result the kernel stores carries no
note, so a cached read's events are unchanged; the kernel's own operations are never annotated.

    pin: `uncached::a_cached_composite_joined_to_a_volatile_source_names_the_source` (crates/ikigai-core/tests/uncached.rs)
    pin: `uncached::a_read_the_kernel_stores_carries_no_note_and_leaves_the_readout_empty` (crates/ikigai-core/tests/uncached.rs)
    pin: `uncached::an_endpoint_that_declared_none_and_joined_a_volatile_source_is_told_both` (crates/ikigai-core/tests/uncached.rs)
    pin: `uncached::a_refused_or_failed_dependency_is_named_and_a_miss_is_not` (crates/ikigai-core/tests/uncached.rs)
    pin: `uncached::past_eight_names_the_rest_are_counted_not_dropped` (crates/ikigai-core/tests/uncached.rs)
    pin: `uncached::a_volatile_piped_input_is_named_upstream` (crates/ikigai-core/tests/uncached.rs)
    pin: `uncached::a_deadline_with_no_clock_or_already_past_is_named_and_a_future_one_is_stored` (crates/ikigai-core/tests/uncached.rs)
    pin: `uncached::a_cut_while_computing_and_a_policy_refusal_are_named` (crates/ikigai-core/tests/uncached.rs)
    pin: `uncached::the_readout_names_the_chain_is_bounded_and_never_records_a_kernel_operation` (crates/ikigai-core/tests/uncached.rs)
    doctest: `UNCACHED_NOTE`

**Proposition R4.7 (the readout and the probe say what would be served).** A cut is lazy: it
bumps gen(T) and leaves every entry pinned to the old generation resident until a read finds ν
false and evicts it. So what the cache HOLDS and what it would SERVE differ right after every
write. `urn:kernel:cache` marks each row with ν as of the kernel's clock — `live`, `cut` (an
edge's generation moved), or `expired` (a deadline passed, or there is no clock to say it has
not) — and counts the stale rows in its header; it evicts nothing, so reading it cannot change
what it reads (ledger #612). And `urn:kernel:cached target=<iri>` (capability
`urn:cap:kernel:inspect`) answers ν for the key a read BY THE ASKER would use: the asker's
capability fingerprint and the asker's chain, which for an endpoint's sub-request is the chain
its other sub-requests run in. There is no argument naming another capability, so an asker learns
whether its own read would hit and never whether someone else's would. It probes an argument-free
request; a read with arguments is a different entry and is not addressable there.

    pin: `kernel::tests::the_cache_readout_marks_what_an_edit_has_cut` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::an_endpoint_can_ask_whether_its_own_read_is_cached` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::the_probe_is_gated_and_refuses_what_is_never_cached` (crates/ikigai-core/src/kernel.rs)
    pin: `cache::tests::the_rows_say_which_entries_a_cut_has_made_stale_without_evicting_them` (crates/ikigai-core/src/cache.rs)
    doctest: `EntryState`

**Proposition R4.8 (a cut can be heard, and the kernel still issues nothing).** NetKernel's
golden-thread listeners and recalculating golden thread (News 7.5, 7.6): a host registers a
`ListenSpec` (threads by exact name or prefix) with `Kernel::listen`, and every later cut of a
matching thread T appends a `CutEvent` (T, its place in R4.2's total order, and the targets of the
resident entries whose edge on T was pinned at the generation the cut moved) to that listener's
own bounded queue, which the host drains or awaits on a `Waker`. The kernel never spawns, awaits
or issues from inside a cut; the event is queued under the cache lock, so every listener hears
concurrent cuts in sequence order, and the waiting hosts are woken after every lock is released.
Registering requires `urn:cap:kernel:listen`. Root hears every matching cut; any other authority
hears T only when an entry computed under its own capability fingerprint depends on T — a name its
reads were already handed on their representations' threads — and its events name only those
entries, so a listener learns no name it could not read. A full queue does not queue the cut and
counts it in `CutBatch::dropped` (the history is then a prefix, and the host resynchronizes); an
event names at most 64 targets and counts the rest. Nothing is silently truncated. What the host
does with an event is its own: re-issue an invalidated read under the registrant's capability so
the next reader is served from the cache, or push a notice to a page. What it cannot learn: a
result the kernel never stored (its derivation from T is not recorded anywhere), and a cut that
began before `listen` returned.

    pin: `listen::a_sink_is_heard_as_exactly_the_threads_it_cut` (crates/ikigai-core/tests/listen.rs)
    pin: `listen::the_host_recomputes_before_the_first_reader` (crates/ikigai-core/tests/listen.rs)
    pin: `listen::a_listener_learns_only_the_names_its_own_reads_rest_on` (crates/ikigai-core/tests/listen.rs)
    pin: `listen::a_full_queue_counts_what_it_dropped_and_keeps_the_prefix` (crates/ikigai-core/tests/listen.rs)
    pin: `listen::an_event_names_a_bounded_number_of_targets_and_counts_the_rest` (crates/ikigai-core/tests/listen.rs)
    pin: `listen::a_waiting_host_is_woken_by_the_cut` (crates/ikigai-core/tests/listen.rs)
    pin: `listen::the_same_cut_reaches_every_listener_in_one_order` (crates/ikigai-core/tests/listen.rs)
    doctest: `ListenSpec`

**Across processes.** Generations are per-process counters; another instance's 6 is not this
one's 6, so ν does not transfer and no cache import exists — the honest first tranche would
admit only thread-free `Never` entries (`docs/design/cache-ejection.md` §1). Not built.

---

## 5. Resolution terminates by construction; computation does not (yet)

The paper's §10: with a mapper's fallback edge, termination of resolution is undecidable in
general (Prop. 5), a single mapper is universal (corollary), and a hop bound restores both
termination and Thm. 4(a) (Cor. 3). Its Appendix B.7 records that NetKernel has no hop counter
and relies on a nesting budget instead, which makes Reach depend on nesting depth.

**Theorem R5.1 (resolution over a static tree terminates).** Let the root be a finite tree of
core's combinators. `resolve` is structural recursion over it: `EndpointSpace` loops its
bindings once; `Mount` tests the prefix and calls its inner space at most once; `Fallback`
calls each member at most once, in order; `Rewrite` calls its inner space exactly once, with
τ(i) or with i; `Alias` walks its table — refusing a cycle by a visited set and an over-long
chain by a hop budget (default 8) — then calls its inner space exactly once; a `map_endpoint`
overlay calls its inner space exactly once. No combinator calls an enclosing space, so a
resolution makes at most one call per node plus a bounded table walk, and Prop. 5's
construction — which needs the fallback edge out of an owned corridor — cannot be built.

*Hypotheses:* (i) every `Space` in the tree is one of core's combinators, or a foreign
implementation that calls only spaces it encloses (review); (ii) the tree is acyclic as a
graph of `Arc`s, which holds for a tree built by value and can be defeated only with interior
mutability (review). The paper's "dynamic chains need a separate argument" (Q3) is exactly
where these hypotheses stop.

    pin: `alias::tests::a_cycle_is_refused_not_truncated` (crates/ikigai-core/src/alias.rs)
    pin: `alias::tests::an_over_long_chain_is_refused` (crates/ikigai-core/src/alias.rs)
    pin: `alias::a_cycle_is_refused_rather_than_recursed_or_truncated` (crates/ikigai-core/tests/alias.rs)
    pin: `alias::a_cycle_under_a_nested_alias_is_refused_never_half_applied` (crates/ikigai-core/tests/alias.rs)
    pin: `alias::a_miss_after_a_rewrite_is_reported_as_a_rewrite` (crates/ikigai-core/tests/alias.rs)

A refusal (cycle, over-long chain, a substitution that is not an IRI) is not a miss and not a
truncation: a `Space` cannot return an error, so a hand-composed `Alias` resolves to an
endpoint that fails on invoke with the trail, and the kernel — which holds the table — refuses
before dispatch. Decision 5 of `alias.rs`: never a half-applied name.

**Proposition R5.2 (the regular fragment, by enumeration).** Thm. 4(a) constructs Reach(Γ)
from the arrangement when doors are regular, rewritings rational, and paths bounded. ikigai
computes Reach by enumeration: `entries()` lists every binding's pattern — a singleton for
`Exact`, a level-1 template for `UriTemplate`, both regular — and composes through `Mount` and
`Fallback` by concatenation. The one construct that cannot enumerate is the closure `Rewrite`:
an arbitrary `Fn(&Iri) -> Option<Iri>` is the paper's "arbitrary rewriting → Rice's theorem",
and its `entries()` is `None` for that reason; the kernel reports that it cannot say rather
than reporting an empty catalog. `Alias` is the paper's template mapper — exact and prefix
rules, whose preimages are regular — and *is* enumerable, listing the backing names once.

    pin: `space::tests::rewrite_is_not_enumerable` (crates/ikigai-core/src/space.rs)
    pin: `kernel::tests::a_non_enumerable_root_still_reports_that_it_cannot_say` (crates/ikigai-core/src/kernel.rs)
    pin: `alias::tests::the_overlay_is_transparent_to_enumeration` (crates/ikigai-core/src/alias.rs)
    pin: `grammar::tests::pattern_reflects_the_grammar` (crates/ikigai-core/src/grammar.rs)

**Proposition R5.3 (the nesting budget bounds computation within one kernel).** The paper
separates the resolution hop counter (which ikigai does not need, by R5.1) from the nesting
budget on sub-requests, and ikigai has the second: the `Invocation` carries a private depth — 0
for a request the host issued, one more for each sub-request between it and this one, inherited
across a `fan_out` spawn and a `scope_sync` bridge — and the kernel refuses a request whose depth
would exceed `max_depth` (`Kernel::with_max_depth`, default 64) before it resolves anything,
with `Error::DepthExceeded { depth, target }`, permanent, and an event under `DEPTH_NOTE` whose
parent is the invocation that asked for one level too many. So an endpoint that sources its own
IRI, or a transclusion cycle, terminates at the bound with the trace saying where, and a
legitimate chain shorter than the bound is unaffected. B.7's caching obligation — a refusal at
the bound must not be served to a shallower request — holds twice over: the refusal never
reaches the store (the kernel's own refusals never do; only a failure an endpoint answered with a
stated expiry is cached, R4.5), and a composite that swallows it and returns a cacheable
fallback is forced uncacheable by R4.5.

**And a result that fits is reused only where it still fits** (ledger #3792). The converse
obligation: a result computed and cached near the top must not be served to the same request
issued deep enough that a fresh evaluation would be refused. Each evaluation records δ, the
greatest depth any part of its computation reached minus its own start depth; a sub-request
that was a hit at depth d for an entry with δ = j reaches d + j. δ is stored with the entry
(and with a cached failure, and kept on an entry refreshed by revalidation), and a lookup at
depth n uses it only if n + δ ≤ `max_depth`; otherwise it is a miss, neither served nor
evicted, and the request evaluates afresh, refused if it must be. One integer per entry, one
atomic per invocation; no allocation. Out of scope, with the reason: the kernel has no request
coalescing; the floor memo keys contracts, not results; a host bridge on a plain-`issue` seam
restarts the count at 0, and a sub-request through an issuer that does not report how deep it
went is charged its own depth only, which is the same stop R5.3 already states.

**Unless clean reuse is on** (`Kernel::with_clean_reuse`, off by default; ledger #4581). Each
evaluation also records whether it is CLEAN: no `DepthExceeded` occurred anywhere in it, a hit
contributing its entry's bit, a miss clean, and an evaluation that caught a refusal not clean.
With the switch on, a clean entry is served at any depth n ≤ `max_depth` and one that is not
clean only at the depth it was computed at; the budget check still runs before the cache is
consulted, so no stack goes deeper than the budget. So a warm cache can answer a request a cold
evaluation at the same budget refuses. That is a weakening of "a hit answers what a fresh
evaluation would", stated here, and why the switch is off by default. Two facts bound it:

- **Every stored entry is clean today.** An evaluation that catches a refusal is forced
  uncacheable by R4.5 (the refusal carries no stated expiry), and so is everything above it, so
  no unclean answer reaches the store. The clean bit guards the rule against a later change to
  R4.5; with R4.5 as it is, "on" means "a stored entry is served at any depth within the
  budget".
- **An evaluation that catches a refusal can depend on what is cached.** A catcher that reads a
  name a cold evaluation cannot finish answers its fallback cold, and the name's value once the
  name is cached clean. Nothing stale is served (the catcher is never stored), but depth then
  decides what such an answer is, not only whether it is produced.

    pin: `clean_reuse::a_clean_entry_is_served_where_its_depth_does_not_fit_only_with_the_switch_on` (crates/ikigai-core/tests/clean_reuse.rs)
    pin: `clean_reuse::a_request_past_the_budget_is_refused_even_when_a_clean_entry_exists` (crates/ikigai-core/tests/clean_reuse.rs)
    pin: `clean_reuse::a_composite_that_catches_a_depth_refusal_is_never_stored` (crates/ikigai-core/tests/clean_reuse.rs)
    pin: `clean_reuse::with_the_switch_on_an_answer_that_catches_a_refusal_depends_on_what_is_cached` (crates/ikigai-core/tests/clean_reuse.rs)
    pin: `thread_sets::under_a_small_budget_every_answer_and_every_cut_matches_the_oracle` (crates/ikigai-core/tests/thread_sets.rs)
    doctest: `Kernel::with_clean_reuse`

    pin: `kernel::tests::a_self_issuing_endpoint_is_refused_at_the_bound_and_the_trace_says_where` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_transclusion_cycle_is_refused_at_the_bound` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_chain_shorter_than_the_bound_is_unaffected_and_the_default_is_sixty_four` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::fan_out_branches_inherit_the_depth` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_depth_refusal_swallowed_into_a_fallback_is_not_cached` (crates/ikigai-core/src/kernel.rs)
    pin: `error::tests::transient_is_only_timeout_and_unavailable` (crates/ikigai-core/src/error.rs)
    pin: `depth_reuse::a_deep_reuse_that_does_not_fit_is_not_served` (crates/ikigai-core/tests/depth_reuse.rs)
    pin: `depth_reuse::an_entry_that_exactly_fits_is_reused` (crates/ikigai-core/tests/depth_reuse.rs)
    pin: `depth_reuse::depth_consumed_propagates_through_a_hit_inside_a_computation` (crates/ikigai-core/tests/depth_reuse.rs)
    pin: `depth_reuse::a_depth_refusal_is_still_never_cached` (crates/ikigai-core/tests/depth_reuse.rs)
    pin: `depth_reuse::cached_and_fresh_answers_always_agree` (crates/ikigai-core/tests/depth_reuse.rs)
    doctest: `Kernel::with_max_depth`

**Within one kernel.** The depth travels on the `Invocation` and through
`Issuer::issue_at_depth`; an issuer that implements only the plain `issue` seam (a module host
bridge) restarts the count on its side, and the wire has no field for it (`ikigai-wire`'s
`Call`), so a cycle between two peers that mount each other — the shape of ledger
[#408](http://localhost:1062/l/default/item/408) — stays unbounded by this budget. Carrying it
costs a wire-protocol version bump, which is a separate decision
([#513](http://localhost:1062/l/default/item/513)'s remainder).

    UNPINNED — the depth does not cross the wire: a test in ikigai-cli would mount two kernels on each other, source a cycle, and observe that no `DepthExceeded` arrives

---

## 6. Verbs are first-class, deliberately

The paper folds verbs into identifiers: a request with verb v for i is a request for v:i over an
extended alphabet, "every result about resolution holds with verbs folded into identifiers",
and state-changing requests enter the model only as the changes of §7. ikigai keeps `Verb`
first-class — `Source`, `Sink`, `Exists`, `Delete`, `Meta` — and this is a deviation with an
argument, not an oversight.

**R6.1 (the identity space is I × V).** The verb is hashed into `RequestId`, so `source:x` and
`sink:x` are distinct identities exactly as the paper's encoding would make them. Nothing about
resolution changes: a door's family may differ per verb (a per-verb `ActionSpec`, the paper's
"door that serves an identifier only for some verbs"), and each verb's declaration is enforced
independently.

    pin: `request::tests::distinct_inputs_have_distinct_identity` (crates/ikigai-core/src/request.rs)
    pin: `kernel::tests::per_verb_action_specs_enforce_independently` (crates/ikigai-core/src/kernel.rs)
    pin: `describe::tests::action_specs_normalize_both_authoring_forms` (crates/ikigai-core/src/describe.rs)

**R6.2 (why the kernel must see the verb: who cuts what).** §5.3 says a dependency on an
external condition is represented by a resource "invalidated explicitly when that condition
changes", and B.6 records that NetKernel's golden thread is cut by the endpoint that knows.
ikigai answers the question the paper leaves to the endpoint — *who cuts what* — in the kernel:
after a mutating verb it dispatched (successful, or failed after it ran) the kernel cuts the
thread named after the canonical target (R4.4). Under the verb-as-prefix encoding `sink:x` and `source:x` are unrelated identifiers, and
the kernel could connect them only by a naming convention it would have to parse out of the
identifier — which is the verb, spelled differently. Keeping the verb visible is what lets the
kernel own the internal half of invalidation, so an endpoint never has to remember to cut its
own thread on a write. It is also what gives `Verb::is_cacheable` and `is_mutating` a single
definition the cache and the cut both read. The cost is that the paper's "verb-free model" is
recovered only up to R6.1's encoding; the theorems still apply, per verb.

    pin: `kernel::tests::a_sink_invalidates_the_cached_source_of_its_target` (crates/ikigai-core/src/kernel.rs)
    pin: `alias::a_sink_through_one_name_invalidates_a_source_through_the_other` (crates/ikigai-core/tests/alias.rs)
    pin: `verb::tests::cacheability_matches_idempotency` (crates/ikigai-core/src/verb.rs)

**Smaller differences.** There is no `new`; a `Sink` to a resolvable name makes it reifiable.
`Exists` is answered by the endpoint that resolution finds, as the paper says — resolvability
is necessary, the endpoint's own approximation decides. `Meta` never invokes the endpoint: the
kernel renders its description, so Prop. 4's "metadata requests are outside the proposition"
is how `Confine` behaves without a special case (§1.3).

---

## 7. Scope and §9.4

§9.4: a cached representation may be shared across a trapdoor boundary only if the corridors
actually used in resolving it are the same on both sides; an implementation must ensure the
scope recorded with an entry distinguishes a result computed in confinement from one computed
outside. `docs/design/resolution-scope.md` is the full account; this section states what is
pinned and where the realization is coarser than the paper's rule.

**R7.1 (the chain is a property of the request, and holds below it).** A request resolves in
⟨injected corridors innermost first, root unless severed⟩. The kernel stamps the invocation
with the chain its request resolved in, and every sub-request — through `issue`, `source`,
`issue_attenuated`, `fan_out` across a spawn — resolves in the same chain. An injected corridor
shadows a root door for the request and for everything below it; a severed chain leaves a
root-bound name `Unresolved` for everything below it. Since [#563](http://localhost:1062/l/default/item/563) what the invocation is stamped
with is the **resolved** scope — the chain with its level stack replaced by the levels the
endpoint was found in (R7.11) — which for an endpoint found in no level is the chain its request
resolved in, unchanged: the host's corridors and a confinement hold below it exactly as before.

    pin: `scope::an_injected_corridor_shadows_a_root_door_for_the_request_and_for_its_sub_requests` (crates/ikigai-core/tests/scope.rs)
    pin: `scope::a_confined_sub_request_for_a_root_bound_iri_is_unresolved_and_the_root_endpoint_is_never_entered` (crates/ikigai-core/tests/scope.rs)
    pin: `scope::fan_out_from_a_confined_endpoint_stays_confined` (crates/ikigai-core/tests/scope.rs)
    doctest: `Kernel::issue_in`
    doctest: `Invocation::confine`

**R7.2 (the fingerprint: names, order, severed-ness, level stack; whole chain).**
`Scope::fingerprint` is BLAKE3 over whether the root is present and each corridor's identity in
chain order — a name the injector supplied, or a process-unique number for an anonymous
corridor — and, **only when there is one**, the level stack by name, with the split between
the host's corridors and the confined ones (which decides whether a corridor is consulted
before the levels or after them). Mandatory, not an optimization: a sub-request issued from
level L can resolve a short name differently from the same name issued from level M, and the
key must tell them apart. A chain without levels hashes exactly the bytes it hashed before, so
every key built before levels existed is still the key. A level is named, and its name is the
same claim a corridor's is (same name ⇒ same doors). Same name ⇒ one
entry across rebuilt corridors; a different name, a different order, or severing ⇒ a different
entry; an anonymous corridor shares only with its own clones. The empty chain fingerprints to
0, so every key built before scopes existed is the empty chain's key, byte for byte. The
fingerprint covers the **whole chain, not the corridors consulted**: sound and over-partitioned.
The paper's §5.1 remedy, keying on the corridors consulted, needs the resolver to report which
corridor answered; since 0.1.78 it does (`Resolved::answered_by` — the innermost named space
on the path, or the named corridor the hit came from — disclosed as `ANSWERED_NOTE`), and the
keying on it is **not built**: the datum exists, the cache still hashes the whole chain. The
same holds with levels: the whole RESOLUTION scope, level stack included, is keyed; keying on
the FOUND part of it — NetKernel's up-to-eight keys per entry,
[#548](http://localhost:1062/l/default/item/548) — is phase 2 of #563, after measuring the
fragmentation.

    pin: `levels::two_levels_binding_the_same_short_name_keep_separate_cache_entries` (crates/ikigai-core/tests/levels.rs)
    pin: `levels::the_level_path_is_in_the_fingerprint_by_name_and_only_when_there_is_one` (crates/ikigai-core/tests/levels.rs)
    pin: `scope::two_requests_with_the_same_named_scope_share_one_cache_entry_and_different_names_do_not` (crates/ikigai-core/tests/scope.rs)
    pin: `scope::the_empty_scope_is_the_status_quo` (crates/ikigai-core/tests/scope.rs)
    doctest: `Scope`
    pin: `topology::a_named_corridor_answers_for_an_anonymous_space_and_every_traced_event_says_who` (crates/ikigai-core/tests/topology.rs)
    UNPINNED — consulted-corridors keying: a test would inject two corridors, source a name only the outer binds, and assert one entry is shared with a chain lacking the inner corridor; today it is not, though `answered_by` now says which corridor it would key on

**R7.3 (`urn:kernel:*` is ahead of the chain — and core's is one of the sealed prefixes).** The
kernel intercepts its own namespace before the chain and before the root: an injected corridor
cannot shadow a kernel operation, a severed chain still reaches one (capability-gated as ever),
and `Alias` refuses to alias one away. The answer therefore does not depend on the chain and is
keyed with scope 0. Consequence, stated: a confined endpoint can read `urn:kernel:catalog` and
see names it cannot resolve — names, not content, the same leak the names in a dependency set
already carry. Since [#563](http://localhost:1062/l/default/item/563) `urn:kernel:` is the first of the kernel's **sealed prefixes** — core's — and
the host and levels may add their own, each with exactly one owner (R7.12).

**One operation answers FOR the chain rather than ahead of it.** `urn:kernel:topology`'s
subject is the chain: it renders ⟨corridors innermost first, root unless severed⟩ as an
`ik:Chain` whose `ik:layers` are those spaces in that order, and it is keyed by the chain's
fingerprint as any scoped resolution is (`urn:kernel:cache` names the chain on its row). It is
the resource face of "what can I see from here" ([#516](http://localhost:1062/l/default/item/516)
said the manifold had one and the arrangement did not), and the reachability check of §1.1 is
a query over it — **for a fragment of the arrangement, and it says so**
([#552](http://localhost:1062/l/default/item/552)). Two questions, both over the graph; the check is the pair, and *safe* is
the first `false` AND the second `false`.

**The first: is a door of the family reachable from the entry with no limiter over it ahead
of it on the path?** A limiter counts when its family is a prefix of the door's pattern. An
`ik:Alias` is EXPANDED, because its table is visible: a rule whose canonical is prefix-related
to the family maps into it; the family's names as that rule admits them are
`logical ++ family[|canonical|..]` (`urn:other` for an exact rule into the family;
`urn:a:personal:` for `urn:a:` → `urn:`); if no wall ahead of the alias is a prefix of those,
the canonical is followed inside the alias's space, with the walls the admitted name passed
left behind. That is the paper's §12.5 — one added rule opens a path that never passes the
gatekeeper — and the kernel is RIGHT to resolve it: Def. 7's limiter admits identifiers, the
wall stands over the NAME, and the name that reached it was the logical one (the limiter
branch fires on a hit on ⊥ itself, and this hit is on the door). 0.1.78's check called that
arrangement guarded; it is pinned now as the leak it is. A rule whose every canonical is
outside the family maps nothing into it, and the names the table passes through unchanged
meet the wall: that alias is the one mapper behind a wall the check calls safe, because it
sees the whole table.

**The second: does a reachable path hold something the first question does not evaluate?**
`true` means the first answer is not to be trusted. Four things: an `ik:OpaqueSpace`
anywhere (it may hold a door of the family, or be a mapper into it); an `ik:Rewrite` behind a
wall that touches the family (τ is a closure — behind the wall it may do what the alias above
does, and the graph cannot show it; above every such wall it can only choose among the doors
its space has, and is walked through); a template door whose `{` falls inside the family; a
template family on a limiter whose head touches the family. **Templates are placed by their
literal head — the text before the first `{` — never evaluated.** A head inside the family is
a door of it (every expansion is: `urn:personal:doc/{id}`, which the first question's
`STRSTARTS` already counts); a head that diverges from the family is not (no expansion can be:
`urn:file:{path}`); a head the family *extends* (`urn:{ns}:inbox` against `urn:personal:`)
may or may not, and is what the check does not answer. A template family on a limiter can
never be shown to cover the family, so the first question ignores it and the second reports it
when its head touches the family. Evaluating templates is a different arc (`select::probe`
does it for the manifold).

**The fragment, stated.** Answered: `Chain`, `Fallback`, `Mount`, `Limit` with a plain
family, `EndpointSpace` with exact patterns or templates whose head is inside or outside the
family, `Alias` expanded, `Rewrite` above every wall that touches the family. Not answered,
and the second question says so: `Rewrite` behind such a wall, `OpaqueSpace`, a template
astride the family, a template family on a limiter whose head touches it. `Confine` is walked
through as `Confine::topology()` renders it; in a chain a confinement appears only as a door's
`ik:confinedTo`, which the walk does not follow — the confined corridor is where that endpoint's
sub-requests go, not a door an outside name enters. One place the fragment can under-report:
`ik:family` is read as a prefix (`Limit::new`), and `Limit::matching(Exact(i))` renders the same
literal `i`, so a door that *extends* `i` is read as walled when that limiter would not stop it.
The kind marker that closes it is emitted since 0.1.83 (`ik:matchKind` on the `ik:Limit`:
`prefix`, `exact`, `template` or `custom`); neither the walk nor the SPARQL below reads it yet,
so the under-report stands in both until one does.

**Levels push, and the walk follows the pushes** (§1.1). An `ik:Level` is transparent from
outside; a level with a door an outside request can reach is entered, and its space and its
enclosing levels' spaces are walked again from the level, with no gate and only the host
corridors' walls — the resolved scope its endpoints run in. A door of a SEALED family counts
only where its owner is: never inside a level for a family the host seals (the walk is told the
host's seals, as a doctor reads `Kernel::sealed()`; they are kernel configuration, not
structure), only inside the sealing level for one a level seals (`ik:seals` is in the graph).
Doors met through a non-owner frame on the way to a nested owner are counted — an
over-approximation, in the direction a gatekeeper check can afford.

**Where the SPARQL form is coarser than the walk the test runs** — four places, the first two
in the direction of a false alarm, the third not: (1) a mount's prefix is not checked against
the door, nor against an alias's admitted names; the walk checks both. (2) The query's wall is
per LIST — a limiter in an earlier cell of the same `ik:layers` list as the branch that leads to
the door — while the kernel's is per ORDER: `Fallback` returns the first hit and a hit on ⊥ is
a hit, so a limiter met earlier in pre-order on an admitting path ends resolution for a door in
an outer list too (`Fallback([Fallback([Limit(p), x]), personal])` is limited). The query calls
that door reachable; the walk follows pre-order, narrows a wall to the mount it sits under,
keeps a wall met inside a mapper to the mapper's own subtree (the closure or the table may
rename the family away before it), and does not. (3) A named space stated twice — beside a wall
and behind it — has one IRI, and a property path has no path identity: `NOT EXISTS` finds the
guarded occurrence and the query answers `false` for a door the kernel serves; the walk
answers per path. Fixable without a store extension only as two steps — CONSTRUCT the
family-relative unguarded-edge relation, then ASK over its closure — because the guard is a
property of an EDGE (a cell's position after a limiter) and a property path closes over a
predicate, not a filtered pattern; one ASK cannot keep it. (4) It follows no pushes: its
property paths walk INTO a level from outside, never from a level back out through its
unguarded space. So the second question reports any `ik:Level` on a reachable path, and
"safe" is not available to the query for a tree with levels in it — the walk answers there.

Both queries were run over the rendered Turtle of every arrangement the tests below pin, in
an in-memory oxigraph store (the engine behind `urn:sparql:*`), and answer as each test
states. One SPARQL trap, recorded because it cost a round: the family is bound INSIDE each
`UNION` branch — a `BIND` ahead of a `UNION` is not in scope for the branches' filters, and an
unbound variable in a `FILTER` is an error, which an `ASK` reads as `false`.

```sparql
PREFIX ik:  <https://ikigai-rs.dev/ns#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
# 1. Is a door of the family reachable from the entry without passing a limiter over it?
ASK {
  {
    # A plain door of the family, with no plain limiter over it AHEAD of it on the path.
    BIND("urn:personal:" AS ?family)
    <urn:ikigai:chain:root> (ik:layers/rdf:rest*/rdf:first | ik:space)* ?leaf .
    ?leaf a ik:EndpointSpace ; ik:pattern ?door .
    FILTER(STRSTARTS(?door, ?family))
    FILTER NOT EXISTS {
      <urn:ikigai:chain:root> (ik:layers/rdf:rest*/rdf:first | ik:space)* ?owner .
      ?owner ik:layers ?head . ?head rdf:rest* ?cell . ?cell rdf:first ?limiter .
      ?limiter a ik:Limit ; ik:family ?limited .
      FILTER(!CONTAINS(?limited, "{") && STRSTARTS(?door, ?limited))
      ?cell rdf:rest+ ?later . ?later rdf:first ?branch .
      ?branch (ik:layers/rdf:rest*/rdf:first | ik:space)* ?leaf .
    }
  } UNION {
    # An alias rule INTO the family: the family's names as the table admits them pass
    # every wall ahead of the alias, and the canonical is followed inside it.
    BIND("urn:personal:" AS ?family)
    <urn:ikigai:chain:root> (ik:layers/rdf:rest*/rdf:first | ik:space)* ?alias .
    ?alias a ik:Alias ; ik:rewrites ?rule ; ik:space ?inner .
    ?rule ik:logical ?logical ; ik:canonical ?canonical .
    FILTER(STRSTARTS(?canonical, ?family) || STRSTARTS(?family, ?canonical))
    BIND(IF(STRSTARTS(?canonical, ?family), ?canonical, ?family) AS ?sub)
    BIND(CONCAT(?logical, SUBSTR(?family, STRLEN(?canonical) + 1)) AS ?admitted)
    ?inner (ik:layers/rdf:rest*/rdf:first | ik:space)* ?leaf .
    ?leaf a ik:EndpointSpace ; ik:pattern ?door .
    FILTER(STRSTARTS(?door, ?sub))
    FILTER NOT EXISTS {   # a wall ahead of the alias over the admitted names
      <urn:ikigai:chain:root> (ik:layers/rdf:rest*/rdf:first | ik:space)* ?owner .
      ?owner ik:layers ?head . ?head rdf:rest* ?cell . ?cell rdf:first ?limiter .
      ?limiter a ik:Limit ; ik:family ?limited .
      FILTER(!CONTAINS(?limited, "{") && STRSTARTS(?admitted, ?limited))
      ?cell rdf:rest+ ?later . ?later rdf:first ?branch .
      ?branch (ik:layers/rdf:rest*/rdf:first | ik:space)* ?alias .
    }
    FILTER NOT EXISTS {   # a wall inside the alias, ahead of the door, over the canonical
      ?inner (ik:layers/rdf:rest*/rdf:first | ik:space)* ?owner .
      ?owner ik:layers ?head . ?head rdf:rest* ?cell . ?cell rdf:first ?limiter .
      ?limiter a ik:Limit ; ik:family ?limited .
      FILTER(!CONTAINS(?limited, "{") && STRSTARTS(?door, ?limited))
      ?cell rdf:rest+ ?later . ?later rdf:first ?branch .
      ?branch (ik:layers/rdf:rest*/rdf:first | ik:space)* ?leaf .
    }
  }
}
```

```sparql
PREFIX ik:  <https://ikigai-rs.dev/ns#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
# 2. Does a reachable path hold something the first query does not evaluate?
#    `true` means the first answer is not to be trusted. (The family is bound in each
#    branch: a BIND ahead of a UNION is not in scope for the branches' filters.)
ASK {
  <urn:ikigai:chain:root> (ik:layers/rdf:rest*/rdf:first | ik:space)* ?node .
  {
    # An opaque space: it may hold a door of the family, or be a mapper into it.
    ?node a ik:OpaqueSpace .
  } UNION {
    # A closure rewrite behind a wall that touches the family: τ may map an admitted
    # name into it. Above every such wall it can only choose among visible doors.
    BIND("urn:personal:" AS ?family)
    ?node a ik:Rewrite .
    <urn:ikigai:chain:root> (ik:layers/rdf:rest*/rdf:first | ik:space)* ?owner .
    ?owner ik:layers ?head . ?head rdf:rest* ?cell . ?cell rdf:first ?limiter .
    ?limiter a ik:Limit ; ik:family ?limited .
    FILTER(!CONTAINS(?limited, "{") && (STRSTARTS(?family, ?limited) || STRSTARTS(?limited, ?family)))
    ?cell rdf:rest+ ?later . ?later rdf:first ?branch .
    ?branch (ik:layers/rdf:rest*/rdf:first | ik:space)* ?node .
  } UNION {
    # A template door whose `{` falls inside the family: `urn:{ns}:inbox` may or may
    # not expand into it. (A head inside the family is a door of it and the first
    # query counts it; a head that diverges from the family is not, and is ignored.)
    BIND("urn:personal:" AS ?family)
    ?node a ik:EndpointSpace ; ik:pattern ?door .
    FILTER(CONTAINS(?door, "{") && !STRSTARTS(?door, ?family) && STRSTARTS(?family, STRBEFORE(?door, "{")))
  } UNION {
    # A level: an endpoint found inside it resolves from its own level, without the
    # guard it was entered through, so reachability follows a push this query does
    # not take. The walk takes it; the query says it stopped.
    ?node a ik:Level .
  } UNION {
    # A template family on a limiter whose head touches the family: it may wall part
    # of it, and the first query ignored it.
    BIND("urn:personal:" AS ?family)
    ?node a ik:Limit ; ik:family ?limited .
    FILTER(CONTAINS(?limited, "{") && (STRSTARTS(?family, STRBEFORE(?limited, "{")) || STRSTARTS(STRBEFORE(?limited, "{"), ?family)))
  }
}
```

`false`/`false` for `Fallback([Limit("urn:personal:"), root])` — safe; `true`/`false` for
`root` alone, and for the alias into the family behind the wall; `false`/`true` for an
opaque space or a closure rewrite behind it, and for any arrangement with a level on a
reachable path — the module behind the wall (which the walk calls reachable, and the kernel
serves) and a module with no door of the family (which the walk calls unreachable) alike: the
query stops where the push begins, and says so; for a non-empty chain the entry is
`urn:ikigai:chain:{fingerprint}`, and a limiter injected as a corridor is a cell of the
chain's own list, so the same queries find it.

    pin: `scope::an_injected_corridor_cannot_shadow_urn_kernel_and_a_severed_chain_still_reaches_it` (crates/ikigai-core/tests/scope.rs)
    pin: `alias::the_kernel_namespace_cannot_be_aliased_away` (crates/ikigai-core/tests/alias.rs)
    pin: `alias::tests::the_kernel_namespace_is_not_aliasable` (crates/ikigai-core/src/alias.rs)
    pin: `topology::the_topology_renders_the_chain_and_every_core_combinator_as_iris_with_ordered_layers` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::the_papers_12_5_check_is_a_walk_over_the_topology_no_with_the_limiter_and_yes_without` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::an_alias_into_the_family_behind_the_wall_resolves_because_the_wall_is_over_the_name_not_the_door` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::the_check_reports_an_alias_into_the_family_behind_the_wall_by_its_logical_name` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::a_rewrite_behind_the_wall_is_not_answered` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::an_alias_behind_the_wall_whose_every_canonical_is_outside_the_family_is_unreachable` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::an_opaque_space_behind_the_wall_is_not_answered_and_the_second_question_says_so` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::a_template_door_is_placed_by_its_literal_head_and_answered_only_when_that_is_sound` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::a_template_family_on_a_limiter_may_wall_the_family_and_is_not_answered` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::a_named_space_shared_behind_the_wall_and_beside_it_is_answered_per_path` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::a_limiter_walls_only_what_the_mount_above_it_admits` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::a_door_behind_a_modules_guard_is_reachable_through_the_modules_own_endpoint` (crates/ikigai-core/tests/topology.rs)
    pin: `topology::a_modules_own_frame_reaches_its_sealed_name_behind_a_wall_over_it` (crates/ikigai-core/tests/topology.rs)

**R7.4 (kernel dispatch checks the answering corridor's floor).** For requests dispatched
through the kernel, a corridor shadowing an open root door with a gated one is gated on its own
declaration, and its cached entry is fenced from a caller the declaration refuses. Since
[#3866](http://localhost:1062/l/default/item/3866) an endpoint reaches a corridor only by
dispatching through the kernel: `Invocation::scope` and `Scope::spaces` are crate-private (R7.14),
so no endpoint holds a chain's live corridor spaces to resolve in and invoke past the floor. The
[scope-hypothesis audit, B3](../formal/scope-hypothesis-audit.md#b3-closed-scopespaces-no-longer-hands-an-endpoint-live-corridors)
is closed. An endpoint that holds a space value by capture, or a `Kernel`, is the audit's C3 and
B4, and R7.5's trust condition, not this rule.

    pin: `scope::the_capability_floor_is_evaluated_on_the_corridor_endpoint_that_answered` (crates/ikigai-core/tests/scope.rs)
    pin: `scope_hypothesis::an_endpoint_reaches_a_corridors_door_only_through_its_floor` (crates/ikigai-core/tests/scope_hypothesis.rs)
    doctest: `Scope::spaces`

**R7.5 (injection is authority; severing is not).** Whoever pushes a corridor innermost can
stand in for any door for every sub-request of that resolution, so injection with the root
present requires a kernel or an issuer accepting an explicit chain. This is a trust condition
on who holds those handles, not a type-enforced separation between host and endpoint code. An
endpoint holding only its `Invocation`, without a separate kernel or issuer handle, can change
its sub-request chain only through `Invocation::confine`, whose placement (§1.3) makes it strictly
narrowing in reach, including doors of a space value the endpoint already holds.
`Invocation::with_scope` is crate-private for the reason `issue_under` is (R2.2), and pinned the
same way — a `compile_fail` doctest on it, refused with E0624 from outside the crate. Nested
confinement adds doors in the root's old position and shadows nothing. A `Level` changes none of
this: the level stack is the kernel's to set (`Scope::descend`, crate-private, from the path
resolution found), an endpoint cannot push a level onto its invocation's chain, and confinement
leaves the stack behind with the root (§1.3).

An endpoint holding a `Kernel` can instead choose any chain with `issue_in`, or drop the caller's
chain with `issue`. Its door can therefore report `ik:confinedTo` while its body reads the root.
The [scope-hypothesis audit, B4](../formal/scope-hypothesis-audit.md#b4-an-endpoint-holding-a-kernel-chooses-any-chain-and-its-door-can-report-the-opposite)
pins this behavior and records host bridges that use it. Treating a declared confinement as a
bound on sub-request reach requires that the endpoint hold no separate kernel or issuer that
can issue outside that confinement; core does not check that condition. The audit's
[certificate conditions](../formal/scope-hypothesis-audit.md#the-answer) also account for held
space values and opaque graph edges.

Two consequences of that placement are stated where the decision is
(`docs/design/resolution-scope.md`, decision 3), and cited here rather than copied:
- because S sits behind the host's corridors, **a host-injected corridor can shadow S's own
  doors inside a confinement** — the price of the §1.3 deviation from Def. 10, stated there;
- because `Confine` is bound at one door and is not transparent, **the paper's §12.3 leak (a
  door of S reachable from outside through a transparent trapdoor) cannot arise** — it is the
  trapdoor already wrapped in §9.3's mapper that exposes one identifier.

    pin: `scope::an_endpoint_can_only_narrow_its_chain` (crates/ikigai-core/tests/scope.rs)
    pin: `scope_hypothesis::finding_an_endpoint_holding_the_kernel_leaves_the_confinement_its_door_reports` (crates/ikigai-core/tests/scope_hypothesis.rs)
    pin: `scope::a_host_corridor_shadows_the_confined_spaces_own_door` (crates/ikigai-core/tests/scope.rs)
    doctest: `Invocation::with_scope`
    doctest: `Invocation::confine`
    doctest: `Kernel::issue_in`

**R7.6 (the chain is legible).** Every traced event of a non-empty-chain resolution carries the
chain, innermost first, ending in `root` or `severed`; a miss inside a non-empty chain is
traced with the name that had no binding there, since the error is indistinguishable from
"unbound" by design. Empty-chain events are byte-identical to before scopes existed.

    pin: `scope::the_chain_is_disclosed_on_every_traced_event_and_a_confined_miss_is_traced` (crates/ikigai-core/tests/scope.rs)

**R7.7 (the wire drops the chain — the paper's named exception).** A mounted remote cannot
carry a chain: the wire has no field for it. A `Confine`d endpoint that reaches a mount inside
S escapes the confinement at the wire, and the remote resolves in its own root — in Prop. 4's
terms a mount is a *named exception endpoint* whose external access is part of the boundary,
so confining to a corridor that contains a mount confines to whatever the mount reaches. That
is the host's decision when it builds S. The half core can close, it closes: the default
`Issuer::issue_in_scope` **refuses** a non-empty chain instead of dropping it, so an issuer
written before scopes existed fails loudly rather than resolving in the plain root on the
branch that looks like success.

    pin: `scope::an_issuer_that_cannot_carry_the_chain_refuses_a_non_empty_scope_rather_than_escaping_it` (crates/ikigai-core/tests/scope.rs)
    UNPINNED — the escape at the wire is in ikigai-cli's `MountedRemote`; a test there would confine an endpoint to a corridor holding a mount and record that the remote resolved in its own root

**R7.8 (selection is over the chain).** `Kernel::select_transreptor_in` / `select_action_in` /
`select_actions_in` enumerate the kernel's own operations, then each injected corridor innermost
first, then the root unless severed — the walk `resolve_in` takes (`Scope::consulted`), presented
to the `entries → Meta → describe` walks as one space with a shadowed pattern listed once as the
innermost binds it. `Invocation::select_*` pass the invocation's chain, so a confined endpoint's
manifold never names a root-only action or transreptor, a corridor that shadows a transreptor's
IRI is the one the plan names, and the `Meta` arm plans and runs `transrept_meta` inside the
chain (falling back to canonical Turtle where the chain has no plan, instead of failing on a
branch the root made look selectable). The empty chain's results are equal to the unscoped
forms', and the defaulted `Issuer::select_*_in` offer nothing in a chain they cannot select in.

    pin: `temporal_corridor::a_confined_endpoints_manifold_never_lists_a_root_only_action_or_transreptor` (crates/ikigai-core/tests/temporal_corridor.rs)
    pin: `temporal_corridor::a_corridor_that_shadows_a_transreptor_is_the_one_the_plan_uses_and_meta_transrepts_through_it` (crates/ikigai-core/tests/temporal_corridor.rs)
    pin: `temporal_corridor::selection_in_the_empty_scope_is_byte_identical_to_selection_over_the_root` (crates/ikigai-core/tests/temporal_corridor.rs)
    pin: `temporal_corridor::an_issuer_that_cannot_select_in_a_chain_offers_nothing_rather_than_the_root` (crates/ikigai-core/tests/temporal_corridor.rs)

**R7.9 (the probe and the pipe are over the chain).** `Kernel::is_cached_in` answers for the
chain's entry — the empty chain's and a corridor's are different entries — judging freshness on
the kernel's clock as serving does; `urn:kernel:cache` names the chain each row was computed in.
`Kernel::issue_with_incoming_in` resolves a pipe stage in the chain with the upstream provenance
folded as in the empty chain. Each unscoped form is its scoped form at the empty chain.

    pin: `temporal_corridor::is_cached_in_answers_for_the_chain_and_the_readout_names_it` (crates/ikigai-core/tests/temporal_corridor.rs)
    pin: `temporal_corridor::a_pipe_stage_resolves_in_the_chain_and_folds_its_upstream` (crates/ikigai-core/tests/temporal_corridor.rs)

**R7.10 (the chain's clock is derived from the corridor that pins time; validity is not).**
Decided 2026-09-25 ([#517](http://localhost:1062/l/default/item/517)), built 0.1.75.
`Scope::with_named_at(name, space, clock)` injects a corridor and sets the chain's clock in one
call — the only way a chain acquires a clock, so the binding and the clock cannot be set
independently. `Invocation::now()` answers from an attached clock, then the chain's, then the
issuer's; innermost wins; a corridor without a clock leaves the chain's; confinement keeps it.
The kernel judges `Expiry::At` against its **own** clock, never the chain's: a pinned past
cannot un-expire a live entry and a pinned future cannot expire a fresh one. The fingerprint
includes the corridor's name AND the instant its clock read at injection (since ledger
[#3869](http://localhost:1062/l/default/item/3869); before, the name alone, and two injections
under one name at two instants were one context): the clock reaches an answer's content only
through an expiry or a name that carries its instant, and core checks the instant rather than
trusting the name to carry it. The clock itself is not hashed (an `Arc<dyn Clock>` has no stable
identity), so a ticking clock is identified by the instant it read, which is sound and shares
little. And a deadline an endpoint states after a pinned FUTURE instant is put on the kernel's
clock: served at most `min(until, now + (until - instant))`, never until the corridor's time comes
round; under no corridor, a pinned past, or a deadline at or before the instant it is served as
stated. A failure's stated expiry takes the same clamp beside the ceiling. The pairing of door
and clock is a **claim** core cannot observe, pinned as a declaration; the trace discloses the
instant the chain's clock read beside the chain (`SCOPE_CLOCK_NOTE`). The payoff is one test: an
endpoint reading time by resolution and by `now()` sees one instant under the corridor and the
live one under the root, is `Never` under the corridor and `Always` under the root, and is served
from the cache on a second request under the same name.

    pin: `temporal_corridor::a_temporal_corridor_pins_both_faces_of_time_and_the_pinned_read_is_cacheable` (crates/ikigai-core/tests/temporal_corridor.rs)
    pin: `temporal_corridor::validity_is_judged_on_the_kernels_clock_never_the_chains` (crates/ikigai-core/tests/temporal_corridor.rs)
    pin: `temporal_corridor::the_innermost_clock_wins_and_confinement_keeps_it` (crates/ikigai-core/tests/temporal_corridor.rs)
    pin: `temporal_corridor::the_fingerprint_is_the_corridors_name_and_its_instant` (crates/ikigai-core/tests/temporal_corridor.rs)
    pin: `admission_only::two_instants_under_one_name_never_share_an_entry` (crates/ikigai-core/tests/admission_only.rs)
    pin: `admission_only::a_success_stated_under_a_pinned_future_is_served_only_its_window` (crates/ikigai-core/tests/admission_only.rs)
    pin: `admission_only::a_failure_stated_under_a_pinned_future_is_served_only_its_window` (crates/ikigai-core/tests/admission_only.rs)
    pin: `admission_only::the_clamp_leaves_a_live_read_and_a_pinned_past_as_stated` (crates/ikigai-core/tests/admission_only.rs)
    pin: `temporal_corridor::the_trace_discloses_the_chains_clock_beside_the_chain` (crates/ikigai-core/tests/temporal_corridor.rs)
    pin: `endpoint::tests::now_prefers_an_attached_clock_then_the_chain_then_the_issuer` (crates/ikigai-core/src/endpoint.rs)
    doctest: `Scope::with_named_at`
    UNPINNED — by construction: that the corridor's time door answers the instant its clock reads is the injector's claim; core would have to resolve the door to check it, and a corridor is any `Space`

**R7.11 (an endpoint runs in the scope at the level where it was found).** Decided
2026-09-28 ([#563](http://localhost:1062/l/default/item/563); all five of the brief's questions as recommended). A `Level` is explicit,
opt-in and always named: nothing in a kernel changes until a host wraps a space in one, and
`Mount`, `Fallback`, `Rewrite`, `Alias` and `Limit` keep their meaning. A hit through levels
reports its found path, innermost first (`Resolved::levels`, a PRIVATE field with a builder,
`Resolved::within` — so it was not a flag day, and no later field will be). The request resolves
in its **resolution** scope; the endpoint runs in its **resolved** scope: (1) the host's
injected corridors, unchanged and whole — host-chosen context still stands in for any name,
the module's own included; (2) the found level, then each enclosing level outward, each as its
own space without the guard it was entered through; (3) the confined corridors, where the root
was; (4) the root unless severed. So `Mount(prefix, Level(name, inner))` guards the way in and
not the module's own sub-requests: a short internal name reaches its siblings (Cor. 2's richer
context, shorter identifier), and the same name from outside meets the guard. Capabilities are
unchanged. Selection walks the resolved scope — space-scoped transreptors — and the `Meta` arm
plans in it. An endpoint found in no level gets exactly the chain the request resolved in: the
backward-compatibility property, pinned byte for byte in answers, cache keys and traces.
`LEVEL_NOTE` names the found path on every event of an endpoint found in a level, and
`SCOPE_NOTE` renders a level of the stack as `@name`.

**The root stays whole** (Brian, 2026-11-17: by design). Step (4) is the WHOLE root, not the
part of it below the member the endpoint was found in, so an endpoint found in a later member
of the root's `Fallback` still reaches the earlier members. The paper drops the levels ahead of
the one found; ikigai does not, because the root is not a stack of levels but a namespace of
sibling modules, each entered through its own guard. A later module reaches an earlier one's
public surface only, never its internal names, and sealed names (R7.12) still decide who may
answer a name at all. A host that wants a module unable to reach a sibling says so with a
`Limit` or a confinement, not by order. This is the third deliberate difference from the paper
in §1.1, beside the host's corridors ahead of the levels and the mapper without fallback.

    pin: `levels::the_root_stays_whole_so_a_later_module_reaches_an_earlier_one_through_its_guard` (crates/ikigai-core/tests/levels.rs)
    pin: `levels::a_kernel_without_a_level_is_byte_identical_in_answers_cache_keys_and_traces` (crates/ikigai-core/tests/levels.rs)
    pin: `levels::an_endpoint_in_a_level_reaches_its_siblings_by_short_name_and_they_stay_private` (crates/ikigai-core/tests/levels.rs)
    pin: `levels::a_sub_request_falls_outward_through_the_enclosing_levels_to_the_root` (crates/ikigai-core/tests/levels.rs)
    pin: `levels::an_injected_corridor_still_stands_in_for_a_name_inside_a_level` (crates/ikigai-core/tests/levels.rs)
    pin: `levels::the_capability_floor_and_attenuation_still_apply_inside_a_level` (crates/ikigai-core/tests/levels.rs)
    pin: `levels::the_found_path_is_innermost_first_and_survives_decoration` (crates/ikigai-core/tests/levels.rs)
    pin: `levels::every_traced_event_names_the_level_it_was_found_in` (crates/ikigai-core/tests/levels.rs)
    pin: `levels::an_endpoint_plans_through_the_transreptor_its_own_level_binds` (crates/ikigai-core/tests/levels.rs)
    pin: `levels::the_topology_renders_a_level_and_the_chain_an_endpoint_inside_one_sees` (crates/ikigai-core/tests/levels.rs)
    doctest: `Level`
    doctest: `Resolved::levels`

**R7.12 (sealed names: answered by their owner or not at all).** Brian, 2026-09-28: a module
must not be able to override core or security names, and a module may introduce sealed names
of its own that conflict with no one's. A `Mount` limits what ENTERS a module, not what it
binds, so with levels a module binding `urn:sign:trust-set` would answer every sub-request
resolved at its level — no authority is gained (the fake runs under the same attenuated
capability) and no one else's cache is touched (R7.2), but trusted code running inside the
level (a library, a runtime, a verifier) is a deputy it can confuse. So the kernel holds sealed
prefixes, each with exactly one owner — core (`urn:kernel:`), the host (`Kernel::with_sealed`),
or one level (`Level::sealing`, only inside its namespace: its mount prefix, or one the host
accepted with `Level::in_namespace`). **Resolution:** a sealed name skips every level but its
owner's; the host's injected corridors may stand in for it (host authority); a confined corridor
may not (an endpoint's choice). **Build:** the topology is checked and refused, naming what
collided — a door inside a sealed family held by anyone but its owner, a template that can
expand into one where a request for it can reach, a seal outside the level's namespace, two
owners' overlapping claims (core and the host checked first). A limiter is a hole, not a door,
and is never counted. **Runtime backstop:** what the topology cannot show is refused on
resolution (`Error::Endpoint`, `SEALED_NOTE`), never skipped. Sealed names therefore have
exactly the reach they had before levels existed (§1.1).

    pin: `seals::a_module_binding_a_host_sealed_name_is_refused_at_build_naming_the_level_door_and_prefix` (crates/ikigai-core/tests/seals.rs)
    pin: `seals::a_sealed_name_requested_from_inside_a_level_skips_the_level_and_reaches_the_root` (crates/ikigai-core/tests/seals.rs)
    pin: `seals::an_injected_corridor_still_stands_in_for_a_sealed_name_and_a_confined_one_does_not` (crates/ikigai-core/tests/seals.rs)
    pin: `seals::a_module_seals_a_name_in_its_namespace_and_another_modules_copy_is_never_consulted` (crates/ikigai-core/tests/seals.rs)
    pin: `seals::sealing_outside_its_namespace_is_refused_and_the_host_can_accept_one` (crates/ikigai-core/tests/seals.rs)
    pin: `seals::two_overlapping_claims_are_refused_naming_both` (crates/ikigai-core/tests/seals.rs)
    pin: `seals::a_module_cannot_claim_a_core_or_host_seal` (crates/ikigai-core/tests/seals.rs)
    pin: `seals::a_breach_the_topology_cannot_show_is_refused_on_resolution_and_traced` (crates/ikigai-core/tests/seals.rs)
    pin: `seals::a_sealing_level_the_topology_cannot_see_is_refused_rather_than_unenforced` (crates/ikigai-core/tests/seals.rs)
    pin: `topology::a_host_sealed_family_has_exactly_the_reach_it_had_without_levels` (crates/ikigai-core/tests/topology.rs)
    doctest: `Kernel::with_sealed`
    doctest: `Level::sealing`

**R7.13 (two injectors compose).** Ledger [#582](http://localhost:1062/l/default/item/582).
`outer.stack(&inner)` is the chain built by applying to `outer` the steps that built `inner`:
`inner`'s host corridors innermost under their own identities (an anonymous one keeps its
number, which a rebuild could not); its clock if it has one; severed if either is; its confined
corridors behind `outer`'s, severing and leaving `outer`'s level stack behind as `confined`
does; `outer`'s level stack otherwise. The fingerprint is recomputed over the result (R7.2), so
the two orders of a pair are two chains with two cache entries, and innermost wins in each. A
stacked chain equals the one built by the same pushes at once — fingerprint, rendering, clock,
answers, one shared entry — stacking is associative, and the empty chain is its identity on
both sides. Authority is R7.5's, unchanged: `stack` builds what `with_named` builds, a chain
does nothing until `Kernel::issue_in` issues in it, and an endpoint cannot issue in a chain it
built. A corridor arriving by `stack` is a host corridor, so it stands in for a sealed name
(R7.12) and ahead of the level stack (R7.11).

    pin: `stack::two_corridors_stacked_in_either_order_innermost_wins_and_the_fingerprints_differ` (crates/ikigai-core/tests/stack.rs)
    pin: `stack::a_chain_built_by_stacking_is_the_chain_built_by_the_same_pushes_at_once` (crates/ikigai-core/tests/stack.rs)
    pin: `stack::stacking_the_empty_chain_on_either_side_changes_nothing` (crates/ikigai-core/tests/stack.rs)
    pin: `stack::the_inner_clock_wins_and_an_inner_chain_without_one_keeps_the_outer_clock` (crates/ikigai-core/tests/stack.rs)
    pin: `stack::severing_and_confinement_carry_across_as_the_replay_would_leave_them` (crates/ikigai-core/tests/stack.rs)
    pin: `stack::stacked_corridors_stand_in_inside_a_level_and_the_level_stack_is_unaffected` (crates/ikigai-core/tests/stack.rs)
    pin: `stack::stacking_onto_a_resolved_scope_keeps_its_level_stack` (crates/ikigai-core/tests/stack.rs)
    pin: `stack::a_stacked_host_corridor_still_stands_in_for_a_sealed_name` (crates/ikigai-core/tests/stack.rs)
    doctest: `Scope::stack`

**R7.14 (opacity: an endpoint uses its scope only by issuing requests into it).** Decided
2026-11-20 ([#3866](http://localhost:1062/l/default/item/3866)), and now a property the kernel
guarantees. What an endpoint requests, the value it returns and that value's validity depend on
its scope only through what its requests into the scope answer. The kernel's semantics require
it: the cache keys an answer on the request chain's fingerprint (R7.2), so an endpoint able to
read more of its scope than the key covers could return a cacheable answer the kernel serves to
another scope that shares the key, which makes reusing a cached answer across scopes unsound.
Through 0.3.x `Invocation::scope` was public and handed endpoint code the resolved scope, with
its level stack, its live corridors, their count, whether it was severed, its fingerprint and
its printed form. Now:
- `Invocation::scope` is crate-private, and so are `Scope::spaces` and `Scope::levels`, each
  refused from outside the crate with E0624 by a `compile_fail` doctest. An endpoint never
  receives a `Scope` at all; the kernel keeps its own access.
- Time stays: `Invocation::now`, unchanged (R7.10). The scope facts an endpoint may read
  besides it are `Invocation::clock_pinned`, whether that time is a temporal corridor's, and
  `Invocation::pinned_now`, that corridor's instant alone, never a live clock's (since ledger
  [#4285](http://localhost:1062/l/default/item/4285)). Both are covered by the key through the
  corridor's name and instant: a clock reaches a chain only beside the corridor it is derived from, and the fingerprint hashes the instant it read at injection
  (R7.10, since ledger [#3869](http://localhost:1062/l/default/item/3869)). So a pinned answer is
  never served to a chain without that corridor, nor to the same name with no clock or another
  instant.
- A test that must see what resolution did reads the chain through `ikigai_core::testkit`,
  behind the `testkit` feature, which is not API; core's own tests enable it through a
  dev-dependency on the crate itself.

What it does not reach: a `Space` still receives the request chain in `Space::resolve`, and can
read what remains public on a host's chain (its fingerprint, its rendering, whether it is
severed, its clock). A space is the arrangement, composed by the host, and a resolution is not
an answer the cache keys; whether that path needs closing too is open.

    pin: `opacity::two_scopes_that_share_a_key_are_indistinguishable_to_an_endpoint` (crates/ikigai-core/tests/opacity.rs)
    pin: `opacity::a_pinned_clock_answer_is_not_served_to_an_unpinned_scope` (crates/ikigai-core/tests/opacity.rs)
    pin: `opacity::one_name_with_and_without_a_clock_is_two_keys` (crates/ikigai-core/tests/opacity.rs)
    pin: `scope_hypothesis::an_endpoint_reaches_a_corridors_door_only_through_its_floor` (crates/ikigai-core/tests/scope_hypothesis.rs)
    doctest: `Invocation::scope`
    doctest: `Scope::spaces`
    doctest: `Invocation::clock_pinned`
    doctest: `Invocation::pinned_now`

**The read measurement** (§10): injecting the chain into every issue cost 0–10 ns on a ~410 ns
cache-hit read once the empty chain became a null handle; reaching the four faces and adding the
chain clock cost nothing measurable on a ~305 ns read (0–10 ns under main).

---

## 8. Transreption

Def. 8: a transreption is an **injective** function on representations that changes form
without changing which resource is represented; Def. 9: a projection is any non-injective map,
and a projection of r is a different resource with its own identifier; Thm. 1: H(f(X)) ≤ H(X)
with equality iff f is injective on the support.

**R8.1 (the declaration).** A transreptor is an endpoint of kind `Transreptor(Transreption
{ from, to, lossless })`: the media types it reads, the media types it produces, and whether
it DECLARES the conversion a transreption (Def. 8, `lossless: true`) or a projection (Def. 9,
`lossless: false`, authored by `Description::lossy`). The default is the definition: a
transreptor that says nothing claims to be one, in Rust, in the JSON contract (a contract
without the field reads `true`) and in the graph (`ik:lossless`, emitted on every transreptor,
`true` included, so the claim is stated rather than implied by absence). Selection finds a
direct edge from → to if one exists, else a two-hop pivot through the canonical hub
`text/turtle`; only auto-invocable transreptors (every required input is `content` or `as`)
are selected; identity and unreachable pairs select nothing. Meta rendering rides the same
selection to reach a non-canonical type.

**Injectivity is a declaration** ([#514](http://localhost:1062/l/default/item/514)), and stays
one. Core cannot decide from a description whether a function on representations is injective;
like `requires` before 0.1.49 it carries the claim and plans by it, and conformance can
round-trip a declared-lossless transreptor where a reverse edge exists. A declaration that is
wrong is a module defect the planner cannot see — stated on the field, pinned as a declaration.

    pin: `describe::tests::transreptor_builder_records_its_conversions` (crates/ikigai-core/src/describe.rs)
    pin: `describe::tests::a_projection_declares_itself_lossy` (crates/ikigai-core/src/describe.rs)
    pin: `describe::tests::a_contract_without_the_flag_reads_as_lossless` (crates/ikigai-core/src/describe.rs)
    pin: `describe::tests::lossy_on_a_plain_endpoint_is_refused_not_ignored` (crates/ikigai-core/src/describe.rs)
    doctest: `Description::lossy`
    pin: `lib::tests::renders_a_transreptor` (crates/ikigai-vocab/src/lib.rs)
    pin: `lib::tests::renders_a_projection_as_a_lossy_transreptor` (crates/ikigai-vocab/src/lib.rs)
    pin: `select::tests::finds_a_direct_hop` (crates/ikigai-core/src/select.rs)
    pin: `select::tests::pivots_via_turtle_when_no_direct_hop` (crates/ikigai-core/src/select.rs)
    pin: `select::tests::none_when_unreachable_or_identity` (crates/ikigai-core/src/select.rs)
    pin: `select::tests::parameterized_transreptors_are_not_auto_invocable` (crates/ikigai-core/src/select.rs)
    pin: `kernel::tests::meta_transrepts_to_a_non_canonical_type_via_selection` (crates/ikigai-core/src/kernel.rs)

**Proposition R8.2 (the star, and two hops).** With one hub, the representation spaces
reachable by selection form a star of radius one around `text/turtle`, and every selected
plan has length ≤ 2. If t₁ : s → hub and t₂ : hub → s′ are transreptions (Def. 8) then t₂∘t₁ is
one: a composition of injective functions is injective, and the defining equation composes.
Conversely, if the two-hop plan is a transreption then t₁ is injective on its domain and t₂ is
injective on t₁'s image — so a lossy first edge is never rescued, and a lossy second edge is
rescued only where the hub representations actually reached happen to be distinguished by it.
**"Two-hop lossless iff both edges are" is the reading the planner takes**, per edge: a pivot
with a lossy first hop under a lossless second is a lossy plan, and so is the converse — refused
by default, planned with consent, and then each step reports its own declaration. The pivot
test pins the plan shape; the per-edge test pins the rule; neither pins injectivity (R8.1).

    pin: `select::tests::pivots_via_turtle_when_no_direct_hop` (crates/ikigai-core/src/select.rs)
    pin: `select::tests::a_pivot_is_lossless_iff_both_edges_are` (crates/ikigai-core/src/select.rs)

**R8.3 (lossless-only planning, and consent).** Selection plans through lossless edges only
under the default `TransreptionPolicy`; every plan of 0.1.76 is unchanged, and each step now
carries the declaration it planned on. A lossy edge is admitted only by an explicit policy
(`TransreptionPolicy::allow_lossy`; `lossy=allow` on a `Meta` request; an endpoint's
`Invocation::select_transreptor_with`), and consent WIDENS the search without reordering it:
(1) a lossless direct hop, (2) a lossless pivot, then (3) any direct hop, (4) any pivot — so a
lossless plan is chosen wherever one exists whatever the policy, a lossless two-hop beats a
lossy one-hop (Thm. 1: a composition of injections conserves information; a projection does
not), and a plan that crosses a lossy edge says so on the step (`TransreptionStep::lossless`,
`is_lossless_plan`). An issuer that cannot see the declarations offers nothing under a
consenting policy rather than a plan it cannot vouch for (the `Issuer` default; fail closed, as
`select_transreptor_in` does for a chain it cannot select in).

    pin: `select::tests::every_default_plan_is_lossless_and_says_so` (crates/ikigai-core/src/select.rs)
    pin: `select::tests::a_lossy_direct_hop_is_not_chosen_by_default_but_is_with_consent_and_reported` (crates/ikigai-core/src/select.rs)
    pin: `select::tests::consent_widens_the_search_but_a_lossless_plan_still_wins` (crates/ikigai-core/src/select.rs)
    pin: `select::tests::the_policy_defaults_to_lossless_only` (crates/ikigai-core/src/select.rs)
    pin: `kernel::tests::an_invocation_plans_through_a_projection_only_with_its_own_consent` (crates/ikigai-core/src/kernel.rs)

**A deviation in strictness, kept — and one route it never takes.** When no transreptor
reaches a requested Meta type, the kernel serves the canonical Turtle rather than failing. The
paper's "choice of representation space" would call that a substitution; ikigai's Meta prefers
a description in a space the caller did not ask for to no description. It is a substitution
and not a lie: the representation's `repr_type` SAYS `text/turtle`, so a caller that reads the
type it was handed learns exactly what it got (#21 records the client that did not). Decided
in 0.1.77 to stay, stated on `transrept_meta`. **A lossy route is not a substitution and is
not taken**: when the only chain to the requested type crosses a declared projection, Meta
refuses by default rather than answering a description that lost information under the very
type asked for — which no reader of `repr_type` could detect — and rather than substituting,
which would hide that a route exists; the refusal (`Error::Endpoint`, argued on the method)
names the lossy step and the consent (`lossy=allow`) that admits it. A mistyped consent is
refused as an argument, never read as the default.

    pin: `kernel::tests::meta_falls_back_to_turtle_when_no_transreptor_reaches_the_type` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::meta_refuses_a_lossy_route_by_default_and_names_the_consent` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::meta_crosses_a_lossy_route_with_consent` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::meta_through_a_lossless_route_is_unchanged_beside_a_projection` (crates/ikigai-core/src/kernel.rs)
    pin: `kernel::tests::a_mistyped_consent_is_refused_not_read_as_the_default` (crates/ikigai-core/src/kernel.rs)

---

## 9. The register: UNPINNED and conditional

This list is the finding. Each item is a claim the code cannot yet vouch for, with the ledger
item that would discharge it where one exists. The gate counts these; it does not resolve them.

**Absent constructs (the paper has them, ikigai does not):**

- §1 — path cache (#510). Its validity predicate, `urn:kernel:bindings`, exists since 0.1.74;
  its design is `docs/design/path-cache.md`; a trigger named there brings it back.

**Conditional theorems (stated with the precondition explicit):**

- R8.1/R8.3 — a plan is a transreption iff every edge it crosses IS injective, and the
  planner sees only what each edge DECLARES (`Transreption::lossless`). The declaration is
  pinned (the `Description::lossy` doctest, the serde default), the planning by it is pinned
  (R8.3); injectivity itself is not observable by the kernel, and a wrong declaration is a
  module defect for conformance's round-trip to find where a reverse edge exists.

- R3.2 — the key does not identify the binding behind the canonical name, for a STORED READ
  (#510, #26). By decision since 0.1.74; the derived faces hang from `urn:kernel:bindings`
  and are pinned.
- R3.2 — two facts in the key are claims: a corridor's name (same name ⇒ same doors) and a
  reported canonical (a name in this kernel's namespace). Both pinned as declarations
  (doctests), neither observable by the kernel.
- R7.2 — the fingerprint covers the whole chain, not the corridors consulted; the corridor
  that answered is reported since 0.1.78 (`Resolved::answered_by`), the keying on it is not
  built. With levels the whole resolution scope is keyed, level stack included; keying on
  the found part of it ([#548](http://localhost:1062/l/default/item/548)) is phase 2 of [#563](http://localhost:1062/l/default/item/563), after measuring the fragmentation.
- R7.11 — a level's name is a claim (same name ⇒ same doors), as a corridor's is: it enters
  the key, and the kernel cannot observe that two levels named alike hold the same doors.
- R7.3 — the gatekeeper check answers for a fragment ([#552](http://localhost:1062/l/default/item/552)): a closure rewrite
  behind a wall, an opaque space, a template astride the family and a template family that
  touches it are reported unanswered by the second query, never answered `false`; an
  `Exact` limiter's family is read as a prefix; the SPARQL form is per list where the kernel
  is per order, and loses path identity on a shared named space — the walk answers, the
  query does not. The query follows no level pushes (§1.1): its second question reports any
  `ik:Level`, so for a tree with levels only the walk answers. A host's seals are kernel
  configuration, not structure: the walk is told them, the graph does not carry them.
- R7.10 — a temporal corridor's door and its clock answer the same instant: the injector's
  claim, pinned as a declaration (the `with_named_at` doctest), not observable by the kernel.
- R5.1 — hypotheses (i) foreign `Space`s call only what they enclose and (ii) the `Arc` graph
  is acyclic are review, not tests.

**Outside this crate (realized, not reachable by a test here):**

- §1 — opaque overlay (`MountedRemote`), the served surface (`ikigai-embedded`), Hypothesis H
  for wasm modules (`ikigai-module`), the QUIC clamp site (`ikigai-cli`).
- R7.7 — the escape at the wire.
- R5.3 — the nesting budget stops at the wire and at a plain-`issue` host bridge (#513's
  remainder, a protocol decision).

**Discharged since the first revision** (kept so the shortening is visible): R4.4's
precondition P (hole A of #512) and hole B (R4.5), 0.1.73; R2.2's structural half, a
`compile_fail` doctest, 2026-09-26; R3.2's derived-faces half (#26) and the per-request
`describe()` at the floor (#22), 0.1.74; R2.3's second qualification (selection over the root)
and the §7 clock seam, 0.1.75 (R7.8–R7.10); the limiter (#511) — the first absent construct
to leave the list — and the subtraction half of R2.3's first qualification, 0.1.76; the
lossless flag and lossless-only selection (#514) — the second absent construct to leave the
list — with R8.2's two-hop rule and Meta's refusal of a lossy route, 0.1.77 (R8.1, R8.3); the
arrangement as a resource (#515) — the third, leaving {path cache} — with identity on the
space, the answering space on the resolution and the check of §1.1 as a query, 0.1.78 (§1,
R7.3); the paper's per-level scope — an endpoint runs where it was found — narrowing §1.1's
deviation to a host's choice, with sealed names beside it and the check following the pushes,
[#563](http://localhost:1062/l/default/item/563) (R7.11, R7.12).

**Not built, by decision:**

- §2 — delegation (Part B of `sub-request-authority.md`).
- §7 — the chain on the wire (#516's fourth face): a protocol bump, not a default.
- §1.3 — "confine to my own level" (a module sandbox in one call): deferred, [#563](http://localhost:1062/l/default/item/563)'s fifth
  question.
- §1.4 — the behavioral half of "values are not corridors" has no test.
- R3.2 — a stored read does not hang from `urn:kernel:bindings` (0.1.74; argued above and at
  `Kernel::bindings_changed`). The host cuts the names it moved.
- A mutable root (`Kernel::set_root`, an `ArcSwap`): who may rebind a running kernel is the
  `Capability::root()` trust line and its own item; 0.1.74 built the thread, not the swap.

**Pins that did not exist under the name the outline guessed** (recorded for the hub): the
race test from PR #108 is `a_cut_during_an_in_flight_invocation_is_not_consumed_by_the_entry_it_invalidates`;
the "§9.4 test" is the pair `a_result_computed_{outside,inside}_confinement_is_not_served_{inside,outside}_it`;
the `urn:kernel:actions` test is `the_action_manifold_is_capability_scoped`; the kernel.rs
"~3911" test is `cutting_a_thread_invalidates_the_entry_that_declared_it`; the `select_transreptor`
pivot test is `pivots_via_turtle_when_no_direct_hop`; the "cycle/over-long chain refusal tests
in `alias.rs`" are `a_cycle_is_refused_not_truncated` and `an_over_long_chain_is_refused`
(unit) plus `a_cycle_is_refused_rather_than_recursed_or_truncated` (integration); `tests/scope.rs`
holds thirteen tests, all pinned above, and `tests/temporal_corridor.rs` eleven, all pinned
above (R7.10 also pins a unit test in `endpoint.rs`, where the crate-private `with_scope` lets
all three rungs of `now()` be set).

---

## 10. Numbers cited, with date and instrument

| Number | What | Date | Instrument |
|---|---|---|---|
| ~0.6 µs | a cache-hit `Kernel::issue`, end to end | 2026-09-25 | scratch crate over core 0.1.71, release build, `Fallback` of `Mount`s over `EndpointSpace`s, 200 000 iterations; 12 / 300 / 3000 bindings gave 601–628 / 589–662 / 577–902 ns (first / last binding). Ledger #510. Not committed. |
| 7–330 ns | `root.resolve` alone, same bench | 2026-09-25 | 7–21 / 7–96 / 7–327 ns at 12 / 300 / 3000 bindings, first / last binding. `describe()` 124–138 ns; `request.id()` 144–155 ns. Ledger #510. |
| 408–411 ns → 410–421 ns | cache-hit read before / after the chain landed | 2026-09-25 | twenty-line bench against the public API, one cacheable `FnEndpoint`, 200 000 re-issues × 3 rounds, release, `futures::block_on`, M-series laptop; interleaved runs under load ~2.5. First cut (two `Vec`s by value) was +16–24 ns; the shipped `Option<Arc<Chain>>` is 0–10 ns above main. Table in `docs/design/resolution-scope.md`, PR #120. Not committed. |
| ~20 µs → ~1.0 s | a cached graph read after one uncacheable source was joined in | 2026-08-13 | `ikigai-cms-web` PR #71, measured on the live reading room; 68 tests passed on the slow version. |
| 321–332 ns → 344–353 ns → 306–325 ns | cache-hit read before / after hole A's first cut / after its second | 2026-09-26 | the same twenty-line bench (one cacheable `FnEndpoint`, warmed, 200 000 re-issues × 3 rounds, release, `futures::block_on`, M-series laptop, load 1.4–2.3), interleaved main / branch three times each from a detached worktree of `f6a4b01`. The first cut (the thread on an owned `BTreeSet`) cost +20–28 ns (~7 %) — every hit cloned a now non-empty set, a node and a string — and the second (`Option<Arc<BTreeSet>>`, `repr.rs`) took it all back to 0–10 ns *under* main. Not committed. |
| ~335 ns → ~880 ns | a read of the smallest composite that swallows a `Denied` sub-request and returns `.cacheable()`, before / after R4.5 | 2026-09-26 | same bench, second case: before it was a cache hit (334–346 ns); after it recomputes every read (867–900 ns): resolve the composite, invoke, resolve the gated leaf, refuse at the floor. The 2.6× is the designed cost of not caching a result built on a refusal; every affected consumer is listed in the 0.1.73 hub report. Not committed. |
| 304–311 ns → 298–305 ns | cache-hit read before / after the chain reached selection, the probe and the pipe and gained a clock (0.1.75) | 2026-09-26 | the same twenty-line bench (one cacheable `FnEndpoint`, warmed, 200 000 re-issues × 3 rounds, release, `futures::block_on`, M-series laptop, load 2.4–3.4), main (a detached worktree of `d99a180`) and branch interleaved three times each. 0–10 ns under main: nothing added is on the hit path — `resolve_in`'s empty-chain fast path is untouched, `now()` is never called on a hit, the scope-name map is written only on a scoped store. Table in `docs/design/resolution-scope.md`. Not committed. |
| 431–454 ns → 297–328 ns | cache-hit read of an endpoint with an explicit `ActionSpec` (the module shape), before / after the floor memo; a bare `FnEndpoint` 312–324 → 299–316 ns | 2026-09-26 | the same twenty-line bench, three cases (a bare `FnEndpoint`; one declaring an `ActionSpec` that requires a scope, read as root and as the holder), 200 000 re-issues × 3 rounds, release, `futures::block_on`, M-series laptop, main (a detached worktree of `fb63bb0`) and branch interleaved three times each, load 1.5–2.6. The memo took ~135 ns (≈ 31 %) off the module-shaped read — the per-request `describe()` AND the `action_specs()` clone it fed the floor — and ~10 ns off the bare one, whose default description is a single string. Ledger #22. Not committed. |
| 376–458 ns → 352–396 ns (anonymous); +19–45 ns for a NAMED leaf | cache-hit read before / after the topology landed (0.1.78), and the cost of the one opt-in allocation | 2026-09-27 | the same twenty-line bench (one cacheable `FnEndpoint`, warmed, 200 000 re-issues × 3 rounds, release, `futures::block_on`, M-series laptop), main (a detached worktree of `4dfe3f2`) and branch interleaved three times each. First run at load 4.4: main 376–458, branch 352–396 — at or under main; nothing added is on the anonymous hit path (`EndpointSpace::resolve` gained one `Option` compare, the kernel one `Option` borrow). A hit through a **named** leaf pays one `Iri` clone to report `answered_by`: +19–45 ns over the anonymous read in the second run (load 6.4–6.7, absolutes 527–688 — read the interleaved pairs, not the rows). The first cut of that path cost ~+100 ns (a second clone in the kernel and note strings built untraced at the cache-hit site); both were removed before merge, which is what the second run measures. Not committed. |
| 314–320 ns → 312–317 ns; 962–1026 ns → 945–978 ns | cache-hit read, and an uncacheable composite sourcing a cached sibling, before / after levels ([#563](http://localhost:1062/l/default/item/563), PR 1) — no level in the kernel | 2026-09-28 | the same twenty-line bench (warmed, 200 000 issues × 3 rounds, release, `futures::block_on`, M-series laptop), main (an export of `7774fc2`) and branch interleaved three times, load 3.0–3.6. Nothing added is on the level-less path: `descend` of an empty path over a level-less chain returns the handle it already cloned. Not committed. |
| 341–362 ns; 1117–1144 ns | the same two reads with the endpoints inside `Mount(Level(…))` | 2026-09-28 | same run. A hit through a level: +~30 ns (its name cloned into `answered_by`, one frame pushed). A composite that RUNS inside one: +~170 ns per invocation — `descend` builds the resolved scope (one `Arc`, one BLAKE3 over the level names) and the sub-request walks the level frame before the root. Memoizing the resolved scope per (chain, path) would take most of it back; not built. Not committed. |
| 306–314 ns vs 307–328 ns | cache-hit read with eight host seals vs none ([#563](http://localhost:1062/l/default/item/563), PR 2) | 2026-09-28 | same bench, interleaved, load 3.3–3.6. Within noise: the seal table is a short scan of prefixes, taken only when a host or level sealed something; a kernel with only core's seal reads one `bool`. Not committed. |
| 439–466 ns → 455–484 ns; ~1.6 µs → ~1.6 µs; ~310 ns → ~310 ns | an uncacheable read, an uncacheable composite (one cached and one volatile sub-request), and a cache-hit read, before / after R4.6 | 2026-09-29 | scratch crate over the public API, three endpoints, warmed, 200 000 / 100 000 / 500 000 issues × 5 rounds, release, `futures::block_on`, M-series laptop; main (an export of `9243f11`) and branch interleaved twice. The uncached path pays ~+15–25 ns (one lock on the log, one hash lookup, a structural compare); the composite is within noise; the hit path is untouched (nothing added there). Not committed. |
| ~307 ns → ~307 ns; ~1.62 µs → ~1.62 µs | a composite cache hit, and a cut plus a recompute of a composite over one cached sub-request, before / after the invalidation arc (R4.5's carried dependencies, R4.7, R4.8) | 2026-09-29 | scratch crate over the public API, release, `futures::block_on`, best of 7 rounds of 200 000 / 50 000, M-series laptop, load 3.2–4.4; base an export of `9e834a5`, head the R4.8 branch, interleaved base / head / base (306.9–318.0 vs 304.6–316.9 ns; 1615.7–1687.5 vs 1613.3–1677.9 ns). Within noise: the success path of a sub-request gains an empty `Dependencies` (no allocation). Not committed. |
| ~46–49 ns → ~48–51 ns; +2–5 ns | `Kernel::cut` with no listener, and with a listener whose spec does not match, at 0 and 4096 resident entries | 2026-09-29 | same run. With none registered a cut reads one atomic; with a non-matching one it takes a read lock and runs one prefix compare per listener, and never scans the cache. Not committed. |
| ~16–18 µs; ~28 µs; ~100–108 µs | a MATCHED cut at 4096 resident entries: one dependent; 4096 dependents already stale; 4096 dependents it invalidates (all named-and-counted) | 2026-09-29 | same run (0 entries: ~130–210 ns). The cost is one pass over every resident entry's edges under the cache lock — no reverse index exists — plus, when many are invalidated, choosing the 64 named ones. A first cut cloned every dependent's target and sorted them all: 139 µs and 499 µs for the last two; borrowing the targets and keeping a bounded smallest-set took them to the figures here. Paid only when a listener's spec matches the thread. Not committed. |
| ~410 ns → ~465 ns; ~610 ns → ~700 ns; ~410 ns | a cache-hit read and an uncacheable read through the bytes API, before / after streamed bodies ([#2237](http://localhost:1062/l/default/item/2237)); and a cache-hit read through `issue_body` | 2026-10-25 | the same twenty-line bench (one cacheable and one volatile `FnEndpoint`, 64-byte answers, warmed, 200 000 issues × 3 rounds, best round, release, `futures::block_on`, M-series laptop, load 5–9), main (a detached worktree of `e1d21a9`) and branch interleaved three times. The bytes API now runs the body path and converts at the end. The first cut cost +80–90 ns on a hit; copying a buffer caller's hit straight out of the entry (`Answer::Buffer`) instead of sharing then copying took ~30 ns of it back. What is left (~+55 ns on a hit, ~+80 ns uncached, about 12 %) was not localized further: the profile spreads it over moves of the larger answer type and, uncached, the default `invoke_body`'s extra boxed future (~25 ns). A hit through `issue_body` copies nothing and costs what a bytes hit did before. Not committed. |
| ~1.6 → ~1.75 MiB debug; ~0.37 → ~0.45 MiB release | stack for the 65-deep default nesting test, before / after streamed bodies | 2026-10-25 | `RUST_MIN_STACK` bisection of `a_chain_shorter_than_the_bound_is_unaffected_and_the_default_is_sixty_four`, 64 KiB steps (32 in release). A collecting wrapper around the body path cost ~2.1 MiB debug and overflowed the 2 MiB default test thread; the shipped shape awaits the body path inline in every `Issuer` seam (`collected` in `kernel.rs`). |
| ~449 → ~449 ns; ~684 → ~711 ns; ~690 → ~712 ns | a cache-hit read (root and a scoped capability), and an uncacheable read under root and under a scoped capability, before / after the run's byte budget ([#2238](http://localhost:1062/l/default/item/2238)) | 2026-10-26 | the same bench shape as the row above (four cases, 200 000 issues × 3 rounds, best round, release), main `48409dd` exported and branch interleaved four times, load ~8 with another session building. A hit admits nothing (the pool is admitted only for a streamed hit), so it is unchanged; an invocation mints the run's byte pool (one `Arc`), about +25 ns, about 4 %. Not committed. |
| 64 | `DEFAULT_MAX_DEPTH`, the nesting budget | — | `kernel.rs`, a constant; `Kernel::with_max_depth` overrides it. NetKernel: 40 shipped, 32 default, for a counter that also pays for resolution hops. |
| 8 | `DEFAULT_MAX_HOPS`, the alias chain cap | — | `alias.rs`, a constant. |
| 4096 | `CUT_LOG`, cuts the race check remembers | — | `cache.rs`, a constant. |
| 4096 entries / 64 MiB | the default LRU bound | — | `cache.rs`, `CachePolicy` default. |
| 256 events; 64 targets | `LISTEN_CAPACITY`, a cut listener's default queue; `INVALIDATED_NAMED`, targets one event names | — | `listen.rs`, constants; `ListenSpec::capacity` overrides the first. |

Brian's instruction on the first two rows (2026-09-25): revisit once scope, limiter, depth
bound, lossless flag and topology are in; re-measure, do not inherit. **All five are in as of
0.1.78**; the 0.1.78 row above is the branch-versus-main measurement for the last of them.
The star's own re-measure — the first two rows, over `Fallback` of `Mount`s at 12 / 300 /
3000 bindings — is still owed and is not this row.

Not measured in 0.1.77, and why: the lossless flag moved no planning cost on the default
path. `select_transreptor` is the one `entries → Meta → describe` walk it was, with one
`bool` read per candidate and the same first-match scans; a cache hit never plans. The one
new cost is a SECOND walk in `transrept_meta`, taken only on the branch where the default
policy found no plan — the branch that used to substitute Turtle — to decide refusal from
substitution. That branch is a Meta miss on a type no lossless route reaches; it was never on
a hot path, and the topology row above will cover it when the star is re-measured.

---

## 11. Version note

**0.1.73** carries R4.4's discharge, R4.5 and R5.3 — three behavior changes in the kernel, one
new `Error` variant (`DepthExceeded`; the enum is `#[non_exhaustive]`, so additive), one new
builder (`Kernel::with_max_depth`), one new defaulted `Issuer` method (`issue_at_depth`), one
new accessor (`Invocation::depth`) and two constants (`DEPTH_NOTE`, `DEFAULT_MAX_DEPTH`). A minor
in the lockstep workspace rather than a 0.2.0, on the scope arc's argument: a `^0.1.x` pin is a
ceiling, and a 0.2.0 would freeze every consumer out of a change none has to adopt. Two of the
changes alter what a consumer observes without any code of its own changing, and each is stated
where it bites: a cacheable read fronting mutable state no longer needs `.depends_on(itself)`
(R4.4 — the tutorial's golden-threads chapter pins the OLD behavior on purpose and fails on
this bump by design); a composite that swallows a denial stops being cached (R4.5 — the
affected consumers are named in the hub report, and the cost is in §10). `vocabulary.ttl`'s
`owl:versionInfo` moved with the crate; nothing semantic changed in the vocabulary, so the
`/ns` deploy is a header-only drift.

**Unreleased (after 0.3.5)** completes R5.3's caching half (ledger #3792): a cached result is
reused only where its depth still fits the budget. One behavior change in the kernel, no API
change: `CacheKey` is unchanged, and the depth a result's computation consumed is recorded with
the entry. What a consumer observes without code of its own changing: a request issued deep
enough that a cached answer's computation would not fit under `max_depth` now evaluates afresh,
and is answered `DepthExceeded` where a fresh evaluation is, instead of the cached value. At
any depth the entry fits, nothing changes. A cache-hit `Kernel::issue` measured 377 ns before and
378–381 ns after (§10's twenty-line bench shape, release). Pins: `tests/depth_reuse.rs` (5 tests).

**0.1.74** carries `BINDINGS_THREAD` (`urn:kernel:bindings`) and `Kernel::bindings_changed` —
one constant, one method, both additive — and two changes in what a consumer observes without
code of its own changing. The catalog, the manifold, validation reports and every `Meta` answer
now carry a dependency: a consumer reading `threads()` on one of those sees an edge where
there was none, and a consumer that cuts `urn:kernel:bindings` for a purpose of its own now
invalidates them all. And the capability floor reads a memoized contract keyed by endpoint
identity, so an endpoint whose `describe()` varied per request is floored on its first
description until the thread is cut — which was never sound (the catalog already cached it
`Never`) and is now stated where it is assumed (`FloorMemo`). A patch in the lockstep 0.1.x line
on the same argument as 0.1.73. `vocabulary.ttl`'s `owl:versionInfo` moved with the crate;
nothing semantic changed, so the `/ns` deploy is header-only drift. Not built, on purpose: a
mutable root (§9), and a path cache (`docs/design/path-cache.md`).

**0.1.75** carries the three faces of [#516](http://localhost:1062/l/default/item/516) and the
clock of [#517](http://localhost:1062/l/default/item/517): on `Kernel`, `select_transreptor_in`,
`select_action_in`, `select_actions_in`, `is_cached_in`, `issue_with_incoming_in`; on `Scope`,
`with_named_at`, `clock`, `now`; on `Issuer`, two defaulted methods (`select_transreptor_in`,
`select_action_in`); on `ReprCache`, `rows_with_scope` and the `CacheRow` it returns; one
constant (`SCOPE_CLOCK_NOTE`) — all additive. Three changes in what a consumer observes without
code of its own changing, each stated where it bites: `Invocation::select_action` /
`select_transreptor` answer for the invocation's chain (a confined endpoint's manifold shrinks to
what it can resolve — the correction, not a regression); `Invocation::now()` prefers the chain's
clock (only a chain built with `with_named_at` has one, so no existing caller sees a change); and
`urn:kernel:cache` prints a fifth column. A `Meta` request's transreption steps now run inside
the Meta resolution's chain, trace and depth rather than as plain root issues. A patch in the
lockstep 0.1.x line on the same argument as 0.1.73. `vocabulary.ttl`'s `owl:versionInfo` moved
with the crate; nothing semantic changed, so the `/ns` deploy is header-only drift; `ikigai-log`
wants one term for `scope-clock`.

**0.1.76** carries the limiter ([#511](http://localhost:1062/l/default/item/511)): `Limit`
(a `Space`: `new(prefix)`, `matching(grammar)`), one new **defaulted** `Endpoint` method
(`is_limiter`, `false` unless overridden — no implementor changed), one constant
(`LIMITED_NOTE`) — all additive — and one new kernel branch. The design decision, made on
purpose: a limiter is a HIT on a kernel-known ⊥, not a third `Resolution` variant, because
`Resolution` is matched exhaustively at nine sites outside core and both a new variant and a
prior `#[non_exhaustive]` would each have been a flag day on the `SpaceEntry` scar;
`#[non_exhaustive]` stays with [#27](http://localhost:1062/l/default/item/27)'s one-time
sweep. Two changes in what a consumer observes without code of its own changing, each
deliberate: `Resolution::map_endpoint` no longer runs the wrapper for a hit on ⊥ and
`Resolved::with_endpoint` keeps ⊥ (a governor cannot un-limit — only a stack that contains a
`Limit` sees either), and every self-description walk drops a hit on ⊥ (only a stack with a
`Limit` has one). A limited miss is traced (`LIMITED_NOTE`) where a plain miss is not — the
argument is on the constant. A patch in the lockstep 0.1.x line on the same argument as
0.1.73. `vocabulary.ttl`'s `owl:versionInfo` moved with the crate; nothing semantic changed,
so the `/ns` deploy is header-only drift; `ikigai-log` wants one term for `limited`. Not
changed here, on purpose: `ikigai-embedded`'s per-process surfaces (the follow-up that adopts
`Fallback([Limit("urn:personal:"), root])` is the hub's), and `Kernel::entries()`, which stays
the raw pattern list.

**0.1.77** carries the lossless flag of [#514](http://localhost:1062/l/default/item/514):
`Transreption::lossless` (default `true`; `#[non_exhaustive]` on the struct now, while no
literal exists outside core — the ecosystem was grepped, only the builder is in use — so the
next field is never a flag day), `Description::lossy`, `Transreption::is_lossless`,
`TransreptionPolicy` (`lossless`/`allow_lossy`/`allows_lossy`; `#[non_exhaustive]`, built by
constructor), `TransreptionStep::lossless` (`#[non_exhaustive]` likewise; a step is read, never
authored, outside core), `is_lossless_plan`, `select_transreptor_with` and
`select_transreptor_in_with` (free, on `Kernel`, and on `Issuer` as a defaulted method that
fails closed under a consenting policy), `Invocation::select_transreptor_with`, the constant
`META_LOSSY_ARG` — all additive. In the vocabulary, one new term, `ik:lossless`
(`rdf:Property`, domain `ik:Transreptor`, range `xsd:boolean`), emitted on every transreptor
by the Turtle face, `(lossy)` on the text face, `lossless` in the JSON contract: **a semantic
vocabulary change**, so the context is regenerated, `owl:versionInfo` moves, and the `/ns`
deploy after the vocab publish is a real change, not header drift. A property rather than an
`ik:Projection` class, on three grounds: the JSON face is a boolean field and the context maps
it to the term by the same name, so the two faces say one thing; `?t ik:lossless false` finds
every projection in SPARQL without a consumer knowing a default, because the claim is stated on
every transreptor rather than implied by absence; and a class under `ik:Transreptor` would
assert of a projection the very thing Definition 9 denies, while a sibling class would take it
out of the star the planner walks, where — with consent — it belongs. Two changes in what a
consumer observes without code of its own changing, both deliberate: a Meta `as=` whose only
route crosses a declared projection is refused (`Error::Endpoint`, naming the step and
`lossy=allow`) where it used to run the projection silently — and since no module declares
`.lossy()` until it adopts 0.1.77, nothing is refused today; and every transreptor's Meta
graph carries one more triple. A patch in the lockstep 0.1.x line on the same argument as
0.1.73. Decided here, on purpose: Meta's substitution of canonical Turtle when no route exists
STAYS (the type it hands back says what it is; the alternative breaks the engine's
`describe <iri> <type>` and the book's transreption chapter, and is a separate decision). Not
built here: the engine's spelling of the consent (`describe <iri> <type>` has no way to pass
`lossy=allow` yet), any per-module `.lossy()` declaration (each is a one-line PR in its own
repo), and conformance's round-trip check.

**0.1.78** carries the arrangement as a resource ([#515](http://localhost:1062/l/default/item/515)),
in three parts. **Identity on the space**: one new defaulted `Space` method (`id`, `None`
unless overridden — no implementor changed) and a `.named(iri)` builder on `EndpointSpace`,
`Fallback`, `Mount`, `Rewrite`, `Alias` and `Limit`; `Scope::with` injects a self-named space
under its own name, and `with_named` / `with_named_at` / `confined` / `Confine::new` **refuse**
(a panic — a builder has no error channel, and the conflict is a construction-time claim
made twice) a name that disagrees with the space's own, on the argument that either quiet
resolution is the two-partitions bug: the injector's name over the space's puts one set of
doors under two names, the space's over the injector's drops what the injector's carried (a
temporal corridor named for its instant, one space named for its kind, every instant one
cached answer). No existing space claims an id, so nothing reaches the refusal. **Who
answered**: one new public field, `Resolved::answered_by` (the innermost named space on the
path, else the named corridor the hit came from), `Resolved::with_answered_by`
(get-or-insert, the `with_canonical` rule), `Scope::resolve_in` filling it from a named
corridor, and `ANSWERED_NOTE` on every traced event. ⚠ A **public field is a flag day for a
struct literal**, stated on `Resolved` itself, and there are seven outside core: `ikigai-cli`
(`ikigai-resolve`, three), `ikigai-module` (two) and `ikigai-gonk` (two) cannot compile
against 0.1.78 until each adds `answered_by: None` or takes `Resolved::new` — the same
sequencing `canonical` cost at 0.1.64. Consulted-corridors caching is **not built**; this is
its datum (R7.2). **The resource**: one new defaulted `Space` method (`topology`, an opaque
node unless overridden), the public tree (`Topology`, `SpaceKind`, `TopologyRule`, all
`#[non_exhaustive]`), `Confine::topology()`, `Kernel::topology` / `topology_in`, and
`urn:kernel:topology` — the tenth kernel operation, `urn:cap:kernel:inspect`, Turtle,
cacheable under `urn:kernel:bindings`, and the one operation keyed by the chain's fingerprint
because the chain is its subject (R7.3). In the vocabulary, **twenty-one new terms** (the
"topology" section: `ik:Space` and its kinds, `ik:Chain`, `ik:RewriteRule`, `ik:layers`,
`ik:space`, `ik:prefix`, `ik:family`, `ik:pattern`, `ik:severed`, `ik:rewrites`,
`ik:ruleKind`, `ik:logical`, `ik:canonical`): **a semantic vocabulary change**, so the context
is regenerated, `owl:versionInfo` moves, and the `/ns` deploy after the vocab publish is a
real change. `ik:pattern` rather than the draft's `ik:binds`, whose `rdfs:domain ik:Step`
would have typed every leaf space a plan step. One change in what a consumer observes without
code of its own changing: a traced event through a named space carries one more note — and
no shipped space is named. A patch in the lockstep 0.1.x line on the same argument as 0.1.73.
Not built here, on purpose: consulted-corridors keying (§9), a `Remote` node kind (a
`MountedRemote` reporting its transport and published patterns is `ikigai-cli`'s), the
engine's `topology` command, and `Space::topology` on the overlays outside core
(`ikigai-throttle`'s governors, `ikigai-embedded`'s guards), each of which today makes the
tree under it `ik:OpaqueSpace` — one forwarding line each.

**0.1.79** carries the gatekeeper check's fragment ([#552](http://localhost:1062/l/default/item/552)): a document-and-test
change, nothing in `src/`. The check of R7.3 — the SPARQL a host doctor runs and the walk
`tests/topology.rs` runs — answers only for what the graph shows in full, and says so. An
alias's visible table is expanded, so a rule into the family behind the wall is reported as
the leak it is, by the names the table admits — and the kernel's resolving it is pinned as
CORRECT, the wall being over the name and the limiter branch firing only on a hit on ⊥. A
closure rewrite behind a wall, an opaque space, a template door astride the family and a
template family on a limiter are "not answered", by a second query, so the protocol is two
answers and safe is `false` AND `false`; templates are placed by their literal head, never
evaluated; the walk follows the kernel's order (first hit, ⊥ is a hit; a wall narrowed to its
mount; a wall inside a mapper kept to the mapper) where the query stays per list, and the
query's loss of path identity on a shared named space is stated. The sentence "a rewrite is
walked through, which over-reports rather than under-reports" is gone: it was false for a
mapper behind the wall. Nothing a consumer observes changes; the version moves in lockstep
so this note and the crate agree. `vocabulary.ttl`'s `owl:versionInfo` moves with the crate;
nothing semantic changed, so the `/ns` deploy is header-only drift. Not built here, on
purpose: a kind marker on `ik:family` (an `Exact` limiter is read as a prefix — a vocabulary
term, the hub's call), template evaluation in the check, the two-step CONSTRUCT form that
would keep path identity, and the walk inside the crate (it stays a test until a host doctor
exists, [#67](http://localhost:1062/l/default/item/67)).

The gate itself is as the previous revision left it: a dev-only integration test that reads
this file from the repository, **excluded from the packaged crate**
(`exclude = ["tests/formalism_pins.rs"]`, [#525](http://localhost:1062/l/default/item/525)),
because `docs/` lives above the crate directory and a skip-with-a-message is the silent pass the
gate was built to refuse.

**0.1.80** carries `Error::Conflict` ([#575](http://localhost:1062/l/default/item/575)): a
typed refusal for a request that is well-formed, authorized and names something that exists,
which the current state of the resource refuses — the 409 of the taxonomy. Found by the
tutorial's tic-tac-toe, whose move endpoint had to refuse a taken square as `InvalidArgument`
under an invented argument name. Additive (`Error` is `#[non_exhaustive]`), permanent
(`is_transient` false — only a change of state clears it), message-only like `NotFound`, and
under R4.5 it is `Always`, argued there. Nothing in the kernel's behavior changes: no kernel
path raises it; it exists for endpoints. Until the wire gains a tag for it, a remote caller sees
it as `Endpoint` carrying the displayed text — the same degradation `DepthExceeded` has today.
`vocabulary.ttl` names no error kinds, so only its `owl:versionInfo` moves.

**0.1.81** carries levels, the
resolved scope and sealed names ([#563](http://localhost:1062/l/default/item/563), phase 1, three PRs). **Additive:** `Level`
(`new`, `name`, `sealing`, `in_namespace`), `LevelPath`, `Resolved::levels` and
`Resolved::within`, `Scope::levels`, `SealOwner` and `SealError` (`#[non_exhaustive]`),
`Kernel::with_sealed` / `check_sealing` / `sealed`, `SpaceKind::Level` (the enum is
`#[non_exhaustive]`), and two constants, `LEVEL_NOTE` and `SEALED_NOTE`. **One structural
change, deliberately not a flag day:** `Resolved` gains a PRIVATE field, so a struct literal
outside this crate no longer compiles (E0451) — for this field and every later one. The
ecosystem was grepped first and holds none (the last moved to `Resolved::new` at 0.1.78; the
one hit is a text fixture in ikigai-browse's test corpus, not a crate), so no consumer
recompiles differently; `Resolved { endpoint, .. }` still matches. **What a consumer observes
without code of its own changing:** nothing, for a kernel with no `Level` and no host seal —
pinned byte for byte in answers, the fingerprints of the chains endpoints ran in, traces, the cache readout and
host-built scope fingerprints against a transcript captured on main at `7774fc2`. A kernel
that adopts levels sees `LEVEL_NOTE` and `@name` in `SCOPE_NOTE`; one that seals sees
refusals at build for a module binding a sealed name, and a confined corridor no longer
standing in for a sealed name. A default `Issuer` (one that predates scopes) refuses a
non-empty scope, and the resolved scope of an endpoint inside a level is non-empty — so an
external issuer wrapper that does not override `issue_in_scope` fails loudly on sub-requests
from inside a level, as R7.7 intends. **In the vocabulary:** `ik:Level`, `ik:seals`,
`ik:namespace` — a semantic change, so the context is regenerated and the `/ns` deploy after
the vocab publish is a real change. **Not built, on purpose:** keying on the found scope
([#548](http://localhost:1062/l/default/item/548)), threads identified by name and answering
corridor ([#581](http://localhost:1062/l/default/item/581)), `Kernel::is_cached` through a
resolution ([#561](http://localhost:1062/l/default/item/561)), a scope operation that pushes a
named corridor onto an existing scope ([#582](http://localhost:1062/l/default/item/582)) — phase
2 — and "confine to my own level", deferred.

**0.1.82** carries corridor stacking, the reasons a read was not cached, and invalidation you can
trust and watch. **Additive:** `Scope::stack` (two injectors compose; associative, the empty chain an
identity, R7.13, ledger [#582](http://localhost:1062/l/default/item/582)); `UNCACHED_NOTE` and
`urn:kernel:uncached` (every read the kernel computes and does not store names why: `declared`,
`dependency <iri>`, `denied`, `failed`, `expired`, `cut-in-flight`, `policy`, …; R4.6, NetKernel News
2.47); `Issuer::issue_recording` and `Dependencies` (a failed sub-request carries its own dependency
set, so a fallback over a composite's NotFound is cut when the atom changes; R4.5 amended, ledger
[#611](http://localhost:1062/l/default/item/611)); `CacheRow.state` (`Live` / `Cut` / `Expired`) and
`urn:kernel:cached target=` (ledger [#612](http://localhost:1062/l/default/item/612)); and
`Kernel::listen` with `ListenSpec`, `CutListener`, `CutEvent` and `CutBatch` (cut listeners, R4.7–R4.8,
NetKernel News 7.5 and 7.6: a bounded queue per listener, capability-filtered, never a callback).
**What a consumer observes without code of its own changing:** every uncacheable read's trace event
carries one more note (`uncached`); the `urn:kernel:cache` readout gains a state word per row and a
`(N stale)` count, with the target still the first token; the cache declines to store an `At` result
that has already expired. **Not built, on purpose:** early cutoff (ledger
[#613](http://localhost:1062/l/default/item/613)), cut notices across a mount, and the failure
dependency set across module and wire issuers (both need a wire decision). `vocabulary.ttl` gains no
terms; only its `owl:versionInfo` moves.

**0.1.83** carries spaces as data, arc 1: the arrangement coming IN, the inverse of
`urn:kernel:topology` (design: `docs/design/space-declarations.md`, ledger
[#633](http://localhost:1062/l/default/item/633)). **Breaking (a `SpaceKind` field flag day, no known
downstream Rust consumer):** `SpaceKind::EndpointSpace { doors: Vec<Door> }` replaces `{ patterns }`,
`SpaceKind::Limit` gains `kind: MatchKind`, and `SpaceKind::Alias` gains `max_hops`. **Additive:**
`Door` (`#[non_exhaustive]`), `MatchKind`, `Grammar::match_kind` and `Endpoint::confinement` (both
defaulted, so an overlay that does not forward them reports `Custom` / unconfined); `Registry`,
`build` and `DeclarationError` (pure, always on); and `Topology::from_turtle` behind the new `declare`
feature (strict: a triple not reached from the one root, a blank node, a cycle or an unknown kind is
refused, never skipped). The round trip `build(from_turtle(topology(K)))` is a fixpoint on every
rebuildable kind. **Vocabulary:** `ik:Door`, `ik:doors`, `ik:endpointName`, `ik:matchKind`,
`ik:confinedTo`, `ik:maxHops` (ledger [#608](http://localhost:1062/l/default/item/608): every door
names the endpoint that answers it). **What a consumer observes without code of its own changing:**
the topology Turtle gains the door nodes beside the flat `ik:pattern` it already carried, and a named
space reached twice is rendered once, where it is first met (it was rendered at each occurrence, which
numbered its anonymous children twice). **Not built, on purpose:** hot reload
([#628](http://localhost:1062/l/default/item/628)), declared remote mounts
([#630](http://localhost:1062/l/default/item/630)), factories
([#631](http://localhost:1062/l/default/item/631)), corridor templates
([#632](http://localhost:1062/l/default/item/632)).

**0.1.84** bounds declarations and closes the arrangement nits the s-expression surface found (ledgers
[#643](http://localhost:1062/l/default/item/643), [#644](http://localhost:1062/l/default/item/644)).
**Additive:** `MAX_DECLARATION_DEPTH` (48), `MAX_DECLARATION_NODES` (65,536) and `MAX_DECLARATION_TEXT`
(16 MiB), `DeclarationBound`, and `DeclarationError::TooLarge { bound, limit, node }`: `from_turtle` checks
depth before each descent and counts nodes and text as it produces them, and `build` measures a tree
iteratively before building it, so a declaration past a bound is REFUSED rather than overflowing the
stack or expanding exponentially (the parse and build frames were also made smaller: the tightest walk now
survives 218 levels on a 1 MiB debug-build stack against a bound of 48). `Topology::try_to_turtle`,
`Kernel::root_topology` (the root without its chain wrapper), and a public `SKOLEM_PREFIX`.
**What a consumer observes without code of its own changing:** `urn:kernel:topology` answers
`Conflict` for a kernel in which two different spaces claim one name, where it used to render only the
first; `check_sealing` reads a door's match kind rather than splitting its pattern at `{`; the alias-rule
order is documented as what it always was, sorted precedence (the vocabulary's `ik:Alias` comment still
says "table order" and is corrected with the next vocabulary change); and the `getrandom` floor is 0.3.4,
whose `wasm_js` feature needs no `--cfg` flag. No new vocabulary terms.

**0.1.85** is THE AUDIT RELEASE (ledger [#750](http://localhost:1062/l/default/item/750): an unled audit of 0.1.84
@fc3accc, 11 bugs reproduced, all fixed). **Security, and what a consumer observes:** the capability floor now covers
EVERY verb an endpoint can be asked for, not only the verbs it declares: a declared verb is gated by its own requires;
an undeclared Exists by the Source requires (or every declared requires when Source is not declared); an undeclared
Source, Sink or Delete by every requires the endpoint declares; Meta is answered by the kernel and never enters the
endpoint; an endpoint that declares no requires stays open. A requires declared with NO verb now applies to every verb
(it was silently inert, while the catalog rendered it). ⚠ So a module whose endpoint ignores `request.verb` and was
reachable through an undeclared verb under a narrowed capability is now refused there, which is the fix; and
`ikigai-conformance`'s test that asserted the inert behavior fails until it is updated (ledger
[#756](http://localhost:1062/l/default/item/756)). Nothing answers inside `urn:kernel:` any more except the kernel: a
space or corridor rewrite whose canonical lands in that namespace is refused at canonical adoption and by the seals, so
a module can neither answer `urn:kernel:actions` nor cut a kernel thread without `urn:cap:kernel:cut`. Seals identify a
level by the REGISTERED level object, not its name, so a space wrapping a self-built `Level` under the owner's name is
refused. **⚠ Breaking, one trait method:** `Issuer::record_subtree(&self, parent, trace: Option<&TraceScope>, spans)`
gains the trace scope, so a remote subtree lands in the resolution's own per-call trace (`issue_traced`) and never in
the process-global tracer (a cross-tenant trace leak); only `Kernel` overrides it in the ecosystem, and
`Invocation::record_subtree(spans)` is unchanged. **Bounded:** `Kernel::scope_names` is pruned with the cache it
describes (per-request corridors no longer grow it without bound). **Minors:** a declared name that is also a minted
topology cell is refused at `build`/`try_to_turtle`; `urn:kernel:validate` escapes every character Turtle requires in
`sh:resultMessage`; `UriTemplate` backtracks, so a template matches its own expansion (`urn:x:{name}.json` with
`name=v1.json`); `ContentId::parse` rejects `+`; a relative `XDG_CONFIG_HOME` is ignored, as the XDG spec says; the
`Description::requires` docs say "enforced". **Vocabulary:** no new terms; the `ik:Alias` comment now says sorted
precedence (the correction 0.1.84 promised), so the deployed `/ns` should be refreshed with this release.

**0.1.86** is a patch on the lockstep line like every release since 0.1.73, on the same
argument: a `^0.1.x` pin is a ceiling, and a 0.2.0 would freeze all of the kernel's dependents out of a security fix
until each re-pinned. **Security: exclusions are sticky** (ledger [#858](http://localhost:1062/l/default/item/858),
found by audit round 3 in ikigai-fs). A deny-shaped scope, defined once as `is_deny_scope` (new, public), is never
dropped by `Capability::attenuate` or `Capability::clamp`: grants only shrink, exclusions only accumulate, and a request
or a carried capability can add one. Before this, `attenuate([read:<root>])` from `read:<root>` + `read:-<root>/secret`
read the secret, and so did a peer clamped against a carried `{read:<root>}`; the same held for ikigai-http's
`urn:cap:net:-…` host rules and the tenant rules ikigai-cli localizes. And `Capability::allows` now refuses a
deny-shaped token even when it is held. **What a consumer observes:** a scope set after `attenuate`/`clamp` can now
contain exclusions the request did not name; a test that pinned the old drop (ikigai-fs's
`known_gap_858_a_dropped_deny_scope_widens_access`) fails against this release by design and is flipped then. ⚠ The
positions `urn:cap:<word>:-…` and `urn:cap:<word>:<word>:-…` are RESERVED for exclusions: a grammar whose parameter
sits there (`urn:cap:secret:read:<name>`, `urn:cap:name:admin:<prefix>`) must not let it begin with `-`, or the grant
fails closed. The wildcard `…:*` requirement is still met by a holder of only an exclusion under it (the floor offers;
the module refuses), as before and as now documented. **No type or wire change:** `Kind::Scoped(BTreeSet<String>)`
serializes byte-for-byte as before (pinned). **Vocabulary:** nothing.

**0.1.87** is a patch on the lockstep line (same argument as 0.1.86: a `^0.1.x` pin is a ceiling). **Additive: the
module author's "why"** (ledger [#906](http://localhost:1062/l/default/item/906), [#907](http://localhost:1062/l/default/item/907),
[#14](http://localhost:1062/l/default/item/14)). `urn:kernel:explain target= verb= scopes=` is a DRY RUN of resolution:
one walk shared with real resolution (`Scope::resolve_observed`), reporting per chain member answered / declined /
opaque / **shadowed**, the alias rules that fired (`AliasTable::preview`, which moves no counters), the endpoint, its
door and grammar bindings, and its declared `requires` against the caller's capability; it never invokes, and it is
cached under `urn:kernel:bindings`. `scopes=` answers for an attenuated capability and refuses a wider one (`as=` keeps
its content-negotiation meaning). `urn:kernel:dependents thread=` lists the live cached entries a cut would recompute,
and `urn:kernel:cache`, `threads` and `dependents` gain Turtle faces that join the topology and explain graphs.
`Description::required_scopes(verb)` and `unsatisfied_scopes(verb, &Capability)` expose the kernel's own floor.
**Vocabulary: new terms** (`ik:DryRun`, `ik:Consultation`, `ik:asked`, `ik:resolvedAs`, `ik:chain`, `ik:consulted`,
`ik:layer`, `ik:opaque`, `ik:answer`, `ik:binding`, `ik:bindingValue`, `ik:lacks`, `ik:rewrote`, `ik:CacheEntry`,
`ik:GoldenThread`, `ik:resolvedFrom`, `ik:entryState`, `ik:mediaType`, `ik:sizeBytes`, `ik:hangsFrom`, `ik:threadName`,
`ik:cutCount`), so the deployed `/ns` must be refreshed with this release.

**0.1.88** is a vocabulary patch on the lockstep line: no kernel change. **New terms for natural-language drafting**
(ledger [#974](http://localhost:1062/l/default/item/974)): ikigai-nl's `urn:nl:grounding` and `urn:nl:sparql` move from a
private `nl:` namespace into `ik:`: `ik:Grounding`, `ik:GroundingPart`, `ik:groundingFocus`, `ik:shownItems`,
`ik:offeredItems`, `ik:sampleTriple`, `ik:shownSampleTriples`, `ik:shownClassPartitions`, `ik:shownPropertyPartitions`,
`ik:draftAsk`, `ik:draftValid`, `ik:draftError`, `ik:draftWarning`, and `ik:model` reused for a draft attempt's model.
The deployed `/ns` must be refreshed with this release.

**0.1.89** is a patch on the lockstep line. **A space's name survives only what keeps its doors** (ledger
[#987](http://localhost:1062/l/default/item/987), step 1). A name is a cache claim, but `EndpointSpace::bind` and
`bind_arc` kept it, so extending a self-named space carried its name over a different door set: the cache served the
extended corridor's answer under the plain one, and a tree holding both was refused as one name claimed twice. Both now
drop the name; `.named(..)` after the last `bind` names the extended space. No other core combinator gains members after
construction. **Additive:** `SPACE_PREFIX` (`urn:iki:space:`) and `space_iri(module) -> Iri`, and the convention on
`Space::id`: a configuration-free module space names itself `urn:iki:space:<crate without ikigai->`; instance-built,
parameterized and stateful constructors stay anonymous and the host names them; a different door set gets a different
name or none. **What a consumer observes:** a `.named(..)` followed by `.bind(..)` on the same value loses its name (a
sweep of every sibling repo found none). No space in core or vocab is named yet. **No type or wire change. Vocabulary:**
nothing.

**0.1.90** is a vocabulary-crate patch on the lockstep line: no kernel change. **`ikigai_vocab::space()` names itself**
(ledger [#987](http://localhost:1062/l/default/item/987), step 3): it is configuration-free (one door, `urn:ikigai:vocab`,
over the compiled-in ontology), so it claims `urn:iki:space:vocab`, exported as `ikigai_vocab::SPACE_ID`, and a
conformance test (`ikigai-conformance` 0.6.0) holds it to that. **What a consumer observes:** a tree that mounts the
vocabulary space now shows `urn:iki:space:vocab` instead of a skolem in `urn:kernel:topology` and the space diagrams,
`answered_by` names it, and its cache entries partition under the name. A host that injects it under a different name
(`Scope::with_named`, `Confine::new`, `.confine(..)`) would panic on the claim; a sweep of every sibling repo found none.
Because the workspace moves in lockstep this is a PATCH, so `^0.1` hosts take it on their next resolve rather than by a
deliberate re-pin. `ikigai-vocab` now states its true core floor, 0.1.89. **No type or wire change. Vocabulary:** only
`owl:versionInfo`.

**0.1.91** gives an action match its own identity and makes contracts content-addressed (ledger
[#948](http://localhost:1062/l/default/item/948)). An endpoint's description id is not unique in a kernel (a mount
surfaces a peer's endpoint under its own id; one endpoint can sit at two doors), yet every manifold row was named
`urn:ikigai:endpoint:{id}:action:{verb}`, so copies wrote onto one subject: a mount hid the local copy, two doors
collapsed into one action, and a mounted copy with a different contract merged into the local node, which then appeared
to need the peer's capability. Now a **match** is `urn:ikigai:match:{verb}:{pattern}` (one per door and verb,
`ActionMatch::match_iri()`, a method, not a field), and a **contract** is `urn:ikigai:contract:{id}:{verb}:b3:{hex}`,
the BLAKE3 digest (`ContentId`'s tagged spelling) of a declaration-order-free canonical form of the id, the verb and
every triple on the contract node and its inputs (`ActionSpec::contract_id` / `contract_iri`). `ActionMatch.action`
carries the contract IRI; the vocabulary's `to_turtle` names the `ik:Action` node by it and hangs each contract's
inputs under its own IRI, synthesized actions included. `urn:kernel:validate` accepts a match IRI, a contract IRI, or
the old spelling, which it refuses as ambiguous when copies of the id disagree. **What a consumer observes:** the Turtle
faces of `urn:kernel:actions` and `urn:kernel:catalog` change shape; a consumer that parses the old action IRI (cli's
alias prelude, MCP's local SHACL report, ikigai-nl, the python and deno Turtle mirrors) must move with it. **No type
change** (no public field). **Vocabulary:** new `ik:contract` (domain `ik:ActionMatch`, range `ik:Action`); the
`ik:ActionMatch`, `ik:Action` and `ik:action` comments change.

**0.1.92** makes a failed invocation a trace node (ledger [#559](http://localhost:1062/l/default/item/559),
[#20](http://localhost:1062/l/default/item/20)). Since 0.1.73 a failed sub-request has been a cache dependency, yet the
kernel recorded a `TraceEvent` only after an invocation returned `Ok`, so the trace and the cache disagreed about what a
resolution touched, and a module's own `Denied` from inside `invoke` (a path or host ACL) reached no tracer. Now an
invocation that ran and failed records an event under its parent noted `(FAILED_NOTE, kind)`, with the new
`Error::kind()` word (`not-found`, `denied`, ...): timed, never a cache hit, carrying no text from the error's message.
The floor's refusal stays `DENIED_NOTE` on an event that never ran, so the two refusals differ by key. It also carries
two determinism fixes to the cache readouts (ledger [#1029](http://localhost:1062/l/default/item/1029),
[#1044](http://localhost:1062/l/default/item/1044)): `urn:kernel:cache`
rows, and the entries of its graph faces, sort by every column, so rows sharing a name stop flipping between kernels.
**What a consumer observes:** a tracer receives one more event per failed invocation, where it received none (a test that
counts events on a failing path sees more). **No type change** to `TraceEvent` or `Tracer` (no postcard bump); new public
`Error::kind` and `FAILED_NOTE`. **Vocabulary:** only `owl:versionInfo`.

**0.1.93** puts WHO a request is for into its capability (ledger [#1077](http://localhost:1062/l/default/item/1077),
answering [#76](http://localhost:1062/l/default/item/76)) and lets an endpoint hang a failure from a thread it names
(ledger [#1079](http://localhost:1062/l/default/item/1079)). A door mints `urn:cap:principal:<iri>` with
`Capability::with_principal`; an endpoint reads it with `Capability::principal` or gates on `Capability::acts_as`. One
principal per capability (several read as none), an absolute IRI carried verbatim (what cannot be is refused, never
escaped), narrowing never adds or changes it, `clamp` keeps the ceiling's (so a client's narrower carried capability
cannot shed the identity its channel authenticated, the ledger [#879](http://localhost:1062/l/default/item/879)
failure), root names none and acts as everyone, a held wildcard is never an identity. Rules on `Capability`, reasons in
`docs/design/principal-capability.md`. `Invocation::depends_on(thread)` records a thread for the answer whether the
endpoint succeeds or fails; on a failure it is honored for `NotFound` and `Unresolved` only, so a refusal stays
never-cached. **What a consumer observes:** nothing until it adopts them; `Capability::allows` now refuses a principal
scope held among several, and `attenuate`/`clamp` treat principal scopes by the rules above (no capability in the
ecosystem holds one yet). **No type change**, no wire change (the serialized capability is the same flat scope set).
**Vocabulary:** only `owl:versionInfo`.

**0.1.94** makes a percent escape in a match or contract IRI exactly `%` and two hex digits (ledger
[#1096](http://localhost:1062/l/default/item/1096)): `u8::from_str_radix` takes a leading `+`, so `%+1` decoded to the same
byte as `%01` and two IRIs parsed to one door, the twin of ledger [#750](http://localhost:1062/l/default/item/750) E2's
`ContentId` fix. ikigai-vocab gains `tests/vectors/contract_vectors.json`, the one file of match IRIs, contract IRIs, their
parses and door Turtle that the hand-mirrored faces (ikigai-python, ikigai-deno) pin against, recomputed by a test so it
cannot drift. **What a consumer observes:** `parse_match_iri` and `parse_contract_iri` return `None` for an IRI with a sign
in an escape, where they returned a door; `urn:kernel:validate action=` refuses such an IRI. Lower-case hex, unnecessary
escapes and an upper-case digest still parse as before. **No type change**, no wire change. **Vocabulary:** only
`owl:versionInfo`.

**0.1.95** carries two decisions of 2026-10-10. **Lenient in, canonical out** for match and contract IRIs (ledger
[#1107](http://localhost:1062/l/default/item/1107)): the parse stays lenient, and every match or contract IRI core emits is
the canonical spelling. New `canonical_match_iri` and `canonical_contract_iri`; `urn:kernel:validate` compares a contract IRI
by its parsed digest, so an upper-case digest or an unnecessary escape in the id now pre-flights where it was refused, and
its errors name the canonical spelling rather than echoing the caller's. The shared vectors gain a `canonical` field per
parse case. **A write that ran and failed cuts its target** (ledger [#1105](http://localhost:1062/l/default/item/1105),
R4.4 restated): a `Sink` or `Delete` the kernel dispatched cuts the canonical target's thread whether the endpoint returned
`Ok` or `Err`; a refusal before dispatch (floor, limiter, depth, unbound) still cuts nothing. **What a consumer observes:**
a cached read over a target whose write failed after running now recomputes (ikigai-script's pinned
`a_failed_run_does_not_yet_cut_a_fallback_over_its_record` flips); hand-typed contract IRIs validate; faces copying
`contract_vectors.json` see a new key. **No type change**, no wire change; two new public functions. ikigai-vocab's core
floor stays 0.1.91 (its library uses nothing new; only its tests call the new functions). **Vocabulary:** only
`owl:versionInfo`.

**0.1.96** adds the layer vocabulary (ledger [#1182](http://localhost:1062/l/default/item/1182), layers arc 1 of
[#1170](http://localhost:1062/l/default/item/1170)), in core before anything emits it. Classes `ik:Layer`,
`ik:Collaboration`, `ik:Machine` (⊑ `prov:SoftwareAgent`), `ik:Message`, `ik:Question` (⊑ `ik:Message`), `ik:Offer`,
`ik:Progress`, `ik:Release`, `ik:Handback` (each entry class ⊑ `prov:Entity`); properties `ik:layerModel`, `ik:body`,
`ik:brief`, `ik:note`, `ik:repository` (an IRI, where `ik:repo` stays a browse root's name), `ik:offer`, `ik:addressedTo`,
`ik:evidence`, `ik:seq`, `ik:supersedes` (⊑ `prov:wasRevisionOf`) and `ik:inReplyTo`. Only `ik:layerModel` declares a
domain; `tests/layers.rs` runs every domain and range in the vocabulary over an example graph of the family and fails on
a node typed into a family it is not in. **What a consumer observes:** nothing in core; `ikigai_vocab::VOCABULARY` and
`CONTEXT` define twenty new terms. **No type change**, no wire change. **Vocabulary:** twenty terms and
`owl:versionInfo`; `/ns` needs a deploy.

**0.1.97** makes a floor refusal for a FAMILY requirement say what satisfies it (ledger
[#1292](http://localhost:1062/l/default/item/1292)). A declared `prefix*` is met by any held grant under the prefix
(`cap_satisfies`), and the endpoint is never entered on a denial, so the kernel's text is the only explanation a caller gets.
**What a consumer observes:** a wildcard denial reads ``capability does not grant `urn:cap:script:run:open-*` (declared by
`urn:script:open-door`; any grant under `urn:cap:script:run:open-` satisfies it)``; a bare `*` says "any grant at all
satisfies it". An exact requirement's text is byte-identical. A page or test that prints the whole old wildcard text (the
tutorial's `code/authority.md` and the gonk book's `ledger/your-own.md`) needs the new line when it takes this release;
a `contains` on the scope still matches. **No type change**, no wire change. **Vocabulary:** only `owl:versionInfo`.

**0.1.98** is the release of main after 0.1.97, and it exists because **0.1.97 on crates.io was published from the wrong
commit**: `ccf0cdb`, the head of the DRAFT vocabulary branch (ikigai-rs/ikigai-core PR 185), one unmerged commit on top
of the release commit `e7d21b5`. So the published 0.1.97 carries draft terms (`ik:principal`, `ik:holds`,
`ik:egressContext`, `ik:sharedWith`, `ik:maxEntryBytes`, `ik:regionCount` among them) and lacks PRs 186-190. **Those draft
terms are NOT part of the vocabulary**: they await PR 185's review, `/ns` never served them, and 0.1.97 is yanked. Take
0.1.98: it is 0.1.97 as merged (the family floor refusal above) plus five PRs merged on main after its release commit:
- **PR 186** (ledger [#1113](http://localhost:1062/l/default/item/1113)), tests only: `contract_vectors.json` gains the
  `core/hostile-terms` door (a hostile class and requires, control characters in summaries), and every door's Turtle is
  parsed back.
- **PR 187** (ledger [#1345](http://localhost:1062/l/default/item/1345)): a `%` in an endpoint id or input name is encoded
  as `%25` in the Meta Turtle face's endpoint and input node IRIs and in explain's `ik:answer`, so `to_turtle` no longer
  emits an IRI a parser refuses. New door `core/percent-names`; `deno/edge` and `python/guarded` change bytes.
- **PR 188** (ledger [#1352](http://localhost:1062/l/default/item/1352)): the same rule in the other NAME positions: plan
  var, input and argument IRIs, thread IRIs (`urn:kernel:cache`, `threads`, `dependents`), explain binding keys and
  validate's `sh:resultPath` (which now joins the catalog for a name like `a%41`). A plan id keeps every real `%XX` escape;
  only a bare `%` becomes `%25`, so no plan IRI that parsed before changes.
- **PR 189** (ledger [#1356](http://localhost:1062/l/default/item/1356)): an authored scope is one term in every face. The
  manifold's `ik:requires` and explain's `ik:requires`/`ik:lacks` use the catalog's rule: a `urn:`/`http(s)://` scope is
  escaped and then parsed, bracketed only when the escaped form is an IRI, and a literal otherwise.
- **PR 190** (ledger [#791](http://localhost:1062/l/default/item/791)): the floor memo degrades gracefully past its bound
  (a sweep evicts down to three quarters of it, so a round-robin over 4097 live endpoints misses a quarter of the time,
  not every time), and `escape_iri_fragment` writes hex directly (same bytes, about 7x faster).

**What a consumer observes:** Turtle faces that carried a bare `%` in a name or an unparseable scope now parse, with
`%25` in those IRIs and a literal for such a scope; a root with more than 4096 live endpoints re-describes far less
often. Contract digests,
contract IRIs and match IRIs do not move. **No type change**, no wire change. ikigai-vocab's core floor stays 0.1.91.
**Vocabulary:** only `owl:versionInfo` (0.1.97 → 0.1.98 against `/ns`, which was deployed from main and never served
the draft terms).

**0.1.99** carries one PR on top of 0.1.98, **PR 192** (ledger [#1351](http://localhost:1062/l/default/item/1351)):
`Description::validate` refuses a NAME no IRI can carry. DEL, the C1 controls, private use and the noncharacters (every
code point outside RFC 3987's `ucschar`) are legal in a Turtle `IRIREF`, so neither escaper encodes them, and an IRI
parser refuses them: an endpoint id or input name holding one was spelled into the endpoint node, the input nodes and the
contract IRI as it was, and oxttl refused the whole document. `validate` now returns `Error::InvalidArgument` naming the
field (`id`, `input name`) and the code point, for the id, every flat input name and every input name on an explicit
`ActionSpec`; the predicate is swept against `oxiri` over every code point so the two cannot drift. An authored `class`
or `requires` value is an IRI, not a name, and keeps degrading to a literal. **What a consumer observes:** a host that
calls `validate` now refuses such an endpoint at bind time; one that does not still emits the unparseable Turtle, since
`validate` stays opt-in. No encoding changes, so no endpoint node, contract IRI or digest moves. **No type change**, no
wire change. ikigai-vocab's core floor stays 0.1.91. **Vocabulary:** only `owl:versionInfo` (0.1.98 → 0.1.99).

**0.1.100** carries one PR on top of 0.1.99, **PR 194** (ledger [#1361](http://localhost:1062/l/default/item/1361)): a
NAME is encoded whatever it holds, so the emitters never write an unparseable document. The name escaper (now public as
`ikigai_core::encode_name`, which ikigai-vocab's `to_turtle` calls) also percent-encodes `[`, `]` and every code point
outside RFC 3987's `ucschar`, in an endpoint id, an input name, a door pattern, a thread name and an explain binding key:
`http://[::1]/x` is `urn:ikigai:endpoint:http://%5B::1%5D/x`. Before, those characters were spelled raw and the endpoint
node, the contract IRI, the match IRI and every document carrying them were refused by an IRI parser. An authored IRI (a
`class`, a `requires` scope, a plan id) keeps its brackets: `escape_iri_fragment` does not change. `Description::validate`
admits brackets, still refuses a non-`ucschar` name as the strict opt-in, and returns `Error::InvalidArgument` naming the
field for both of its refusals (the IRIREF one was `Error::Endpoint`). **What a consumer observes:** only names that
produced unparseable IRIs are respelled (a test sweeps every code point against the old rule), contract digests do not
move, and the lenient parse still accepts the raw spelling. The shared contract vectors gain a `core/bracket-names` door;
the Python and Deno faces must follow. ikigai-vocab's core floor moves to 0.1.100 (`encode_name`). **Vocabulary:** only
`owl:versionInfo`.

**0.1.101** carries one PR on top of 0.1.100, **PR 196** (ledger [#1390](http://localhost:1062/l/default/item/1390),
[#1391](http://localhost:1062/l/default/item/1391)): a NAME is one path segment of the IRI minted from it, so
`encode_name` also percent-encodes `#` (`%23`) and `?` (`%3F`), always. Before, a raw `#` moved the rest of a name into a
fragment and a `?` into a query: id `a#b#c`, or an input `x#y` under id `a#b`, made the Turtle and the contract IRI
unparseable, and id `a#b` parsed but was `urn:ikigai:endpoint:a` to anything that drops fragments, the same resource as
`a#c`. **This respells names that parsed before**, deliberately: an id `a#b` was `urn:ikigai:endpoint:a#b` and is now
`urn:ikigai:endpoint:a%23b`, and its input nodes, contract IRI and match IRI move with it. No literal endpoint id, input
name or door pattern in the ecosystem holds either character (surveyed). And a plan id sits inside a `urn:plan:` path,
where `[`, `]`, `#` and `?` are never legal, so ikigai-vocab's `plan::process_iri`, and every step, var, fork, input and
argument IRI built on it, spells the id through `encode_name`, keeping only a real `%XX` escape byte for byte (the ledger
#1352 read-back rule): `a[0]` was `urn:plan:a[0]`, which no IRI parser accepts, and is `urn:plan:a%5B0%5D`. No stored plan
id holds those characters (script names are lowercase single segments). `escape_iri_fragment` does not change: an
AUTHORED IRI (`class`, `requires`) keeps its brackets, fragment and query. **What a consumer observes:** contract digests
do not move (they cover the raw id), and the lenient parse still accepts the raw spelling. The shared contract vectors gain
a `core/hash-query-names` door, `hash-id` and `query-id` contracts, two patterns and five parses; the Python and Deno
faces must follow. **A patch, not a minor:** it respells only names nobody in the ecosystem uses, and a 0.2.0 would put
every consumer's `0.1.x` pin below a ceiling for that. ikigai-vocab's core floor moves to 0.1.101 (the behavior
`plan::process_iri` relies on; no new API). **Vocabulary:** only `owl:versionInfo`.

**0.1.102** carries six PRs on top of 0.1.101, from one backlog batch. Additive in the API (no signature changes); three
change what a caller observes. **PR 198** (ledger [#9](http://localhost:1062/l/default/item/9)): `Verb` derives
`PartialOrd`/`Ord` in declaration order (Source < Sink < Exists < Delete < Meta, also the discriminant order), so
`(id, verb)` keys a `BTreeSet`. **PR 199** (ledger [#439](http://localhost:1062/l/default/item/439)):
`Capability::satisfies(scope)`, the kernel's declared-scope predicate (`cap_satisfies`: exact for a plain scope, a
presence test under the prefix for a trailing `*`), public beside `allows`, which stays exact; both doc comments say which
one a host wants. **PR 200** (ledger [#16](http://localhost:1062/l/default/item/16)): `ActionQuery::want` / `want=`
compares media types, not strings: the essence case-insensitively, a parameter only when the want asks for it (a
declaration stating a different value is out, one stating none is in). Declared outputs are not canonicalized (that would
move contract digests). **PR 201** (ledger [#271](http://localhost:1062/l/default/item/271)): an action declaring no
inputs is trivially satisfiable in class-driven selection and ranks after every fitted match. **What a consumer
observes:** a typed `select_action` / `select_actions` / `urn:kernel:actions types=` now ends with every argument-free
action, the kernel's own `aliases`, `catalog`, `constraint`, `scheduler`, `topology` and `uncached` among them
(capability-filtered in `urn:kernel:actions`; `Kernel::select_action` has no capability axis), so a suite asserting an
exact typed list sees them. An action with only optional inputs is unchanged. **PR 202** (ledger
[#39](http://localhost:1062/l/default/item/39)): every `urn:kernel:*` operation is a trace node, served (`cache_hit`) or
computed (with `uncached` when not stored, `failed` when it fails on anything but capability); a denial is still recorded
once, and the constraint window is unchanged. **PR 203** (ledger [#28](http://localhost:1062/l/default/item/28)):
`urn:kernel:validate endpoint=` resolves the name where the request would, the kernel's operations ahead and then the
caller's chain (corridors, then the root unless severed), and its cached answer is keyed by the chain. ikigai-vocab's core
floor stays 0.1.101 (it uses none of this). **Vocabulary:** only `owl:versionInfo`.

**0.1.103** carries one PR on top of 0.1.102. **PR 206** (ledger [#271](http://localhost:1062/l/default/item/271),
option a): an action declaring no inputs is still satisfiable in class-driven selection, but it is offered only beside a
**fitted** match (an action whose required inputs are all typed and present), after every one of them. The rule runs after
the capability, verb and `want=` filters, so a fitted match the caller may not invoke unlocks nothing. **What a consumer
observes:** a typed query that fits nothing answers nothing again, as before 0.1.102, so `urn:agent:select
types=urn:no:Such` can say that no authorized action fits; a typed query with a fit keeps 0.1.102's answer (the fitted
matches, then the argument-free ones, the kernel's own among them). An empty present set is unchanged: no type filter. No
API change. ikigai-vocab's core floor stays 0.1.101 (it uses none of this). **Vocabulary:** only `owl:versionInfo`.

**0.1.104** carries eight PRs on top of 0.1.103. **PR 208**: docs and doctests only (the cache key's parts, a
`Description` on the wire wants a self-describing format, a transreptor's declaration is a cross product, a grammar
matches the shape and validates in `invoke`, the catalog names an endpoint by its description id, the chain's entry
node); no behavior change. **PR 209** (ledger [#527](http://localhost:1062/l/default/item/527)): a test pins that a host
corridor binding the same name as a confined space answers inside the confinement; gate-header notes. **PR 210**
(ledger [#91](http://localhost:1062/l/default/item/91), [#17](http://localhost:1062/l/default/item/17)): the
`urn:kernel:` prefix is the kernel's in any ASCII case (RFC 8141), the operation after it exact; and the catalog renders
each distinct description once and marks an endpoint node whose id several different descriptions share. **What a
consumer observes:** `URN:KERNEL:actions` is the manifold, not a root door; a catalog with a duplicated identical
description loses the duplicate. **PR 211** (ledger [#52](http://localhost:1062/l/default/item/52),
[#73](http://localhost:1062/l/default/item/73), [#369](http://localhost:1062/l/default/item/369),
[#967](http://localhost:1062/l/default/item/967), [#792](http://localhost:1062/l/default/item/792)): additive API,
`describe_entry` and `EntryDescription` (`#[non_exhaustive]`), `Kernel::canonical`, `Kernel::try_new` and
`try_with_sealed`, and `urn:kernel:uncached target=`. **PR 212** (ledger [#1583](http://localhost:1062/l/default/item/1583)):
shared capability vectors for the Python and Deno faces; tests only. **PR 213** (ledger
[#1579](http://localhost:1062/l/default/item/1579)): `Description` gains `contract_caching` (`UntilRebind` by default,
today's behavior; `MaxAge`; `Volatile`), honored wherever the kernel caches something derived from a description. It is
serde-skipped and out of `Description`'s equality, so JSON contracts and the catalog's dedup are unchanged. A new public
field on a struct that is not `#[non_exhaustive]`: a consumer building `Description` by a struct literal without
`..Default::default()` stops compiling, and none in the ecosystem does (checked 2026-10-17). **PR 214** (ledger
[#1734](http://localhost:1062/l/default/item/1734)): the cache decides admission before copying an answer, so an answer
it refuses is allocated once, not twice; what gets cached is unchanged. **PR 215** (ledger
[#1821](http://localhost:1062/l/default/item/1821)): the principal vocabulary. ikigai-vocab's core floor stays 0.1.101
(it uses none of this). **Vocabulary:** eight additive terms, `ik:BlindedPrincipal`, `ik:Credential`, `ik:Grant`,
`ik:authenticatedBy`, `ik:authMethod`, `ik:grantee`, `ik:scope` and `ik:notAfter`, plus `ik:Machine`'s comment and
`owl:versionInfo`; `/ns` needs a manual deploy after the publish.

**0.1.105** carries nine PRs on top of 0.1.104 (PR 217 to PR 225): the builtins' rename (ledger
[#11](http://localhost:1062/l/default/item/11)) and the ArgSpec shape (ledger
[#1547](http://localhost:1062/l/default/item/1547); design note
`ikigai-devtools/claude/research/argspec-shape-2026-10-17.md`). A PATCH on the lockstep line, on the 0.1.73 argument,
and the most breaking 0.1.x release so far: it is source compatible for every consumer in the ecosystem (no struct
literal of `ArgSpec` or `ActionSpec` exists outside core, checked 2026-10-17, and every builder keeps its signature), but
it changes what a consumer observes in ten places without any code of its own changing. Each is marked ⚠ below.

**The PRs.** **PR 217** (ledger [#11](http://localhost:1062/l/default/item/11)): the builtins' ids follow the crate's
naming convention (the table below). **PR 218**: one checker, `ActionSpec::check(&ProposedArgs) -> Vec<Violation>`;
`urn:kernel:validate` renders it, and each shape violation names its `sh:sourceConstraintComponent`. **PR 219** (ledger
[#15](http://localhost:1062/l/default/item/15), [#1853](http://localhost:1062/l/default/item/1853)): `InputGroup`
(exactly one, at least one, at most one, an optional `pipe` member) and `ArgSpec::needs`; kernel-cut and kernel-validate
declare and enforce them. **PR 220** (ledger [#497](http://localhost:1062/l/default/item/497),
[#387](http://localhost:1062/l/default/item/387), [#1731](http://localhost:1062/l/default/item/1731)): `ArgSpec::list`,
whose `one_of` and `class` apply per item and whose repeats are joined, and `ActionSpec::join_repeats`. **PR 221**
(ledger [#607](http://localhost:1062/l/default/item/607), [#358](http://localhost:1062/l/default/item/358),
[#708](http://localhost:1062/l/default/item/708)): open and envelope argument sets (`Arguments`), and per-value notes
(`ArgSpec::value`, `ValueNote`: a summary, producer-owned tags, the inputs a value needs). **PR 222** (ledger
[#41](http://localhost:1062/l/default/item/41), [#357](http://localhost:1062/l/default/item/357),
[#45](http://localhost:1062/l/default/item/45), [#301](http://localhost:1062/l/default/item/301)): the empty enumeration,
`ArgSpec::example`, `OutputFrom`. **PR 223** (ledger [#19](http://localhost:1062/l/default/item/19)): the kernel injects
a declared default. **PR 224** (ledger [#32](http://localhost:1062/l/default/item/32),
[#30](http://localhost:1062/l/default/item/30)): `ik:Stage`, and `ik:cap` is an IRI. **PR 225**: `ArgSpec` and
`ActionSpec` are `#[non_exhaustive]`, and the shared vectors gain the v2 contract rows and `validation_vectors.json`.

**Renamed** (PR 217): the builtins' ids are a short noun in `kebab-case` that agrees with the constructor's `snake_case`
name up to the separator.

| constructor | old id | new id |
| --- | --- | --- |
| `builtins::to_upper()` | `toUpper` | `to-upper` |
| `builtins::reverse_list()` | `reverseList` | `reverse-list` |
| `builtins::echo()` | `echo` | `echo` (unchanged) |

**The contract digest has two forms, chosen by content**: a contract using none of the new constructs keeps its
`ikigai:contract:v1` digest, so its contract IRI does not move; one using any of them (a group, `needs`, a list, an open
or envelope argument set, a value note, an empty enumeration, an example, `output_from`) is digested under
`ikigai:contract:v2`.

**What a consumer observes:**

- ⚠ **The shape features.** A contract can now say exactly-one-of, at-least-one-of and at-most-one-of
  (`InputGroup`, with the member a pipe fills), that an input needs another (`ArgSpec::needs`), that a value is a
  separated list (`ArgSpec::list(ListSeparator::…)`), that an action takes any name (`open_arguments`) or carries its
  fields in one input (`envelope`), what one `one_of` value means and needs (`ArgSpec::value`), examples of a lexical
  form (`ArgSpec::example`), and that the output type comes from an input or the origin (`OutputFrom`). Group members
  are declared optional, so a reader that predates groups sees the looser contract, never a false refusal. What changes
  unasked: `urn:kernel:validate` (and `ActionSpec::check`) reports group, dependency, list-item, repeat and
  empty-enumeration violations on contracts that declare them, and kernel-cut and kernel-validate declare them, so
  validate no longer blesses an empty cut or validate call, and a bare `sink urn:kernel:cut` is refused instead of
  cutting the empty thread (ledger [#1853](http://localhost:1062/l/default/item/1853)); both given is
  `InvalidArgument`.
- ⚠ **The default prefill.** A declared default is injected by the kernel before dispatch, as the inline argument a
  caller spelling it out would send, and BEFORE the request's identity is taken: the call with or without the default
  spelled out is one request and one cache entry. Never on `Meta`; an undeclared `Exists` takes `Source`'s defaults. A
  caller's value always wins, an empty one included. The kernel's own operations and the cache probe (`is_cached_in`,
  `urn:kernel:cached`) prefill the same way, and `DEFAULTED_NOTE` (`defaulted`) names the filled inputs on the trace.
  An endpoint that answered `MissingArgument` for an omitted defaulted input now reads the default (no test in the
  ecosystem asserted the old answer, checked 2026-10-17). `ArgSpec::default_value` takes `impl Into<DefaultValue>`:
  `&str` and `String` still work; a `bool` or an integer records its lexical form and, when the input declares no
  class, its XSD datatype.
- ⚠ **`"one_of": []` means "accepts no value".** An empty enumeration used to be the same as none (any value).
  `ArgSpec::one_of` with an empty list now sets the enumeration (`ArgSpec::is_enumerated`), the wire writes
  `"one_of": []` (an absent `one_of` stays open-valued), the checker refuses every value of it, and
  `urn:kernel:actions` does not offer an action whose required input, or every member of a required group, accepts
  nothing. A module that builds a `one_of` from configuration and finds none configured now says so truthfully; before,
  that input accepted anything.
- ⚠ **A duplicated argument key is refused at decode.** A `Request` whose arguments repeat a name fails to decode, in
  JSON and on the postcard wire, where serde's map used to keep the last value silently (ledger
  [#1731](http://localhost:1062/l/default/item/1731)). No valid encoding changes. The checker joins a list argument's
  repeats with its canonical separator and reports a repeat of any other name as `given twice`, once; `validate` used
  to keep the first value while the engine kept the last (ledger [#387](http://localhost:1062/l/default/item/387)).
  kernel-actions' `types` and kernel-explain's `scopes` are comma-or-whitespace lists.
- ⚠ **`ik:cap` is now an IRI.** Its range moves from `xsd:string` to `rdfs:Resource`, so the JSON-LD context coerces
  `cap` to `@id`: a JSON or YAML route table's `cap` string now expands as an IRI, and a Turtle table authors
  `ik:cap <urn:cap:…>`. A host needs a route loader that reads both forms: ikigai-cli 0.1.64 (ledger
  [#30](http://localhost:1062/l/default/item/30) step 1, on crates.io). A loader older than that reports a route whose
  caps include an IRI as having NO cap, so the server's default capability applies (design note 4.2): do not run an
  unlocked build of an older cli against this vocabulary.
- ⚠ **`ik:Stage`.** The new superclass of `ik:Step` and `ik:Fork`; the domains of `ik:binds`, `ik:mapOver` and
  `ik:forkOf` move to it, so a fork can bind a name, be mapped over and be a fork's branch, and asserting one of those
  on a fork no longer entails that the fork is an `ik:Step`. `ik:order` stays domain-free (it is also a route's
  priority). `shapes.ttl`'s stage property shapes move to `urn:ikigai:shape:stage:*`, listed by both the step and the
  fork shape. No existing plan graph changes.
- ⚠ **`to-upper` and `reverse-list`.** Both the `Endpoint::name()` and the `Description::id` move. Nothing resolves by
  an id, so every bound IRI answers as before, but the id is what the MCP projection turns into a tool name
  (`toUpper__source` becomes `to-upper__source`), what `Meta` and the catalog report (`ik:id "to-upper"`), and what an
  action IRI carries (`urn:ikigai:endpoint:to-upper:action:source`). Anything matching on the old ids or tool names
  breaks; there is no alias, because an id is not an IRI. ikigai-fn's `urn:fn:toUpper` is its own and unchanged here.
  The docs' example IRI is now `urn:example:to-upper`.
- ⚠ **`is_auto_invocable` now reads the Source action** (through `action_specs()`, both authoring forms) instead of
  the flat `inputs`, and counts an exactly-one or at-least-one group as a required slot, as `spec_satisfiable` does. A
  transreptor that declares its inputs per verb, with a required Source input other than `content` or `as` (or such a
  group with neither among its members), was auto-selected before and is not now.
- ⚠ **`Description::validate`'s new refusals.** It refuses, each as `InvalidArgument` naming the field: a group of
  fewer than two members, or naming an undeclared input, a binding, a required input or one with a default; a group's
  `pipe` that is not a member, or on a Sink or Delete that is not `content`; an envelope whose carrier is not a declared
  by-value input; an `output_from` naming an undeclared input; a default on a binding or a required input, or one its
  own contract refuses; an example its own contract refuses; a `needs` naming an undeclared input or itself; a value
  note for a value outside `one_of`, or needing an undeclared input; a dependency (`needs` on the input, or on its
  default value) beside a default. The kernel does not call `validate` at bind; ikigai-conformance's DECLARATIONS check
  does, so a module whose contract trips one of these fails conformance at its next lock update.
- ⚠ **The contract IRIs that move.** Under the dual digest, the four kernel operations that now use a v2 construct
  move: **kernel-cut** and **kernel-validate** (groups, and validate's `endpoint` needs `verb`), **kernel-actions** and
  **kernel-explain** (list arguments). Every other kernel operation's contract IRI, and every existing contract that
  adopts nothing, keeps its v1 IRI.

Also: `ArgSpec` and `ActionSpec` are `#[non_exhaustive]` (a field added later is never a flag day again; reads and
assignments still compile), and a struct literal of either outside core stops compiling. New public API: `ProposedArgs`,
`Violation`, `ViolationKind`, `ViolationPath`, `InputGroup`, `GroupKind`, `ListSeparator`, `Arguments`, `ValueNote`,
`OutputFrom`, `DefaultValue`, `ActionSpec::check`, `join_repeats`, `pipe_slots` and `excluded_by_groups`.
ikigai-vocab's core floor rises to 0.1.105: its `to_turtle` emits the new terms. **Vocabulary:** additive terms
`ik:InputGroup`, `ik:group`, `ik:groupKind`, `ik:member`, `ik:pipe`, `ik:needs`, `ik:listSeparator`, `ik:valueNote`,
`ik:tag`, `ik:openArguments`, `ik:envelope`, `ik:enumerated`, `ik:example`, `ik:outputFrom`, `ik:Origin`, `ik:Stage`;
the domains of `ik:binds`, `ik:mapOver` and `ik:forkOf` move to `ik:Stage`; `ik:cap`'s range becomes `rdfs:Resource`
(context `@id`); `ik:default`'s comment says the kernel injects it; `owl:versionInfo`. `/ns` needs a manual deploy after
the publish.

**Migrating to 0.1.105.**

1. Bump `ikigai-core` and `ikigai-vocab` to `"0.1.105"` (and ikigai-conformance and the cli crates when their adopting
   releases are out). Nothing you wrote stops compiling unless you built an `ArgSpec` or `ActionSpec` with a struct
   literal: use `ArgSpec::new(..)` and the builders.
2. Run your tests. What can change without an edit:
   - a declared default now arrives in the invocation; a test asserting `MissingArgument` for an omitted DEFAULTED
     argument now sees the default (none exist in the ecosystem today);
   - a request whose arguments repeat a name is refused at decode; the engine and validate refuse a repeated non-list
     name;
   - `to-upper` and `reverse-list` are core's builtin ids;
   - `urn:kernel:validate` reports group and dependency violations on contracts that declare them;
   - `Description::validate` (and so conformance's DECLARATIONS) refuses the declarations listed above.
3. Where you declare a piped-or-named intake as two optional inputs (or one required one): declare both optional and
   add `.group(InputGroup::exactly_one([..]).pipe(<the piped one>))`.
4. Where a value is a separated list: `.list(ListSeparator::…)`, and keep `one_of` and `class` (they now apply per
   element).
5. Where you parse meaning out of another crate's summary prose: read `values` (tags, needs, summaries).
6. Where you waived `Check::Outputs` for a pass-through: declare `output_from(..)` and delete the waiver; grep
   `opt_out_check(.., Check::Outputs` in your repo.
7. Where a value has a lexical form a fixture was supplying: `.example(..)`.
8. Route tables: author `ik:cap <urn:cap:…>` as an IRI (Turtle); JSON and YAML tables need no edit. Needs ikigai-cli
   0.1.64 or later.
9. Optional: delete your hand-applied default fallbacks; the kernel applies the declared default.

**0.1.106** carries one PR on top of 0.1.105, **PR 227** (ledger [#1547](http://localhost:1062/l/default/item/1547), a
follow-up: Brian's option (b) of 2026-10-18, which amends the design note's section 1.10). One behavior change.

- ⚠ **A default on an OPTIONAL binding.** 0.1.105's `Description::validate` refused a default on every binding ("a
  binding never has a default"), and three modules declare exactly that for a name segment their grammar can omit:
  ikigai-ledger's `{ledger}` (`…:items` is `…:default:items`), gonk's `ledger`, `op` and `name`, and ikigai-org's
  `{period}`. Now a binding that is optional (`.binding().optional()`, or `.binding().default_value(..)`, since a
  default already implies optional) may declare one, held to its `one_of` and class like any default, and a REQUIRED
  binding with a default is still refused. The kernel fills the binding: when the matched name leaves that segment out,
  the endpoint's `inv.bindings` carries the declared default, from the same per-endpoint floor memo as the by-value
  defaults (the same verb rule, no extra `describe()`), and the `defaulted` trace note names it after the by-value
  arguments. **The cache identity does not change.** `Request::id()` is the target and the arguments; the bindings
  were never in it, since the grammar derives them from the target. So a filled binding moves no key, and the short and
  the spelled-out name stay two requests and two cache entries, as they were on 0.1.105 for ledger, whose grammar
  already inserts `default` itself. One identity for both is a rewrite: an alias, or a space reporting
  `Resolved::canonical`. Pins: `kernel::tests::an_omitted_optional_binding_is_filled_from_its_default`,
  `kernel::tests::a_filled_binding_changes_no_identity`, `describe::tests::validate_refuses_a_default_the_kernel_could_not_honor`
  (crates/ikigai-core/src).

No API changes, and no contract digest moves: `default` was already a v1 field on every input, bindings included.
**Vocabulary:** `ik:default`'s comment states the binding case; the JSON-LD context is unchanged; `owl:versionInfo`.
`/ns` needs a manual deploy after the publish. ikigai-vocab's core floor stays 0.1.105 (it uses nothing new).

**Migrating to 0.1.106.** Bump `ikigai-core` and `ikigai-vocab` to `"0.1.106"`. A module whose optional segment
declares a default now passes `validate` (and conformance's DECLARATIONS once conformance stops refusing it), and needs
no other edit: a grammar that already fills the binding itself (ledger's) keeps doing so, and the kernel's fill is a
no-op for it.

**0.1.107** carries one PR on top of 0.1.106, **PR 229** (ledger [#1884](http://localhost:1062/l/default/item/1884)): a
performance fix with no behavior change to what is served.

- **The cache-status probe no longer resolves a name the kernel has served.** 0.1.105's `Kernel::is_cached_in`
  prefilled the declared defaults by resolving a `Meta` for the target, because the per-endpoint floor memo that holds
  them is keyed by the endpoint's allocation and only a resolution produces one. A mount answers a `Meta` resolution
  by asking its peer (ledger [#1146](http://localhost:1062/l/default/item/1146)), and ikigai-cli's `Resolver::issue_as`
  probes before every read, so every hot mounted read paid one peer round trip again, the one ledger
  [#1577](http://localhost:1062/l/default/item/1577) had removed. Now the issue path records, per name, verb and chain,
  the defaults it has just prefilled from, kept as long as the description's `ContractCaching` allows (never, for a
  volatile contract), and cleared with the floor memo by a cut of `urn:kernel:bindings`. The probe prefills from that
  record and resolves a `Meta` only for a name not served in that chain since the bindings changed. Only the issue path
  writes it, so the probe keys a request exactly as the last served read of that name was keyed; a peer's changed
  default reaches the probe with the next served read. A `Meta` probe prefills nothing. Pins:
  `kernel::tests::a_hot_mounted_read_does_not_ask_the_peer_from_the_cache_probe`,
  `kernel::tests::the_probe_keys_a_mounted_read_as_the_issue_path_served_it`,
  `kernel::tests::the_probe_memo_honors_the_contract_caching_bound` (crates/ikigai-core/src).

No API changes, and no contract digest moves. **Vocabulary:** `owl:versionInfo` only; `/ns` needs a manual deploy after
the publish. ikigai-vocab's core floor stays 0.1.105.

**Migrating to 0.1.107.** Bump `ikigai-core` and `ikigai-vocab` to `"0.1.107"`; nothing else changes. ikigai-cli's
`the_cache_probe_asks_a_mounts_peer_once_per_resolver_read` counts one `Meta` per resolver read on 0.1.106 and will
count one for all of them once its lock reaches 0.1.107.

**0.1.108** carries five PRs on top of 0.1.107 (ledger [#1546](http://localhost:1062/l/default/item/1546) and
[#200](http://localhost:1062/l/default/item/200), step 1 of the retry-authority design: devtools
`claude/research/retry-authority-2026-10-18.md`, every recommendation taken on 2026-10-18). All additive: one minor, no
breaking change, and nothing changes for a kernel or a module that adopts none of it.

- **PR 231, failure classes.** `FailureClass` (`#[non_exhaustive]`): `transient`, `retry-after`, `over-budget`, `denied`,
  `refused`, `permanent`, `unknown`, each a retry rule; `Error::class()` is a pure function of the variant. Four new
  variants: `RetryAfter { delay: Option<Duration>, detail }`, `OverBudget { detail }`, `Refused(String)` and
  `Unsupported { verb: Option<Verb>, detail }` (a verb the target does not answer, or a missing host facility, so an
  edge can answer 405 or 501). `Endpoint` is `unknown`, `DepthExceeded` `permanent`. `Error::retry_after_millis()` is
  the delay rounded up, the wire and display form. `is_transient()` keeps its meaning: `RetryAfter` is not transient,
  so an overlay built before it treats a rate limit as permanent, the safe reading.
- **PR 232, idempotence.** `Verb::is_idempotent()`: Source, Exists, Meta and Delete, as RFC 9110 has it. The
  transports' stricter replay rule (no Delete after a read-phase failure) is stated beside it as a rule for a narrower
  situation.
- **PR 233, declaration.** `ActionSpec.failures` and the flat `Description.failures` (`Failures::Unstated` or
  `Only(..)`), the `fails(..)` builders and `ActionSpec::admits_failure`, the one predicate (implied: `permanent`
  always, `denied` beside a `requires`). Stated classes join the v2 contract digest last and only when stated, so **an
  action that states nothing keeps its contract IRI** (the contract vectors gained rows and changed none). The kernel
  notes `undeclared-failure=<class>` on the trace of a failure its action's declaration does not admit, and never
  rewrites the error. Vocabulary: `ik:mayFail` (no domain), `ik:FailureClass` and seven individuals,
  `ik:TransientFailure` … `ik:UnknownFailure`, emitted on the endpoint and contract nodes; `ikigai_vocab::failure_class_iri`.
- **PR 234, the retry budget and the run deadline.** The ceiling is the capability grant `urn:cap:retry:<n>`
  (`cap_retry`, `RetryLimits`), monotone and clamped to the host's ceiling as `urn:cap:store:budget:<ms>` is;
  `Kernel::with_retry_budget(base, ceiling)` opts a host in. The count is ONE shared `RetryBudget` pool per resolution
  tree, carried in the new `IssueContext` through every sub-request as the depth is and narrowed at each to what its
  capability is entitled to; `Invocation::retry_budget`, `with_retries`. The same context carries the run's deadline
  (`not_after`), minted by a door (`Kernel::issue_with_context`, `issue_traced_with_context`), read by an endpoint
  (`Invocation::not_after`, `time_left`) and only ever shortened (`with_not_after`); the kernel does not enforce it. The
  new seam is `Issuer::issue_in_context`; its default drops the context, as `issue_at_depth`'s drops the depth. **With
  no retry budget configured there is no pool** (decision 5): every overlay keeps its own `attempts`.
- **PR 235, vectors.** `crates/ikigai-vocab/tests/vectors/failure_class_vectors.json`: per variant its kind, class,
  transient flag, display form and rounded-up delay as core computes them, beside the decided wire v9 tag and HTTP edge
  status and `Retry-After` rule (Timeout 504, OverBudget 422, Refused 502, DepthExceeded and Endpoint 500, RetryAfter
  429), for the wire suite, the edge and the Python and Deno faces to pin.

One deviation from the note: a sub-request whose capability lacks the retry grant gets min(what is left, its own
entitlement), which is the host's base, rather than an empty pool. With a base of 0, the setting for a host that grants
retries, that is the note's empty pool; the literal rule would make two equal capabilities behave differently by how
they were reached. Pins: `error::tests::the_new_variants_are_never_transient_and_each_has_its_class`,
`verb::tests::idempotence_is_every_verb_but_sink`, `run::tests::a_child_pool_spends_from_its_parent_and_refunds_on_failure`
(crates/ikigai-core/src); `tests/failure_declarations.rs`, `tests/retry_budget.rs`.

**Vocabulary:** the terms above, the JSON-LD context regenerated, `owl:versionInfo`. `/ns` needs a manual deploy after
the publish. ikigai-vocab's core floor moves to 0.1.108 (it reads the new fields and `FailureClass`).

**Migrating to 0.1.108.** Bump `ikigai-core` and `ikigai-vocab` to `"0.1.108"`; nothing else is required. A crate that
matches `Error` exhaustively already has a wildcard arm (`#[non_exhaustive]`); the four new variants reach it. To adopt:
refuse a bound with `OverBudget` instead of `Timeout` or `InvalidArgument`, a known delay with `RetryAfter`, an
origin's 401/403 with `Refused`, an unanswered verb or a missing facility with `Unsupported`; read `class()` instead of
`is_transient()` where the difference matters; declare `fails(..)` with the next conformance adoption. The wire carries
the new variants as `Endpoint(display)` until wire v9.

**0.1.109** carries one PR on top of 0.1.108: dynamic spaces, version one (ikigai-rs/ikigai-core PR 237, ledger
[#2006](http://localhost:1062/l/default/item/2006); design in devtools `claude/briefs/ikigai-core-dynamic-spaces-2006.md`).
All additive: nothing changes for a kernel or a module that does not use it.

- **`Threaded { inner, thread }`**: a space that resolves through `inner` and makes every answer it serves depend on
  `thread`, so cutting that thread invalidates everything the space served. `Threaded::session(id, inner)` names a
  per-session space and its thread `urn:iki:space:session:{id}`; ending the session is cutting it.
- **`DynamicSpace::new(name, declaration_iri, registry)`**: a space the host places in its arrangement, whose doors come
  from a declaration resource (Turtle in the `ik:` arrangement vocabulary) and change when that resource does.
  `install_topology` always; `install`, `refresh` and `drive` behind the `declare` feature. A change is checked before
  it binds (build's refusals, a refusal of new sealing levels, then an optional host `SpaceCheck`); a refused change
  keeps the old doors and is reported. A successful one swaps the inner space, cuts the space's own thread
  `urn:iki:space:dynamic:{name}` (every answer the old doors served goes) and calls `bindings_changed`. The space starts
  empty and says why when it has no valid declaration. Its status is a door on the space itself,
  `urn:iki:space:dynamic:{name}:status` (text/plain and `as=text/turtle`, uncacheable). A dynamic space keeps a FIXED
  name: `Space::id`'s doc now says a space whose doors change may keep one name only if it cuts what it served.
- **Topology**: `SpaceKind::Dynamic { declaration }` renders `ik:DynamicSpace ; ik:declaration <…> ; ik:space <inner>`;
  `from_turtle` parses it and `build` refuses it as a node of a declaration (`DeclarationError::Dynamic`). Both enums
  are `#[non_exhaustive]`, so a consumer's wildcard arm receives the new variant.

Known limits, filed: under a narrowed capability `drive` does not hear a change to a declaration served uncacheable
(the listener authority rule; ledger [#2048](http://localhost:1062/l/default/item/2048)), so a host drives it under
root for now; the status door is not in the topology ([#2049](http://localhost:1062/l/default/item/2049)). The finer
cut, only the names a change removed, is [#2034](http://localhost:1062/l/default/item/2034). Pins: `tests/dynamic.rs`
(15 tests under the `declare` feature).

**Vocabulary:** `ik:DynamicSpace`, `ik:declaration`, and the status terms `ik:inForce`, `ik:installs` and
`ik:refusal`; the JSON-LD context regenerated; `owl:versionInfo`. `/ns` needs a manual deploy after the publish.
ikigai-vocab's core floor stays 0.1.108 (its code reads nothing new).

**Migrating to 0.1.109.** Bump `ikigai-core` and `ikigai-vocab` to `"0.1.109"`; nothing else is required. A host that
wants a dynamic space builds a `Registry` of the endpoints a declaration may bind, places `DynamicSpace::new(..)` in its
arrangement, installs once at start, and spawns `drive` under a capability holding `urn:cap:kernel:listen` and read on
the declaration.

**0.1.112** exports `ikigai_core::escape_literal` (escaped contents) and
`ikigai_core::turtle_literal` (a complete quoted Turtle string literal). Modules can
write string literals without adding an RDF dependency. Both use core's existing
`STRING_LITERAL_QUOTE` escaping: backslash, double quote, LF and CR are escaped;
tabs and non-ASCII characters remain unchanged. Core's own Turtle output is unchanged.
Doctests and `tests/turtle_literal.rs` pin exact bytes and parser round trips.

This patch also includes PR 245's refusal of unsupported response faces across kernel
operations. The workspace keeps its lockstep version; no vocabulary terms change.

**Migrating to 0.1.112.** Bump `ikigai-core` and `ikigai-vocab` to `"0.1.112"`.
Consumers writing Turtle can use `turtle_literal(value)` directly in an object position,
or `escape_literal(value)` inside quotes they provide themselves.

**0.1.111** carries three PRs on top of 0.1.110, all additive:

- **Turtle faces for `urn:kernel:scheduler` and `urn:kernel:constraint`** (ikigai-rs/ikigai-core PR 243, for the UI
  book's kernel inspector, ledger [#1800](http://localhost:1062/l/default/item/1800)). `as=text/turtle` on either now
  answers a graph over the same rows as the text face, so the two cannot disagree. The scheduler is one
  `ik:Scheduler` node with typed properties for the rows the kernel knows (backend, worker threads, active, spawned
  and completed tasks), and an `ik:Reading` (label, value and position) for any other row, so nothing a reporter says is
  dropped. The constraint window is an `ik:ConstraintWindow` with one `ik:ConstraintTarget` per ranked target, the same
  top five as the text face. Both still need `urn:cap:kernel:inspect` and are still uncacheable; any other `as` is
  refused. One text-face change: constraint ties now break by target name, so the order is the same in every process.
  `SchedulerReporter` is unchanged.
- **Alias attribution checks the hop** (PR 241): `AliasTable::record_unresolved` ignores a hop that does not belong to
  this table, where an empty table panicked and a re-sorted one counted a miss against the wrong rule.
- **The plan/script split, documented** (PR 242, ledger [#2087](http://localhost:1062/l/default/item/2087)): the
  vocabulary and crate docs say that `urn:plan:{name}` names the plan graph, `urn:script:{name}` stores the plan and
  `urn:script:{name}:result` runs it, and a test keeps the retired spelling from coming back.

**Vocabulary:** 21 new terms (`ik:Scheduler`, `ik:Reading`, `ik:ConstraintWindow`, `ik:ConstraintTarget` and their
properties); the JSON-LD context regenerated; `owl:versionInfo`. `/ns` needs a manual deploy after the publish.

**Migrating to 0.1.111.** Bump `ikigai-core` and `ikigai-vocab` to `"0.1.111"`; nothing else is required.

**0.1.110** carries one PR on top of 0.1.109: views, a declared alias whose target resolves from the root
(ikigai-rs/ikigai-core PR 239, ledger [#2061](http://localhost:1062/l/default/item/2061); found when gonk's views arc,
[#2006](http://localhost:1062/l/default/item/2006) arc 2, stopped at its premise check). All additive: an existing
alias behaves exactly as before.

- **`ResolveAt { Child, Root }`** (`#[non_exhaustive]`, `Child` the default) on an alias rule:
  `AliasTable::exact_at_root`, `prefix_at_root` and `rule_at(kind, from, to, at)`; the text form takes an optional
  fourth field, `root`. A child rule resolves its rewritten name in the alias's own child, as every rule did before. A
  ROOT rule answers through a forwarding endpoint (`alias-view`) that re-issues the rewritten name as a sub-request in
  the invocation's scope, under the caller's own capability: a view grants nothing, and a host that places the alias
  last in its arrangement keeps a view from standing in for any name it already answers.
- **Cache:** a view is its own entry, depending on the target's threads (and, inside a `DynamicSpace` or `Threaded`,
  on the space's thread); no canonical name is reported, so the view and its target do not share an entry.
- **Declarations:** `TopologyRule` gains `at` (the struct is `#[non_exhaustive]`), rendered as `ik:resolveAt "root"` on
  an `ik:RewriteRule`; `declare::build` refuses a root-rule self-loop, cycle or over-long chain, naming the rule.
- **Docs:** `Alias` now says an alias resolves only in its child, and only `Kernel::with_aliases` rewrites before root
  resolution.

Known gap, filed: a view is invisible to discovery (its `Meta` describes the forwarder, and the catalog does not list
view names; ledger [#2065](http://localhost:1062/l/default/item/2065)). Pins: `tests/root_alias.rs` (9 tests).

**Vocabulary:** `ik:resolveAt`; the JSON-LD context regenerated; `owl:versionInfo`. `/ns` needs a manual deploy after
the publish. ikigai-vocab's core floor stays 0.1.108 (its code reads nothing new).

**Migrating to 0.1.110.** Bump `ikigai-core` and `ikigai-vocab` to `"0.1.110"`; nothing else is required. To declare a
view, add `ik:resolveAt "root"` to an `ik:RewriteRule`, or build it with `exact_at_root` / `prefix_at_root`.
