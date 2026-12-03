//! **The cone decides cache validity, behind a switch that is off by default**
//! (ledger #4681, `docs/design/golden-thread-cost.md` §8.2.6).
//!
//! Each test names the §8.2.6 condition it pins. Every kernel here runs with the shadow
//! on, so any hit or store the cone decides differently from today's cut log is recorded,
//! and `finish` fails the test on one.

use std::collections::BTreeSet;
use std::sync::{mpsc, Arc, Mutex};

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

fn source(target: &str) -> Request {
    Request::new(Verb::Source, iri(target))
}

fn read(kernel: &Kernel, target: &str) -> Representation {
    block_on(kernel.issue(source(target), &Capability::root())).unwrap()
}

fn cached(kernel: &Kernel, target: &str) -> bool {
    kernel.is_cached(&source(target), &Capability::root())
}

fn names(r: &Representation) -> BTreeSet<String> {
    r.threads().iter().map(|t| t.as_str().to_string()).collect()
}

/// Fail on any disagreement the shadow recorded.
fn finish(kernel: &Kernel) {
    let found = kernel.cone_disagreements();
    assert!(
        found.is_empty(),
        "the cone and today's path disagreed: {found:#?}"
    );
}

#[derive(Clone, Default)]
#[allow(clippy::type_complexity)]
struct Gate(Arc<Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>>);

impl Gate {
    fn arm(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *self.0.lock().unwrap() = Some((entered_tx, release_rx));
        (entered_rx, release_tx)
    }
    fn pass(&self) {
        let armed = self.0.lock().unwrap().take();
        if let Some((entered, release)) = armed {
            entered.send(()).unwrap();
            release.recv().unwrap();
        }
    }
}

/// `urn:r:{n}`: a chain whose leaf declares `urn:t:leaf`; `urn:top:{d}` reads level `d`,
/// pauses at the gate, then answers.
fn chain_space(gate: &Gate) -> EndpointSpace {
    let top_gate = gate.clone();
    EndpointSpace::new()
        .bind(
            UriTemplate::parse("urn:r:{n}").unwrap(),
            AsyncFnEndpoint::new("level", |inv| {
                let n: u64 = inv.bindings.get("n").unwrap().parse().unwrap();
                Box::pin(async move {
                    if n == 0 {
                        return Ok(text("leaf").cacheable().depends_on("urn:t:leaf"));
                    }
                    let below = inv.source(&iri(&format!("urn:r:{}", n - 1))).await?;
                    Ok(text(below.bytes).cacheable())
                })
            }),
        )
        .bind(
            UriTemplate::parse("urn:top:{d}").unwrap(),
            AsyncFnEndpoint::new("top", move |inv| {
                let gate = top_gate.clone();
                let d: u64 = inv.bindings.get("d").unwrap().parse().unwrap();
                Box::pin(async move {
                    let below = inv.source(&iri(&format!("urn:r:{d}"))).await?;
                    gate.pass();
                    Ok(text(below.bytes).cacheable())
                })
            }),
        )
}

fn cone_kernel(space: EndpointSpace) -> Kernel {
    Kernel::new(Arc::new(space))
        .with_max_depth(u32::MAX / 2)
        .with_cone_validity(true)
        .with_cone_shadow(true)
}

#[test]
fn the_cone_is_off_by_default() {
    let kernel = Kernel::new(Arc::new(chain_space(&Gate::default())));
    // A whole-suite shadow run (`--features cone-shadow-env` with IKIGAI_CONE_SHADOW) forces
    // the switch on everywhere, so the default is checked only without it.
    if std::env::var_os("IKIGAI_CONE_SHADOW").is_none() {
        assert!(!kernel.cone_validity());
    }
    assert!(Kernel::new(Arc::new(EndpointSpace::new()))
        .with_cone_validity(true)
        .cone_validity());
    // Off, the answers and the drops are today's (the accessor names the full closure).
    read(&kernel, "urn:r:3");
    assert!(cached(&kernel, "urn:r:3"));
    kernel.cut("urn:t:leaf");
    assert!(!cached(&kernel, "urn:r:3"));
}

/// Conditions 1 and 4, at the kernel: a cut of the leaf between the top request's snapshot
/// and its store is declined, at depth 1 and at depth 1,000; and not raced, the same
/// request stores and the leaf's cut then drops it, through stamps alone.
fn race_at_depth(depth: u64) {
    let gate = Gate::default();
    let kernel = cone_kernel(chain_space(&gate));
    for n in 0..=depth {
        read(&kernel, &format!("urn:r:{n}"));
    }
    let top = format!("urn:top:{depth}");
    let (entered, release) = gate.arm();
    let answer = std::thread::scope(|scope| {
        let (kernel, top) = (&kernel, top.as_str());
        let reader = scope.spawn(move || read(kernel, top));
        entered.recv().unwrap();
        kernel.cut("urn:t:leaf");
        release.send(()).unwrap();
        reader.join().unwrap()
    });
    let mut expected: BTreeSet<String> = (0..=depth).map(|n| format!("urn:r:{n}")).collect();
    expected.insert("urn:t:leaf".to_string());
    expected.insert(top.clone());
    assert_eq!(names(&answer), expected, "C6: the full closure, by name");
    assert!(
        !cached(&kernel, &top),
        "the raced store is declined at depth {depth}"
    );
    for n in 0..=depth {
        read(&kernel, &format!("urn:r:{n}"));
    }
    read(&kernel, &top);
    assert!(cached(&kernel, &top));
    kernel.cut("urn:t:leaf");
    assert!(
        !cached(&kernel, &top),
        "the cut reaches the top at depth {depth}"
    );
    finish(&kernel);
}

#[test]
fn a_cut_racing_a_store_is_declined_at_depth_1() {
    race_at_depth(1);
}

#[test]
fn a_cut_racing_a_store_is_declined_at_depth_1000() {
    race_at_depth(1_000);
}

/// Condition 3: two kernels in one process cutting the same names never invalidate each
/// other, though their entries' sets are built over the same names.
#[test]
fn two_kernels_cutting_the_same_names_leave_each_other_alone() {
    let (one, two) = (
        cone_kernel(chain_space(&Gate::default())),
        cone_kernel(chain_space(&Gate::default())),
    );
    for kernel in [&one, &two] {
        read(kernel, "urn:r:4");
        assert!(cached(kernel, "urn:r:4"));
    }
    for _ in 0..3 {
        one.cut("urn:t:leaf");
    }
    assert!(!cached(&one, "urn:r:4"));
    assert!(
        cached(&two, "urn:r:4"),
        "another kernel's cuts left this one alone"
    );
    two.cut("urn:t:leaf");
    assert!(!cached(&two, "urn:r:4"));
    finish(&one);
    finish(&two);
}

/// C4 and condition 2: a stored ancestor whose descendants were evicted (a bound of two
/// entries) is still dropped by a cut of the leaf's declared thread and of a miss's name.
#[test]
fn a_stored_ancestor_of_evicted_descendants_is_still_cut() {
    let space = chain_space(&Gate::default()).bind(
        UriTemplate::parse("urn:fill:{n}").unwrap(),
        AsyncFnEndpoint::new("fill", |inv| {
            let n = inv.bindings.get("n").unwrap_or_default().to_string();
            Box::pin(async move { Ok(text(n).cacheable()) })
        }),
    );
    let kernel = cone_kernel(space)
        .with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(2, 1 << 20))));
    read(&kernel, "urn:r:3");
    for n in 0..8 {
        read(&kernel, &format!("urn:fill:{n}"));
    }
    read(&kernel, "urn:r:3");
    assert!(cached(&kernel, "urn:r:3"));
    assert!(!cached(&kernel, "urn:r:1"), "the descendants are gone");
    kernel.cut("urn:t:leaf");
    assert!(
        !cached(&kernel, "urn:r:3"),
        "the leaf's thread still reaches the ancestor"
    );
    finish(&kernel);
}

/// Condition 2, a miss: a composite over an unresolved name hangs from it, and a write that
/// brings the name into being drops the composite.
#[test]
fn a_composite_over_a_miss_is_cut_by_the_missing_name() {
    let space = EndpointSpace::new().bind(
        UriTemplate::parse("urn:over:{n}").unwrap(),
        AsyncFnEndpoint::new("over", |inv| {
            Box::pin(async move {
                let missing = inv.source(&iri("urn:nowhere:thing")).await;
                Ok(text(if missing.is_err() {
                    "absent"
                } else {
                    "present"
                })
                .cacheable())
            })
        }),
    );
    let kernel = cone_kernel(space);
    assert_eq!(read(&kernel, "urn:over:1").bytes, b"absent");
    assert!(cached(&kernel, "urn:over:1"));
    kernel.cut("urn:nowhere:thing");
    assert!(!cached(&kernel, "urn:over:1"));
    finish(&kernel);
}

/// C6: the accessors name the same closure with the switch on and off.
#[test]
fn the_accessors_name_the_same_closure_on_and_off() {
    let off = Kernel::new(Arc::new(chain_space(&Gate::default()))).with_max_depth(u32::MAX / 2);
    let on = cone_kernel(chain_space(&Gate::default()));
    for _ in 0..2 {
        assert_eq!(names(&read(&off, "urn:r:9")), names(&read(&on, "urn:r:9")));
    }
    finish(&on);
}

/// Condition 3 at kernel level: the one way a set crosses kernels is an endpoint that
/// returns another kernel's answer as it is (here `urn:pass:{d}` on kernel `two` hands back
/// what kernel `one` answered for `urn:r:{d}`, set and all). A set is stamped only by the
/// cache that admitted it, so `two` flattens the foreign set into one of its own, indexed
/// in its own cone. Without that, `two`'s cut of the leaf's thread would never reach its
/// entry (the set's threads are indexed in `one`), and `one`'s cuts would be read against
/// `two`'s count. So each kernel's cuts reach exactly its own entries.
#[test]
fn a_set_another_kernel_admitted_is_flattened_and_cut_only_where_it_is_stored() {
    let one = Arc::new(cone_kernel(chain_space(&Gate::default())));
    let upstream = Arc::clone(&one);
    let two = cone_kernel(EndpointSpace::new().bind(
        UriTemplate::parse("urn:pass:{d}").unwrap(),
        AsyncFnEndpoint::new("pass", move |inv| {
            let one = Arc::clone(&upstream);
            let d = inv.bindings.get("d").unwrap().to_string();
            Box::pin(async move {
                one.issue(source(&format!("urn:r:{d}")), &Capability::root())
                    .await
            })
        }),
    ));
    let answer = read(&two, "urn:pass:3");
    assert!(names(&answer).contains("urn:t:leaf"));
    assert!(cached(&two, "urn:pass:3"));
    // Flattened: `two`'s set (its target's name) over ONE leaf of its own holding the
    // foreign set's whole closure, not over `one`'s chain of four.
    assert_eq!(answer.cone_shape(), Some((2, 1)));
    assert_eq!(read(&one, "urn:r:3").cone_shape(), Some((4, 3)));

    one.cut("urn:t:leaf");
    assert!(!cached(&one, "urn:r:3"));
    assert!(
        cached(&two, "urn:pass:3"),
        "one's cut left two's entry alone"
    );

    two.cut("urn:t:leaf");
    assert!(
        !cached(&two, "urn:pass:3"),
        "two's own cut of a thread the foreign set added reaches its entry"
    );

    read(&one, "urn:r:3");
    read(&two, "urn:pass:3");
    two.cut("urn:r:0");
    assert!(cached(&one, "urn:r:3"), "two's cut left one's entry alone");
    assert!(!cached(&two, "urn:pass:3"));
    finish(&one);
    finish(&two);
}
