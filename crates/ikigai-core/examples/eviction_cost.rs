//! Release benchmark: cargo run -p ikigai-core --release --example eviction_cost
use ikigai_core::cache::{
    CacheBound, CacheKey, CachePolicy, CostAware, Fifo, Lru, Partitioned, ReprCache, ScanResistant,
};
use ikigai_core::{Iri, ReprType, Representation, Request, Verb};
use std::{sync::Arc, time::Instant};

fn policy(name: &str, bound: CacheBound) -> Arc<dyn CachePolicy> {
    match name {
        "lru" => Arc::new(Lru::with_bound(bound)),
        "fifo" => Arc::new(Fifo::with_bound(bound)),
        "cost" => Arc::new(CostAware::with_bound(bound)),
        "scan" => Arc::new(ScanResistant::with_bound(bound)),
        _ => unreachable!(),
    }
}
fn hit(cache: &ReprCache, n: usize) {
    let target = format!("urn:bench:{n}");
    let request = Request::new(Verb::Source, Iri::parse(&target).unwrap());
    let _ = cache.get(&CacheKey::new(request.id(), 0), None);
}
fn store(cache: &ReprCache, n: usize, size: usize) -> bool {
    let target = format!("urn:bench:{n}");
    let request = Request::new(Verb::Source, Iri::parse(&target).unwrap());
    cache.store(
        CacheKey::new(request.id(), 0),
        target,
        Representation::new(ReprType::new("text/plain"), vec![0; size]).cacheable(),
        cache.snapshot(),
        Some(if size > 64 { 100 } else { 1 }),
    )
}
fn main() {
    const SAMPLES: usize = 20;
    const WARMUP: usize = 5;
    println!("policy,workload,residents,samples,warmup,admitted,victims,median_ns_insert,min_ns_insert,max_ns_insert,ns_victim");
    for size in [100, 1000, 10000] {
        for name in [
            "lru",
            "fifo",
            "cost",
            "scan",
            "partition-lru",
            "partition-fifo",
            "partition-cost",
            "partition-scan",
        ] {
            for workload in ["single", "multi", "below"] {
                if workload == "below" && !name.starts_with("partition-") {
                    continue;
                }
                let bound = CacheBound::new(
                    if workload == "below" {
                        size + SAMPLES + WARMUP + 1
                    } else {
                        size
                    },
                    (size
                        + if workload == "below" {
                            SAMPLES + WARMUP + 1
                        } else {
                            0
                        })
                        * 64,
                );
                let child = name.strip_prefix("partition-").unwrap_or(name);
                let p = policy(child, bound);
                let p: Arc<dyn CachePolicy> = if name.starts_with("partition-") {
                    Arc::new(Partitioned::new(p))
                } else {
                    p
                };
                let cache = ReprCache::new(p);
                for n in 0..size {
                    assert!(store(&cache, n, 64));
                    if child == "scan" && workload != "below" {
                        hit(&cache, n);
                    }
                }
                let mut times = Vec::new();
                let mut victims = 0;
                let mut admitted = 0;
                for n in 0..(SAMPLES + WARMUP) {
                    let before = cache.evictions();
                    let start = Instant::now();
                    let ok = store(&cache, size + n, if workload == "multi" { 640 } else { 64 });
                    let elapsed = start.elapsed().as_nanos();
                    if n >= WARMUP {
                        times.push(elapsed);
                        victims += cache.evictions() - before;
                        admitted += usize::from(ok);
                    }
                    if workload == "multi" {
                        store(&cache, size + n, 64);
                        if child == "scan" {
                            hit(&cache, size + n);
                        }
                        while cache.len() < size {
                            let refill = size + SAMPLES + WARMUP + n * 10 + cache.len();
                            store(&cache, refill, 64);
                            if child == "scan" {
                                hit(&cache, refill);
                            }
                        }
                    } else if child == "scan" && workload == "single" {
                        hit(&cache, size + n);
                    }
                }
                times.sort_unstable();
                let total: u128 = times.iter().sum();
                println!(
                    "{name},{workload},{size},{SAMPLES},{WARMUP},{admitted},{victims},{},{},{},{}",
                    times[SAMPLES / 2],
                    times[0],
                    times[SAMPLES - 1],
                    if victims == 0 {
                        0
                    } else {
                        total / u128::from(victims)
                    }
                );
            }
        }
    }
}
