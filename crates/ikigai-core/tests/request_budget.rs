use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, Capability, EndpointSpace, Error, Exact, FnEndpoint, Iri, IssueContext,
    Kernel, ReprType, Representation, Request, Verb,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

fn source(target: &str) -> Request {
    Request::new(Verb::Source, Iri::parse(target).unwrap())
}
fn text() -> Representation {
    Representation::new(ReprType::new("text/plain"), Vec::new())
}

#[test]
fn repeated_subrequests_are_refused_at_the_bound() {
    let count = Arc::new(AtomicUsize::new(0));
    let runner_count = count.clone();
    let runner = AsyncFnEndpoint::new("runner", move |inv| {
        let count = runner_count.clone();
        Box::pin(async move {
            loop {
                inv.issue(source("urn:leaf")).await?;
                count.fetch_add(1, Ordering::SeqCst);
            }
        })
    });
    let leaf = FnEndpoint::new("leaf", |_| Ok(text()));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:runner"), runner)
            .bind(Exact::new("urn:leaf"), leaf),
    ))
    .with_max_requests(4);
    assert!(matches!(
        block_on(kernel.issue(source("urn:runner"), &Capability::root())),
        Err(Error::OverBudget { .. })
    ));
    assert_eq!(count.load(Ordering::SeqCst), 4);
}

#[test]
fn narrowing_is_shared_and_never_widens() {
    let runner = AsyncFnEndpoint::new("runner", |inv| {
        Box::pin(async move {
            assert_eq!(inv.requests_remaining(), Some(3));
            let first = inv.with_request_limit(1);
            let narrow = first.with_request_limit(99);
            narrow.issue(source("urn:leaf")).await?;
            assert!(matches!(
                narrow.issue(source("urn:leaf")).await,
                Err(Error::OverBudget { .. })
            ));
            assert_eq!(inv.requests_remaining(), Some(2));
            inv.issue(source("urn:leaf")).await?;
            inv.issue(source("urn:leaf")).await?;
            inv.with_request_limit(99).issue(source("urn:leaf")).await
        })
    });
    let leaf = FnEndpoint::new("leaf", |_| Ok(text()));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:runner"), runner)
            .bind(Exact::new("urn:leaf"), leaf),
    ))
    .with_max_requests(5);
    let run = IssueContext::new()
        .with_request_limit(3)
        .with_request_limit(100);
    assert!(matches!(
        block_on(kernel.issue_with_context(source("urn:runner"), &Capability::root(), run)),
        Err(Error::OverBudget { .. })
    ));
}

#[test]
fn hits_cost_the_same_and_caught_refusals_do_not_cache() {
    let runs = Arc::new(AtomicUsize::new(0));
    let leaf_runs = runs.clone();
    let leaf = FnEndpoint::new("leaf", move |_| {
        leaf_runs.fetch_add(1, Ordering::SeqCst);
        Ok(text().cacheable())
    });
    let runner = AsyncFnEndpoint::new("runner", |inv| {
        Box::pin(async move {
            for _ in 0..3 {
                inv.issue(source("urn:leaf")).await?;
            }
            Ok(text())
        })
    });
    let catches = AsyncFnEndpoint::new("catches", |inv| {
        Box::pin(async move {
            assert!(matches!(
                inv.with_request_limit(0).issue(source("urn:leaf")).await,
                Err(Error::OverBudget { .. })
            ));
            Ok(text().cacheable())
        })
    });
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:runner"), runner)
            .bind(Exact::new("urn:catches"), catches)
            .bind(Exact::new("urn:leaf"), leaf),
    ))
    .with_max_requests(2);
    let root = Capability::root();
    for _ in 0..2 {
        assert!(matches!(
            block_on(kernel.issue(source("urn:runner"), &root)),
            Err(Error::OverBudget { .. })
        ));
    }
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert!(!kernel.is_cached(&source("urn:runner"), &root));
    for _ in 0..2 {
        block_on(kernel.issue(source("urn:catches"), &root)).unwrap();
        assert!(!kernel.is_cached(&source("urn:catches"), &root));
    }
}

#[test]
fn fan_out_and_context_clones_share_a_pool() {
    let runner = AsyncFnEndpoint::new("runner", |inv| {
        Box::pin(async move {
            let results = inv
                .fan_out(vec![
                    source("urn:leaf"),
                    source("urn:leaf"),
                    source("urn:leaf"),
                ])
                .await;
            assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 2);
            assert_eq!(
                results
                    .iter()
                    .filter(|r| matches!(r, Err(Error::OverBudget { .. })))
                    .count(),
                1
            );
            Ok(text())
        })
    });
    let leaf = FnEndpoint::new("leaf", |_| Ok(text()));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:runner"), runner)
            .bind(Exact::new("urn:leaf"), leaf),
    ));
    let context = IssueContext::new().with_request_limit(2);
    block_on(kernel.issue_with_context(source("urn:runner"), &Capability::root(), context.clone()))
        .unwrap();
    assert_eq!(context.requests_remaining(), Some(0));
    assert!(
        block_on(kernel.issue_with_context(source("urn:leaf"), &Capability::root(), context))
            .is_ok()
    );
}

#[test]
fn composite_hits_spend_the_same_pool_as_cold_evaluation() {
    let mid = AsyncFnEndpoint::new("mid", |inv| {
        Box::pin(async move {
            for target in ["urn:a", "urn:b", "urn:c"] {
                inv.issue(source(target)).await?;
            }
            Ok(text().cacheable())
        })
    });
    let runner = AsyncFnEndpoint::new("runner", |inv| {
        Box::pin(async move { inv.issue(source("urn:mid")).await })
    });
    let mut space = EndpointSpace::new()
        .bind(Exact::new("urn:runner"), runner)
        .bind(Exact::new("urn:mid"), mid);
    for target in ["urn:a", "urn:b", "urn:c"] {
        space = space.bind(
            Exact::new(target),
            FnEndpoint::new(target, |_| Ok(text().cacheable())),
        );
    }
    let kernel = Kernel::new(Arc::new(space)).with_max_requests(3);
    let root = Capability::root();
    for warm in [false, true] {
        if warm {
            block_on(kernel.issue(source("urn:mid"), &root)).unwrap();
            assert!(kernel.is_cached(&source("urn:mid"), &root));
        }
        let run = IssueContext::new().with_request_limit(3);
        let result = block_on(kernel.issue_with_context(source("urn:runner"), &root, run.clone()));
        assert!(
            matches!(result, Err(Error::OverBudget { .. })),
            "warm={warm}: {result:?}"
        );
        assert_eq!(run.requests_remaining(), Some(0));
    }
}

#[test]
fn dropping_the_run_restarts_the_pool_even_at_depth() {
    use ikigai_core::{Issuer, Scope};
    let leaf = FnEndpoint::new("leaf", |inv| {
        assert_eq!(inv.requests_remaining(), Some(0));
        Ok(text())
    });
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:leaf"), leaf),
    ))
    .with_max_requests(1);
    for _ in 0..2 {
        block_on(kernel.issue_at_depth(
            source("urn:leaf"),
            &Capability::root(),
            None,
            None,
            Scope::empty(),
            7,
        ))
        .unwrap();
    }
}

#[test]
fn a_cached_root_includes_the_subtrees_of_its_cached_children() {
    let mid = AsyncFnEndpoint::new("mid", |inv| {
        Box::pin(async move {
            inv.issue(source("urn:leaf")).await?;
            Ok(text().cacheable())
        })
    });
    let runner = AsyncFnEndpoint::new("runner", |inv| {
        Box::pin(async move {
            for result in inv
                .fan_out(vec![source("urn:mid"), source("urn:mid")])
                .await
            {
                result?;
            }
            Ok(text().cacheable())
        })
    });
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            .bind(Exact::new("urn:runner"), runner)
            .bind(Exact::new("urn:mid"), mid)
            .bind(
                Exact::new("urn:leaf"),
                FnEndpoint::new("leaf", |_| Ok(text().cacheable())),
            ),
    ))
    .with_leaf_key(true);
    let root = Capability::root();
    block_on(kernel.issue(source("urn:leaf"), &root)).unwrap();
    block_on(kernel.issue(source("urn:mid"), &root)).unwrap();
    for limit in [5, 4, 3] {
        let run = IssueContext::new().with_request_limit(limit);
        let result = block_on(kernel.issue_with_context(source("urn:runner"), &root, run.clone()));
        if limit < 4 {
            assert!(matches!(result, Err(Error::OverBudget { .. })));
        } else {
            result.unwrap();
        }
        assert_eq!(run.requests_remaining(), Some(limit.saturating_sub(4)));
        assert!(kernel.is_cached(&source("urn:runner"), &root));
    }
}
