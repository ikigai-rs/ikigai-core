//! The leaf key's index (ledger #4911, `docs/design/leaf-cache-across-arrangements.md`): with
//! [`Kernel::with_leaf_key`](crate::Kernel::with_leaf_key) on, a request that has a SERVED
//! IDENTITY (the leaf key's base key, `LeafPlan::key`) finds every entry it could be served
//! from in one bucket, reached by one hash probe:
//!
//! - the bucket's HEAD, the entry under the base key itself: the leaf answer of a run that
//!   read nothing, or the marker (ledger #4855) naming the set its answers vary on;
//! - the secondary entries that marker names, and the composite (chain-key) entries stored or
//!   served for requests with this identity, each matched by its exact key.
//!
//! Every key in a bucket shares the base key's request and capability (a secondary key and a
//! chain key differ from it only in their scope), so the bucket matches them by scope, which is
//! already a hash, with a hasher that does no more than mix it. A probe here costs a few
//! nanoseconds, against the full key's SipHash for a probe of the map.
//!
//! Nothing else changes: every entry keeps its own [`CacheKey`], `placed` says which bucket a
//! filed key is in, so a lookup by key alone (the public faces, a request with no served
//! identity) still finds it, and cuts, eviction, the race check and the policy see the same
//! entries they saw when every entry was in one map. With the switch off nothing is filed, and
//! no bucket is ever built.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use super::{
    face_of, offer_of, Admit, Answer, CacheKey, CacheState, Decided, Miss, MissCause, Offer, Pass,
    ReprCache, Served, Slot,
};
use crate::leaf::{ContextReads, LeafIdentity};
use crate::repr::{Provenance, Time};
use std::sync::Arc;

/// Hashes a key's scope, which is already a hash (a chain's fingerprint, the leaf key's
/// partition, or a secondary key's), with one multiply: the high bits reach the low ones the
/// table indexes by.
#[derive(Default)]
pub(super) struct ScopeHasher(u64);

impl Hasher for ScopeHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        // Only `write_u64` is reached (the key is a `u64`); a fallback all the same.
        for &byte in bytes {
            self.write_u64(self.0.rotate_left(8) ^ u64::from(byte));
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = (n ^ (n >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

/// One served identity's entries (see the module docs).
pub(super) struct Bucket {
    /// The base key: the leaf key of the identity.
    base: CacheKey,
    /// The entry under the base key: a leaf answer of a run that read nothing, or the marker.
    pub(super) head: Option<Slot>,
    /// Every other entry filed here, by its key's scope: the secondary entries and the
    /// composite ones. Each holds its own full key, which the readouts and the policy see.
    rest: HashMap<u64, (CacheKey, Slot), BuildHasherDefault<ScopeHasher>>,
}

/// Whether `key` may be filed in the bucket of `base`: only a key that differs from it in
/// its scope alone, so a match by scope is a match by the whole key.
pub(super) fn files(base: &CacheKey, key: &CacheKey) -> bool {
    key.request == base.request && key.capability == base.capability
}

impl Bucket {
    fn new(base: CacheKey) -> Self {
        Bucket {
            base,
            head: None,
            rest: HashMap::default(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.head.is_none() && self.rest.is_empty()
    }

    pub(super) fn get(&self, key: &CacheKey) -> Option<&Slot> {
        if *key == self.base {
            self.head.as_ref()
        } else {
            self.rest.get(&key.scope).map(|(_, slot)| slot)
        }
    }

    pub(super) fn get_mut(&mut self, key: &CacheKey) -> Option<&mut Slot> {
        if *key == self.base {
            self.head.as_mut()
        } else {
            self.rest.get_mut(&key.scope).map(|(_, slot)| slot)
        }
    }

    fn take(&mut self, key: &CacheKey) -> Option<Slot> {
        if *key == self.base {
            self.head.take()
        } else {
            self.rest.remove(&key.scope).map(|(_, slot)| slot)
        }
    }

    fn put(&mut self, key: CacheKey, slot: Slot) -> Option<Slot> {
        debug_assert!(
            files(&self.base, &key),
            "a key filed in a bucket not its own"
        );
        if key == self.base {
            self.head.replace(slot)
        } else {
            self.rest
                .insert(key.scope, (key, slot))
                .map(|(_, slot)| slot)
        }
    }

    /// Every entry here, with its key.
    pub(super) fn iter(&self) -> impl Iterator<Item = (&CacheKey, &Slot)> {
        self.head
            .iter()
            .map(|slot| (&self.base, slot))
            .chain(self.rest.values().map(|(key, slot)| (key, slot)))
    }
}

impl CacheState {
    /// The entry under `key`, wherever it is filed.
    pub(super) fn slot(&self, key: &CacheKey) -> Option<&Slot> {
        if let Some(slot) = self.entries.get(key) {
            return Some(slot);
        }
        if self.placed.is_empty() {
            return None;
        }
        let base = self.placed.get(key)?;
        self.index.get(base)?.get(key)
    }

    /// How many entries are resident, filed or not.
    pub(super) fn slot_count(&self) -> usize {
        self.entries.len() + self.placed.len()
    }

    /// Every resident entry with its key: the map's, then each bucket's.
    pub(super) fn slots(&self) -> impl Iterator<Item = (&CacheKey, &Slot)> {
        self.entries
            .iter()
            .chain(self.index.values().flat_map(Bucket::iter))
    }

    /// Take the entry under `key` out of wherever it is, dropping a bucket it empties. Counts
    /// nothing: the caller says whether it was an eviction.
    pub(super) fn remove_slot(&mut self, key: &CacheKey) -> Option<Slot> {
        if let Some(slot) = self.entries.remove(key) {
            return Some(slot);
        }
        if self.placed.is_empty() {
            return None;
        }
        let base = self.placed.remove(key)?;
        let bucket = self.index.get_mut(&base)?;
        let slot = bucket.take(key);
        if bucket.is_empty() {
            self.index.remove(&base);
        }
        slot
    }

    /// File `slot` under `key`, replacing (and returning) what was there. With `filed`, in
    /// that served identity's bucket (when the key may be filed there); without, where the key
    /// already is, or in the map.
    pub(super) fn insert_slot(
        &mut self,
        key: CacheKey,
        filed: Option<CacheKey>,
        slot: Slot,
    ) -> Option<Slot> {
        let filed = filed.filter(|base| files(base, &key));
        let at = if self.placed.is_empty() {
            None
        } else {
            self.placed.get(&key).copied()
        };
        match (filed, at) {
            (None, None) => self.entries.insert(key, slot),
            // Already filed: it stays where it is, so a lookup by key still finds it.
            (None, Some(at)) => self.bucket(at).put(key, slot),
            (Some(base), Some(at)) if base == at => self.bucket(base).put(key, slot),
            (Some(base), _) => {
                let replaced = self.remove_slot(&key);
                self.placed.insert(key, base);
                self.bucket(base).put(key, slot);
                replaced
            }
        }
    }

    fn bucket(&mut self, base: CacheKey) -> &mut Bucket {
        self.index.entry(base).or_insert_with(|| Bucket::new(base))
    }

    /// Judge the entry `entry` of a bucket for a lookup, as the map's path judges one of its
    /// own (`ReprCache::serve_or_offer`), and say whether the caller must take it out (a
    /// stale entry not kept for revalidation).
    #[allow(clippy::too_many_arguments)] // the entry, the lookup's facts, its pass
    pub(super) fn judge<T>(
        &mut self,
        entry: &mut Slot,
        now: Option<Time>,
        face: impl FnOnce(&Slot) -> Option<T>,
        offer: impl FnOnce(&Slot) -> Option<Arc<Offer>>,
        on_miss: impl FnOnce(&mut CacheState),
        leaf_first: bool,
        prior: Option<MissCause>,
    ) -> (Served<T>, bool) {
        let missed = |state: &mut CacheState, own: MissCause| {
            prior.unwrap_or(own).count(&mut state.counts);
        };
        match self.decide(entry, now, face, offer, leaf_first) {
            Decided::Hit(answer) => {
                let stamp = self.count_hit(leaf_first);
                entry.served(stamp);
                (Served::Hit(answer), false)
            }
            Decided::Unusable if leaf_first => (Served::LeafMiss(Some(MissCause::Unusable)), false),
            Decided::Unusable => {
                missed(self, MissCause::Unusable);
                on_miss(self);
                (Served::Miss, false)
            }
            Decided::Stale(own, offered) => {
                if !leaf_first {
                    missed(self, own);
                    on_miss(self);
                }
                if let Some(offered) = offered {
                    return (offered.map_or(Served::Miss, Served::Offer), false);
                }
                let served = if leaf_first {
                    Served::LeafMiss(Some(own))
                } else {
                    Served::Miss
                };
                (served, true)
            }
        }
    }

    /// Take a stale entry out of `bucket` as an eviction.
    fn evict_from(&mut self, bucket: &mut Bucket, key: &CacheKey) {
        if let Some(evicted) = bucket.take(key) {
            self.placed.remove(key);
            self.bytes = self.bytes.saturating_sub(evicted.bytes());
            self.evictions = self.evictions.saturating_add(1);
        }
    }

    /// The map's lookup of a key that is filed in a bucket (`ReprCache::serve_or_offer`):
    /// `None` when it is not filed.
    #[allow(clippy::too_many_arguments)] // the key, the lookup's facts, its pass
    pub(super) fn serve_filed<T>(
        &mut self,
        key: &CacheKey,
        now: Option<Time>,
        face: impl FnOnce(&Slot) -> Option<T>,
        offer: impl FnOnce(&Slot) -> Option<Arc<Offer>>,
        on_miss: impl FnOnce(&mut CacheState),
        leaf_first: bool,
        prior: Option<MissCause>,
    ) -> Option<Served<T>> {
        let base = *self.placed.get(key)?;
        // Out of the state while it is judged, so the state can count; put back below.
        let mut index = std::mem::take(&mut self.index);
        let served = index.get_mut(&base).and_then(|bucket| {
            let entry = bucket.get_mut(key)?;
            let (served, stale) = self.judge(entry, now, face, offer, on_miss, leaf_first, prior);
            if stale {
                self.evict_from(bucket, key);
            }
            Some((served, bucket.is_empty()))
        });
        if let Some((_, true)) = served {
            index.remove(&base);
        }
        self.index = index;
        served.map(|(served, _)| served)
    }
}

/// What one indexed lookup found (ledger #4911).
pub(crate) enum Indexed {
    /// A leaf answer: under the base key, or under the secondary key the marker named, with
    /// that set (empty for the base key's).
    Leaf((Answer, u32, u32, bool), ContextReads),
    /// An answer under the request's chain key.
    Chain((Answer, u32, u32, bool)),
    /// Nothing served: a miss, counted once, or an offer, left in the lookup's [`Miss`].
    Miss,
}

/// What the bucket alone decided.
enum InBucket {
    /// The lookup is over.
    Done(Indexed),
    /// The chain key's entry, stale by time only, offered for revalidation.
    Offered(Arc<Offer>),
    /// The chain key is not in the bucket: the map is asked for it, as the second lookup
    /// of the two-probe path, with what the leaf lookups found.
    Elsewhere(Option<MissCause>),
}

impl ReprCache {
    /// The lookup of a request that has a served identity (ledger #4911): ONE probe for the
    /// bucket of `base`, then, inside it, the base key, the secondary key a marker there names
    /// (`vary` makes it from the set), and `key`, the request's chain key. Returns what the
    /// two-probe path (`get_leaf`, `get_leaf` again under a marker, then
    /// `get_or_offer_after_leaf`) returns, counted the same way: once, as a leaf hit, a hit or
    /// one miss by one cause. Only a chain key never filed here (stored by a first sighting,
    /// or for another identity) costs a second probe, of the map, and a hit on it files it
    /// here for the next lookup.
    #[allow(clippy::too_many_arguments)] // the identity's keys, the lookup's facts
    pub(crate) fn get_indexed<'a>(
        &'a self,
        (base, leaf, vary): (&CacheKey, &LeafIdentity, &dyn Fn(ContextReads) -> CacheKey),
        key: &'a CacheKey,
        now: Option<Time>,
        buffer: bool,
        incoming: Option<&Provenance>,
        miss: &mut Miss<'a>,
        admit: Admit,
    ) -> Indexed {
        let mut state = self.state.lock().expect("cache lock");
        // One tick per request, as for the two-probe path's first lookup.
        state.request_tick = state.request_tick.saturating_add(1);
        let on_miss = |state: &mut CacheState| {
            if let Some(in_flight) = &mut state.in_flight {
                miss.register(self, key, in_flight, &mut state.counts.miss_overlapping);
            }
        };
        let mut index = std::mem::take(&mut state.index);
        let mut emptied = false;
        let found = match index.get_mut(base) {
            None => InBucket::Elsewhere(None),
            Some(bucket) => {
                let found = in_bucket(
                    &mut state,
                    bucket,
                    (base, leaf, vary),
                    key,
                    (now, buffer, incoming, admit),
                    on_miss,
                );
                emptied = bucket.is_empty();
                found
            }
        };
        if emptied {
            index.remove(base);
        }
        state.index = index;
        let prior = match found {
            InBucket::Done(found) => return found,
            InBucket::Offered(offer) => {
                miss.offer = Some(offer);
                return Indexed::Miss;
            }
            InBucket::Elsewhere(prior) => prior,
        };
        // Not filed here: the map's lookup, exactly the two-probe path's second.
        let served = self.serve_locked(
            &mut state,
            key,
            now,
            |entry| {
                face_of(
                    entry,
                    None,
                    buffer,
                    incoming,
                    admit,
                    &std::cell::Cell::new(None),
                )
            },
            |entry| offer_of(entry, None, incoming, admit),
            |state| {
                if let Some(in_flight) = &mut state.in_flight {
                    miss.register(self, key, in_flight, &mut state.counts.miss_overlapping);
                }
            },
            Pass::AfterLeaf(prior),
        );
        match served {
            Served::Hit(answer) => {
                // Filed under this identity from now on: the next lookup finds it in one
                // probe. Moving it changes nothing a lookup by its key sees.
                if let Some(slot) = state.remove_slot(key) {
                    state.insert_slot(*key, Some(*base), slot);
                }
                Indexed::Chain(answer)
            }
            Served::Offer(offer) => {
                miss.offer = Some(offer);
                Indexed::Miss
            }
            Served::Miss | Served::LeafMiss(_) => Indexed::Miss,
        }
    }
}

/// The part of [`ReprCache::get_indexed`] the bucket answers.
fn in_bucket<'a>(
    state: &mut CacheState,
    bucket: &mut Bucket,
    (base, leaf, vary): (&CacheKey, &LeafIdentity, &dyn Fn(ContextReads) -> CacheKey),
    key: &CacheKey,
    (now, buffer, incoming, admit): (Option<Time>, bool, Option<&Provenance>, Admit),
    on_miss: impl FnOnce(&mut CacheState) + 'a,
) -> InBucket {
    // The head, as the leaf lookup of the base key.
    let marked = std::cell::Cell::new(None);
    let mut prior = None;
    if let Some(entry) = bucket.head.as_mut() {
        let (served, stale) = state.judge(
            entry,
            now,
            |entry| face_of(entry, Some(leaf), buffer, incoming, admit, &marked),
            |_| None,
            |_| {},
            true,
            None,
        );
        if stale {
            state.evict_from(bucket, base);
        }
        match served {
            Served::Hit(answer) => {
                return InBucket::Done(Indexed::Leaf(answer, ContextReads::NONE));
            }
            Served::LeafMiss(cause) => prior = cause,
            Served::Offer(_) | Served::Miss => {}
        }
    }
    // A marker names the set: the secondary key under this request's values for it, as the
    // leaf lookup of that key (ledger #4855). What it finds replaces what the head found.
    if let Some(set) = marked.get() {
        let varied = vary(set);
        prior = None;
        let again = std::cell::Cell::new(None);
        if let Some(entry) = bucket.get_mut(&varied) {
            let (served, stale) = state.judge(
                entry,
                now,
                |entry| face_of(entry, Some(leaf), buffer, incoming, admit, &again),
                |_| None,
                |_| {},
                true,
                None,
            );
            if stale {
                state.evict_from(bucket, &varied);
            }
            match served {
                Served::Hit(answer) => return InBucket::Done(Indexed::Leaf(answer, set)),
                // A marker under a secondary key is not one to follow: no entry's cause.
                Served::LeafMiss(_) if again.get().is_some() => {}
                Served::LeafMiss(cause) => prior = cause,
                Served::Offer(_) | Served::Miss => {}
            }
        }
    }
    // The chain key, if it is filed here.
    let Some(entry) = bucket.get_mut(key) else {
        return InBucket::Elsewhere(prior);
    };
    let (served, stale) = state.judge(
        entry,
        now,
        |entry| {
            face_of(
                entry,
                None,
                buffer,
                incoming,
                admit,
                &std::cell::Cell::new(None),
            )
        },
        |entry| offer_of(entry, None, incoming, admit),
        on_miss,
        false,
        prior,
    );
    if stale {
        state.evict_from(bucket, key);
    }
    match served {
        Served::Hit(answer) => InBucket::Done(Indexed::Chain(answer)),
        Served::Offer(offer) => InBucket::Offered(offer),
        Served::Miss | Served::LeafMiss(_) => InBucket::Done(Indexed::Miss),
    }
}
