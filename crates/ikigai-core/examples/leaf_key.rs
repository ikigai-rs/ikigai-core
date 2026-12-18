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
//! - **edit stream**: the shape a downstream edit-stream benchmark timed (ledger #4854):
//!   cheap leaves probed over and over, an edit between passes. [`STREAM_LEAVES`] leaves,
//!   each read in the empty chain and in one of four corridors (which corridor rotates
//!   with the pass), and [`STREAM_COMPOSITES`] composites that each read one leaf: 40
//!   probes a pass. Between passes one leaf is edited (its thread cut), [`EDITS`] edits in
//!   all. Reported per probed lookup, with the evaluations each side ran and the switch's
//!   cost per probe (on minus off).
//!
//! With `LEAF_KEY_PREFIX_SHADOW=1` the edit stream also runs twice more with the
//! consulted-prefix shadow on (ledger #4984, `Kernel::with_prefix_shadow`), the leaf key off
//! and then on (ledger #4991), and prints what a key on each kept answer's consulted prefix
//! would have shared.
//!
//! A release build is what the numbers mean.

use std::sync::atomic::{AtomicU64, Ordering};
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
/// Leaves in the edit stream, each probed in two chains a pass.
const STREAM_LEAVES: u32 = 15;
/// Composites in the edit stream, each probed once a pass.
const STREAM_COMPOSITES: u32 = 10;
/// Edits in the edit stream: one between each pair of passes.
const EDITS: u32 = 200;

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
    /// Reads the pinned clock (ledger #4855): in a corridor with a fixed clock.
    Pinned,
    /// Reads its grant (ledger #4855).
    Granted,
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
    let space = space
        .bind(
            Exact::new("urn:pinned"),
            FnEndpoint::new("pinned", |inv| {
                let at = inv.pinned_now().map_or(0, |t| t.as_millis());
                Ok(text(at.to_string().into_bytes()).cacheable())
            }),
        )
        .bind(
            Exact::new("urn:granted"),
            FnEndpoint::new("granted", |inv| {
                let said = if inv.grant().is_some() { "g" } else { "n" };
                Ok(text(said.as_bytes().to_vec()).cacheable())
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
    let kernel = if matches!(what, Read::Granted) {
        kernel.with_grants(&Capability::root(), [("urn:granted", ["urn:cap:anything"])])
    } else {
        kernel
    };
    let target = match what {
        Read::Leaf => "urn:leaf",
        Read::Composite => "urn:composite",
        Read::Miss => "urn:volatile",
        Read::Wrapped => "urn:wrapped",
        Read::Pinned => "urn:pinned",
        Read::Granted => "urn:granted",
    };
    let cap = Capability::root();
    let scope = || {
        if matches!(what, Read::Pinned) {
            Scope::empty().with_named_at(
                iri("urn:ctx:time:bench"),
                Arc::new(EndpointSpace::new()),
                Arc::new(ikigai_core::FixedClock::at(1_000)),
            )
        } else if chain {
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

/// One edit stream's time and the evaluations it ran.
fn stream_point(leaf_key: bool) -> (Duration, u64, u32) {
    stream_point_with(leaf_key, false).0
}

/// The edit stream, and with `shadow` the consulted-prefix shadow's counts from its first run.
fn stream_point_with(
    leaf_key: bool,
    shadow: bool,
) -> (
    (Duration, u64, u32),
    Option<ikigai_core::PrefixShadowCounts>,
) {
    let mut counted = None;
    let evaluations = Arc::new(AtomicU64::new(0));
    let leaf: Arc<dyn Endpoint> = {
        let evaluations = Arc::clone(&evaluations);
        Arc::new(FnEndpoint::new("leaf", move |inv| {
            evaluations.fetch_add(1, Ordering::Relaxed);
            let n = inv.bindings.get("n").expect("n").to_string();
            inv.depends_on(format!("urn:edit:{n}"));
            Ok(text(n.into_bytes()).cacheable())
        }))
    };
    let composite: Arc<dyn Endpoint> = {
        let evaluations = Arc::clone(&evaluations);
        Arc::new(AsyncFnEndpoint::new("composite", move |inv| {
            evaluations.fetch_add(1, Ordering::Relaxed);
            let n = inv.bindings.get("n").expect("n").to_string();
            Box::pin(async move {
                let leaf = inv.source(&iri(&format!("urn:leaf:{n}"))).await?;
                Ok(text(leaf.bytes).cacheable())
            })
        }))
    };
    let corridors: Vec<Iri> = (0..4)
        .map(|c| iri(&format!("urn:ctx:corridor:{c}")))
        .collect();
    let leaves: Vec<Iri> = (0..STREAM_LEAVES)
        .map(|n| iri(&format!("urn:leaf:{n}")))
        .collect();
    let composites: Vec<Iri> = (0..STREAM_COMPOSITES)
        .map(|n| iri(&format!("urn:composite:{n}")))
        .collect();
    let probes = (EDITS + 1) * (2 * STREAM_LEAVES + STREAM_COMPOSITES);
    let mut runs = Vec::new();
    let samples = (0..REPS)
        .map(|_| {
            evaluations.store(0, Ordering::Relaxed);
            let kernel = bounded(Kernel::new(Arc::new(
                EndpointSpace::new()
                    .bind_arc(
                        UriTemplate::parse("urn:leaf:{n}").unwrap(),
                        Arc::clone(&leaf),
                    )
                    .bind_arc(
                        UriTemplate::parse("urn:composite:{n}").unwrap(),
                        Arc::clone(&composite),
                    ),
            )))
            .with_leaf_key(leaf_key)
            .with_prefix_shadow(shadow);
            let cap = Capability::root();
            let probe = |target: &Iri, scope: Scope| {
                block_on(kernel.issue_in(Request::new(Verb::Source, target.clone()), &cap, scope))
                    .expect("resolves");
            };
            let started = Instant::now();
            for pass in 0..=EDITS {
                if pass > 0 {
                    kernel.cut(format!("urn:edit:{}", (pass - 1) % STREAM_LEAVES));
                }
                let corridor = &corridors[pass as usize % corridors.len()];
                for leaf in &leaves {
                    probe(leaf, Scope::empty());
                    probe(
                        leaf,
                        Scope::empty().with_named(corridor.clone(), Arc::new(EndpointSpace::new())),
                    );
                }
                for composite in &composites {
                    probe(composite, Scope::empty());
                }
            }
            let elapsed = started.elapsed();
            runs.push(evaluations.load(Ordering::Relaxed));
            if counted.is_none() {
                counted = kernel.prefix_shadow_counts();
            }
            elapsed
        })
        .collect();
    ((median(samples), runs[0], probes), counted)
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
        ("pinned-clock hit", Read::Pinned, true),
        ("grant-reading hit", Read::Granted, false),
    ];
    for (label, what, chain) in points {
        println!(
            "{label:<22}  on {:>8} ns   off {:>8} ns   (per read)",
            read_point(true, what, chain).as_nanos(),
            read_point(false, what, chain).as_nanos(),
        );
    }
    println!();
    for work in [0, WORK] {
        println!(
            "route cut + re-read, leaf work {work:>5}  on {:>8} ns   off {:>8} ns   (per composite)",
            cut_point(true, work).as_nanos(),
            cut_point(false, work).as_nanos(),
        );
    }
    println!();
    let (on, on_runs, probes) = stream_point(true);
    let (off, off_runs, _) = stream_point(false);
    println!(
        "edit stream ({probes} probes, {EDITS} edits)  on {:>8} µs   off {:>8} µs   (per stream)",
        on.as_micros(),
        off.as_micros(),
    );
    println!(
        "  evaluations  on {on_runs}   off {off_runs};   per probed lookup  on {} ns   off {} ns;   switch costs {:+.0} ns a probe",
        (on / probes).as_nanos(),
        (off / probes).as_nanos(),
        (on.as_nanos() as f64 - off.as_nanos() as f64) / f64::from(probes),
    );
    if std::env::var("LEAF_KEY_PREFIX_SHADOW").is_ok_and(|value| value == "1") {
        let ((shadowed, _, _), counts) = stream_point_with(false, true);
        let c = counts.expect("the shadow is on");
        println!(
            "edit stream, leaf key off, prefix shadow on  {:>8} µs   (off and no shadow {:>8} µs)",
            shadowed.as_micros(),
            off.as_micros(),
        );
        println!(
            "  prefix shadow  kept {}, exact {}, would share {}; consulted {} of {} chain members; {} whole keys, {} prefix keys",
            c.kept, c.exact, c.shared, c.consulted_members, c.chain_members, c.whole_keys, c.prefix_keys,
        );
        // The leaf key on beside the shadow (ledger #4991): a leaf hit reports its own
        // resolution's position, so the composites over leaf hits are measured too.
        let ((shadowed, _, _), counts) = stream_point_with(true, true);
        let c = counts.expect("the shadow is on");
        println!(
            "edit stream, leaf key on, prefix shadow on   {:>8} µs   (on and no shadow  {:>8} µs)",
            shadowed.as_micros(),
            on.as_micros(),
        );
        println!(
            "  prefix shadow  kept {}, exact {}, would share {}; consulted {} of {} chain members; {} whole keys, {} prefix keys",
            c.kept, c.exact, c.shared, c.consulted_members, c.chain_members, c.whole_keys, c.prefix_keys,
        );
    }
}
