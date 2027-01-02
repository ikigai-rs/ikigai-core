//! What one store into a FULL cache costs, and one hit, at three sizes (ledger #60).
//!
//! Release benchmark: `cargo run -p ikigai-core --release --example full_cache_store`.
//!
//! For each size the cache is filled to its entry bound under the default policy ([`Lru`]),
//! so every further store evicts one entry. It then prints, in nanoseconds per operation:
//!
//! - `store`: a store of a new key, nothing served in between;
//! - `mixed_store`: a store of a new key after 8 hits on resident keys, so the eviction
//!   order has moved since the last store;
//! - `hit_1t`: a hit on a resident key, one thread;
//! - `hit_8t`: a hit on a resident key, 8 threads at once (per hit, per thread).
//!
//! `--policy fifo` runs the same under [`Fifo`].
use ikigai_core::cache::{CacheBound, CacheKey, CachePolicy, Fifo, Lru, ReprCache};
use ikigai_core::{Iri, ReprType, Representation, Request, Verb};
use std::{sync::Arc, time::Instant};

fn key(n: usize) -> (CacheKey, String) {
    let target = format!("urn:bench:{n}");
    let request = Request::new(Verb::Source, Iri::parse(&target).expect("iri"));
    (CacheKey::new(request.id(), 0), target)
}

fn store(cache: &ReprCache, (key, target): &(CacheKey, String)) {
    let repr = Representation::new(ReprType::new("text/plain"), vec![0; 64]).cacheable();
    assert!(cache.store(*key, target.clone(), repr, cache.snapshot(), Some(1)));
}

/// A small deterministic generator, so before and after read the same keys.
fn next(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

fn main() {
    let fifo = std::env::args().any(|arg| arg == "fifo");
    println!("policy,entries,store_ns,mixed_store_ns,hit_1t_ns,hit_8t_ns");
    for size in [1_024usize, 4_096, 65_536] {
        let bound = CacheBound::new(size, usize::MAX);
        let policy: Arc<dyn CachePolicy> = if fifo {
            Arc::new(Fifo::with_bound(bound))
        } else {
            Arc::new(Lru::with_bound(bound))
        };
        let cache = Arc::new(ReprCache::new(policy));
        let total = size * 3;
        let keys: Vec<_> = (0..total).map(key).collect();
        for k in &keys[..size] {
            store(&cache, k);
        }
        assert_eq!(cache.len(), size);

        // Stores into the full cache, nothing served in between.
        let stores = size.min(4_096);
        let start = Instant::now();
        for k in &keys[size..size + stores] {
            store(&cache, k);
        }
        let store_ns = start.elapsed().as_nanos() / stores as u128;
        assert_eq!(cache.len(), size);

        // Residents are now keys[stores..size + stores].
        let resident = |seed: &mut u64| stores + (next(seed) as usize % size);

        // Hits, one thread.
        let hits = 200_000;
        let mut seed = 0x9e37_79b9_7f4a_7c15;
        let picks: Vec<usize> = (0..hits).map(|_| resident(&mut seed)).collect();
        let start = Instant::now();
        for &i in &picks {
            assert!(cache.get(&keys[i].0, None).is_some());
        }
        let hit_1t_ns = start.elapsed().as_nanos() / hits as u128;

        // Hits, 8 threads at once.
        let start = Instant::now();
        std::thread::scope(|scope| {
            for t in 0..8u64 {
                let (cache, keys) = (&cache, &keys);
                scope.spawn(move || {
                    let mut seed = 0x2545_f491_4f6c_dd1d ^ (t + 1);
                    for _ in 0..hits / 8 {
                        let i = stores + (next(&mut seed) as usize % size);
                        assert!(cache.get(&keys[i].0, None).is_some());
                    }
                });
            }
        });
        let hit_8t_ns = start.elapsed().as_nanos() / (hits / 8) as u128;

        // Stores after hits: 8 hits on residents, then one new key.
        let rounds = stores;
        let mut seed = 0x853c_49e6_748f_ea9b;
        let start = Instant::now();
        for r in 0..rounds {
            for _ in 0..8 {
                // Recent residents: the last `size` keys stored.
                let newest = size + stores + r;
                let i = newest - 1 - (next(&mut seed) as usize % (size - 1));
                let _ = cache.get(&keys[i].0, None);
            }
            store(&cache, &keys[size + stores + r]);
        }
        let mixed_ns = start.elapsed().as_nanos() / rounds as u128;
        assert_eq!(cache.len(), size);
        println!(
            "{},{size},{store_ns},{mixed_ns},{hit_1t_ns},{hit_8t_ns}",
            if fifo { "fifo" } else { "lru" }
        );
    }
}
