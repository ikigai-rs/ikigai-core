//! **The leaf key** (ledger #4844, `docs/design/leaf-cache-across-arrangements.md`): an
//! opt-in second key for answers computed without a sub-request, behind
//! [`Kernel::with_leaf_key`](crate::Kernel::with_leaf_key), off by default.
//!
//! The representation cache keys an answer by its request, its capability and the WHOLE
//! resolution chain. That is sound and over-partitioned for an evaluation that issues no
//! sub-request: the same instance reached from two chains is stored twice, and an
//! arrangement change that cuts the route above it drops an answer that did not change.
//! **Leafness is observed per request, never declared**: a run that issued no
//! sub-request (and did not read its chain through selection) could not have reached its
//! chain through anything the kernel routes. The rest of what a run can read of its
//! context is either in the key below or marks the run as reaching out
//! ([`Invocation::grant`](crate::Invocation::grant) does; the design note's "As built"
//! classifies every method). So its answer is a function of the key, as far as the cache
//! already trusts any answer marked cacheable. The kernel keys it by:
//!
//! - the settled request identity (canonical target, verb, every argument by content);
//! - the capability fingerprint;
//! - the endpoint instance's **identity**: a token this module assigns, never reused,
//!   with a generation [`Kernel::endpoint_reloaded`](crate::Kernel::endpoint_reloaded)
//!   rotates;
//! - the grammar bindings the endpoint reads (a function of the target in one binding,
//!   but two bindings of one instance can capture differently);
//! - (ledger #4855) NOT the temporal corridor, and not the grant: a run records what it
//!   read of them ([`ContextReads`]), and the answer is stored under a secondary key made
//!   of this base key, that set and its values for the request, behind a marker under the
//!   base key. A run that read neither is shared across corridors;
//! - the threads of the session spaces on its route (`Peeled::held`), so nothing is shared
//!   across sessions;
//! - and nothing else of the chain, and no depth.
//!
//! Two kinds of instance never take the leaf key, so the switch is never worse than off
//! for them: one only its own resolution holds (a wrapper built per resolution), and one
//! seen for the first time (`LeafIdentities::identify_instance`; one built afresh per request
//! never returns). Both are served and stored under the chain's key. Every answer an
//! identified instance computes, under either key, hangs from its [`instance_thread`],
//! which [`Kernel::endpoint_reloaded`](crate::Kernel::endpoint_reloaded) cuts.
//!
//! **Route and resource dependencies are told apart by provenance.** The only wrapper the
//! kernel sees through is core's own route hop ([`RouteHop`]: a dynamic space's thread,
//! a missed space's thread, a frame's thread), which adds one dependency and changes
//! nothing else. Its threads are the ROUTE: the kernel invokes the endpoint under it
//! directly, stores a leaf answer with only what the invocation itself recorded (its
//! target, its declared threads, what it added), and attaches the route to each delivery,
//! so a composite that reads the leaf still hangs from the route it was reached by. A
//! thread both a hop and the endpoint add is recorded by the endpoint, so it stays.
//! Any other wrapper is opaque: it IS the endpoint, its allocation the identity (so
//! [`Kernel::endpoint_reloaded`](crate::Kernel::endpoint_reloaded) for an endpoint behind
//! a stable opaque wrapper does nothing: name the wrapper). A run that
//! did issue a sub-request is stored under the chain's key with the route recorded on it,
//! as the hops would have recorded it.

use std::collections::HashMap;
use std::sync::{Arc, RwLock, Weak};

use crate::cache::CacheKey;
use crate::endpoint::Endpoint;
use crate::grammar::Bindings;
use crate::repr::Thread;
use crate::space::Scope;

/// One route hop: the endpoint a core space wrapped, and the thread the wrapper adds
/// ([`Endpoint::route_hop`]). Its fields are the crate's, and its type cannot be named
/// outside it, so no endpoint written elsewhere can claim to be one.
pub struct RouteHop<'a> {
    pub(crate) inner: &'a Arc<dyn Endpoint>,
    pub(crate) thread: &'a Thread,
}

/// What a run read of its context without issuing a sub-request (ledger #4855,
/// `docs/design/context-reads.md`): a small set, recorded by [`Invocation`](crate::Invocation).
/// With the leaf key on, an answer varies on exactly what its run read.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug)]
pub struct ContextReads(u8);

impl ContextReads {
    /// Nothing read.
    pub const NONE: ContextReads = ContextReads(0);
    /// The innermost temporal corridor: [`pinned_now`](crate::Invocation::pinned_now),
    /// [`clock_pinned`](crate::Invocation::clock_pinned), and
    /// [`now`](crate::Invocation::now) when it returns a fixed corridor's pinned instant.
    pub const TEMPORAL: ContextReads = ContextReads(1);
    /// The host's grant: [`grant`](crate::Invocation::grant).
    pub const GRANT: ContextReads = ContextReads(2);

    pub(crate) fn bits(self) -> u8 {
        self.0
    }

    pub(crate) fn from_bits(bits: u8) -> Self {
        ContextReads(bits & 3)
    }

    /// Nothing was read.
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether the temporal corridor was read.
    pub fn temporal(self) -> bool {
        self.0 & 1 != 0
    }

    /// Whether the grant was read.
    pub fn grant(self) -> bool {
        self.0 & 2 != 0
    }

    /// Both sets' members.
    pub fn union(self, other: ContextReads) -> ContextReads {
        ContextReads(self.0 | other.0)
    }
}

impl std::fmt::Display for ContextReads {
    /// `clock,grant`, the members read, or `none`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.temporal(), self.grant()) {
            (false, false) => f.write_str("none"),
            (true, false) => f.write_str("clock"),
            (false, true) => f.write_str("grant"),
            (true, true) => f.write_str("clock,grant"),
        }
    }
}

/// The identity a leaf entry was stored under, as `urn:kernel:cache` reports it
/// (ledger #4844): the endpoint's name, the token the kernel assigned the instance, and
/// its generation. `#[non_exhaustive]`, like the row it sits on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct LeafIdentity {
    /// The endpoint's [`name`](crate::Endpoint::name).
    pub endpoint: Arc<str>,
    /// The kernel-assigned token for the endpoint instance: never reused within a kernel.
    pub token: u64,
    /// The instance's generation: `0` until the host calls
    /// [`Kernel::endpoint_reloaded`](crate::Kernel::endpoint_reloaded) for it.
    pub generation: u64,
}

impl LeafIdentity {
    /// The text the readouts print: `{endpoint} #{token}.{generation}`.
    pub(crate) fn label(&self) -> String {
        format!("{} #{}.{}", self.endpoint, self.token, self.generation)
    }
}

/// Everything the issue path needs to serve or store one request under the leaf key.
pub(crate) struct LeafPlan {
    /// The key: the settled request and capability, with the leaf's identity, bindings
    /// and temporal corridor in place of the chain's fingerprint.
    pub(crate) key: CacheKey,
    /// The endpoint under the route hops: the one invoked, whose instance is the identity.
    pub(crate) endpoint: Arc<dyn Endpoint>,
    /// The route hops' threads, outermost first: attached to each delivery, never stored.
    pub(crate) route: Vec<Thread>,
    /// The route threads that are ALSO the resource's: a session's
    /// ([`Threaded::session`](crate::Threaded::session)), which promises that nothing is
    /// shared across sessions and that ending the session drops what it served. In the
    /// partition, so a leaf computed in a session is not served outside it, and recorded
    /// on the invocation, so the session's end-cut drops the entry.
    pub(crate) held: Vec<Thread>,
    /// The identity the entry is marked with.
    pub(crate) identity: LeafIdentity,
    /// The innermost temporal corridor's value for this request, hashed: what a run that
    /// read [`ContextReads::TEMPORAL`] varies on (ledger #4855).
    pub(crate) temporal: u64,
    /// The grant this request would run under, what a run that read
    /// [`ContextReads::GRANT`] varies on.
    pub(crate) grant: Option<Arc<crate::grant::Grant>>,
    /// What the run read, set once it has run (ledger #4855).
    pub(crate) reads: ContextReads,
}

impl LeafPlan {
    /// The SECONDARY key an answer that varies on `reads` is stored and served under: the
    /// base key, the set, and the set's values for this request.
    pub(crate) fn varied_key(&self, reads: ContextReads) -> CacheKey {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::hash::DefaultHasher::new();
        "ikigai.leaf.vary.v0".hash(&mut hasher);
        self.key.scope.hash(&mut hasher);
        reads.bits().hash(&mut hasher);
        if reads.temporal() {
            self.temporal.hash(&mut hasher);
        }
        if reads.grant() {
            match &self.grant {
                None => 0u8.hash(&mut hasher),
                Some(grant) => {
                    1u8.hash(&mut hasher);
                    grant.fingerprint().hash(&mut hasher);
                    grant.prefix().hash(&mut hasher);
                }
            }
        }
        CacheKey {
            scope: hasher.finish(),
            ..self.key
        }
    }
}

/// A resolved endpoint with core's route hops peeled off, borrowed from the resolution
/// (ledger #4854): a request that does not take the leaf key copies nothing out of it.
pub(crate) struct Peeled<'a> {
    /// The endpoint under the hops.
    pub(crate) endpoint: &'a Arc<dyn Endpoint>,
    /// The threads the hops add, outermost first.
    pub(crate) route: Vec<&'a Thread>,
    /// Those of them that are a session's ([`crate::SESSION_PREFIX`]).
    pub(crate) held: Vec<&'a Thread>,
}

impl Peeled<'_> {
    /// Whether something besides this resolution holds the instance. The resolution
    /// holds it once (the resolved endpoint, or the innermost hop's field; this value only
    /// borrows it), and the kernel's `answering` copy once more when it is this allocation (taken
    /// only when grants are declared, to check a grant against): a strong count of no more
    /// than that means a space built it for this resolution alone (a wrapper made per
    /// resolution, as an access log does), so it is dropped when the resolution ends and
    /// no later request can reach an entry keyed by it.
    pub(crate) fn is_held_elsewhere(&self, answering: Option<&Arc<dyn Endpoint>>) -> bool {
        let copied =
            answering.is_some_and(|answering| address(answering) == address(self.endpoint));
        Arc::strong_count(self.endpoint) > 1 + usize::from(copied)
    }
}

/// The thread every answer an identified instance computes hangs from, while the leaf key
/// is on (ledger #4844): [`Kernel::endpoint_reloaded`](crate::Kernel::endpoint_reloaded)
/// cuts it, so a reload reaches the answers stored under a chain's key too (a first
/// sighting's, a run that reached out) and every composite built on them. Named from the
/// token, which no other instance of this kernel ever gets. The registry names it once, when
/// it registers the instance (ledger #4854); a reload and a sweep name it again to cut it.
pub(crate) fn instance_thread(token: u64) -> Thread {
    Thread::new(format!("urn:ikigai:leaf:instance:{token}"))
}

/// Peel core's route hops off a resolved endpoint. Borrows: nothing is cloned, and an
/// endpoint with no hop allocates nothing.
pub(crate) fn peel(endpoint: &Arc<dyn Endpoint>) -> Peeled<'_> {
    let mut current = endpoint;
    let mut route: Vec<&Thread> = Vec::new();
    let mut held = Vec::new();
    while let Some(hop) = current.route_hop() {
        if !route.contains(&hop.thread) {
            route.push(hop.thread);
            if hop.thread.as_str().starts_with(crate::SESSION_PREFIX) {
                held.push(hop.thread);
            }
        }
        current = hop.inner;
    }
    Peeled {
        endpoint: current,
        route,
        held,
    }
}

/// The leaf key's partition: what stands in for the chain's fingerprint in a leaf
/// entry's [`CacheKey`]. A separate hash domain from [`Scope::fingerprint`]; the cache
/// also marks each leaf entry with its identity and a leaf lookup checks it, so the two
/// kinds of key are told apart by tag, not only by hash.
///
/// In-process only: the token is this kernel's, so nothing outside the process can name a
/// leaf key, and the partition need not be stable across processes as a chain's
/// fingerprint is. So it is a fixed-key SipHash, not a digest: a leaf lookup pays for it
/// on every read. `str`'s `Hash` writes a terminator, so adjacent strings cannot run
/// together.
pub(crate) fn partition(identity: &LeafIdentity, held: &[&Thread], bindings: &Bindings) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    "ikigai.leaf.key.v0".hash(&mut hasher);
    identity.token.hash(&mut hasher);
    identity.generation.hash(&mut hasher);
    held.len().hash(&mut hasher);
    for thread in held {
        thread.as_str().hash(&mut hasher);
    }
    let mut captured = 0u64;
    for (name, value) in bindings.iter() {
        name.hash(&mut hasher);
        value.hash(&mut hasher);
        captured += 1;
    }
    captured.hash(&mut hasher);
    hasher.finish()
}

/// The innermost temporal corridor's value for a request, hashed (ledger #4855): its name,
/// pinned instant and kind, or live.
pub(crate) fn temporal_value(scope: &Scope) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    match scope.temporal() {
        // Live: no corridor pinned time.
        None => 0u8.hash(&mut hasher),
        Some((name, instant, fixed)) => {
            // A fixed corridor's answer must not serve a ticking one that started at the
            // same instant, as the chain's fingerprint already keeps apart.
            (if fixed { 1u8 } else { 2u8 }).hash(&mut hasher);
            name.as_str().hash(&mut hasher);
            instant.as_millis().hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// How many endpoint instances the registry holds before it sweeps: dead ones first, then
/// live ones down to [`IDENTITIES_LOW`]. A live instance swept out gets a NEW token the
/// next time it is seen, so its old leaf entries are never reached again, and its old
/// token's [`instance_thread`] is cut (`Registry::retired`), so what it computed under a
/// chain's key, and every composite over it, recomputes too: a reload, which reaches only
/// the current token, would otherwise miss them. A cost, never a wrong answer, and one paid
/// only past about 3,000 live instances.
const IDENTITIES_BOUND: usize = 4096;
const IDENTITIES_LOW: usize = IDENTITIES_BOUND - IDENTITIES_BOUND / 4;

/// The kernel's registry of leaf identities: one token per endpoint instance, never
/// reused, and a generation per instance.
///
/// Keyed by the instance's address, with a [`Weak`] that RESERVES it, as the floor memo
/// does: an allocation outlives its last strong reference while a weak one exists, so no
/// other endpoint can be allocated at an address this registry holds, and a hit is the
/// same instance by construction. Tokens come from a counter, so an instance dropped and
/// another allocated later at the same address (once the entry is swept) gets a new one.
#[derive(Default)]
pub(crate) struct LeafIdentities {
    state: RwLock<Registry>,
}

#[derive(Default)]
struct Registry {
    next: u64,
    entries: HashMap<usize, Registered>,
    /// Tokens of LIVE instances the sweep evicted, not yet cut: an identity is never
    /// forgotten while answers that hang from it are still cached, so the kernel takes
    /// these ([`LeafIdentities::take_retired`]) and cuts each one's [`instance_thread`]
    /// once this lock is released. Otherwise a reload after the instance is re-identified
    /// under a new token would cut only the new token's thread, and the answers stored
    /// under the old one would go on being served.
    retired: Vec<u64>,
}

struct Registered {
    /// Reserves the key's address; see [`LeafIdentities`].
    endpoint: Weak<dyn Endpoint>,
    /// Its name, read once, so an identification allocates nothing.
    name: Arc<str>,
    /// Its [`instance_thread`], named once, when it is registered (ledger #4854).
    thread: Arc<Thread>,
    token: u64,
    generation: u64,
}

fn address(endpoint: &Arc<dyn Endpoint>) -> usize {
    Arc::as_ptr(endpoint) as *const () as usize
}

impl LeafIdentities {
    /// The instance's identity, and whether an EARLIER request already saw it; the first
    /// time it is seen, it is registered (a token assigned) and `false` comes back. The leaf
    /// key is worth an instance only if it is reached again: one a corridor or a space
    /// builds afresh for each request never is, and keyed by its instance it would miss
    /// where the chain's key, keyed by names, hits. So a first sight takes the chain's key,
    /// exactly as with the switch off, and only a returning instance takes the leaf key. A
    /// first sight is still registered, so its answer hangs from [`instance_thread`] and a
    /// reload reaches it. Comes back with that thread, named when the instance was
    /// registered, never per request (ledger #4854).
    pub(crate) fn identify_instance(
        &self,
        endpoint: &Arc<dyn Endpoint>,
    ) -> (LeafIdentity, Arc<Thread>, bool) {
        let key = address(endpoint);
        let named = |entry: &Registered| {
            (
                LeafIdentity {
                    endpoint: Arc::clone(&entry.name),
                    token: entry.token,
                    generation: entry.generation,
                },
                Arc::clone(&entry.thread),
            )
        };
        if let Some(entry) = self
            .state
            .read()
            .expect("leaf identities lock")
            .entries
            .get(&key)
        {
            let (identity, thread) = named(entry);
            return (identity, thread, true);
        }
        let mut state = self.state.write().expect("leaf identities lock");
        if let Some(entry) = state.entries.get(&key) {
            let (identity, thread) = named(entry);
            return (identity, thread, true);
        }
        state.sweep();
        state.next += 1;
        let entry = Registered {
            endpoint: Arc::downgrade(endpoint),
            name: Arc::from(endpoint.name()),
            thread: Arc::new(instance_thread(state.next)),
            token: state.next,
            generation: 0,
        };
        let (identity, thread) = named(&entry);
        state.entries.insert(key, entry);
        (identity, thread, false)
    }

    /// [`identify_instance`](Self::identify_instance) without the thread.
    #[cfg(test)]
    pub(crate) fn identify_once(&self, endpoint: &Arc<dyn Endpoint>) -> (LeafIdentity, bool) {
        let (identity, _, earlier) = self.identify_instance(endpoint);
        (identity, earlier)
    }

    /// The tokens of live instances the sweep evicted since the last call, whose
    /// [`instance_thread`]s the caller cuts (outside this registry's lock).
    pub(crate) fn take_retired(&self) -> Vec<u64> {
        if self
            .state
            .read()
            .expect("leaf identities lock")
            .retired
            .is_empty()
        {
            return Vec::new();
        }
        std::mem::take(&mut self.state.write().expect("leaf identities lock").retired)
    }

    /// Whether the instance is registered now.
    #[cfg(test)]
    pub(crate) fn knows(&self, endpoint: &Arc<dyn Endpoint>) -> bool {
        self.state
            .read()
            .expect("leaf identities lock")
            .entries
            .contains_key(&address(endpoint))
    }

    #[cfg(test)]
    fn identify(&self, endpoint: &Arc<dyn Endpoint>) -> LeafIdentity {
        self.identify_once(endpoint).0
    }

    /// Rotate the instance's generation, so nothing stored under the previous one is
    /// served again and an in-flight computation that began under it is not stored.
    /// Returns the instance's token, whose [`instance_thread`] the caller cuts, or `None`
    /// for an instance never identified.
    pub(crate) fn reloaded(&self, endpoint: &Arc<dyn Endpoint>) -> Option<u64> {
        let key = address(endpoint);
        let mut state = self.state.write().expect("leaf identities lock");
        // An instance never identified has nothing stored and nothing in flight that hangs
        // from its thread: its first identification happens after this call, so it already
        // observes whatever the reload changed.
        let entry = state.entries.get_mut(&key)?;
        entry.generation += 1;
        Some(entry.token)
    }

    /// Whether `identity` is still the instance's current one: checked before a leaf
    /// answer is stored, so one computed across a reload is not filed (its key already
    /// names the old generation, so it could never be served under the new one either).
    pub(crate) fn is_current(&self, endpoint: &Arc<dyn Endpoint>, identity: &LeafIdentity) -> bool {
        self.state
            .read()
            .expect("leaf identities lock")
            .entries
            .get(&address(endpoint))
            .is_some_and(|entry| {
                entry.token == identity.token && entry.generation == identity.generation
            })
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.state
            .read()
            .expect("leaf identities lock")
            .entries
            .len()
    }
}

impl Registry {
    fn sweep(&mut self) {
        if self.entries.len() < IDENTITIES_BOUND {
            return;
        }
        // A dead instance can never be reloaded, so what hangs from it needs no cut.
        self.entries
            .retain(|_, entry| entry.endpoint.strong_count() > 0);
        let mut excess = self.entries.len().saturating_sub(IDENTITIES_LOW);
        let retired = &mut self.retired;
        self.entries.retain(|_, entry| {
            if excess == 0 {
                return true;
            }
            excess -= 1;
            retired.push(entry.token);
            false
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins;

    #[test]
    fn an_instance_keeps_its_token_and_a_new_one_gets_another() {
        let ids = LeafIdentities::default();
        let a: Arc<dyn Endpoint> = Arc::new(builtins::echo());
        let b: Arc<dyn Endpoint> = Arc::new(builtins::echo());
        let first = ids.identify(&a);
        assert_eq!(ids.identify(&a), first);
        let other = ids.identify(&b);
        assert_ne!(other.token, first.token);
    }

    #[test]
    fn a_reload_rotates_the_generation_and_retires_the_old_identity() {
        let ids = LeafIdentities::default();
        let a: Arc<dyn Endpoint> = Arc::new(builtins::echo());
        let before = ids.identify(&a);
        assert_eq!(ids.reloaded(&a), Some(before.token));
        let after = ids.identify(&a);
        assert_eq!(after.token, before.token);
        assert_eq!(after.generation, before.generation + 1);
        assert!(!ids.is_current(&a, &before));
        assert!(ids.is_current(&a, &after));
    }

    #[test]
    fn an_instance_is_seen_only_from_its_second_sighting() {
        let ids = LeafIdentities::default();
        let a: Arc<dyn Endpoint> = Arc::new(builtins::echo());
        let (first, earlier) = ids.identify_once(&a);
        assert!(!earlier);
        assert_eq!(ids.identify_once(&a), (first, true));
    }

    #[test]
    fn tokens_are_never_reused_after_a_sweep() {
        let ids = LeafIdentities::default();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..(IDENTITIES_BOUND + 10) {
            let e: Arc<dyn Endpoint> = Arc::new(builtins::echo());
            assert!(seen.insert(ids.identify(&e).token), "a token was reused");
        }
        assert!(ids.len() <= IDENTITIES_BOUND);
    }
}
