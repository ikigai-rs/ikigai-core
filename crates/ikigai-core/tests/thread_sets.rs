//! **What a golden-thread set must keep meaning while its representation changes**
//! (ledger #4581, `docs/design/golden-thread-cost.md` §2.1 and §5).
//!
//! The thread sets every cacheable answer carries are about to stop being private copies
//! and become shared. These pins are written against the copies first, so they are
//! regression pins for that change rather than tests of it:
//!
//! - **Sets held across a sweep.** A set that lives OUTSIDE the cache (a representation a
//!   caller holds and later pipes in, or an in-flight request's dependency set) must still
//!   be reached by a cut of a name after the cache has forgotten everything it knew about
//!   that name. Today the checks that see such sets compare names; a scheme that compares
//!   interned ids must not lose the cut when an id is forgotten (§3.A).
//! - **The race at depth.** A cut of a leaf thread between a request's snapshot and its
//!   store declines the store (R4.2), at depth 1 and at depth 1,000.
//! - **The public accessors.** `Representation::threads()` and `Provenance::threads` name
//!   the full closure.
//! - **Evicted descendants.** A stored ancestor whose descendants were evicted is still
//!   dropped by a cut of a thread only those descendants declared (§8). The random
//!   composition below also counts such cuts and requires that it saw some.
//! - **No more, no less.** A seeded random composition (a DAG of endpoints, cacheable or
//!   not, with declared threads, misses, piped provenance and a small cache bound, so
//!   entries are evicted) is driven through reads, writes, watcher cuts and generation
//!   sweeps and checked after every step against an oracle that computes each answer and
//!   each closure from the composition alone: every answer equals a fresh evaluation, every
//!   live entry hangs from exactly its closure, `urn:kernel:dependents` names exactly the
//!   live entries a cut will drop, and the cut drops exactly those.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{mpsc, Arc, Mutex, OnceLock, Weak};

use futures::executor::block_on;
use ikigai_core::{
    ArgRef, AsyncFnEndpoint, CacheBound, Capability, EndpointSpace, Error, Exact, Expiry, Iri,
    Kernel, Lru, Provenance, ReprType, Representation, Request, Thread, UriTemplate, Verb,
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

fn names(representation: &Representation) -> BTreeSet<String> {
    representation
        .threads()
        .iter()
        .map(|thread| thread.as_str().to_string())
        .collect()
}

fn provenance(representation: &Representation) -> Provenance {
    Provenance::new(representation.expiry, representation.threads().clone())
}

/// An endpoint that, when armed, announces it is inside its invocation and then waits to
/// be released: what makes a cut land mid-flight rather than between two calls.
#[derive(Clone, Default)]
#[allow(clippy::type_complexity)] // the two ends of one armed gate
struct Gate(Arc<Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>>);

impl Gate {
    /// Arm the gate for the next invocation that passes it: the receiver hears it enter,
    /// the sender releases it.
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

/// `urn:x:fill:{n}`: a cacheable answer per `n`, to push entries out of a small cache.
fn fillers(space: EndpointSpace) -> EndpointSpace {
    space.bind(
        UriTemplate::parse("urn:x:fill:{n}").unwrap(),
        AsyncFnEndpoint::new("fill", |inv| {
            let n = inv.bindings.get("n").unwrap_or_default().to_string();
            Box::pin(async move { Ok(text(n).cacheable()) })
        }),
    )
}

/// More distinct cuts than the generation sweep's watermark (1,024 at a small bound),
/// then a store, which runs the sweep: afterwards the cache keeps a generation only for
/// a thread a resident entry pins. Checked through `urn:kernel:threads`.
fn force_sweep(kernel: &Kernel, tag: &str) {
    for n in 0..1_100 {
        kernel.cut(format!("urn:noise:{tag}:{n}"));
    }
    read(kernel, &format!("urn:x:fill:sweep-{tag}"));
    let threads = read(kernel, "urn:kernel:threads");
    let threads = String::from_utf8(threads.bytes).unwrap();
    assert!(
        !threads.contains(&format!("urn:noise:{tag}:0")),
        "the sweep ran and forgot the noise:\n{threads}"
    );
}

/// ★ A STORED ANCESTOR OF EVICTED DESCENDANTS IS STILL CUT (golden-thread-cost §8).
/// `urn:e:top` sources `urn:e:mid`, which sources `urn:e:leaf`, which declares `urn:t:L`.
/// At a bound of two the leaf and then the middle are evicted while the top stays stored.
/// A cut of the leaf's own name, or of the thread it declared, must still drop the top. A
/// representation that reached a child's threads through the child's cache ENTRY would lose
/// both cuts here, so this pins the case for any change to how a composite holds them.
#[test]
fn a_stored_ancestor_of_evicted_descendants_is_still_cut() {
    for thread in ["urn:e:leaf", "urn:t:L"] {
        let relay = |below: &'static str| {
            AsyncFnEndpoint::new("relay", move |inv| {
                Box::pin(async move {
                    inv.source(&iri(below)).await?;
                    Ok(text("relay").cacheable())
                })
            })
        };
        let space = fillers(
            EndpointSpace::new()
                .bind(Exact::new("urn:e:top"), relay("urn:e:mid"))
                .bind(Exact::new("urn:e:mid"), relay("urn:e:leaf"))
                .bind(
                    Exact::new("urn:e:leaf"),
                    AsyncFnEndpoint::new("leaf", |_| {
                        Box::pin(async { Ok(text("leaf").cacheable().depends_on("urn:t:L")) })
                    }),
                ),
        );
        let kernel = Kernel::new(Arc::new(space))
            .with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(2, usize::MAX))));
        let top = read(&kernel, "urn:e:top");
        assert!(names(&top).contains(thread), "{thread}: the top's closure");
        read(&kernel, "urn:x:fill:1");
        assert!(
            !cached(&kernel, "urn:e:leaf"),
            "{thread}: the leaf is evicted"
        );
        assert!(
            !cached(&kernel, "urn:e:mid"),
            "{thread}: the middle is evicted"
        );
        assert!(
            cached(&kernel, "urn:e:top"),
            "{thread}: the top stays stored"
        );
        // A hit makes the top the most recently used, so the sweep's own store evicts the
        // filler, not the top.
        read(&kernel, "urn:e:top");
        force_sweep(&kernel, &format!("ancestor-{thread}"));
        assert!(
            cached(&kernel, "urn:e:top"),
            "{thread}: the sweep keeps the top"
        );
        kernel.cut(thread);
        assert!(
            !cached(&kernel, "urn:e:top"),
            "{thread}: a cut below evicted descendants drops the stored top"
        );
    }
}

/// ★ PIPED PROVENANCE HELD ACROSS A SWEEP IS STILL CUT (§5). A caller holds an answer that
/// hangs from `urn:t:T` while its entry is evicted and the cache forgets `urn:t:T`
/// entirely; `urn:t:T` is then cut while a request piping the held answer is in flight.
/// That store must be declined, and once a later request stores, a cut of `urn:t:T` must
/// drop it.
#[test]
fn piped_provenance_held_across_a_sweep_is_still_cut() {
    let gate = Gate::default();
    let echo_gate = gate.clone();
    let space = fillers(
        EndpointSpace::new()
            .bind(
                Exact::new("urn:p:data"),
                AsyncFnEndpoint::new("data", |_| {
                    Box::pin(async { Ok(text("data").cacheable().depends_on("urn:t:T")) })
                }),
            )
            .bind(
                Exact::new("urn:p:echo"),
                AsyncFnEndpoint::new("echo", move |_| {
                    let gate = echo_gate.clone();
                    Box::pin(async move {
                        gate.pass();
                        Ok(text("echo").cacheable())
                    })
                }),
            ),
    );
    let kernel = Kernel::new(Arc::new(space))
        .with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(2, usize::MAX))));

    let held = read(&kernel, "urn:p:data");
    assert_eq!(
        names(&held),
        BTreeSet::from(["urn:p:data".to_string(), "urn:t:T".to_string()])
    );
    read(&kernel, "urn:x:fill:1");
    read(&kernel, "urn:x:fill:2");
    assert!(
        !cached(&kernel, "urn:p:data"),
        "the held answer's entry is evicted"
    );
    force_sweep(&kernel, "piped");

    let (entered, release) = gate.arm();
    let piped = std::thread::scope(|scope| {
        let kernel = &kernel;
        let held = &held;
        let reader = scope.spawn(move || {
            block_on(kernel.issue_with_incoming(
                source("urn:p:echo"),
                &Capability::root(),
                provenance(held),
            ))
            .unwrap()
        });
        entered.recv().unwrap();
        kernel.cut("urn:t:T");
        release.send(()).unwrap();
        reader.join().unwrap()
    });
    assert_eq!(
        names(&piped),
        BTreeSet::from([
            "urn:p:data".to_string(),
            "urn:p:echo".to_string(),
            "urn:t:T".to_string()
        ]),
        "a piped answer carries its own threads and the upstream's"
    );
    assert!(
        !cached(&kernel, "urn:p:echo"),
        "a store whose snapshot predates the cut of a piped thread is declined"
    );

    block_on(kernel.issue_with_incoming(
        source("urn:p:echo"),
        &Capability::root(),
        provenance(&held),
    ))
    .unwrap();
    assert!(
        cached(&kernel, "urn:p:echo"),
        "stored once nothing raced it"
    );
    kernel.cut("urn:t:T");
    assert!(
        !cached(&kernel, "urn:p:echo"),
        "a cut of the piped thread drops the stored composite"
    );
}

/// ★ AN IN-FLIGHT SET HELD ACROSS A SWEEP IS STILL CUT (§5). A request reads a child that
/// hangs from `urn:t:T` and waits; meanwhile the child is evicted, the cache forgets
/// `urn:t:T`, and `urn:t:T` is cut. Released, the request's store must be declined.
#[test]
fn an_in_flight_set_held_across_a_sweep_is_still_cut() {
    let gate = Gate::default();
    let parent_gate = gate.clone();
    let space = fillers(
        EndpointSpace::new()
            .bind(
                Exact::new("urn:i:child"),
                AsyncFnEndpoint::new("child", |_| {
                    Box::pin(async { Ok(text("child").cacheable().depends_on("urn:t:T")) })
                }),
            )
            .bind(
                Exact::new("urn:i:parent"),
                AsyncFnEndpoint::new("parent", move |inv| {
                    let gate = parent_gate.clone();
                    Box::pin(async move {
                        let child = inv.source(&iri("urn:i:child")).await?;
                        gate.pass();
                        let mut body = b"parent of ".to_vec();
                        body.extend_from_slice(&child.bytes);
                        Ok(text(body).cacheable())
                    })
                }),
            ),
    );
    let kernel = Kernel::new(Arc::new(space))
        .with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(2, usize::MAX))));

    let (entered, release) = gate.arm();
    let parent = std::thread::scope(|scope| {
        let kernel = &kernel;
        let reader = scope.spawn(move || read(kernel, "urn:i:parent"));
        entered.recv().unwrap();
        assert!(
            cached(kernel, "urn:i:child"),
            "the child was read and stored"
        );
        read(kernel, "urn:x:fill:1");
        read(kernel, "urn:x:fill:2");
        assert!(
            !cached(kernel, "urn:i:child"),
            "the child is evicted mid-flight"
        );
        force_sweep(kernel, "in-flight");
        kernel.cut("urn:t:T");
        release.send(()).unwrap();
        reader.join().unwrap()
    });
    assert!(names(&parent).contains("urn:t:T"));
    assert!(
        !cached(&kernel, "urn:i:parent"),
        "an in-flight set that held urn:t:T across the sweep still sees its cut"
    );

    read(&kernel, "urn:i:parent");
    assert!(cached(&kernel, "urn:i:parent"));
    kernel.cut("urn:t:T");
    assert!(!cached(&kernel, "urn:i:parent"));
}

/// `urn:r:{n}` sources `urn:r:{n-1}` down to `urn:r:0`, which hangs from `urn:t:leaf`;
/// `urn:top:{d}` sources `urn:r:{d}` and then passes the gate.
fn race_kernel(gate: &Gate) -> Kernel {
    let top_gate = gate.clone();
    let space = EndpointSpace::new()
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
        );
    // Each level is built on a hit on the one below, which counts that entry's depth
    // (ledger #3792), so the budget must cover the whole chain.
    Kernel::new(Arc::new(space)).with_max_depth(u32::MAX / 2)
}

/// ★ THE RACE AT DEPTH (R4.2): a cut of the LEAF's thread between the top request's
/// snapshot and its store declines the store, whatever lies between them; and the top
/// answer names every level's thread (the public accessor reads the full closure).
fn race_at_depth(depth: u64) {
    let gate = Gate::default();
    let kernel = race_kernel(&gate);
    for n in 0..=depth {
        read(&kernel, &format!("urn:r:{n}"));
    }
    let top = format!("urn:top:{depth}");
    let (entered, release) = gate.arm();
    let answer = std::thread::scope(|scope| {
        let kernel = &kernel;
        let top = top.as_str();
        let reader = scope.spawn(move || read(kernel, top));
        entered.recv().unwrap();
        kernel.cut("urn:t:leaf");
        release.send(()).unwrap();
        reader.join().unwrap()
    });
    let mut expected: BTreeSet<String> = (0..=depth).map(|n| format!("urn:r:{n}")).collect();
    expected.insert("urn:t:leaf".to_string());
    expected.insert(top.clone());
    assert_eq!(names(&answer), expected, "the full closure, by name");
    assert!(
        !cached(&kernel, &top),
        "a cut of the leaf mid-flight declines the store at depth {depth}"
    );
    // Not raced, the same request stores; the leaf's cut then drops it.
    for n in 0..=depth {
        read(&kernel, &format!("urn:r:{n}"));
    }
    read(&kernel, &top);
    assert!(cached(&kernel, &top));
    kernel.cut("urn:t:leaf");
    assert!(!cached(&kernel, &top));
}

#[test]
fn a_cut_of_the_leaf_mid_flight_declines_the_store_at_depth_1() {
    race_at_depth(1);
}

#[test]
fn a_cut_of_the_leaf_mid_flight_declines_the_store_at_depth_1000() {
    race_at_depth(1_000);
}

/// `Provenance::threads` is what the caller handed in, and a piped answer's
/// `Representation::threads()` is its own closure plus that set.
#[test]
fn the_public_accessors_name_the_full_closure() {
    let space = EndpointSpace::new()
        .bind(
            Exact::new("urn:a:leaf"),
            AsyncFnEndpoint::new("leaf", |_| {
                Box::pin(async { Ok(text("leaf").cacheable().depends_on("urn:t:declared")) })
            }),
        )
        .bind(
            Exact::new("urn:a:top"),
            AsyncFnEndpoint::new("top", |inv| {
                Box::pin(async move {
                    let leaf = inv.source(&iri("urn:a:leaf")).await?;
                    Ok(text(leaf.bytes).cacheable())
                })
            }),
        );
    let kernel = Kernel::new(Arc::new(space));
    let upstream: BTreeSet<Thread> = [Thread::new("urn:up:1"), Thread::new("urn:up:2")].into();
    let incoming = Provenance::new(Expiry::Never, upstream.clone());
    assert_eq!(incoming.threads, upstream);
    let answer =
        block_on(kernel.issue_with_incoming(source("urn:a:top"), &Capability::root(), incoming))
            .unwrap();
    assert_eq!(
        names(&answer),
        BTreeSet::from([
            "urn:a:leaf".to_string(),
            "urn:a:top".to_string(),
            "urn:t:declared".to_string(),
            "urn:up:1".to_string(),
            "urn:up:2".to_string(),
        ])
    );
}

// ---------------------------------------------------------------------------------------
// No more, no less: a seeded random composition checked against an oracle.
// ---------------------------------------------------------------------------------------

const NODES: usize = 10;
const EXTERNAL: usize = 4;
const SEEDS: u64 = 40;
const STEPS: usize = 60;

/// xorshift64*: a deterministic generator, so a failing seed reproduces.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

#[derive(Clone, Debug)]
enum Child {
    Bound(usize),
    /// A name nothing binds: the composite catches the miss and answers anyway.
    Missing(String),
}

#[derive(Clone, Debug)]
struct Node {
    cacheable: bool,
    declared: Vec<usize>,
    children: Vec<Child>,
}

/// The composition and the state its answers read: one version per node (a write through
/// its name) and one per external thread (what a watcher reports).
struct World {
    nodes: Vec<Node>,
    own: Vec<u64>,
    external: Vec<u64>,
    /// A cut armed to land INSIDE an evaluation (ledger #4681): when node `.0` has read all
    /// its children and before it answers, the world changes under thread `.1` and the
    /// thread is cut, racing the store and the registration of the node's set and every
    /// ancestor's above it.
    race: Option<(usize, String)>,
    /// How many armed cuts fired.
    raced: usize,
}

impl World {
    fn generate(rng: &mut Rng) -> World {
        let nodes = (0..NODES)
            .map(|i| Node {
                cacheable: rng.chance(75),
                declared: (0..EXTERNAL).filter(|_| rng.chance(25)).collect(),
                children: (0..rng.below(4))
                    .filter_map(|c| {
                        if rng.chance(15) {
                            Some(Child::Missing(format!("urn:gone:{i}:{c}")))
                        } else if i == 0 {
                            None
                        } else {
                            Some(Child::Bound(rng.below(i)))
                        }
                    })
                    .collect(),
            })
            .collect();
        World {
            nodes,
            own: vec![0; NODES],
            external: vec![0; EXTERNAL],
            race: None,
            raced: 0,
        }
    }

    /// What changes in the world when `thread` is cut: a node's own version, or an
    /// external thread's; a missing name changes nothing.
    fn change(&mut self, thread: &str) {
        if let Some(i) = thread.strip_prefix("urn:n:") {
            self.own[i.parse::<usize>().unwrap()] += 1;
        } else if let Some(k) = thread.strip_prefix("urn:ext:") {
            self.external[k.parse::<usize>().unwrap()] += 1;
        }
    }

    /// What a fresh evaluation of `urn:n:{i}` answers.
    fn fresh(&self, i: usize) -> String {
        let node = &self.nodes[i];
        let mut out = format!("n{i}v{}", self.own[i]);
        for &k in &node.declared {
            out.push_str(&format!("e{k}={}", self.external[k]));
        }
        for child in &node.children {
            match child {
                Child::Bound(j) => out.push_str(&format!("({})", self.fresh(*j))),
                Child::Missing(_) => out.push_str("(miss)"),
            }
        }
        out
    }

    /// Whether `urn:n:{i}`'s answer can be stored: it declared itself cacheable and
    /// nothing it read was volatile (a miss is not volatile).
    fn storable(&self, i: usize) -> bool {
        let node = &self.nodes[i];
        node.cacheable
            && node.children.iter().all(|child| match child {
                Child::Bound(j) => self.storable(*j),
                Child::Missing(_) => true,
            })
    }

    /// The threads `urn:n:{i}`'s answer hangs from: what it declared, its own name when it
    /// can be stored, every miss by name, and every bound child's closure.
    fn closure(&self, i: usize) -> BTreeSet<String> {
        let node = &self.nodes[i];
        let mut threads: BTreeSet<String> = node
            .declared
            .iter()
            .map(|k| format!("urn:ext:{k}"))
            .collect();
        if self.storable(i) {
            threads.insert(format!("urn:n:{i}"));
        }
        for child in &node.children {
            match child {
                Child::Bound(j) => threads.extend(self.closure(*j)),
                Child::Missing(name) => {
                    threads.insert(name.clone());
                }
            }
        }
        threads
    }

    /// `urn:pipe:{i}` reads `urn:n:{i}` under a piped upstream.
    fn pipe_closure(&self, i: usize, upstream: &Provenance) -> BTreeSet<String> {
        let mut threads = self.closure(i);
        if self.storable(i) {
            threads.insert(format!("urn:pipe:{i}"));
        }
        threads.extend(upstream.threads.iter().map(|t| t.as_str().to_string()));
        threads
    }
}

/// How the kernel the composition runs on is configured: the default budget, or a small
/// one with or without clean reuse (ledger #4581).
#[derive(Clone, Copy, Debug)]
struct Budget {
    max_depth: u32,
    clean_reuse: bool,
    /// Whether the cone decides validity (ledger #4681), with the shadow comparing every
    /// hit, store, cut and dependents query against today's path.
    cone: bool,
}

const UNBOUNDED: Budget = Budget {
    max_depth: 64,
    clean_reuse: false,
    cone: false,
};

fn world_kernel(world: &Arc<Mutex<World>>, budget: Budget) -> Arc<Kernel> {
    let nodes = Arc::clone(world);
    // The kernel the armed race cuts, set once the kernel exists.
    let cutter: Arc<OnceLock<Weak<Kernel>>> = Arc::default();
    let raced_kernel = Arc::clone(&cutter);
    let node = AsyncFnEndpoint::new("node", move |inv| {
        let i: usize = inv.bindings.get("i").unwrap().parse().unwrap();
        let (node, own, external) = {
            let world = nodes.lock().unwrap();
            (world.nodes[i].clone(), world.own[i], world.external.clone())
        };
        let (nodes, raced_kernel) = (Arc::clone(&nodes), Arc::clone(&raced_kernel));
        Box::pin(async move {
            let mut out = format!("n{i}v{own}");
            for &k in &node.declared {
                out.push_str(&format!("e{k}={}", external[k]));
            }
            for child in &node.children {
                match child {
                    Child::Bound(j) => {
                        let answer = inv.source(&iri(&format!("urn:n:{j}"))).await?;
                        out.push_str(&format!("({})", String::from_utf8(answer.bytes).unwrap()));
                    }
                    Child::Missing(name) => match inv.source(&iri(name)).await {
                        // Refused for depth under a small budget: never caught, so no
                        // answer here ever branches on depth.
                        Err(refused @ Error::DepthExceeded { .. }) => return Err(refused),
                        Err(_) => out.push_str("(miss)"),
                        Ok(_) => panic!("{name} is unbound"),
                    },
                }
            }
            let armed = {
                let mut world = nodes.lock().unwrap();
                match world.race.take() {
                    Some((at, thread)) if at == i => {
                        world.change(&thread);
                        world.raced += 1;
                        Some(thread)
                    }
                    other => {
                        world.race = other;
                        None
                    }
                }
            };
            if let Some(thread) = armed {
                let kernel = raced_kernel.get().and_then(Weak::upgrade).unwrap();
                kernel.cut(thread);
            }
            let mut answer = text(out);
            for &k in &node.declared {
                answer = answer.depends_on(format!("urn:ext:{k}"));
            }
            Ok(if node.cacheable {
                answer.cacheable()
            } else {
                answer
            })
        })
    });
    let pipe = AsyncFnEndpoint::new("pipe", |inv| {
        let i: usize = inv.bindings.get("i").unwrap().parse().unwrap();
        Box::pin(async move {
            let inner = inv.source(&iri(&format!("urn:n:{i}"))).await?;
            let mut body = b"pipe(".to_vec();
            body.extend_from_slice(&inner.bytes);
            body.push(b')');
            Ok(text(body).cacheable())
        })
    });
    let space = fillers(
        EndpointSpace::new()
            .bind(UriTemplate::parse("urn:n:{i}").unwrap(), node)
            .bind(UriTemplate::parse("urn:pipe:{i}").unwrap(), pipe),
    );
    let kernel = Arc::new(
        Kernel::new(Arc::new(space))
            .with_cache_policy(Arc::new(Lru::with_bound(CacheBound::new(6, usize::MAX))))
            .with_max_depth(budget.max_depth)
            .with_clean_reuse(budget.clean_reuse)
            .with_cone_validity(budget.cone)
            .with_cone_shadow(budget.cone),
    );
    cutter.set(Arc::downgrade(&kernel)).ok().unwrap();
    kernel
}

/// One resident entry as the Turtle face of `urn:kernel:cache` (or `urn:kernel:dependents`)
/// states it: the IRI it was resolved from, whether it is live, and its threads by name.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Resident {
    target: String,
    live: bool,
    threads: BTreeSet<String>,
}

fn between(line: &str) -> &str {
    let start = line.find('<').unwrap() + 1;
    let end = line[start..].find('>').unwrap() + start;
    &line[start..end]
}

fn residents(turtle: &str) -> Vec<Resident> {
    let mut out: Vec<Resident> = Vec::new();
    let mut open = false;
    for line in turtle.lines() {
        let line = line.trim();
        if line.contains("a ik:CacheEntry") {
            out.push(Resident {
                target: String::new(),
                live: false,
                threads: BTreeSet::new(),
            });
            open = true;
        } else if line.starts_with('<') {
            open = false;
        } else if open {
            let entry = out.last_mut().unwrap();
            if line.starts_with("ik:resolvedFrom") {
                entry.target = between(line).to_string();
            } else if line.starts_with("ik:entryState") {
                entry.live = line.contains("\"live\"");
            } else if line.starts_with("ik:hangsFrom") {
                let name = between(line)
                    .strip_prefix("urn:ikigai:thread:")
                    .unwrap()
                    .to_string();
                entry.threads.insert(name);
            }
        }
    }
    out
}

fn ask(kernel: &Kernel, op: &str, args: &[(&str, &str)]) -> String {
    let mut request = source(&format!("urn:kernel:{op}"));
    for (name, value) in args {
        request = request.with_arg(*name, ArgRef::Inline(value.as_bytes().to_vec()));
    }
    String::from_utf8(
        block_on(kernel.issue(request, &Capability::root()))
            .unwrap()
            .bytes,
    )
    .unwrap()
}

/// The oracle's closure for a resident entry, by the name it was resolved from.
fn expected_closure(
    world: &World,
    pipes: &BTreeMap<usize, Provenance>,
    target: &str,
) -> BTreeSet<String> {
    if let Some(i) = target.strip_prefix("urn:n:") {
        return world.closure(i.parse().unwrap());
    }
    if let Some(i) = target.strip_prefix("urn:pipe:") {
        let i: usize = i.parse().unwrap();
        let upstream = pipes
            .get(&i)
            .expect("a stored pipe has a recorded upstream");
        return world.pipe_closure(i, upstream);
    }
    assert!(target.starts_with("urn:x:fill:"), "{target}");
    BTreeSet::from([target.to_string()])
}

/// Before a cut of `thread`: every live entry hangs from exactly its closure, and
/// `urn:kernel:dependents` names exactly the live entries that hang from `thread`. After
/// it: exactly those are no longer served, and every other live entry still is.
///
/// Returns how many live entries hang from a node's own thread while that node, which
/// could have been stored, is not resident: a child evicted before its thread is cut while
/// its parent stays stored. That is the case any representation that does not copy a
/// child's threads into its parent can lose, so the drivers assert that it happens.
fn cut_and_check(
    kernel: &Kernel,
    world: &Arc<Mutex<World>>,
    pipes: &BTreeMap<usize, Provenance>,
    thread: &str,
    seed: u64,
    step: usize,
) -> usize {
    let resident = residents(&ask(kernel, "cache", &[("as", "text/turtle")]));
    let evicted_child = thread
        .strip_prefix("urn:n:")
        .and_then(|i| i.parse::<usize>().ok())
        .is_some_and(|i| {
            world.lock().unwrap().storable(i) && !resident.iter().any(|e| e.target == thread)
        });
    let live: Vec<Resident> = resident.into_iter().filter(|entry| entry.live).collect();
    {
        let world = world.lock().unwrap();
        for entry in &live {
            assert_eq!(
                entry.threads,
                expected_closure(&world, pipes, &entry.target),
                "seed {seed} step {step}: {} hangs from exactly its closure",
                entry.target
            );
        }
    }
    let dependents: BTreeSet<String> = residents(&ask(
        kernel,
        "dependents",
        &[("thread", thread), ("as", "text/turtle")],
    ))
    .into_iter()
    .map(|entry| entry.target)
    .collect();
    let hanging: BTreeSet<String> = live
        .iter()
        .filter(|entry| entry.threads.contains(thread))
        .map(|entry| entry.target.clone())
        .collect();
    assert_eq!(
        dependents, hanging,
        "seed {seed} step {step}: dependents of {thread}"
    );
    kernel.cut(thread);
    for entry in &live {
        assert_eq!(
            cached(kernel, &entry.target),
            !entry.threads.contains(thread),
            "seed {seed} step {step}: after a cut of {thread}, {} (hanging from {:?})",
            entry.target,
            entry.threads
        );
    }
    if evicted_child {
        live.iter()
            .filter(|entry| entry.threads.contains(thread))
            .count()
    } else {
        0
    }
}

fn check_answer(
    world: &World,
    answer: &Representation,
    body: &str,
    storable: bool,
    closure: &BTreeSet<String>,
    what: &str,
) {
    assert_eq!(
        String::from_utf8(answer.bytes.clone()).unwrap(),
        body,
        "{what}: the answer is a fresh evaluation's"
    );
    assert_eq!(&names(answer), closure, "{what}: the closure");
    let _ = world;
    assert_eq!(
        answer.expiry == Expiry::Never,
        storable,
        "{what}: the expiry ({:?})",
        answer.expiry
    );
}

/// An answer, or a refusal for depth, which only a small budget may give. With clean
/// reuse on, a request a cold evaluation would refuse may be answered from clean entries;
/// whatever IS answered must still be the fresh evaluation's value at a budget large
/// enough, since no endpoint here branches on a refusal.
fn answered(
    result: ikigai_core::Result<Representation>,
    budget: Budget,
    what: &str,
) -> Option<Representation> {
    match result {
        Ok(answer) => Some(answer),
        Err(Error::DepthExceeded { .. }) if budget.max_depth < UNBOUNDED.max_depth => None,
        Err(other) => panic!("{what}: {other}"),
    }
}

/// What one seed's drive met.
#[derive(Clone, Copy, Default)]
struct Driven {
    /// How many cuts reached a stored parent of an evicted child (`cut_and_check`).
    orphans: usize,
    /// How many armed cuts fired inside an evaluation, in this seed's world alone.
    raced: usize,
}

impl std::ops::AddAssign for Driven {
    fn add_assign(&mut self, other: Driven) {
        self.orphans += other.orphans;
        self.raced += other.raced;
    }
}

/// Drives one seed; returns what it met. Each count is this drive's own, never another
/// test's: the tests in this binary run in parallel.
fn drive(seed: u64, budget: Budget) -> Driven {
    let mut orphans = 0;
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let world = Arc::new(Mutex::new(World::generate(&mut rng)));
    let kernel = world_kernel(&world, budget);
    let mut held: BTreeMap<usize, Provenance> = BTreeMap::new();
    // The upstream each pipe's resident variant was stored under: the last piped read
    // whose answer could be stored (a hit or a replacing store, either way that one).
    let mut pipes: BTreeMap<usize, Provenance> = BTreeMap::new();
    for step in 0..STEPS {
        let roll = rng.below(100);
        if roll < 40 {
            let i = rng.below(NODES);
            let what = format!("seed {seed} step {step} {budget:?}: read urn:n:{i}");
            let issued = block_on(kernel.issue(source(&format!("urn:n:{i}")), &Capability::root()));
            let Some(answer) = answered(issued, budget, &what) else {
                continue;
            };
            let w = world.lock().unwrap();
            check_answer(
                &w,
                &answer,
                &w.fresh(i),
                w.storable(i),
                &w.closure(i),
                &what,
            );
            held.insert(i, provenance(&answer));
        } else if roll < 55 && !held.is_empty() {
            let i = rng.below(NODES);
            let keys: Vec<usize> = held.keys().copied().collect();
            let upstream = held[&keys[rng.below(keys.len())]].clone();
            let what = format!("seed {seed} step {step} {budget:?}: pipe urn:pipe:{i}");
            let issued = block_on(kernel.issue_with_incoming(
                source(&format!("urn:pipe:{i}")),
                &Capability::root(),
                upstream.clone(),
            ));
            let Some(answer) = answered(issued, budget, &what) else {
                continue;
            };
            let w = world.lock().unwrap();
            let storable = w.storable(i) && upstream.expiry == Expiry::Never;
            check_answer(
                &w,
                &answer,
                &format!("pipe({})", w.fresh(i)),
                storable,
                &w.pipe_closure(i, &upstream),
                &what,
            );
            if storable {
                pipes.insert(i, upstream);
            }
        } else if roll < 75 {
            let k = rng.below(EXTERNAL);
            world.lock().unwrap().external[k] += 1;
            orphans += cut_and_check(&kernel, &world, &pipes, &format!("urn:ext:{k}"), seed, step);
        } else if roll < 90 {
            let i = rng.below(NODES);
            world.lock().unwrap().own[i] += 1;
            orphans += cut_and_check(&kernel, &world, &pipes, &format!("urn:n:{i}"), seed, step);
        } else if roll < 95 {
            // A cut of a missing name: nothing changed, but whatever caught the miss
            // hangs from it and is dropped.
            let i = rng.below(NODES);
            let c = rng.below(3);
            orphans += cut_and_check(
                &kernel,
                &world,
                &pipes,
                &format!("urn:gone:{i}:{c}"),
                seed,
                step,
            );
        } else if roll < 97 {
            force_sweep(&kernel, &format!("{seed}-{step}"));
        } else {
            // A cut racing an evaluation: armed on node `j` with one of `i`'s threads (or a
            // name nothing holds), it lands after `j` read its children and before it
            // answers, so `j`'s set and every ancestor's are registered against a cut
            // they must not lose. The racing answer itself may be stale; the next read of
            // `i` must be fresh, so nothing stale was stored or served.
            let i = rng.below(NODES);
            let closure: Vec<String> = world.lock().unwrap().closure(i).into_iter().collect();
            let j = rng.below(i + 1);
            let thread = if closure.is_empty() || rng.chance(20) {
                format!("urn:ext:{}", rng.below(EXTERNAL))
            } else {
                closure[rng.below(closure.len())].clone()
            };
            world.lock().unwrap().race = Some((j, thread.clone()));
            let what = format!(
                "seed {seed} step {step} {budget:?}: race {thread} at urn:n:{j} under urn:n:{i}"
            );
            let issued = block_on(kernel.issue(source(&format!("urn:n:{i}")), &Capability::root()));
            world.lock().unwrap().race = None;
            if let Some(answer) = answered(issued, budget, &what) {
                let w = world.lock().unwrap();
                assert_eq!(&names(&answer), &w.closure(i), "{what}: the closure");
            }
            let issued = block_on(kernel.issue(source(&format!("urn:n:{i}")), &Capability::root()));
            if let Some(answer) = answered(issued, budget, &what) {
                let w = world.lock().unwrap();
                check_answer(
                    &w,
                    &answer,
                    &w.fresh(i),
                    w.storable(i),
                    &w.closure(i),
                    &format!("{what}, read again"),
                );
            }
        }
    }
    let found = kernel.cone_disagreements();
    assert!(
        found.is_empty(),
        "seed {seed} {budget:?}: the cone and today's path disagreed: {found:#?}"
    );
    let raced = world.lock().unwrap().raced;
    Driven { orphans, raced }
}

#[test]
fn every_answer_and_every_cut_matches_the_oracle() {
    let mut met = Driven::default();
    for seed in 0..SEEDS {
        met += drive(seed, UNBOUNDED);
    }
    assert!(met.raced > 0, "no armed cut fired");
    // The cuts above include children evicted before their thread was cut while a parent
    // stayed stored, and every such parent was dropped (`cut_and_check`).
    assert!(
        met.orphans > 0,
        "no cut reached a stored parent of an evicted child"
    );
}

/// ★ CLEAN REUSE, NO MORE AND NO LESS (ledger #4581). The same compositions under a budget
/// of 3, shallower than many of them: with clean reuse on, a read a cold evaluation would
/// refuse may be answered from the clean entries below it, and every answer still equals
/// the fresh evaluation at a budget large enough, every live entry still hangs from exactly
/// its closure, and every cut still drops exactly the entries that hang from it. Off, the
/// same under today's rule.
#[test]
fn under_a_small_budget_every_answer_and_every_cut_matches_the_oracle() {
    for clean_reuse in [true, false] {
        let mut met = Driven::default();
        for seed in 0..SEEDS {
            met += drive(
                seed,
                Budget {
                    max_depth: 3,
                    clean_reuse,
                    cone: false,
                },
            );
        }
        assert!(
            met.raced > 0,
            "clean reuse {clean_reuse}: no armed cut fired"
        );
    }
}

/// ★ THE CONE AGAINST THE ORACLE (ledger #4681, Step 3). The same compositions, including
/// cuts racing evaluations (and so the registration of every set built above the cut), with
/// the cone deciding validity and the shadow comparing every hit, store, cut and dependents
/// query with today's path: unbounded, and under a budget of 3 with clean reuse on and off,
/// each set explicitly. Every disagreement fails the seed that met it.
#[test]
fn with_the_cone_every_answer_and_every_cut_matches_the_oracle() {
    let mut orphans = 0;
    for (max_depth, clean_reuse) in [(64, false), (64, true), (3, true), (3, false)] {
        let mut met = Driven::default();
        for seed in 0..SEEDS {
            met += drive(
                seed,
                Budget {
                    max_depth,
                    clean_reuse,
                    cone: true,
                },
            );
        }
        assert!(
            met.raced > 0,
            "depth {max_depth}, clean reuse {clean_reuse}: no armed cut fired"
        );
        orphans += met.orphans;
    }
    assert!(
        orphans > 0,
        "no cut reached a stored parent of an evicted child"
    );
}
