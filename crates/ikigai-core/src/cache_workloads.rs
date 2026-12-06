//! Deterministic release-profile workload comparisons using the actual cache.
use super::tests::{named, repr};
use super::{CacheBound, CacheKey, CachePolicy, CostAware, DecayingCostAware, Lru, ReprCache};
use std::sync::Arc;

#[derive(Default)]
struct WorkloadResult {
    hits: usize,
    saved_ms: u64,
    total_ms: u64,
}

struct WorkloadEntry {
    key: CacheKey,
    target: String,
    bytes: usize,
    cost_ms: u64,
}

impl WorkloadEntry {
    fn new(n: usize, bytes: usize, cost_ms: u64) -> Self {
        let (key, target) = named(&format!("urn:measure:{n}"));
        Self {
            key,
            target,
            bytes,
            cost_ms,
        }
    }
}

fn replay_workload(
    policy: Arc<dyn CachePolicy>,
    entries: &[WorkloadEntry],
    trace: impl Iterator<Item = (usize, u64)>,
) -> WorkloadResult {
    let cache = ReprCache::new(policy);
    let mut result = WorkloadResult::default();
    for (n, cost_ms) in trace {
        let entry = &entries[n];
        result.total_ms += cost_ms;
        if cache.get(&entry.key, None).is_some() {
            result.hits += 1;
            result.saved_ms += cost_ms;
        } else {
            cache.store(
                entry.key,
                entry.target.clone(),
                repr(entry.bytes),
                cache.snapshot(),
                Some(cost_ms),
            );
        }
    }
    result
}

struct WorkloadRng(u64);

impl WorkloadRng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }

    fn unit(&mut self) -> f64 {
        // Open interval (0, 1), using the high bits.
        ((self.next() >> 12) as f64 + 0.5) / ((1u64 << 52) as f64)
    }

    fn index(&mut self, len: usize) -> usize {
        (self.unit() * len as f64) as usize
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for end in (1..items.len()).rev() {
            items.swap(end, self.index(end + 1));
        }
    }

    fn log_normal(&mut self, median: f64) -> u64 {
        let normal = (-2.0 * self.unit().ln()).sqrt() * (std::f64::consts::TAU * self.unit()).cos();
        (median * normal.exp()).round().max(1.0) as u64
    }
}

fn sized_entries(seed: u64, count: usize) -> Vec<WorkloadEntry> {
    let mut rng = WorkloadRng(seed ^ 0x58ce_7625_9af0_3b81);
    (0..count)
        .map(|n| {
            let cost_ms = rng.log_normal(4.0);
            let bytes = rng.log_normal(64.0) as usize;
            WorkloadEntry::new(n, bytes, cost_ms)
        })
        .collect()
}

const SHIFT_PHASE: usize = 10_000;

fn phased_zipf_trace(seed: u64, count: usize) -> Vec<usize> {
    let mut ranking: Vec<_> = (0..count).collect();
    let mut cdf = Vec::with_capacity(count);
    let mut sum = 0.0;
    for rank in 1..=count {
        sum += (rank as f64).powf(-0.8);
        cdf.push(sum);
    }

    let mut ranking_rng = WorkloadRng(seed);
    let mut demand_rng = WorkloadRng(seed ^ 0xd23e_4c93_716a_b805);
    ranking_rng.shuffle(&mut ranking);
    let hot = count / 5;
    let mut hot_ranks: Vec<_> = (0..hot).collect();
    let mut cold_ranks: Vec<_> = (hot..count).collect();
    let mut trace = Vec::with_capacity(8 * SHIFT_PHASE);
    for phase in 0..8 {
        if phase != 0 {
            ranking_rng.shuffle(&mut hot_ranks);
            ranking_rng.shuffle(&mut cold_ranks);
            for (&a, &b) in hot_ranks.iter().zip(&cold_ranks).take(hot / 2) {
                ranking.swap(a, b);
            }
        }
        for _ in 0..SHIFT_PHASE {
            let draw = demand_rng.unit() * sum;
            trace.push(ranking[cdf.partition_point(|&limit| limit <= draw)]);
        }
    }
    trace
}

fn greedy_phase_reference(entries: &[WorkloadEntry], trace: &[usize], capacity: usize) -> u64 {
    let (phases, remainder) = trace.as_chunks::<SHIFT_PHASE>();
    assert!(remainder.is_empty());
    phases
        .iter()
        .map(|phase| {
            let mut requests = vec![0u64; entries.len()];
            for &n in phase {
                requests[n] += 1;
            }
            let density =
                |n: usize| (requests[n] * entries[n].cost_ms) as f64 / entries[n].bytes as f64;
            let mut ranked: Vec<_> = (0..entries.len()).filter(|&n| requests[n] > 0).collect();
            ranked.sort_by(|&a, &b| density(b).total_cmp(&density(a)).then_with(|| a.cmp(&b)));
            let mut remaining = capacity;
            let mut saved = 0;
            for n in ranked {
                if entries[n].bytes <= remaining {
                    remaining -= entries[n].bytes;
                    saved += (requests[n] - 1) * entries[n].cost_ms;
                }
            }
            saved
        })
        .sum()
}

fn report_workload(
    scenario: &str,
    seed: u64,
    percent: usize,
    policy: &str,
    lookups: usize,
    reference_ms: u64,
    result: &WorkloadResult,
) {
    println!(
        "workload {scenario} {seed} {percent} {policy} {lookups} {} {} {} {reference_ms}",
        result.hits, result.saved_ms, result.total_ms
    );
}

#[test]
fn cost_policy_workload_measurement() {
    for seed in [4764, 4765, 4766] {
        let entries = sized_entries(seed, 1000);
        let trace = phased_zipf_trace(seed, entries.len());
        for percent in [1, 10] {
            let capacity = entries.iter().map(|e| e.bytes).sum::<usize>() * percent / 100;
            let bound = CacheBound::new(usize::MAX, capacity);
            let reference = greedy_phase_reference(&entries, &trace, capacity);
            let run = |policy| {
                replay_workload(
                    policy,
                    &entries,
                    trace.iter().map(|&n| (n, entries[n].cost_ms)),
                )
            };
            let lru = run(Arc::new(Lru::with_bound(bound)));
            let cost = run(Arc::new(CostAware::with_bound(bound)));
            for (name, result) in [("lru", &lru), ("cost", &cost)] {
                report_workload("zipf", seed, percent, name, trace.len(), reference, result);
            }
            for half in [1000, DecayingCostAware::DEFAULT_HALF_LIFE, 10_000, 100_000] {
                let result = run(Arc::new(DecayingCostAware::new(bound, half)));
                assert!(
                    result.saved_ms > cost.saved_ms.max(lru.saved_ms),
                    "seed {seed}, capacity {percent}%, half-life {half}: saved {} ms vs CostAware {} ms and LRU {} ms",
                    result.saved_ms,
                    cost.saved_ms,
                    lru.saved_ms,
                );
                report_workload(
                    "zipf",
                    seed,
                    percent,
                    &half.to_string(),
                    trace.len(),
                    reference,
                    &result,
                );
            }
        }
    }
}

#[test]
fn cost_policy_comparison_traces() {
    let mut random = 4764u64;
    let mut adverse_shift = Vec::new();
    for phase in 0..8 {
        for _ in 0..3000 {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            let n = (random >> 32) as usize;
            adverse_shift.push(if n.is_multiple_of(10) {
                n % 800
            } else {
                phase * 100 + n % 100
            });
        }
    }
    let scan: Vec<_> = (0..30).flat_map(|_| 0..800).collect();
    let repl: Vec<_> = (0..800)
        .flat_map(|i| (0..30).map(move |n| if n < 24 { n % 8 } else { 8 + (i * 6 + n) % 792 }))
        .collect();
    let fixed = sized_entries(4764, 800);
    let equal: Vec<_> = (0..800).map(|n| WorkloadEntry::new(n, 16, 0)).collect();
    for (name, trace, entries) in [
        ("adverse-shift", &adverse_shift, &equal),
        ("scan", &scan, &fixed),
        ("repl", &repl, &fixed),
    ] {
        for percent in [1, 10] {
            let capacity = entries.iter().map(|e| e.bytes).sum::<usize>() * percent / 100;
            let bound = CacheBound::new(usize::MAX, capacity);
            let run = |policy| {
                let mut rng = WorkloadRng(987654321);
                replay_workload(
                    policy,
                    entries,
                    trace.iter().map(|&n| {
                        let cost_ms = if name == "adverse-shift" {
                            if rng.next() >> 60 < 2 {
                                20
                            } else {
                                1
                            }
                        } else {
                            entries[n].cost_ms
                        };
                        (n, cost_ms)
                    }),
                )
            };
            for (label, policy) in [
                (
                    "lru",
                    Arc::new(Lru::with_bound(bound)) as Arc<dyn CachePolicy>,
                ),
                ("cost", Arc::new(CostAware::with_bound(bound))),
            ] {
                report_workload(name, 4764, percent, label, trace.len(), 0, &run(policy));
            }
            for half in [1000, 3000, DecayingCostAware::DEFAULT_HALF_LIFE, 12_000] {
                let result = run(Arc::new(DecayingCostAware::new(bound, half)));
                report_workload(
                    name,
                    4764,
                    percent,
                    &half.to_string(),
                    trace.len(),
                    0,
                    &result,
                );
            }
        }
    }
}
