//! **What the cone keeps alive once every entry is gone** (ledger #4681, Step 4).
//!
//! Sets held only by other sets must be freed once no entry or in-flight request holds
//! them. The count of live sets is process-wide, so this file holds one test and runs in a
//! test binary of its own.

use std::sync::Arc;

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, CacheBound, Capability, EndpointSpace, Iri, Kernel, Lru, ReprType,
    Representation, Request, UriTemplate, Verb,
};

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn text(body: impl Into<Vec<u8>>) -> Representation {
    Representation::new(ReprType::new("text/plain"), body.into())
}

fn read(kernel: &Kernel, target: &str) -> Representation {
    block_on(kernel.issue(Request::new(Verb::Source, iri(target)), &Capability::root())).unwrap()
}

#[test]
fn once_every_entry_is_evicted_only_the_residents_sets_are_alive() {
    // `urn:r:{n}` sources `n - 1` and declares `urn:t:{n}`; `urn:fan:{n}` sources ten
    // levels of the chain; `urn:fill:{n}` depends on nothing but its own name.
    let space = EndpointSpace::new()
        .bind(
            UriTemplate::parse("urn:r:{n}").unwrap(),
            AsyncFnEndpoint::new("level", |inv| {
                let n: u64 = inv.bindings.get("n").unwrap().parse().unwrap();
                Box::pin(async move {
                    let mut answer = text(n.to_string()).depends_on(format!("urn:t:{n}"));
                    if n > 0 {
                        inv.source(&iri(&format!("urn:r:{}", n - 1))).await?;
                    }
                    answer = answer.cacheable();
                    Ok(answer)
                })
            }),
        )
        .bind(
            UriTemplate::parse("urn:fan:{n}").unwrap(),
            AsyncFnEndpoint::new("fan", |inv| {
                let n: u64 = inv.bindings.get("n").unwrap().parse().unwrap();
                Box::pin(async move {
                    for k in 0..10 {
                        inv.source(&iri(&format!("urn:r:{}", n + k))).await?;
                    }
                    Ok(text("fan").cacheable())
                })
            }),
        )
        .bind(
            UriTemplate::parse("urn:fill:{n}").unwrap(),
            AsyncFnEndpoint::new("fill", |inv| {
                let n = inv.bindings.get("n").unwrap_or_default().to_string();
                Box::pin(async move { Ok(text(n).cacheable()) })
            }),
        );
    let bound = 4;
    let kernel = Kernel::new(Arc::new(space))
        .with_max_depth(u32::MAX / 2)
        .with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(
            bound,
            usize::MAX,
        ))))
        .with_cone_validity(true)
        .with_cone_shadow(true);
    let before = Kernel::cone_sets_alive();

    for n in [0, 40, 80] {
        read(&kernel, &format!("urn:fan:{n}"));
    }
    // The top's set holds the whole chain's, though all but the last four entries were
    // evicted on the way up (C4).
    let top = read(&kernel, "urn:r:99");
    assert_eq!(top.cone_shape(), Some((100, 99)));
    let held = Kernel::cone_sets_alive() - before;
    assert!(held >= 100, "the chain's sets are alive: {held}");
    drop(top);
    kernel.cut("urn:t:50");

    // Every one of those entries evicted by fillers.
    for n in 0..(2 * bound) {
        read(&kernel, &format!("urn:fill:{n}"));
    }
    assert_eq!(kernel.cache_len(), bound);
    // Only the resident fillers' sets (a leaf each, over the filler's own name) are alive.
    assert_eq!(
        Kernel::cone_sets_alive() - before,
        bound as u64,
        "no set outlives every entry that rests on it"
    );
    // Churn: 3,000 fillers through a bound of four leave about 3,000 dead registrations
    // unless the amortized prune drops them. `registrations` counts the dead too, so the
    // bound is on the live ones, plus the prune floor (1,024), plus slack for the
    // additions that trigger a prune.
    for n in 0..3_000 {
        read(&kernel, &format!("urn:fill:{}", 1_000 + n));
    }
    let census = kernel.cone_census();
    let alive = census.registrations - census.dead_registrations;
    assert!(
        census.dead_registrations <= alive + 1_024 + 16,
        "{census:?}"
    );
    assert_eq!(
        Kernel::cone_sets_alive() - before,
        bound as u64,
        "the churn's sets died with their entries"
    );
    assert!(kernel.cone_disagreements().is_empty());
    drop(kernel);
    assert_eq!(
        Kernel::cone_sets_alive(),
        before,
        "the kernel's sets died with it"
    );
}
