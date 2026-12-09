//! The leaf key's cost and its gain (ledger #4844, `Kernel::with_leaf_key`).
//!
//! ```text
//! cargo run --release -p ikigai-core --example leaf_key
//! ```
//!
//! Each point is the median of [`REPS`] timed runs in this process, with the switch ON
//! against OFF on the same workload:
//!
//! - **leaf hit, root / chain**: one top-level read served from the cache, per read, of an
//!   endpoint that issues nothing: with the switch on it is a leaf hit, off a chain-keyed
//!   hit. Once with the empty chain and once inside a named corridor.
//! - **composite hit**: the same for an endpoint that issues one sub-request. On, it pays
//!   the identity and the partition hash, an absent leaf lookup, then the chain's key.
//! - **miss**: a read of an endpoint that issues nothing and is never cacheable, so every
//!   read computes. On, it pays the identity, the hash and both lookups.
//! - **wrapped hit**: a hit on an endpoint a space wraps afresh for every resolution (an
//!   access log's shape). On, it pays only the check that keeps such an instance on the
//!   chain's key.
//!
//! Every point first reads its target once in a corridor of its own: the leaf key takes an
//! instance only from its second sighting, so the timed reads see a returning one.
//! - **route cut + re-read**: [`LEAVES`] composites each read one leaf through a threaded
//!   route; the route is cut and every composite read again. Reported per composite, for a
//!   leaf that costs nothing and for one that spins [`WORK`] rounds of a hash.
//!
//! A release build is what the numbers mean.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, CacheBound, Capability, Endpoint, EndpointSpace, Exact, Fallback, FnEndpoint,
    Invocation, Iri, Kernel, Lru, ReprType, Representation, Request, Resolution, Scope, Space,
    Threaded, UriTemplate, Verb,
};

/// Timed runs per point; the median is reported.
const REPS: usize = 21;
/// Reads per timed run of a hit point.
const READS: u32 = 10_000;
/// Composites (and leaves) in the route-cut point.
const LEAVES: u32 = 1_000;
/// Rounds of work an expensive leaf spins.
const WORK: u32 = 2_000;

fn text(bytes: Vec<u8>) -> Representation {
    Representation::new(ReprType::new("text/plain"), bytes)
}

fn iri(s: &str) -> Iri {
    Iri::parse(s).expect("an IRI")
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

fn bounded(kernel: Kernel) -> Kernel {
    kernel.with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(
        1 << 20,
        usize::MAX,
    ))))
}

fn spin(rounds: u32, seed: &str) -> Vec<u8> {
    let mut digest = blake3::hash(seed.as_bytes());
    for _ in 0..rounds {
        digest = blake3::hash(digest.as_bytes());
    }
    digest.to_hex().as_bytes()[..8].to_vec()
}

#[derive(Clone, Copy)]
enum Read {
    Leaf,
    Composite,
    Miss,
    Wrapped,
}

/// An opaque wrapper, built afresh per resolution by [`Fresh`].
struct Wrap(Arc<dyn Endpoint>);

#[async_trait::async_trait]
impl Endpoint for Wrap {
    async fn invoke(&self, inv: &Invocation<'_>) -> ikigai_core::Result<Representation> {
        self.0.invoke(inv).await
    }
    fn name(&self) -> &str {
        self.0.name()
    }
}

struct Fresh(Arc<dyn Space>);

impl Space for Fresh {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        self.0
            .resolve(request, scope)
            .map_endpoint(|e| Arc::new(Wrap(e)) as Arc<dyn Endpoint>)
    }
}

fn read_point(on: bool, what: Read, chain: bool) -> Duration {
    let space = EndpointSpace::new()
        .bind(
            Exact::new("urn:leaf"),
            FnEndpoint::new("leaf", |_| Ok(text(b"v".to_vec()).cacheable())),
        )
        .bind(
            Exact::new("urn:volatile"),
            FnEndpoint::new("volatile", |_| Ok(text(b"v".to_vec()))),
        )
        .bind(
            Exact::new("urn:composite"),
            AsyncFnEndpoint::new("composite", |inv| {
                Box::pin(async move {
                    let leaf = inv.source(&iri("urn:leaf")).await?;
                    Ok(text(leaf.bytes).cacheable())
                })
            }),
        );
    let wrapped = EndpointSpace::new().bind(
        Exact::new("urn:wrapped"),
        FnEndpoint::new("wrapped", |_| Ok(text(b"v".to_vec()).cacheable())),
    );
    let kernel = bounded(Kernel::new(Arc::new(Fallback::new(vec![
        Arc::new(space) as Arc<dyn Space>,
        Arc::new(Fresh(Arc::new(wrapped))),
    ]))))
    .with_leaf_key(on);
    let target = match what {
        Read::Leaf => "urn:leaf",
        Read::Composite => "urn:composite",
        Read::Miss => "urn:volatile",
        Read::Wrapped => "urn:wrapped",
    };
    let cap = Capability::root();
    let scope = || {
        if chain {
            Scope::empty().with_named(iri("urn:ctx:bench"), Arc::new(EndpointSpace::new()))
        } else {
            Scope::empty()
        }
    };
    let read = || {
        block_on(kernel.issue_in(Request::new(Verb::Source, iri(target)), &cap, scope()))
            .expect("resolves")
    };
    // The first sighting, in a corridor of its own.
    let first =
        Scope::empty().with_named(iri("urn:ctx:first-sight"), Arc::new(EndpointSpace::new()));
    block_on(kernel.issue_in(Request::new(Verb::Source, iri(target)), &cap, first))
        .expect("resolves");
    read();
    let samples = (0..REPS)
        .map(|_| {
            let started = Instant::now();
            for _ in 0..READS {
                read();
            }
            started.elapsed() / READS
        })
        .collect();
    median(samples)
}

fn cut_point(leaf_key: bool, work: u32) -> Duration {
    let leaf: Arc<dyn Endpoint> = Arc::new(FnEndpoint::new("leaf", move |inv| {
        let n = inv.bindings.get("n").expect("n").to_string();
        Ok(text(spin(work, &n)).cacheable())
    }));
    let composite: Arc<dyn Endpoint> = Arc::new(AsyncFnEndpoint::new("composite", |inv| {
        let n = inv.bindings.get("n").expect("n").to_string();
        Box::pin(async move {
            let leaf = inv.source(&iri(&format!("urn:leaf:{n}"))).await?;
            Ok(text(leaf.bytes).cacheable())
        })
    }));
    let samples = (0..REPS)
        .map(|_| {
            let kernel = bounded(Kernel::new(Arc::new(Fallback::new(vec![
                Arc::new(Threaded::new(
                    Arc::new(EndpointSpace::new().bind_arc(
                        UriTemplate::parse("urn:leaf:{n}").unwrap(),
                        Arc::clone(&leaf),
                    )),
                    "urn:route",
                )),
                Arc::new(EndpointSpace::new().bind_arc(
                    UriTemplate::parse("urn:composite:{n}").unwrap(),
                    Arc::clone(&composite),
                )),
            ]))))
            .with_leaf_key(leaf_key);
            let cap = Capability::root();
            let read_all = || {
                for n in 0..LEAVES {
                    let target = iri(&format!("urn:composite:{n}"));
                    block_on(kernel.issue(Request::new(Verb::Source, target), &cap))
                        .expect("resolves");
                }
            };
            read_all();
            let started = Instant::now();
            kernel.cut("urn:route");
            read_all();
            started.elapsed() / LEAVES
        })
        .collect();
    median(samples)
}

fn main() {
    println!("leaf key (ledger #4844), median of {REPS} runs, release build expected\n");
    let points = [
        ("leaf hit, root", Read::Leaf, false),
        ("leaf hit, chain", Read::Leaf, true),
        ("composite hit, root", Read::Composite, false),
        ("composite hit, chain", Read::Composite, true),
        ("miss, root", Read::Miss, false),
        ("miss, chain", Read::Miss, true),
        ("wrapped hit, root", Read::Wrapped, false),
    ];
    for (label, what, chain) in points {
        println!(
            "{label:<22}  on {:>9.0?}   off {:>9.0?}   (per read)",
            read_point(true, what, chain),
            read_point(false, what, chain),
        );
    }
    println!();
    for work in [0, WORK] {
        println!(
            "route cut + re-read, leaf work {work:>5}  on {:>9.1?}   off {:>9.1?}   (per composite)",
            cut_point(true, work),
            cut_point(false, work),
        );
    }
}
