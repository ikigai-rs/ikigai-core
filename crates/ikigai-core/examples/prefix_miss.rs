//! Time the proposed marker and prefix lookups without serving anything.
//! Run with `cargo run --release -p ikigai-core --example prefix_miss`.
use ikigai_core::{
    testkit::prefix_fingerprint, EndpointSpace, Iri, Request, RequestId, Scope, Verb,
};
use std::collections::HashMap;
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

type Marker = (RequestId, u64);
type Prefix = (RequestId, u64, u64);

fn scope(corpus: &str, length: usize) -> Scope {
    let mut scope = Scope::empty();
    // The root counts as one. Add two outer corridors for the five-probe case.
    for i in 0..length - 2 {
        scope = scope.with_named(
            Iri::parse(format!("urn:person:{i}")).unwrap(),
            Arc::new(EndpointSpace::new()),
        );
    }
    scope.with_named(Iri::parse(corpus).unwrap(), Arc::new(EndpointSpace::new()))
}

struct Tables {
    markers: HashMap<Marker, [usize; 5]>,
    prefixes: HashMap<Prefix, ()>,
}

impl Tables {
    fn probe(&self, key: Marker, chain: &Scope, r: usize) -> bool {
        let fp = prefix_fingerprint(chain, r, false);
        self.prefixes.contains_key(&(key.0, key.1, fp))
    }

    fn lookup(&self, key: Marker, chain: &Scope, k: usize) -> bool {
        let lengths = self.markers.get(&key).expect("missing benchmark marker");
        lengths[..k].iter().any(|&r| self.probe(key, chain, r))
    }
}

fn measure(label: &str, keys: &[Marker], operation: impl Fn(Marker) -> bool) {
    let batch = |offset: usize| {
        let start = Instant::now();
        let mut unexpected = 0;
        for i in 0..32_768 {
            // Sequential inputs, scattered buckets because both tables hash the key.
            let key = keys[(offset + i) % keys.len()];
            unexpected += usize::from(black_box(operation(black_box(key))));
        }
        let ns = start.elapsed().as_secs_f64() * 1e9 / 32_768.0;
        assert_eq!(unexpected, 0, "unexpected lookup result in {label}");
        ns
    };
    batch(0);
    let mut runs: [f64; 11] = std::array::from_fn(|i| batch((i + 1) * 32_768));
    runs.sort_by(f64::total_cmp);
    println!(
        "{label}, median {:.1} ns, range {:.1} to {:.1} ns",
        runs[5], runs[0], runs[10]
    );
}

fn main() {
    let notebook = scope("urn:corpus:one", 3);
    let longer = scope("urn:corpus:one", 5);
    let stored = scope("urn:corpus:two", 3);
    let fp = prefix_fingerprint(&stored, 1, false);
    for size in [100, 10_000, 1_000_000] {
        // Request identity and the fixed capability fingerprint are already known
        // at lookup. Every marker exists, but the stored corpus differs at r = 1.
        let keys: Vec<Marker> = (0..size)
            .map(|i| {
                let target = Iri::parse(format!("urn:note:page:{i}")).unwrap();
                (Request::new(Verb::Source, target).id(), 42)
            })
            .collect();
        let tables = Tables {
            markers: keys.iter().map(|&key| (key, [1, 2, 3, 4, 5])).collect(),
            prefixes: keys.iter().map(|&(id, cap)| ((id, cap, fp), ())).collect(),
        };
        assert_eq!(tables.markers.len(), size);
        assert_eq!(tables.prefixes.len(), size);
        assert!(tables.lookup(keys[0], &stored, 1));
        println!("{size} entries per table");
        measure("Marker read", &keys, |key| {
            !tables.markers.contains_key(&key)
        });
        for r in 1..=5 {
            let chain = if r <= 3 { &notebook } else { &longer };
            measure(&format!("Probe at length {r}"), &keys, |key| {
                tables.probe(key, chain, r)
            });
        }
        for k in [1, 2, 3, 5] {
            let chain = if k <= 3 { &notebook } else { &longer };
            let unit = if k == 1 { "probe" } else { "probes" };
            measure(&format!("Miss with {k} {unit}"), &keys, |key| {
                tables.lookup(key, chain, k)
            });
        }
    }
}
