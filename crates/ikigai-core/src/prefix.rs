//! The consulted-prefix SHADOW (ledger #4984, stage 1 of ledger #548;
//! `docs/design/consulted-prefix-key.md`): for every kept answer, the prefix of its
//! resolution chain it was a function of, and what a key on that prefix would have
//! shared. Measured beside the real key and never used: no lookup, store or answer
//! changes. Off by default ([`Kernel::with_prefix_shadow`](crate::Kernel::with_prefix_shadow)).
//!
//! An answer's `R` is a count of members in [`consulted`](crate::Scope) order (the
//! host's corridors innermost first, then the levels, then the confined corridors,
//! then the root). It is the greatest of:
//!
//! - its own resolution's: the position of the member that answered, plus one;
//! - each sub-answer's, RE-BASED onto this chain: a sub-request runs in the resolved
//!   scope (the level stack replaced, or a confinement on it), so its positions are not
//!   this chain's. Each member of the sub-answer's prefix is tagged with its position
//!   here ([`rebase`]); a member this chain does not have contributes nothing.
//!
//! An answer is EXACT (needs the whole chain) when its own resolution or any
//! sub-request's missed, when a sub-answer was EXACT or its issuer could not say, when
//! it read its chain through selection, and for a `Meta` or a chain-reading kernel
//! operation.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::cache::CacheKey;
use crate::space::{MemberId, Scope};

/// What one computation consulted of the chain it was ISSUED in: the first `r` members,
/// or the whole chain when `exact`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reached {
    pub(crate) r: usize,
    pub(crate) exact: bool,
}

impl Reached {
    /// The whole chain.
    pub(crate) const EXACT: Reached = Reached { r: 0, exact: true };

    /// The members a parent re-bases this by: the chain's first `r`, or `None` when
    /// the answer needs the whole chain.
    pub(crate) fn members(self, scope: &Scope) -> Option<std::sync::Arc<[MemberId]>> {
        if self.exact {
            return None;
        }
        let mut ids = scope.member_ids();
        ids.truncate(self.r);
        Some(ids.into())
    }
}

/// What an invocation's sub-answers consulted, each as members of the chain the
/// sub-request was issued in (the invocation's resolved scope, or a confinement of it).
#[derive(Debug, Default)]
pub(crate) struct Consulting {
    pub(crate) members: Vec<MemberId>,
    pub(crate) exact: bool,
}

impl Consulting {
    /// Fold one sub-answer's report in: its members, or EXACT when it had none to give.
    pub(crate) fn absorb(&mut self, consulted: Option<&[MemberId]>) {
        match consulted {
            None => self.exact = true,
            Some(members) => {
                for member in members {
                    if !self.members.contains(member) {
                        self.members.push(member.clone());
                    }
                }
            }
        }
    }

    /// This computation's `Reached` in `chain` (the chain its request was issued in),
    /// its own resolution having answered at `own` members (`None`: it missed, or is
    /// a face that needs the whole chain).
    pub(crate) fn reached(&self, own: Option<usize>, chain: &[MemberId]) -> Reached {
        match own {
            Some(own) if !self.exact => Reached {
                r: own.max(rebase(chain, &self.members)),
                exact: false,
            },
            _ => Reached::EXACT,
        }
    }
}

/// The greatest position (one-based) in `chain` of any of `members`; `0` when none of
/// them is on it. A member on the chain twice is tagged with its later position, the
/// longer prefix, so the result is never short.
pub(crate) fn rebase(chain: &[MemberId], members: &[MemberId]) -> usize {
    members
        .iter()
        .filter_map(|member| chain.iter().rposition(|id| id == member))
        .map(|at| at + 1)
        .max()
        .unwrap_or(0)
}

/// What the consulted-prefix shadow measured (ledger #4984), from
/// [`Kernel::prefix_shadow_counts`](crate::Kernel::prefix_shadow_counts). Every count is
/// over the answers the kernel KEPT (stored under the chain's key or the leaf key)
/// since it was built.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PrefixShadowCounts {
    /// Kept answers recorded.
    pub kept: u64,
    /// Of those, the ones that needed their whole chain (EXACT): a miss on the way, a
    /// selection, a `Meta`, a sub-answer that was EXACT or could not say.
    pub exact: u64,
    /// Kept answers whose prefix key had already been recorded under ANOTHER whole-chain
    /// key: an answer a key on the consulted prefix would have shared.
    pub shared: u64,
    /// The sum over kept answers of the members their answer was a function of (`R`;
    /// the whole chain for an EXACT one).
    pub consulted_members: u64,
    /// The sum over kept answers of their chain's length, the root counted.
    pub chain_members: u64,
    /// Distinct whole-chain keys recorded.
    pub whole_keys: u64,
    /// Distinct prefix keys recorded: `whole_keys - prefix_keys` entries a prefix key
    /// would not have held.
    pub prefix_keys: u64,
    /// Kept answers not recorded because the shadow's table was full
    /// ([`SHADOW_KEYS`] whole keys); a hit on such an answer counts as EXACT.
    pub untracked: u64,
}

/// The most whole-chain keys the shadow remembers an `R` for. Past it, a newly kept
/// answer is counted in `untracked` and nothing more: the shadow is a measurement, and
/// must not grow without bound beside a bounded cache.
pub const SHADOW_KEYS: usize = 1 << 16;

/// A prefix key: the request, the capability and the prefix's fingerprint.
type PrefixKey = (crate::request::RequestId, u64, u64);

#[derive(Default)]
struct State {
    /// Each kept answer's `Reached`, by its whole-chain key: what a later hit on that
    /// entry reports to the request that issued it.
    reached: HashMap<CacheKey, Reached>,
    /// For each prefix key, the whole-chain fingerprints it was recorded under.
    prefixes: HashMap<PrefixKey, Vec<u64>>,
    counts: PrefixShadowCounts,
}

/// The shadow's table, one per kernel that turned it on.
#[derive(Default)]
pub(crate) struct PrefixShadow {
    state: Mutex<State>,
}

impl PrefixShadow {
    /// Record a kept answer: `key` is its whole-chain key, `scope` the chain its
    /// request was issued in, `grants` whether the kernel declared host grants (then
    /// the prefix key also holds whether the chain is confined; see
    /// [`Scope::prefix_fingerprint`]).
    pub(crate) fn record(&self, key: CacheKey, scope: &Scope, reached: Reached, grants: bool) {
        let length = scope.member_count();
        let (r, prefix) = if reached.exact {
            // An EXACT answer's prefix is its whole chain: its own key, apart from every
            // prefix fingerprint by a tag no prefix hashes.
            (length, exact_prefix(key.scope))
        } else {
            (reached.r, scope.prefix_fingerprint(reached.r, grants))
        };
        let mut state = self.state.lock().expect("prefix shadow lock");
        let state = &mut *state;
        if !state.reached.contains_key(&key) && state.reached.len() >= SHADOW_KEYS {
            state.counts.untracked += 1;
            return;
        }
        state.counts.kept += 1;
        state.counts.exact += u64::from(reached.exact);
        state.counts.consulted_members += r as u64;
        state.counts.chain_members += length as u64;
        if state.reached.insert(key, reached).is_none() {
            state.counts.whole_keys += 1;
        }
        let wholes = state
            .prefixes
            .entry((key.request, key.capability, prefix))
            .or_default();
        if wholes.is_empty() {
            state.counts.prefix_keys += 1;
        }
        if wholes.iter().any(|whole| *whole != key.scope) {
            state.counts.shared += 1;
        }
        if !wholes.contains(&key.scope) {
            wholes.push(key.scope);
        }
    }

    /// The `Reached` stored with the entry under `key`, for a hit on it: never a
    /// re-traversal. `None` when the shadow did not record it (kept before the table
    /// filled, or stored by a host through the public cache).
    pub(crate) fn stored(&self, key: &CacheKey) -> Option<Reached> {
        self.state
            .lock()
            .expect("prefix shadow lock")
            .reached
            .get(key)
            .copied()
    }

    pub(crate) fn counts(&self) -> PrefixShadowCounts {
        self.state.lock().expect("prefix shadow lock").counts
    }
}

/// An EXACT answer's prefix fingerprint: its whole chain's, under a context no prefix
/// fingerprint uses.
fn exact_prefix(whole: u64) -> u64 {
    let mut hasher = blake3::Hasher::new_derive_key("ikigai.consulted-prefix.exact.v0");
    hasher.update(&whole.to_le_bytes());
    u64::from_le_bytes(
        hasher.finalize().as_bytes()[..8]
            .try_into()
            .expect("8 bytes"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iri::Iri;

    fn level(name: &str) -> MemberId {
        MemberId::Level(Iri::parse(name).unwrap())
    }

    #[test]
    fn rebase_takes_the_greatest_tag_and_ignores_members_the_chain_lacks() {
        let chain = vec![level("urn:l:n1"), level("urn:l:n2"), MemberId::Root];
        // A child chain ⟨N2, root⟩ that consulted both: root is position 3 here.
        assert_eq!(rebase(&chain, &[level("urn:l:n2"), MemberId::Root]), 3);
        // Only N2: position 2, whatever its position in the child's chain was (1).
        assert_eq!(rebase(&chain, &[level("urn:l:n2")]), 2);
        // A level the child entered itself: no tag.
        assert_eq!(rebase(&chain, &[level("urn:l:inner")]), 0);
    }

    #[test]
    fn a_member_on_the_chain_twice_is_tagged_with_its_later_position() {
        let chain = vec![level("urn:l:m"), level("urn:l:n"), level("urn:l:m")];
        assert_eq!(rebase(&chain, &[level("urn:l:m")]), 3);
    }

    #[test]
    fn a_child_that_could_not_say_makes_the_parent_exact() {
        let mut consulting = Consulting::default();
        consulting.absorb(Some(&[MemberId::Root]));
        assert_eq!(
            consulting.reached(Some(1), &[MemberId::Root]),
            Reached { r: 1, exact: false }
        );
        consulting.absorb(None);
        assert!(consulting.reached(Some(1), &[MemberId::Root]).exact);
    }

    #[test]
    fn an_own_miss_is_exact() {
        assert!(Consulting::default().reached(None, &[MemberId::Root]).exact);
    }

    // ---- The kernel, end to end (the item's tests) ----

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use futures::executor::block_on;

    use crate::space::Level;
    use crate::{
        AsyncFnEndpoint, Capability, EndpointSpace, Error, Exact, FnEndpoint, Kernel, ReprType,
        Representation, Request, Space, Verb,
    };

    fn iri(name: &str) -> Iri {
        Iri::parse(name).unwrap()
    }

    fn get(name: &str) -> Request {
        Request::new(Verb::Source, iri(name))
    }

    fn text(s: &str) -> Representation {
        Representation::new(ReprType::new("text/plain"), s.as_bytes().to_vec()).cacheable()
    }

    /// A door answering `s`, cacheable.
    fn says(s: &'static str) -> FnEndpoint {
        FnEndpoint::new(s, move |_| Ok(text(s)))
    }

    /// A door that sources `child` and answers what it got, cacheable.
    fn sourcing(child: &'static str) -> AsyncFnEndpoint {
        AsyncFnEndpoint::new("sourcing", move |inv| {
            Box::pin(async move {
                let got = inv.source(&iri(child)).await?;
                Ok(Representation::new(ReprType::new("text/plain"), got.bytes).cacheable())
            })
        })
    }

    fn space(doors: Vec<(&'static str, Arc<dyn crate::Endpoint>)>) -> Arc<dyn Space> {
        let mut space = EndpointSpace::new();
        for (name, door) in doors {
            space = space.bind_arc(Exact::new(name), door);
        }
        Arc::new(space)
    }

    /// The item's first example: `p` in ⟨N1, N2, C3a⟩ is answered at N2 (position 2);
    /// its sub-request runs in ⟨N2, C3a⟩ and is answered at ITS position 2, which is
    /// p's position 3. Re-based, p's R is 3. A raw R of 2 would put p's answer under
    /// the prefix ⟨N1, N2⟩, which ⟨N1, N2, C3b⟩ shares, where a fresh evaluation differs.
    #[test]
    fn a_sub_answer_is_rebased_onto_the_chain_that_issued_it() {
        let n1 = Level::new(iri("urn:level:n1"), space(vec![]));
        let n2 = Level::new(
            iri("urn:level:n2"),
            space(vec![("urn:p", Arc::new(sourcing("urn:c")))]),
        );
        let confined = |name: &str, answer: &'static str| {
            crate::Scope::empty()
                .confined(iri(name), space(vec![("urn:c", Arc::new(says(answer)))]))
        };
        let kernel = Kernel::new(space(vec![])).with_prefix_shadow(true);
        let cap = Capability::root();
        let a = confined("urn:ctx:c3a", "a").descend_into(&[&n1, &n2]);
        let b = confined("urn:ctx:c3b", "b").descend_into(&[&n1, &n2]);
        assert_eq!(
            block_on(kernel.issue_in(get("urn:p"), &cap, a.clone()))
                .unwrap()
                .bytes,
            b"a"
        );
        assert_eq!(
            block_on(kernel.issue_in(get("urn:p"), &cap, b.clone()))
                .unwrap()
                .bytes,
            b"b"
        );

        // The child, in its own chain ⟨N2, C3a⟩: answered at its position 2.
        let child_chain = confined("urn:ctx:c3a", "a").descend_into(&[&n2]);
        assert_eq!(
            kernel.prefix_reached(&get("urn:c"), &cap, &child_chain),
            Some(Reached { r: 2, exact: false })
        );
        // The parent: its own hit at 2, the child's C3a at 3.
        let reached = kernel.prefix_reached(&get("urn:p"), &cap, &a).unwrap();
        assert_eq!(reached, Reached { r: 3, exact: false });
        // So the two chains' answers, which differ, never share a prefix key; the raw R
        // of 2 would have put them under one.
        assert_ne!(
            a.prefix_fingerprint(3, false),
            b.prefix_fingerprint(3, false)
        );
        assert_eq!(
            a.prefix_fingerprint(2, false),
            b.prefix_fingerprint(2, false)
        );
        assert_eq!(kernel.prefix_shadow_counts().unwrap().shared, 0);
    }

    /// The item's second example, a cache hit: a hit reports the R recorded with its
    /// entry, counted from the head of the entry's chain and re-based like a computed
    /// answer, never a re-traversal and never a count from the tail. The child `c`
    /// runs in ⟨A, L, B, root⟩ (its parent was found in level L, injected as corridor A) and
    /// is answered by the root, its position 4; in the parent's ⟨A, B, root⟩ that is
    /// position 3. The second parent's `c` is a hit, and reports exactly what the first
    /// one's computation did.
    #[test]
    fn a_hit_reports_the_prefix_stored_with_its_entry() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs);
        let child = FnEndpoint::new("c", move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(text("c"))
        });
        let root = space(vec![("urn:c", Arc::new(child))]);
        let level = Level::new(
            iri("urn:level:l"),
            space(vec![
                ("urn:p1", Arc::new(sourcing("urn:c"))),
                ("urn:p2", Arc::new(sourcing("urn:c"))),
            ]),
        );
        let level = Arc::new(level);
        let kernel = Kernel::new(root).with_prefix_shadow(true);
        let cap = Capability::root();
        let chain = crate::Scope::empty()
            .with_named(iri("urn:ctx:b"), space(vec![]))
            // The level is named, and injected under its own name.
            .with(Arc::clone(&level) as Arc<dyn Space>);
        block_on(kernel.issue_in(get("urn:p1"), &cap, chain.clone())).unwrap();
        block_on(kernel.issue_in(get("urn:p2"), &cap, chain.clone())).unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the second `c` is a hit");

        let child_chain = chain.descend_into(&[&level]);
        assert_eq!(child_chain.member_count(), 4);
        assert_eq!(
            kernel.prefix_reached(&get("urn:c"), &cap, &child_chain),
            Some(Reached { r: 4, exact: false })
        );
        let computed = kernel.prefix_reached(&get("urn:p1"), &cap, &chain);
        let served = kernel.prefix_reached(&get("urn:p2"), &cap, &chain);
        assert_eq!(computed, Some(Reached { r: 3, exact: false }));
        assert_eq!(served, computed);
    }

    /// A hit whose child `R` is SHORTER than its child's chain (review of PR 451): the
    /// entry `x` is kept in ⟨A, X⟩ (level A, confined X) answered at X, `R` 2; then `p`
    /// in ⟨N, A, X⟩ is answered at A and its `x` is a hit on that entry. Counted from the
    /// head and re-based, the hit's X is p's position 3; a raw `R` would give 2.
    #[test]
    fn a_hit_is_rebased_from_the_head_of_its_entry_chain() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs);
        let x = FnEndpoint::new("x", move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(text("x"))
        });
        let n = Level::new(iri("urn:level:n"), space(vec![]));
        let a = Level::new(
            iri("urn:level:a"),
            space(vec![("urn:p", Arc::new(sourcing("urn:x")))]),
        );
        let x_space = space(vec![("urn:x", Arc::new(x))]);
        let confined_x = || crate::Scope::empty().confined(iri("urn:ctx:x"), Arc::clone(&x_space));
        let kernel = Kernel::new(space(vec![])).with_prefix_shadow(true);
        let cap = Capability::root();
        let child_chain = confined_x().descend_into(&[&a]);
        assert_eq!(child_chain.member_count(), 2);
        block_on(kernel.issue_in(get("urn:x"), &cap, child_chain.clone())).unwrap();
        assert_eq!(
            kernel.prefix_reached(&get("urn:x"), &cap, &child_chain),
            Some(Reached { r: 2, exact: false })
        );
        let chain = confined_x().descend_into(&[&n, &a]);
        assert_eq!(
            block_on(kernel.issue_in(get("urn:p"), &cap, chain.clone()))
                .unwrap()
                .bytes,
            b"x"
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1, "p's `x` is a hit");
        assert_eq!(
            kernel.prefix_reached(&get("urn:p"), &cap, &chain),
            Some(Reached { r: 3, exact: false })
        );
    }

    /// The same, where a count from the TAIL would differ: `x` is kept in ⟨H, root⟩
    /// answered at H (`R` 1, one member unconsulted behind it); `p`, also in H, runs in
    /// ⟨H, L, root⟩, its scope resolved to ⟨H, root⟩, so its `x` is a hit. From the head,
    /// the hit's H is p's position 1; the tail mark (one member left) read against p's
    /// chain of three would say 2.
    #[test]
    fn a_hit_is_never_counted_from_the_tail() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs);
        let x = FnEndpoint::new("x", move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(text("x"))
        });
        let h = space(vec![
            ("urn:x", Arc::new(x)),
            ("urn:p", Arc::new(sourcing("urn:x"))),
        ]);
        let l = Level::new(iri("urn:level:l"), space(vec![]));
        let kernel = Kernel::new(space(vec![])).with_prefix_shadow(true);
        let cap = Capability::root();
        let child_chain = crate::Scope::empty().with_named(iri("urn:ctx:h"), h);
        assert_eq!(child_chain.member_count(), 2);
        block_on(kernel.issue_in(get("urn:x"), &cap, child_chain.clone())).unwrap();
        assert_eq!(
            kernel.prefix_reached(&get("urn:x"), &cap, &child_chain),
            Some(Reached { r: 1, exact: false })
        );
        let chain = child_chain.descend_into(&[&l]);
        assert_eq!(chain.member_count(), 3);
        block_on(kernel.issue_in(get("urn:p"), &cap, chain.clone())).unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 1, "p's `x` is a hit");
        assert_eq!(
            kernel.prefix_reached(&get("urn:p"), &cap, &chain),
            Some(Reached { r: 1, exact: false })
        );
    }

    /// A `Meta` describes its endpoint with the grant it would run under and reads its
    /// chain as a whole: EXACT, even when a corridor ahead of an unconsulted one answered.
    #[test]
    fn a_meta_is_exact() {
        let chain = crate::Scope::empty()
            .with_named(iri("urn:ctx:outer"), space(vec![]))
            .with_named(
                iri("urn:ctx:a"),
                space(vec![("urn:x", Arc::new(says("x")))]),
            );
        struct IdRenderer;
        impl crate::MetaRenderer for IdRenderer {
            fn render(
                &self,
                description: &crate::Description,
                _target: &ReprType,
            ) -> crate::Result<Representation> {
                Ok(Representation::new(
                    ReprType::new("text/plain"),
                    description.id.clone().into_bytes(),
                )
                .cacheable())
            }
        }
        let kernel = Kernel::with_meta_renderer(space(vec![]), Arc::new(IdRenderer))
            .with_prefix_shadow(true);
        let cap = Capability::root();
        let meta = || Request::new(Verb::Meta, iri("urn:x"));
        block_on(kernel.issue_in(meta(), &cap, chain.clone())).unwrap();
        assert_eq!(
            kernel.prefix_reached(&meta(), &cap, &chain),
            Some(Reached::EXACT)
        );
        let counts = kernel.prefix_shadow_counts().unwrap();
        assert_eq!((counts.kept, counts.exact), (1, 1));
        assert_eq!((counts.consulted_members, counts.chain_members), (3, 3));
    }

    /// A GRANT DECIDED BEYOND R (review of PR 451): an endpoint answering from a level
    /// gets the host's grant only when the chain carries no confinement, and the
    /// confined corridor is consulted after the levels. So with grants declared,
    /// ⟨A, L, C⟩ (confined: no grant) and ⟨A, L, root⟩ (the grant) must not share a
    /// prefix key though both are answered at L, position 2. With no grants declared
    /// the bit decides nothing, and they share.
    #[test]
    fn a_confinement_beyond_r_splits_the_prefix_when_grants_are_declared() {
        let l = Level::new(
            iri("urn:level:l"),
            space(vec![("urn:g:x", Arc::new(says("x")))]),
        );
        let host = || crate::Scope::empty().with_named(iri("urn:ctx:a"), space(vec![]));
        let confined = host()
            .confined(iri("urn:ctx:c"), space(vec![]))
            .descend_into(&[&l]);
        let open = host().descend_into(&[&l]);
        assert_eq!((confined.member_count(), open.member_count()), (3, 3));
        let counts = |grants: bool| {
            let mut kernel = Kernel::new(space(vec![])).with_prefix_shadow(true);
            if grants {
                kernel = kernel.with_grants(&Capability::root(), [("urn:g:", ["urn:cap:g"])]);
            }
            let cap = Capability::root();
            for chain in [&confined, &open] {
                block_on(kernel.issue_in(get("urn:g:x"), &cap, chain.clone())).unwrap();
                assert_eq!(
                    kernel.prefix_reached(&get("urn:g:x"), &cap, chain),
                    Some(Reached { r: 2, exact: false })
                );
            }
            kernel.prefix_shadow_counts().unwrap()
        };
        let granted = counts(true);
        assert_eq!(
            (granted.whole_keys, granted.prefix_keys, granted.shared),
            (2, 2, 0)
        );
        let ungranted = counts(false);
        assert_eq!(
            (
                ungranted.whole_keys,
                ungranted.prefix_keys,
                ungranted.shared
            ),
            (2, 1, 1)
        );
        assert_ne!(
            confined.prefix_fingerprint(2, true),
            open.prefix_fingerprint(2, true)
        );
        assert_eq!(
            confined.prefix_fingerprint(2, false),
            open.prefix_fingerprint(2, false)
        );
    }

    /// A sub-answer that missed (an `Unresolved` the parent caught) needs the whole
    /// chain: a corridor added anywhere could bind the name.
    #[test]
    fn a_caught_miss_makes_the_answer_exact() {
        let fallback = AsyncFnEndpoint::new("fallback", |inv| {
            Box::pin(async move {
                match inv.source(&iri("urn:absent")).await {
                    Err(Error::Unresolved(_)) => Ok(text("fallback")),
                    other => other,
                }
            })
        });
        let kernel =
            Kernel::new(space(vec![("urn:f", Arc::new(fallback))])).with_prefix_shadow(true);
        let cap = Capability::root();
        let chain = crate::Scope::empty().with_named(iri("urn:ctx:a"), space(vec![]));
        block_on(kernel.issue_in(get("urn:f"), &cap, chain.clone())).unwrap();
        assert_eq!(
            kernel.prefix_reached(&get("urn:f"), &cap, &chain),
            Some(Reached::EXACT)
        );
        let counts = kernel.prefix_shadow_counts().unwrap();
        assert_eq!((counts.kept, counts.exact), (1, 1));
        // An EXACT answer counts its whole chain as consulted.
        assert_eq!((counts.consulted_members, counts.chain_members), (2, 2));
    }

    /// Selection walks every member, so an answer that read its chain through it is
    /// EXACT even when its own resolution stopped early.
    #[test]
    fn a_selection_makes_the_answer_exact() {
        let selecting = AsyncFnEndpoint::new("selecting", |inv| {
            Box::pin(async move {
                let _ = inv.select_action(&[]);
                Ok(text("selected"))
            })
        });
        let chain = crate::Scope::empty().with_named(
            iri("urn:ctx:a"),
            space(vec![("urn:s", Arc::new(selecting))]),
        );
        let kernel = Kernel::new(space(vec![])).with_prefix_shadow(true);
        let cap = Capability::root();
        block_on(kernel.issue_in(get("urn:s"), &cap, chain.clone())).unwrap();
        assert_eq!(
            kernel.prefix_reached(&get("urn:s"), &cap, &chain),
            Some(Reached::EXACT)
        );
    }

    /// A consecutive repeated level is collapsed by `descend`, so it is one member:
    /// the positions the walk reports and the members a prefix counts agree.
    #[test]
    fn a_consecutive_repeated_level_is_one_member() {
        let l = Level::new(iri("urn:level:l"), space(vec![]));
        let m = Level::new(
            iri("urn:level:m"),
            space(vec![("urn:x", Arc::new(says("x")))]),
        );
        let chain = crate::Scope::empty().descend_into(&[&l, &l, &m]);
        assert_eq!(
            chain.member_ids(),
            vec![
                MemberId::Level(iri("urn:level:l")),
                MemberId::Level(iri("urn:level:m")),
                MemberId::Root
            ]
        );
        assert_eq!(chain.member_count(), 3);
        let kernel = Kernel::new(space(vec![])).with_prefix_shadow(true);
        let cap = Capability::root();
        block_on(kernel.issue_in(get("urn:x"), &cap, chain.clone())).unwrap();
        // Answered by M, the second member (it would be the third uncollapsed).
        assert_eq!(
            kernel.prefix_reached(&get("urn:x"), &cap, &chain),
            Some(Reached { r: 2, exact: false })
        );
    }

    /// The shadow serves nothing: the same requests, on and off, give the same
    /// answers, the same entries, the same counts and the same computations.
    #[test]
    fn the_shadow_changes_nothing_that_is_served() {
        let run = |on: bool| {
            let runs = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&runs);
            let leaf = FnEndpoint::new("leaf", move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(text("leaf"))
            });
            let level = Level::new(
                iri("urn:level:l"),
                space(vec![("urn:p", Arc::new(sourcing("urn:leaf")))]),
            );
            let root = space(vec![("urn:leaf", Arc::new(leaf))]);
            let kernel = Kernel::new(root).with_prefix_shadow(on);
            let cap = Capability::root();
            let mut answers = Vec::new();
            for outer in ["urn:ctx:x", "urn:ctx:y", "urn:ctx:x"] {
                let chain = crate::Scope::empty()
                    .with_named(iri(outer), space(vec![]))
                    .descend_into(&[&level]);
                for name in ["urn:p", "urn:leaf", "urn:absent"] {
                    answers.push(
                        block_on(kernel.issue_in(get(name), &cap, chain.clone()))
                            .map(|answer| answer.bytes)
                            .map_err(|error| error.to_string()),
                    );
                }
            }
            let counts = kernel.cache_counts();
            (
                answers,
                kernel.cache_len(),
                (counts.hits, counts.miss_never),
                runs.load(Ordering::SeqCst),
            )
        };
        assert_eq!(run(true), run(false));
    }

    /// The `urn:kernel:cache` text face prints the counts in words on one line, only with
    /// the switch on: off, the face is the one it was.
    #[test]
    fn the_cache_readout_prints_the_shadow_line_only_when_on() {
        let readout = |on: bool| {
            let kernel =
                Kernel::new(space(vec![("urn:x", Arc::new(says("x")))])).with_prefix_shadow(on);
            let cap = Capability::root();
            block_on(kernel.issue(get("urn:x"), &cap)).unwrap();
            let out = block_on(kernel.issue(get("urn:kernel:cache"), &cap)).unwrap();
            String::from_utf8(out.bytes).unwrap()
        };
        assert!(readout(true).contains(
            "  prefix shadow  kept 1, exact 0, would share 0; consulted 1 of 1 chain members; \
             1 whole keys, 1 prefix keys; untracked 0\n"
        ));
        assert!(!readout(false).contains("prefix shadow"));
    }
}
