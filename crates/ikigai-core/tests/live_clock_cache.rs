use futures::executor::block_on;
use ikigai_core::{
    Capability, Clock, EndpointSpace, Exact, FixedClock, FnEndpoint, Iri, Kernel, ReprType,
    Representation, Request, Scope, Time, Verb,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// A corridor clock that ticks: it reads whatever `tick` holds.
struct Ticking(Arc<AtomicU64>);
impl Clock for Ticking {
    fn now(&self) -> Time {
        Time::from_millis(self.0.load(Ordering::SeqCst))
    }
}
fn text(t: Time) -> Representation {
    Representation::new(
        ReprType::new("text/plain"),
        t.as_millis().to_string().into_bytes(),
    )
}
#[test]
fn ticking_corridor_recomputes() {
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new()
            // Right: the instant the key covers.
            .bind(
                Exact::new("urn:pinned"),
                FnEndpoint::new("pinned", |inv| {
                    Ok(text(inv.pinned_now().unwrap()).cacheable())
                }),
            )
            // Wrong: whatever the ticking clock said at the first miss, kept.
            .bind(
                Exact::new("urn:now"),
                FnEndpoint::new("now", |inv| Ok(text(inv.now().unwrap()).cacheable())),
            ),
    ))
    .with_clock(Arc::new(FixedClock::at(9_000)));
    let cap = Capability::root();
    let source = |name: &str| Request::new(Verb::Source, Iri::parse(name).unwrap());

    let tick = Arc::new(AtomicU64::new(1_000));
    // Injected at 1000: the key covers 1000.
    let corridor = Scope::empty().with_named_at(
        Iri::parse("urn:ctx:time:then").unwrap(),
        Arc::new(EndpointSpace::new()),
        Arc::new(Ticking(Arc::clone(&tick))),
    );
    tick.store(1_005, Ordering::SeqCst); // the corridor's clock moves on

    let read = |name| block_on(kernel.issue_in(source(name), &cap, corridor.clone())).unwrap();
    assert_eq!(read("urn:pinned").bytes, b"1000");
    assert_eq!(
        read("urn:now").bytes,
        b"1005",
        "not the instant the key covers"
    );

    // The pinned answer stays stable, but the live read must see the new time.
    tick.store(1_009, Ordering::SeqCst);
    assert_eq!(read("urn:now").bytes, b"1009");
    assert!(!kernel.is_cached_in(&source("urn:now"), &cap, &corridor));
    assert_eq!(read("urn:pinned").bytes, b"1000");
}
