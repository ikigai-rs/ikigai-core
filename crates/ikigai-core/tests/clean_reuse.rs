//! **Reuse at any depth for clean entries** (ledger #4581, `Kernel::with_clean_reuse`).
//!
//! With clean reuse off, a cached answer whose computation consumed δ levels is served at
//! depth `n` only where `n + δ ≤ max_depth` (ledger #3792), so a warm cache needs the same
//! budget as a cold evaluation. With clean reuse on (the default since 0.5.7, ledger
//! #4598), an answer whose computation met no depth
//! refusal anywhere is served at any depth within the budget; one that met a refusal only
//! at the depth it was computed at. What these pin:
//!
//! - a clean entry computed at depth 0 with δ = k is served at depth `n` where `n + k` is
//!   past the budget with the switch on, and is a miss with it off;
//! - the budget check stays first: a request past the budget is refused even when a clean
//!   entry for its key exists;
//! - a cached failure is admitted by the same rule;
//! - a composite that catches a refusal and answers is never stored, with the switch on as
//!   with it off (R4.5). That is why no cached entry is ever unclean today; the cache-level
//!   admission of one is pinned in `cache.rs`, and the propagation in `endpoint.rs`;
//! - with the switch on, an answer that catches a refusal can depend on what is cached.
//!   That kept the switch off by default until 0.5.7; `Invocation::issue` now tells
//!   endpoint authors what it means for them.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, Capability, EndpointSpace, Error, Exact, FixedClock, Iri, Kernel, ReprType,
    Representation, Request, UriTemplate, Verb,
};

const MAX: u32 = 4;

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn text(body: impl Into<Vec<u8>>) -> Representation {
    Representation::new(ReprType::new("text/plain"), body.into())
}

fn source(kernel: &Kernel, target: &str) -> ikigai_core::Result<Representation> {
    block_on(kernel.issue(Request::new(Verb::Source, iri(target)), &Capability::root()))
}

/// `urn:chain:{k}` sources `urn:chain:{k-1}` down to a cacheable leaf at `urn:chain:0`,
/// counting runs: issued at depth `n`, it reaches `n + k` (δ = k). `urn:pad:{d}:{k}`
/// issues `urn:chain:{k}` at depth `d` through `d` uncacheable pads. `urn:catch:{k}`
/// sources `urn:chain:{k}`, and answers `deep` in its place if it is refused for depth.
fn space(runs: &Arc<AtomicUsize>) -> EndpointSpace {
    let chain_runs = Arc::clone(runs);
    EndpointSpace::new()
        .bind(
            UriTemplate::parse("urn:chain:{k}").unwrap(),
            AsyncFnEndpoint::new("chain", move |inv| {
                chain_runs.fetch_add(1, Ordering::SeqCst);
                let k: u32 = inv.bindings.get("k").unwrap().parse().unwrap();
                Box::pin(async move {
                    if k == 0 {
                        return Ok(text("leaf").cacheable());
                    }
                    let below = inv.source(&iri(&format!("urn:chain:{}", k - 1))).await?;
                    let mut body = format!("{k}<").into_bytes();
                    body.extend_from_slice(&below.bytes);
                    Ok(text(body).cacheable())
                })
            }),
        )
        .bind(
            UriTemplate::parse("urn:pad:{d}:{k}").unwrap(),
            AsyncFnEndpoint::new("pad", |inv| {
                let d: u32 = inv.bindings.get("d").unwrap().parse().unwrap();
                let k: u32 = inv.bindings.get("k").unwrap().parse().unwrap();
                Box::pin(async move {
                    let next = if d <= 1 {
                        format!("urn:chain:{k}")
                    } else {
                        format!("urn:pad:{}:{k}", d - 1)
                    };
                    Ok(text(inv.source(&iri(&next)).await?.bytes))
                })
            }),
        )
        .bind(
            UriTemplate::parse("urn:catch:{k}").unwrap(),
            AsyncFnEndpoint::new("catch", |inv| {
                let k: u32 = inv.bindings.get("k").unwrap().parse().unwrap();
                Box::pin(async move {
                    let body = match inv.source(&iri(&format!("urn:chain:{k}"))).await {
                        Ok(answer) => answer.bytes,
                        Err(Error::DepthExceeded { .. }) => b"deep".to_vec(),
                        Err(other) => return Err(other),
                    };
                    Ok(text(body).cacheable())
                })
            }),
        )
}

fn kernel(clean_reuse: bool, runs: &Arc<AtomicUsize>) -> Kernel {
    Kernel::new(Arc::new(space(runs)))
        .with_max_depth(MAX)
        .with_clean_reuse(clean_reuse)
}

/// ★ THE POINT OF THE SWITCH. `urn:chain:3` computed at depth 0 consumes δ = 3. Issued at
/// depth 2 (2 + 3 = 5 > 4): with the switch on it is served from the cache, without running
/// anything below; with it off it is a miss, and the fresh evaluation is refused.
#[test]
fn a_clean_entry_is_served_where_its_depth_does_not_fit_only_with_the_switch_on() {
    for clean_reuse in [true, false] {
        let runs = Arc::new(AtomicUsize::new(0));
        let kernel = kernel(clean_reuse, &runs);
        assert!(source(&kernel, "urn:chain:3").is_ok());
        assert_eq!(runs.load(Ordering::SeqCst), 4, "levels 3 to 0, once each");
        let deep = source(&kernel, "urn:pad:2:3");
        if clean_reuse {
            assert_eq!(deep.unwrap().bytes, b"3<2<1<leaf");
            assert_eq!(runs.load(Ordering::SeqCst), 4, "served from the cache");
        } else {
            assert!(
                matches!(deep, Err(Error::DepthExceeded { depth: 5, .. })),
                "{deep:?}"
            );
        }
    }
}

/// With the switch on, a chain of any height builds under a budget of 4, one level per
/// request over a hit on the level below; with it off, only as high as the budget.
#[test]
fn with_the_switch_on_a_chain_builds_past_the_budget_one_level_at_a_time() {
    let runs = Arc::new(AtomicUsize::new(0));
    let reusing = kernel(true, &runs);
    for k in 0..=20 {
        assert!(
            source(&reusing, &format!("urn:chain:{k}")).is_ok(),
            "level {k}"
        );
    }
    assert_eq!(runs.load(Ordering::SeqCst), 21, "each level computed once");
    let fitting = kernel(false, &runs);
    for k in 0..=MAX {
        assert!(source(&fitting, &format!("urn:chain:{k}")).is_ok());
    }
    assert!(matches!(
        source(&fitting, &format!("urn:chain:{}", MAX + 1)),
        Err(Error::DepthExceeded { .. })
    ));
}

/// ★ THE BUDGET CHECK STAYS FIRST. `urn:chain:0` is cached and clean, but issued at depth
/// 5 it is refused before the cache is consulted: no stack goes past the budget.
#[test]
fn a_request_past_the_budget_is_refused_even_when_a_clean_entry_exists() {
    let runs = Arc::new(AtomicUsize::new(0));
    let kernel = kernel(true, &runs);
    assert!(source(&kernel, "urn:chain:0").is_ok());
    let refused = source(&kernel, &format!("urn:pad:{}:0", MAX + 1));
    assert!(
        matches!(&refused, Err(Error::DepthExceeded { depth, target })
            if *depth == MAX + 1 && target.as_str() == "urn:chain:0"),
        "{refused:?}"
    );
}

/// A failure cached until a stated time is admitted by the same rule: computed at depth 0
/// after reading `urn:chain:3` (δ = 3), it is served at depth 2 with the switch on, and
/// with it off the request at depth 2 is evaluated afresh and refused.
#[test]
fn a_cached_failure_is_admitted_by_the_same_rule() {
    for clean_reuse in [true, false] {
        let runs = Arc::new(AtomicUsize::new(0));
        let failures = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&failures);
        let space = space(&runs)
            .bind(
                Exact::new("urn:fpad"),
                AsyncFnEndpoint::new("fpad", |inv| {
                    Box::pin(async move { Ok(text(inv.source(&iri("urn:fpad:1")).await?.bytes)) })
                }),
            )
            .bind(
                Exact::new("urn:fpad:1"),
                AsyncFnEndpoint::new("fpad", |inv| {
                    Box::pin(async move { Ok(text(inv.source(&iri("urn:fails")).await?.bytes)) })
                }),
            )
            .bind(
                Exact::new("urn:fails"),
                AsyncFnEndpoint::new("fails", move |inv| {
                    let counted = Arc::clone(&counted);
                    Box::pin(async move {
                        counted.fetch_add(1, Ordering::SeqCst);
                        inv.source(&iri("urn:chain:3")).await?;
                        inv.failure_expires_in(Duration::from_secs(60));
                        Err(Error::Conflict("not today".into()))
                    })
                }),
            );
        let kernel = Kernel::new(Arc::new(space))
            .with_clock(Arc::new(FixedClock::at(1_000)))
            .with_max_depth(MAX)
            .with_clean_reuse(clean_reuse);
        assert!(matches!(
            source(&kernel, "urn:fails"),
            Err(Error::Conflict(_))
        ));
        assert_eq!(failures.load(Ordering::SeqCst), 1);
        // `urn:fpad` issues `urn:fails` at depth 2: 2 + 3 > 4.
        let deep = source(&kernel, "urn:fpad");
        if clean_reuse {
            assert!(matches!(deep, Err(Error::Conflict(_))), "{deep:?}");
            assert_eq!(failures.load(Ordering::SeqCst), 1, "the cached failure");
        } else {
            assert!(matches!(deep, Err(Error::DepthExceeded { .. })), "{deep:?}");
        }
    }
}

/// ★ WHY NO ENTRY IS EVER UNCLEAN TODAY. A composite that catches a depth refusal and
/// answers `.cacheable()` is forced uncacheable (R4.5: a failure with no stated expiry
/// makes its catcher `Always`), with the switch on exactly as with it off. Every
/// cacheable answer is therefore clean, and with the switch on the rule reduces to "a
/// stored entry is served at any depth within the budget". The clean bit guards that
/// reduction against a later change to R4.5.
#[test]
fn a_composite_that_catches_a_depth_refusal_is_never_stored() {
    for clean_reuse in [true, false] {
        let runs = Arc::new(AtomicUsize::new(0));
        let kernel = kernel(clean_reuse, &runs);
        let answer = source(&kernel, "urn:catch:9").unwrap();
        assert_eq!(answer.bytes, b"deep");
        assert!(
            !kernel.is_cached(
                &Request::new(Verb::Source, iri("urn:catch:9")),
                &Capability::root()
            ),
            "clean_reuse = {clean_reuse}"
        );
    }
}

/// ★ WHAT A CAUGHT REFUSAL MEANS, PINNED. With the switch on, an answer that CATCHES a refusal can
/// depend on what is cached: `urn:catch:6` issued at depth 0 reads `urn:chain:6` at depth
/// 1, which a cold evaluation cannot finish under a budget of 4. Cold, the catcher answers
/// `deep`. Once the chain has been built level by level, the same request answers the
/// chain's value, because the hit on `urn:chain:6` is clean. With the switch off it
/// answers `deep` both times. Nothing is served stale (the catcher is never stored), but
/// "depth decides whether an answer is produced, never what it is" does not hold for an
/// endpoint that branches on a refusal. The switch is on by default since 0.5.7, and
/// `Invocation::issue` documents this for endpoint authors.
#[test]
fn with_the_switch_on_an_answer_that_catches_a_refusal_depends_on_what_is_cached() {
    for clean_reuse in [true, false] {
        let runs = Arc::new(AtomicUsize::new(0));
        let kernel = kernel(clean_reuse, &runs);
        assert_eq!(source(&kernel, "urn:catch:6").unwrap().bytes, b"deep");
        for k in 0..=MAX {
            assert!(source(&kernel, &format!("urn:chain:{k}")).is_ok());
        }
        if clean_reuse {
            for k in MAX + 1..=6 {
                assert!(source(&kernel, &format!("urn:chain:{k}")).is_ok());
            }
        }
        let warm = source(&kernel, "urn:catch:6").unwrap().bytes;
        if clean_reuse {
            assert_eq!(warm, b"6<5<4<3<2<1<leaf");
        } else {
            assert_eq!(warm, b"deep");
        }
    }
}
