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
//! chain through anything the kernel routes, so its answer is a function of the settled
//! request, the capability, the endpoint instance and the innermost temporal corridor
//! alone, as far as the cache already trusts any answer marked cacheable. The kernel keys
//! it by those:
//!
//! - the settled request identity (canonical target, verb, every argument by content);
//! - the capability fingerprint;
//! - the endpoint instance's **identity**: a token this module assigns, never reused,
//!   with a generation [`Kernel::endpoint_reloaded`](crate::Kernel::endpoint_reloaded)
//!   rotates;
//! - the grammar bindings the endpoint reads (a function of the target in one binding,
//!   but two bindings of one instance can capture differently);
//! - the innermost temporal corridor's name, pinned instant and clock kind, or live
//!   ([`Scope::temporal`](crate::Scope)), the one part of its chain an endpoint can read
//!   without a sub-request;
//! - and nothing else of the chain, and no depth.
//!
//! **Route and resource dependencies are told apart by provenance.** The only wrapper the
//! kernel sees through is core's own route hop ([`RouteHop`]: a dynamic space's thread,
//! a missed space's thread, a frame's thread), which adds one dependency and changes
//! nothing else. Its threads are the ROUTE: the kernel invokes the endpoint under it
//! directly, stores a leaf answer with only what the invocation itself recorded (its
//! target, its declared threads, what it added), and attaches the route to each delivery,
//! so a composite that reads the leaf still hangs from the route it was reached by. A
//! thread both a hop and the endpoint add is recorded by the endpoint, so it stays.
//! Any other wrapper is opaque: it IS the endpoint, its allocation the identity. A run that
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
    /// The identity the entry is marked with.
    pub(crate) identity: LeafIdentity,
}

/// Peel core's route hops off a resolved endpoint: the endpoint under them, and the
/// threads they add, outermost first.
pub(crate) fn peel(endpoint: &Arc<dyn Endpoint>) -> (Arc<dyn Endpoint>, Vec<Thread>) {
    let mut current = Arc::clone(endpoint);
    let mut route = Vec::new();
    loop {
        let next = match current.route_hop() {
            Some(hop) => {
                if !route.contains(hop.thread) {
                    route.push(hop.thread.clone());
                }
                Arc::clone(hop.inner)
            }
            None => return (current, route),
        };
        current = next;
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
pub(crate) fn partition(identity: &LeafIdentity, bindings: &Bindings, scope: &Scope) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    "ikigai.leaf.key.v0".hash(&mut hasher);
    identity.token.hash(&mut hasher);
    identity.generation.hash(&mut hasher);
    let mut captured = 0u64;
    for (name, value) in bindings.iter() {
        name.hash(&mut hasher);
        value.hash(&mut hasher);
        captured += 1;
    }
    captured.hash(&mut hasher);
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
/// next time it is seen, so its old entries are never reached again: a cost, never a
/// wrong answer.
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
}

struct Registered {
    /// Reserves the key's address; see [`LeafIdentities`].
    endpoint: Weak<dyn Endpoint>,
    /// Its name, read once, so an identification allocates nothing.
    name: Arc<str>,
    token: u64,
    generation: u64,
}

fn address(endpoint: &Arc<dyn Endpoint>) -> usize {
    Arc::as_ptr(endpoint) as *const () as usize
}

impl LeafIdentities {
    /// The instance's identity, assigning a token the first time it is seen.
    pub(crate) fn identify(&self, endpoint: &Arc<dyn Endpoint>) -> LeafIdentity {
        let key = address(endpoint);
        let named = |entry: &Registered| LeafIdentity {
            endpoint: Arc::clone(&entry.name),
            token: entry.token,
            generation: entry.generation,
        };
        if let Some(entry) = self
            .state
            .read()
            .expect("leaf identities lock")
            .entries
            .get(&key)
        {
            return named(entry);
        }
        let mut state = self.state.write().expect("leaf identities lock");
        if let Some(entry) = state.entries.get(&key) {
            return named(entry);
        }
        state.sweep();
        state.next += 1;
        let entry = Registered {
            endpoint: Arc::downgrade(endpoint),
            name: Arc::from(endpoint.name()),
            token: state.next,
            generation: 0,
        };
        let identity = named(&entry);
        state.entries.insert(key, entry);
        identity
    }

    /// Rotate the instance's generation, so nothing stored under the previous one is
    /// served again and an in-flight computation that began under it is not stored.
    pub(crate) fn reloaded(&self, endpoint: &Arc<dyn Endpoint>) {
        let key = address(endpoint);
        let mut state = self.state.write().expect("leaf identities lock");
        if let Some(entry) = state.entries.get_mut(&key) {
            entry.generation += 1;
        }
        // An instance never identified has nothing stored and nothing in flight under
        // the leaf key: its first identification happens after this call, so it already
        // observes whatever the reload changed.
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
        self.entries
            .retain(|_, entry| entry.endpoint.strong_count() > 0);
        let mut excess = self.entries.len().saturating_sub(IDENTITIES_LOW);
        self.entries.retain(|_, _| {
            if excess == 0 {
                return true;
            }
            excess -= 1;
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
        ids.reloaded(&a);
        let after = ids.identify(&a);
        assert_eq!(after.token, before.token);
        assert_eq!(after.generation, before.generation + 1);
        assert!(!ids.is_current(&a, &before));
        assert!(ids.is_current(&a, &after));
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
