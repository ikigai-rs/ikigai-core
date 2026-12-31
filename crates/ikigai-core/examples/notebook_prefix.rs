//! Notebook-shaped prefix-shadow experiment. Run with:
//! `cargo run --release -p ikigai-core --example notebook_prefix`.
//!
//! With `NOTEBOOK_PREFIX_TIME=1` it instead times the shadow's own cost on this workload
//! (ledger #5171): the whole workload with the shadow off and on, alternating, [`REPS`]
//! times each, and reports the difference of the medians per kept answer.
use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, CacheBound, Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, Lru,
    ReprType, Representation, Request, Scope, Space, Verb,
};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::time::Instant;

const PEOPLE: usize = 8;
const PASSES: usize = 20;
const REPS: usize = 21;
fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}
fn text(s: &str) -> Representation {
    Representation::new(ReprType::new("text/plain"), s.as_bytes().to_vec()).cacheable()
}

/// Runs the workload; with `report` prints the shadow's counts and the compute times.
/// Answers the time spent issuing, in nanoseconds, and the answers kept (0 with the
/// shadow off).
fn run(leaf: bool, grants: bool, shadow: bool, report: bool) -> (u128, u64) {
    let times: Arc<[AtomicU64; 3]> = Arc::new(std::array::from_fn(|_| AtomicU64::new(0)));
    let calls: Arc<[AtomicU64; 3]> = Arc::new(std::array::from_fn(|_| AtomicU64::new(0)));
    let composite = |kind: usize, child: &'static str, trail: bool| {
        let times = Arc::clone(&times);
        let calls = Arc::clone(&calls);
        AsyncFnEndpoint::new("notebook composition", move |inv| {
            let times = Arc::clone(&times);
            let calls = Arc::clone(&calls);
            Box::pin(async move {
                let value = inv.source(&iri(child)).await?;
                if trail {
                    inv.source(&iri("urn:note:trail:current")).await?;
                }
                let start = Instant::now();
                // Model CPU work independently of the kernel's lookup machinery.
                let mut hash = blake3::hash(&value.bytes);
                for _ in 0..100 {
                    hash = blake3::hash(hash.as_bytes());
                }
                let result = text(hash.to_hex().as_ref());
                times[kind].fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
                calls[kind].fetch_add(1, Ordering::Relaxed);
                Ok(result)
            })
        })
    };
    let corpus: Arc<dyn Space> = Arc::new(
        EndpointSpace::new()
            .bind(
                Exact::new("urn:note:passage"),
                FnEndpoint::new("passage", |inv| {
                    inv.depends_on("urn:note:corpus-edit");
                    Ok(text("passage"))
                }),
            )
            .bind(
                Exact::new("urn:note:page"),
                composite(0, "urn:note:passage", false),
            )
            .bind(
                Exact::new("urn:note:page:trail"),
                composite(0, "urn:note:passage", true),
            )
            .bind(
                Exact::new("urn:note:neighborhood"),
                composite(2, "urn:note:passage", false),
            )
            .bind(
                Exact::new("urn:note:entity"),
                composite(1, "urn:note:neighborhood", false),
            )
            .bind(
                Exact::new("urn:note:entity:trail"),
                composite(1, "urn:note:neighborhood", true),
            ),
    );
    let people: Vec<Arc<dyn Space>> = (0..PEOPLE)
        .map(|p| {
            let trail = format!("trail {p}");
            let person_trail = trail.clone();
            let workspace = format!("workspace {p}");
            Arc::new(
                EndpointSpace::new()
                    .bind(
                        Exact::new("urn:note:trail:current"),
                        FnEndpoint::new("trail", move |_| Ok(text(&trail))),
                    )
                    .bind(
                        Exact::new(format!("urn:note:trail:person:{p}")),
                        FnEndpoint::new("person trail", move |_| Ok(text(&person_trail))),
                    )
                    .bind(
                        Exact::new(format!("urn:note:workspace:person:{p}")),
                        FnEndpoint::new("workspace", move |_| Ok(text(&workspace))),
                    ),
            ) as Arc<dyn Space>
        })
        .collect();
    let mut kernel = Kernel::new(Arc::new(EndpointSpace::new()))
        .with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(
            1 << 20,
            usize::MAX,
        ))))
        .with_leaf_key(leaf)
        .with_prefix_shadow(shadow);
    if grants {
        kernel = kernel.with_grants(
            &Capability::root(),
            [("urn:note:page", ["urn:cap:corpus:read"])],
        );
    }
    let role = Capability::scoped(["urn:cap:corpus:read"]);
    let targets = [
        "urn:note:page",
        "urn:note:entity",
        "urn:note:page:trail",
        "urn:note:entity:trail",
    ];
    let mut top_shared = [0u64; 4];
    let start = Instant::now();
    for pass in 0..PASSES {
        if pass > 0 {
            kernel.cut("urn:note:corpus-edit");
        }
        for (p, person) in people.iter().enumerate() {
            for (i, target) in targets.iter().enumerate() {
                let scope = Scope::empty()
                    .with_named(iri(&format!("urn:person:{p}")), Arc::clone(person))
                    .with_named(iri("urn:corpus:one"), Arc::clone(&corpus));
                block_on(kernel.issue_in(Request::new(Verb::Source, iri(target)), &role, scope))
                    .unwrap();
                // The first person establishes each pure top-level prefix after a cut.
                if p > 0 && i < 2 {
                    top_shared[i] += 1;
                }
            }
        }
    }
    let elapsed = start.elapsed().as_nanos();
    let kept = kernel.prefix_shadow_counts().map_or(0, |c| c.kept);
    if !report {
        return (elapsed, kept);
    }
    let c = kernel.prefix_shadow_counts().unwrap();
    println!("leaf {leaf}, grants {grants}: prefix shadow  kept {}, exact {}, would share {}; consulted {} of {} chain members; {} whole keys, {} prefix keys; untracked {}", c.kept, c.exact, c.shared, c.consulted_members, c.chain_members, c.whole_keys, c.prefix_keys, c.untracked);
    for (i, name) in ["page", "entity", "neighborhood"].iter().enumerate() {
        let count = calls[i].load(Ordering::Relaxed);
        println!(
            "  {name}: {count} computes, {:.2} µs/compute, exclusive of subrequests",
            times[i].load(Ordering::Relaxed) as f64 / count as f64 / 1000.0
        );
    }
    let saved: f64 = (0..2)
        .map(|i| {
            top_shared[i] as f64 * times[i].load(Ordering::Relaxed) as f64
                / calls[i].load(Ordering::Relaxed) as f64
                / 1000.0
        })
        .sum();
    println!("  pure top-level candidates: page {}, entity {}; estimated exclusive compute saved {saved:.1} µs", top_shared[0], top_shared[1]);
    (elapsed, kept)
}

fn median(mut values: Vec<u128>) -> u128 {
    values.sort_unstable();
    values[values.len() / 2]
}

/// The shadow's cost per kept answer: the median workload time with the shadow on, less
/// the median with it off, over the answers kept.
fn time(leaf: bool, grants: bool) {
    run(leaf, grants, true, false);
    let (mut off, mut on, mut kept) = (Vec::new(), Vec::new(), 0);
    for _ in 0..REPS {
        off.push(run(leaf, grants, false, false).0);
        let (elapsed, k) = run(leaf, grants, true, false);
        on.push(elapsed);
        kept = k;
    }
    let (off, on) = (median(off), median(on));
    println!(
        "leaf {leaf}, grants {grants}: shadow off {off} ns, on {on} ns, kept {kept}: {} ns per kept answer",
        (on as i128 - off as i128) / kept as i128
    );
}
fn main() {
    for leaf in [false, true] {
        for grants in [false, true] {
            if std::env::var("NOTEBOOK_PREFIX_TIME").is_ok_and(|value| value == "1") {
                time(leaf, grants);
            } else {
                run(leaf, grants, true, true);
            }
        }
    }
}
