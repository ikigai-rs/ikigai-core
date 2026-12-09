//! **Dynamic spaces, version one** (ledger #2006): a space that gains and loses doors
//! while the kernel runs, rebuilt from a declaration RESOURCE, and a session space
//! whose teardown is one cut. What these pin, one test per acceptance criterion of
//! the arc:
//!
//! 1. an edit that ADDS a door: after the rebuild it resolves and the catalog lists it;
//! 2. an edit that REMOVES one: it is Unresolved, and its cached answer is gone;
//! 3. a REFUSED edit (unknown endpoint, a host-sealed name, a sealing level): the old
//!    doors still answer, nothing they served was cut, the status names node and reason;
//! 4. a request running across the swap completes on the OLD doors;
//! 5. a session space's thread cut drops its answers and nothing outside it;
//! 6. no cached answer from before a successful swap survives it (the coarse cut);
//! 7. no declaration, or an invalid one, at start: an EMPTY space, and a status why;
//! 8. the topology renders `ik:DynamicSpace` with `ik:declaration` and the inner tree.
//! 9. an answer that FELL THROUGH the space (and a composite over one) is dropped by the
//!    swap, so an added door shadows it; it stays cached until a swap (ledger #3916).
//! 10. an answer resolved inside a FRAME the space built (a level, a confinement's
//!     corridor) is dropped by the swap even when the frame keeps its name, and a
//!     composite that caught a total miss is dropped by the swap that binds the name
//!     (ledger #3916, round 2); both stay cached until a swap.
//!
//! Plus the rebuild loop itself ([`DynamicSpace::drive`]) hearing a write.
#![cfg(feature = "declare")]

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::task::{Context, Poll};

use futures::executor::block_on;
use ikigai_core::{
    ArgRef, AsyncFnEndpoint, Capability, Confine, DeclarationError, Description, DynamicRefusal,
    DynamicSpace, EndpointSpace, Error, Exact, Fallback, FnEndpoint, Iri, Kernel, Level, Limit,
    MetaRenderer, Mount, Registry, ReprType, Representation, Request, Scope, Space, SpaceCheck,
    Swappable, Threaded, Topology, Verb, CAP_LISTEN,
};

const DECL: &str = "urn:test:decl";

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn source(target: &str) -> Request {
    Request::new(Verb::Source, iri(target))
}

fn sink(target: &str, content: &str) -> Request {
    Request::new(Verb::Sink, iri(target))
        .with_arg("content", ArgRef::Inline(content.as_bytes().to_vec()))
}

/// A cacheable endpoint answering its own name, counting its runs.
fn door(name: &'static str, runs: Arc<AtomicU32>) -> Arc<FnEndpoint> {
    Arc::new(FnEndpoint::new(name, move |_| {
        runs.fetch_add(1, Ordering::SeqCst);
        Ok(Representation::new(ReprType::new("text/plain"), name.as_bytes().to_vec()).cacheable())
    }))
}

/// The declaration atom at `urn:test:decl`: a cacheable read of what was last sunk,
/// or NotFound while nothing was. The kernel cuts its thread after every Sink.
fn declaration_space(initial: Option<String>) -> EndpointSpace {
    let held = Arc::new(Mutex::new(initial));
    let atom = FnEndpoint::new("declaration", move |inv| match inv.request.verb {
        Verb::Sink => {
            let text = String::from_utf8(inv.inline_arg("content")?.to_vec()).unwrap();
            *held.lock().unwrap() = Some(text);
            Ok(Representation::new(
                ReprType::new("text/plain"),
                b"ok".to_vec(),
            ))
        }
        _ => match held.lock().unwrap().clone() {
            Some(text) => Ok(
                Representation::new(ReprType::new("text/turtle"), text.into_bytes()).cacheable(),
            ),
            None => Err(Error::NotFound("no declaration yet".into())),
        },
    });
    EndpointSpace::new().bind(Exact::new(DECL), atom)
}

/// Renders a description as its id: enough for the catalog to list a door.
struct IdRenderer;

impl MetaRenderer for IdRenderer {
    fn render(
        &self,
        description: &Description,
        _: &ReprType,
    ) -> ikigai_core::Result<Representation> {
        Ok(Representation::new(
            ReprType::new("text/plain"),
            description.id.clone().into_bytes(),
        ))
    }
}

/// Everything a test needs: the kernel, the dynamic space inside its root, the
/// endpoints a declaration may bind, and how many times each ran.
struct World {
    kernel: Arc<Kernel>,
    dynamic: Arc<DynamicSpace>,
    a: Arc<FnEndpoint>,
    b: Arc<FnEndpoint>,
    runs_a: Arc<AtomicU32>,
}

fn world(initial: Option<String>, registry_extra: impl FnOnce(&mut Registry)) -> World {
    world_with(initial, registry_extra, |space| space)
}

fn world_with(
    initial: Option<String>,
    registry_extra: impl FnOnce(&mut Registry),
    configure: impl FnOnce(DynamicSpace) -> DynamicSpace,
) -> World {
    let runs_a = Arc::new(AtomicU32::new(0));
    let a = door("a", Arc::clone(&runs_a));
    let b = door("b", Arc::new(AtomicU32::new(0)));
    let mut registry = Registry::new();
    registry.register(a.clone()).unwrap();
    registry.register(b.clone()).unwrap();
    registry_extra(&mut registry);
    let dynamic = Arc::new(configure(DynamicSpace::new(
        "test",
        iri(DECL),
        registry.sealing(["urn:sealed:"]),
    )));
    let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![
        Arc::new(declaration_space(initial)),
        dynamic.clone(),
    ]));
    World {
        kernel: Arc::new(Kernel::with_meta_renderer(root, Arc::new(IdRenderer))),
        dynamic,
        a,
        b,
        runs_a,
    }
}

/// The Turtle of an endpoint space binding `doors` (pattern, endpoint) in order.
fn declare(doors: &[(&str, &Arc<FnEndpoint>)]) -> String {
    let mut space = EndpointSpace::new();
    for (pattern, endpoint) in doors {
        space = space.bind_arc(Exact::new(*pattern), Arc::clone(endpoint) as _);
    }
    space.topology().to_turtle()
}

impl World {
    fn get(&self, target: &str) -> Result<Vec<u8>, Error> {
        block_on(self.kernel.issue(source(target), &Capability::root())).map(|r| r.bytes)
    }

    fn cached(&self, target: &str) -> bool {
        self.kernel.is_cached(&source(target), &Capability::root())
    }

    /// Write the declaration (the kernel cuts its thread), then rebuild from it as the
    /// host's loop does on that cut.
    fn edit(&self, turtle: &str) -> Result<(), DynamicRefusal> {
        block_on(self.kernel.issue(sink(DECL, turtle), &Capability::root())).unwrap();
        block_on(self.dynamic.refresh(&self.kernel, &Capability::root()))
    }

    fn status_text(&self) -> String {
        String::from_utf8(self.get(self.dynamic.status_iri().as_str()).unwrap()).unwrap()
    }
}

/// Whether the catalog (each description rendered as its id, one per line) lists the
/// endpoint `name`.
fn lists(catalog: &str, name: &str) -> bool {
    catalog.lines().any(|line| line.trim() == name)
}

fn unresolved(result: Result<Vec<u8>, Error>) -> bool {
    matches!(result, Err(Error::Unresolved(_)))
}

// 1 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn an_edit_that_adds_a_door_resolves_and_is_in_the_catalog() {
    let w = world(None, |_| {});
    let only_a = declare(&[("urn:test:a", &w.a)]);
    w.edit(&only_a).unwrap();
    assert_eq!(w.get("urn:test:a").unwrap(), b"a");
    assert!(unresolved(w.get("urn:test:b")));
    let catalog = String::from_utf8(w.get("urn:kernel:catalog").unwrap()).unwrap();
    assert!(!lists(&catalog, "b"), "{catalog}");

    w.edit(&declare(&[("urn:test:a", &w.a), ("urn:test:b", &w.b)]))
        .unwrap();
    assert_eq!(w.get("urn:test:b").unwrap(), b"b");
    // The catalog hangs from the bindings thread, which the swap cut.
    let catalog = String::from_utf8(w.get("urn:kernel:catalog").unwrap()).unwrap();
    assert!(lists(&catalog, "b"), "{catalog}");
    assert_eq!(w.dynamic.status().installs, 2);
}

// 2 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn an_edit_that_removes_a_door_takes_its_cached_answer_with_it() {
    let w = world(None, |_| {});
    w.edit(&declare(&[("urn:test:a", &w.a), ("urn:test:b", &w.b)]))
        .unwrap();
    assert_eq!(w.get("urn:test:b").unwrap(), b"b");
    assert!(w.cached("urn:test:b"));

    w.edit(&declare(&[("urn:test:a", &w.a)])).unwrap();
    assert!(
        !w.cached("urn:test:b"),
        "the removed door's answer survived"
    );
    assert!(unresolved(w.get("urn:test:b")));
    let catalog = String::from_utf8(w.get("urn:kernel:catalog").unwrap()).unwrap();
    assert!(!lists(&catalog, "b"), "{catalog}");
}

// 3 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn a_refused_edit_keeps_the_old_doors_and_cuts_nothing() {
    let w = world(None, |_| {});
    let good = declare(&[("urn:test:a", &w.a)]);
    w.edit(&good).unwrap();
    assert_eq!(w.get("urn:test:a").unwrap(), b"a");
    assert!(w.cached("urn:test:a"));
    let in_force = w.dynamic.status().in_force;

    // An endpoint name the host never registered.
    let unknown = good.replace("\"a\"", "\"nope\"");
    let refused = w.edit(&unknown).unwrap_err();
    assert!(
        matches!(refused, DynamicRefusal::Declaration(DeclarationError::UnknownEndpoint { ref id, .. }) if id == "nope"),
        "{refused:?}"
    );
    assert!(
        w.cached("urn:test:a"),
        "a refused edit cut what the old doors served"
    );
    assert_eq!(w.get("urn:test:a").unwrap(), b"a");
    assert_eq!(
        w.runs_a.load(Ordering::SeqCst),
        1,
        "served from the cache throughout"
    );
    let status = w.dynamic.status();
    assert_eq!(status.installs, 1);
    assert_eq!(status.in_force, in_force);
    let text = w.status_text();
    assert!(
        text.contains("binds `nope`, which the host did not register"),
        "{text}"
    );
    assert!(
        text.contains("refused at: urn:ikigai:space:_:1:door:1"),
        "{text}"
    );

    // A door under a name the host sealed, inside a level: the seal check refuses it.
    let sealed = Level::new(
        iri("urn:test:level"),
        Arc::new(EndpointSpace::new().bind_arc(Exact::new("urn:sealed:x"), w.a.clone())),
    );
    let refused = w.edit(&sealed.topology().to_turtle()).unwrap_err();
    assert!(
        matches!(
            refused,
            DynamicRefusal::Declaration(DeclarationError::Sealing(_))
        ),
        "{refused:?}"
    );
    assert!(w.cached("urn:test:a"));

    // A level that seals names: the running kernel's seals cannot take it.
    let sealing = Mount::new(
        "urn:mod:",
        Arc::new(
            Level::new(
                iri("urn:test:sealing"),
                Arc::new(EndpointSpace::new().bind_arc(Exact::new("urn:mod:a"), w.a.clone())),
            )
            .sealing(["urn:mod:secret:"]),
        ),
    );
    let refused = w.edit(&sealing.topology().to_turtle()).unwrap_err();
    assert_eq!(
        refused,
        DynamicRefusal::SealingLevel {
            node: "urn:test:sealing".into()
        }
    );
    assert!(w.status_text().contains("refused at: urn:test:sealing"));
    assert!(w.cached("urn:test:a"));
    assert_eq!(w.dynamic.status().installs, 1);

    // The next good edit clears the refusal.
    w.edit(&declare(&[("urn:test:a", &w.a), ("urn:test:b", &w.b)]))
        .unwrap();
    assert!(w
        .status_text()
        .contains("refused: nothing since the last bind"));
}

#[test]
fn the_hosts_check_runs_before_bind_and_can_refuse() {
    let check: SpaceCheck = Arc::new(|candidate: Topology| {
        Box::pin(async move {
            // A rule over the candidate's Turtle, as a host's SPARQL ASK would be.
            if candidate.to_turtle().contains("urn:test:b") {
                Err("urn:test:b is not allowed here".to_string())
            } else {
                Ok(())
            }
        })
    });
    let w = world_with(None, |_| {}, |space| space.with_check(check));
    w.edit(&declare(&[("urn:test:a", &w.a)])).unwrap();
    let refused = w
        .edit(&declare(&[("urn:test:a", &w.a), ("urn:test:b", &w.b)]))
        .unwrap_err();
    assert_eq!(
        refused,
        DynamicRefusal::Check {
            reason: "urn:test:b is not allowed here".into()
        }
    );
    assert!(unresolved(w.get("urn:test:b")));
    assert!(w.status_text().contains("the host's check refused it"));
}

// 4 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn a_request_running_across_the_swap_completes_on_the_old_doors() {
    let (started_tx, started) = mpsc::channel::<()>();
    let (go, go_rx) = mpsc::channel::<()>();
    let started_tx = Mutex::new(started_tx);
    let go_rx = Mutex::new(go_rx);
    let slow = Arc::new(FnEndpoint::new("slow", move |_| {
        started_tx.lock().unwrap().send(()).unwrap();
        go_rx.lock().unwrap().recv().unwrap();
        Ok(Representation::new(ReprType::new("text/plain"), b"old".to_vec()).cacheable())
    }));
    let registered = slow.clone();
    let w = world(None, move |r| r.register(registered).unwrap());
    w.edit(&declare(&[("urn:test:slow", &slow), ("urn:test:a", &w.a)]))
        .unwrap();

    let kernel = Arc::clone(&w.kernel);
    let running = std::thread::spawn(move || {
        block_on(kernel.issue(source("urn:test:slow"), &Capability::root())).map(|r| r.bytes)
    });
    started.recv().unwrap(); // resolved, and inside the old endpoint
    w.edit(&declare(&[("urn:test:a", &w.a)])).unwrap();
    go.send(()).unwrap();

    assert_eq!(running.join().unwrap().unwrap(), b"old");
    // The answer computed across the swap was not kept, and the door is gone.
    assert!(!w.cached("urn:test:slow"));
    assert!(unresolved(w.get("urn:test:slow")));
}

// 5 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn cutting_a_session_thread_drops_its_answers_and_nothing_outside_it() {
    let runs = Arc::new(AtomicU32::new(0));
    let greeting = door("greeting", Arc::clone(&runs));
    let doors = || -> Arc<dyn Space> {
        Arc::new(EndpointSpace::new().bind_arc(Exact::new("urn:test:greeting"), greeting.clone()))
    };
    let outside = door("outside", Arc::new(AtomicU32::new(0)));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind_arc(Exact::new("urn:test:outside"), outside),
    ));
    let cap = Capability::root();
    let one: Arc<dyn Space> = Arc::new(Threaded::session("one", doors()).unwrap());
    let two: Arc<dyn Space> = Arc::new(Threaded::session("two", doors()).unwrap());
    let in_one = || Scope::empty().with(Arc::clone(&one));
    let in_two = || Scope::empty().with(Arc::clone(&two));
    let greet = || source("urn:test:greeting");

    block_on(kernel.issue_in(greet(), &cap, in_one())).unwrap();
    block_on(kernel.issue_in(greet(), &cap, in_two())).unwrap();
    let outside = || source("urn:test:outside");
    block_on(kernel.issue(outside(), &cap)).unwrap();
    block_on(kernel.issue_in(outside(), &cap, in_one())).unwrap();
    block_on(kernel.issue_in(outside(), &cap, in_two())).unwrap();
    assert!(kernel.is_cached_in(&outside(), &cap, &in_one()));
    assert!(kernel.is_cached_in(&outside(), &cap, &in_two()));
    assert!(kernel.is_cached_in(&greet(), &cap, &in_one()));
    assert!(kernel.is_cached_in(&greet(), &cap, &in_two()));
    assert_eq!(
        runs.load(Ordering::SeqCst),
        2,
        "two sessions, two partitions"
    );

    kernel.cut("urn:iki:space:session:one");
    assert!(!kernel.is_cached_in(&greet(), &cap, &in_one()));
    assert!(
        kernel.is_cached_in(&greet(), &cap, &in_two()),
        "another session was cut"
    );
    assert!(
        !kernel.is_cached_in(&outside(), &cap, &in_one()),
        "the session's fall-through answer survived"
    );
    assert!(kernel.is_cached_in(&outside(), &cap, &in_two()));
    assert!(kernel.is_cached(&outside(), &cap), "the root was cut");
}

#[test]
fn a_session_name_is_escaped_and_is_its_thread() {
    let space = Threaded::session("a b", Arc::new(EndpointSpace::new())).unwrap();
    assert_eq!(space.id().unwrap().as_str(), "urn:iki:space:session:a%20b");
    assert_eq!(space.thread().as_str(), "urn:iki:space:session:a%20b");
}

// A host-managed mount swaps its doors through the shared space.
const NEW_README: &str = "urn:repo:new:readme";

fn mounted_before(later: EndpointSpace) -> (Kernel, Arc<Swappable>) {
    let mount = Arc::new(Swappable::new("roots"));
    let kernel = Kernel::new(Arc::new(Fallback::new(vec![
        mount.clone(),
        Arc::new(later),
    ])));
    (kernel, mount)
}

fn bind_readme(kernel: &Kernel, mount: &Swappable) {
    mount.swap(
        kernel,
        Arc::new(EndpointSpace::new().bind_arc(
            Exact::new(NEW_README),
            door("hello", Arc::new(AtomicU32::new(0))),
        )),
    );
}

#[test]
fn swappable_swap_drops_a_composite_that_caught_a_miss() {
    const PAGE: &str = "urn:test:page";
    let page = AsyncFnEndpoint::new("page", |inv| {
        Box::pin(async move {
            let bytes = match inv.source(&iri(NEW_README)).await {
                Ok(answer) => answer.bytes,
                Err(Error::Unresolved(_)) => b"no such root".to_vec(),
                Err(other) => return Err(other),
            };
            Ok(Representation::new(ReprType::new("text/plain"), bytes).cacheable())
        })
    });
    let (kernel, mount) = mounted_before(EndpointSpace::new().bind(Exact::new(PAGE), page));
    let cap = Capability::root();
    let get = |target| block_on(kernel.issue(source(target), &cap)).unwrap().bytes;

    assert_eq!(get(PAGE), b"no such root");
    assert!(kernel.is_cached(&source(PAGE), &cap));

    bind_readme(&kernel, &mount);
    assert_eq!(get(NEW_README), b"hello");
    assert_eq!(get(PAGE), b"hello");
}

#[test]
fn swappable_swap_drops_an_answer_that_fell_through() {
    let (kernel, mount) = mounted_before(EndpointSpace::new().bind_arc(
        Exact::new(NEW_README),
        door("outer", Arc::new(AtomicU32::new(0))),
    ));
    let cap = Capability::root();
    let get = || {
        block_on(kernel.issue(source(NEW_README), &cap))
            .unwrap()
            .bytes
    };

    assert_eq!(get(), b"outer");
    assert!(kernel.is_cached(&source(NEW_README), &cap));

    bind_readme(&kernel, &mount);
    assert_eq!(get(), b"hello");
}

// 6 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn no_cached_answer_survives_a_successful_swap() {
    let w = world(None, |_| {});
    w.edit(&declare(&[("urn:test:a", &w.a), ("urn:test:b", &w.b)]))
        .unwrap();
    w.get("urn:test:a").unwrap();
    w.get("urn:test:b").unwrap();
    assert!(w.cached("urn:test:a") && w.cached("urn:test:b"));

    // An edit that KEEPS urn:test:a (only reorders) still cuts it: version one is coarse.
    w.edit(&declare(&[("urn:test:b", &w.b), ("urn:test:a", &w.a)]))
        .unwrap();
    assert!(!w.cached("urn:test:a"));
    assert!(!w.cached("urn:test:b"));
    assert_eq!(w.get("urn:test:a").unwrap(), b"a");
    assert_eq!(
        w.runs_a.load(Ordering::SeqCst),
        2,
        "recomputed once after the swap"
    );
}

// 7 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn with_no_declaration_the_space_starts_empty_and_says_why() {
    let w = world(None, |_| {});
    let refused = block_on(w.dynamic.refresh(&w.kernel, &Capability::root())).unwrap_err();
    assert!(
        matches!(refused, DynamicRefusal::Unreadable { .. }),
        "{refused:?}"
    );
    assert!(unresolved(w.get("urn:test:a")));
    assert!(unresolved(w.get("urn:anything:else")));
    let status = w.dynamic.status();
    assert_eq!(status.in_force, None);
    assert_eq!(status.installs, 0);
    let text = w.status_text();
    assert!(
        text.contains("in force: nothing (the space is empty)"),
        "{text}"
    );
    assert!(
        text.contains("refused: the declaration could not be read"),
        "{text}"
    );
    assert!(text.contains("no declaration yet"), "{text}");
}

#[test]
fn with_an_invalid_declaration_the_space_starts_empty_and_says_why() {
    let w = world(Some("this is not turtle".into()), |_| {});
    let refused = block_on(w.dynamic.refresh(&w.kernel, &Capability::root())).unwrap_err();
    assert!(
        matches!(
            refused,
            DynamicRefusal::Declaration(DeclarationError::Malformed { .. })
        ),
        "{refused:?}"
    );
    assert!(unresolved(w.get("urn:test:a")));
    let text = w.status_text();
    assert!(text.contains("in force: nothing"), "{text}");
    assert!(text.contains("refused: not a declaration"), "{text}");
    assert!(text.contains("refused digest: b3:"), "{text}");
}

// 8 ─────────────────────────────────────────────────────────────────────────────

#[test]
fn the_topology_renders_the_dynamic_space_its_declaration_and_inner_tree() {
    let w = world(None, |_| {});
    w.edit(&declare(&[("urn:test:a", &w.a)])).unwrap();
    let turtle = w.kernel.root_topology().to_turtle();
    assert!(
        turtle.contains(
            "<urn:iki:space:dynamic:test> a ik:DynamicSpace ;\n    ik:declaration <urn:test:decl> ;\n    ik:space <urn:ikigai:space:_:"
        ),
        "{turtle}"
    );
    assert!(turtle.contains("ik:pattern \"urn:test:a\""), "{turtle}");

    // It reads back as the same tree, and a declaration cannot BUILD one.
    let read = Topology::from_turtle(&turtle).unwrap();
    assert_eq!(read, w.kernel.root_topology());
    let mut registry = Registry::new();
    registry.register(w.a.clone()).unwrap();
    // The root's second layer is the dynamic space (the first is the declaration atom).
    let Err(refused) = ikigai_core::build(&read.children[1], &registry) else {
        panic!("a declared dynamic space was built");
    };
    assert_eq!(
        refused,
        DeclarationError::Dynamic {
            node: "urn:iki:space:dynamic:test".into()
        }
    );

    // The swap changes the rendered inner tree (the topology is a face of the bindings).
    w.edit(&declare(&[("urn:test:b", &w.b)])).unwrap();
    let turtle = w.kernel.root_topology().to_turtle();
    assert!(turtle.contains("ik:pattern \"urn:test:b\""), "{turtle}");
    assert!(!turtle.contains("ik:pattern \"urn:test:a\""), "{turtle}");
}

#[test]
fn the_status_has_a_turtle_face() {
    let w = world(None, |_| {});
    w.edit(&declare(&[("urn:test:a", &w.a)])).unwrap();
    let as_turtle = source(w.dynamic.status_iri().as_str())
        .with_arg("as", ArgRef::Inline(b"text/turtle".to_vec()));
    let turtle = block_on(w.kernel.issue(as_turtle, &Capability::root())).unwrap();
    let text = String::from_utf8(turtle.bytes).unwrap();
    let triples: Vec<_> = oxttl::TurtleParser::new()
        .for_reader(text.as_bytes())
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(triples.len(), 4, "{text}");
    let digest = w.dynamic.status().in_force.unwrap().to_string();
    assert!(text.contains(&format!("ik:inForce \"{digest}\"")), "{text}");
    assert!(
        text.contains("ik:installs \"1\"^^xsd:nonNegativeInteger"),
        "{text}"
    );
    // Live state: never cached.
    assert!(!w.cached(w.dynamic.status_iri().as_str()));
}

#[test]
fn a_declaration_cannot_shadow_the_status() {
    let w = world(None, |_| {});
    w.edit(&declare(&[("urn:iki:space:dynamic:test:status", &w.a)]))
        .unwrap();
    assert!(w
        .status_text()
        .starts_with("space: urn:iki:space:dynamic:test\n"));
}

// The loop ─────────────────────────────────────────────────────────────────────

/// Yield once, so a `select` alongside it polls its other side.
struct YieldNow(bool);

impl Future for YieldNow {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

#[test]
fn the_rebuild_loop_hears_a_write_and_rebuilds() {
    let w = world(Some(String::new()), |_| {});
    let only_a = declare(&[("urn:test:a", &w.a)]);
    block_on(w.kernel.issue(sink(DECL, &only_a), &Capability::root())).unwrap();
    let both = declare(&[("urn:test:a", &w.a), ("urn:test:b", &w.b)]);
    let cap = Capability::root();

    let test = async {
        let wait_for = |installs: u64| {
            let dynamic = Arc::clone(&w.dynamic);
            async move {
                for _ in 0..1000 {
                    if dynamic.status().installs >= installs {
                        return;
                    }
                    YieldNow(false).await;
                }
                panic!("the loop never bound install {installs}");
            }
        };
        // No `block_on` in here: this future is already on one.
        let get = |target: &'static str| w.kernel.issue(source(target), &cap);
        wait_for(1).await;
        assert_eq!(get("urn:test:a").await.unwrap().bytes, b"a");
        assert!(matches!(get("urn:test:b").await, Err(Error::Unresolved(_))));
        // Write the declaration, and only write it: the loop hears the cut.
        w.kernel.issue(sink(DECL, &both), &cap).await.unwrap();
        wait_for(2).await;
        assert_eq!(get("urn:test:b").await.unwrap().bytes, b"b");
    };
    let drive = w.dynamic.drive(&w.kernel, &cap);
    futures::pin_mut!(test, drive);
    match block_on(futures::future::select(test, drive)) {
        futures::future::Either::Left(((), _)) => {}
        futures::future::Either::Right((error, _)) => panic!("the loop stopped: {error}"),
    }
}

#[test]
fn the_rebuild_loop_needs_the_listen_grant() {
    let w = world(None, |_| {});
    let narrow = Capability::scoped(["urn:cap:fs:read"]);
    let error = block_on(w.dynamic.drive(&w.kernel, &narrow));
    assert!(
        matches!(error, Error::Denied(ref m) if m.contains(CAP_LISTEN)),
        "{error}"
    );
}

// An added door shadows a cached answer from further out (ledger #3916) ───────────

/// A root `Fallback [declaration, dynamic, outer]` where `outer` binds `urn:test:x`
/// to a cacheable "outer", counting its runs; the dynamic space may bind it to
/// "inner".
struct Shadowing {
    world: World,
    inner: Arc<FnEndpoint>,
    runs_outer: Arc<AtomicU32>,
}

fn shadowing() -> Shadowing {
    let runs_outer = Arc::new(AtomicU32::new(0));
    let outer = door("outer", Arc::clone(&runs_outer));
    let inner = door("inner", Arc::new(AtomicU32::new(0)));
    let mut registry = Registry::new();
    registry.register(inner.clone()).unwrap();
    let dynamic = Arc::new(DynamicSpace::new("test", iri(DECL), registry));
    let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![
        Arc::new(declaration_space(None)),
        dynamic.clone(),
        Arc::new(EndpointSpace::new().bind_arc(Exact::new("urn:test:x"), outer as _)),
    ]));
    let unused = door("unused", Arc::new(AtomicU32::new(0)));
    Shadowing {
        world: World {
            kernel: Arc::new(Kernel::new(root)),
            dynamic,
            a: unused.clone(),
            b: unused,
            runs_a: Arc::new(AtomicU32::new(0)),
        },
        inner,
        runs_outer,
    }
}

#[test]
fn an_added_door_shadows_a_cached_answer_that_fell_through_the_space() {
    let s = shadowing();
    let w = &s.world;
    w.edit(&declare(&[])).unwrap();
    assert_eq!(w.get("urn:test:x").unwrap(), b"outer");
    assert!(
        w.cached("urn:test:x"),
        "a miss must not make the answer uncacheable"
    );

    w.edit(&declare(&[("urn:test:x", &s.inner)])).unwrap();
    assert!(
        !w.cached("urn:test:x"),
        "the answer that fell through the space survived its swap"
    );
    assert_eq!(w.get("urn:test:x").unwrap(), b"inner");
}

#[test]
fn a_read_through_an_unchanged_dynamic_space_stays_cached_until_a_swap() {
    let s = shadowing();
    let w = &s.world;
    w.edit(&declare(&[])).unwrap();
    for _ in 0..3 {
        assert_eq!(w.get("urn:test:x").unwrap(), b"outer");
    }
    assert_eq!(
        s.runs_outer.load(Ordering::SeqCst),
        1,
        "served from the cache"
    );

    // A refused edit binds nothing, so it cuts nothing.
    assert!(w.edit("not turtle").is_err());
    assert!(w.cached("urn:test:x"));
    assert_eq!(w.get("urn:test:x").unwrap(), b"outer");
    assert_eq!(s.runs_outer.load(Ordering::SeqCst), 1);

    // A successful swap drops it, even one that does not bind the name (the coarse cut).
    w.edit(&declare(&[])).unwrap();
    assert!(!w.cached("urn:test:x"));
    assert_eq!(w.get("urn:test:x").unwrap(), b"outer");
    assert_eq!(s.runs_outer.load(Ordering::SeqCst), 2);
}

#[test]
fn a_composite_over_an_answer_that_fell_through_is_cut_by_the_swap() {
    // The composite's own door sits AHEAD of the dynamic space, so its resolution never
    // reaches it; only its sub-request for `urn:test:x` falls through it.
    let runs_outer = Arc::new(AtomicU32::new(0));
    let outer = door("outer", Arc::clone(&runs_outer));
    let inner = door("inner", Arc::new(AtomicU32::new(0)));
    let composite = AsyncFnEndpoint::new("composite", |inv| {
        Box::pin(async move {
            let x = inv.source(&iri("urn:test:x")).await?;
            Ok(Representation::new(ReprType::new("text/plain"), x.bytes).cacheable())
        })
    });
    let mut registry = Registry::new();
    registry.register(inner.clone()).unwrap();
    let dynamic = Arc::new(DynamicSpace::new("test", iri(DECL), registry));
    let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![
        Arc::new(declaration_space(None).bind(Exact::new("urn:test:y"), composite)),
        dynamic.clone(),
        Arc::new(EndpointSpace::new().bind_arc(Exact::new("urn:test:x"), outer as _)),
    ]));
    let unused = door("unused", Arc::new(AtomicU32::new(0)));
    let w = World {
        kernel: Arc::new(Kernel::new(root)),
        dynamic,
        a: unused.clone(),
        b: unused,
        runs_a: Arc::new(AtomicU32::new(0)),
    };
    w.edit(&declare(&[])).unwrap();
    assert_eq!(w.get("urn:test:y").unwrap(), b"outer");
    assert!(w.cached("urn:test:y"));

    w.edit(&declare(&[("urn:test:x", &inner)])).unwrap();
    assert!(
        !w.cached("urn:test:y"),
        "the composite over an answer that fell through the space survived its swap"
    );
    assert_eq!(w.get("urn:test:y").unwrap(), b"inner");
}

// A frame the space built, and a caught total miss (ledger #3916, round 2) ────────

/// A cacheable composite: sources `urn:internal:helper` and answers its bytes,
/// counting its runs.
fn helper_composite(runs: Arc<AtomicU32>) -> Arc<dyn ikigai_core::Endpoint> {
    Arc::new(AsyncFnEndpoint::new("composite", move |inv| {
        let runs = Arc::clone(&runs);
        Box::pin(async move {
            runs.fetch_add(1, Ordering::SeqCst);
            let x = inv.source(&iri("urn:internal:helper")).await?;
            Ok(Representation::new(ReprType::new("text/plain"), x.bytes).cacheable())
        })
    }))
}

/// A dynamic space whose registry holds `endpoints`, and nothing outside it but the
/// declaration.
fn framed_world(endpoints: &[Arc<dyn ikigai_core::Endpoint>]) -> World {
    let mut registry = Registry::new();
    for endpoint in endpoints {
        registry.register(Arc::clone(endpoint)).unwrap();
    }
    let dynamic = Arc::new(DynamicSpace::new("test", iri(DECL), registry));
    let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![
        Arc::new(declaration_space(None)),
        dynamic.clone(),
    ]));
    let unused = door("unused", Arc::new(AtomicU32::new(0)));
    World {
        kernel: Arc::new(Kernel::new(root)),
        dynamic,
        a: unused.clone(),
        b: unused,
        runs_a: Arc::new(AtomicU32::new(0)),
    }
}

/// `Mount("urn:mod:", Level(level, { public → composite, helper → helper }))`.
fn level_decl(
    level: &str,
    composite: &Arc<dyn ikigai_core::Endpoint>,
    helper: &Arc<FnEndpoint>,
) -> String {
    let module = EndpointSpace::new()
        .bind_arc(Exact::new("urn:mod:public"), Arc::clone(composite))
        .bind_arc(Exact::new("urn:internal:helper"), Arc::clone(helper) as _);
    Mount::new(
        "urn:mod:",
        Arc::new(Level::new(iri(level), Arc::new(module))),
    )
    .topology()
    .to_turtle()
}

/// `{ public → Confine(corridor, composite) }`, the corridor binding the helper.
fn confined_decl(composite: &Arc<dyn ikigai_core::Endpoint>, helper: &Arc<FnEndpoint>) -> String {
    let corridor = EndpointSpace::new()
        .bind_arc(Exact::new("urn:internal:helper"), Arc::clone(helper) as _)
        .named(iri("urn:test:corridor:c"));
    let confined = Confine::new(
        iri("urn:test:corridor:c"),
        Arc::new(corridor),
        Arc::clone(composite),
    );
    EndpointSpace::new()
        .bind(Exact::new("urn:mod:public"), confined)
        .topology()
        .to_turtle()
}

#[test]
fn a_swap_that_keeps_a_level_name_but_changes_its_door_drops_the_inner_answer() {
    let runs = Arc::new(AtomicU32::new(0));
    let h1 = door("helper-v1", Arc::new(AtomicU32::new(0)));
    let h2 = door("helper-v2", Arc::new(AtomicU32::new(0)));
    let c = helper_composite(Arc::clone(&runs));
    let w = framed_world(&[Arc::clone(&c), h1.clone(), h2.clone()]);

    w.edit(&level_decl("urn:test:level:mod", &c, &h1)).unwrap();
    assert_eq!(w.get("urn:mod:public").unwrap(), b"helper-v1");

    // The same level name, its helper door now bound to v2.
    w.edit(&level_decl("urn:test:level:mod", &c, &h2)).unwrap();
    assert_eq!(
        w.get("urn:mod:public").unwrap(),
        b"helper-v2",
        "a stale answer from the old level's door survived the swap"
    );
}

#[test]
fn a_swap_that_keeps_a_confinement_name_but_changes_its_door_drops_the_inner_answer() {
    let h1 = door("helper-v1", Arc::new(AtomicU32::new(0)));
    let h2 = door("helper-v2", Arc::new(AtomicU32::new(0)));
    let c = helper_composite(Arc::new(AtomicU32::new(0)));
    let w = framed_world(&[Arc::clone(&c), h1.clone(), h2.clone()]);

    w.edit(&confined_decl(&c, &h1)).unwrap();
    assert_eq!(w.get("urn:mod:public").unwrap(), b"helper-v1");
    w.edit(&confined_decl(&c, &h2)).unwrap();
    assert_eq!(
        w.get("urn:mod:public").unwrap(),
        b"helper-v2",
        "a stale answer from the old corridor's door survived the swap"
    );
}

/// Control: renaming the level on the swap always served the new door, so what was
/// stale above is the sub-request keyed by the level's name, not the composite.
#[test]
fn renaming_the_level_on_the_swap_serves_the_new_door() {
    let h1 = door("helper-v1", Arc::new(AtomicU32::new(0)));
    let h2 = door("helper-v2", Arc::new(AtomicU32::new(0)));
    let c = helper_composite(Arc::new(AtomicU32::new(0)));
    let w = framed_world(&[Arc::clone(&c), h1.clone(), h2.clone()]);
    w.edit(&level_decl("urn:test:level:mod", &c, &h1)).unwrap();
    assert_eq!(w.get("urn:mod:public").unwrap(), b"helper-v1");
    w.edit(&level_decl("urn:test:level:mod-2", &c, &h2))
        .unwrap();
    assert_eq!(w.get("urn:mod:public").unwrap(), b"helper-v2");
}

/// The cost: inside an unchanged level, the composite and the helper it reads stay
/// cached across reads; only a swap drops them.
#[test]
fn reads_inside_an_unchanged_level_stay_cached_until_a_swap() {
    let runs_c = Arc::new(AtomicU32::new(0));
    let runs_h = Arc::new(AtomicU32::new(0));
    let h = door("helper", Arc::clone(&runs_h));
    let c = helper_composite(Arc::clone(&runs_c));
    let w = framed_world(&[Arc::clone(&c), h.clone()]);
    w.edit(&level_decl("urn:test:level:mod", &c, &h)).unwrap();
    for _ in 0..3 {
        assert_eq!(w.get("urn:mod:public").unwrap(), b"helper");
    }
    assert_eq!(runs_c.load(Ordering::SeqCst), 1, "the composite is cached");
    assert_eq!(runs_h.load(Ordering::SeqCst), 1, "the helper is cached");

    w.edit(&level_decl("urn:test:level:mod", &c, &h)).unwrap();
    assert_eq!(w.get("urn:mod:public").unwrap(), b"helper");
    assert_eq!(runs_c.load(Ordering::SeqCst), 2);
    assert_eq!(
        runs_h.load(Ordering::SeqCst),
        2,
        "the helper resolved inside the level was dropped by the swap"
    );
}

/// A composite AHEAD of the dynamic space catches its sub-request's `Unresolved` (the
/// name is bound nowhere yet) and answers a cacheable default. The swap that binds the
/// name drops the default; until then it stays cached.
#[test]
fn a_cached_fallback_over_an_unresolved_name_is_dropped_by_the_swap_that_binds_it() {
    let x = door("x-bound", Arc::new(AtomicU32::new(0)));
    let runs = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&runs);
    let mut registry = Registry::new();
    registry.register(x.clone()).unwrap();
    let dynamic = Arc::new(DynamicSpace::new("test", iri(DECL), registry));
    let composite = AsyncFnEndpoint::new("composite", move |inv| {
        counted.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let text =
                |b: &[u8]| Representation::new(ReprType::new("text/plain"), b.to_vec()).cacheable();
            match inv.source(&iri("urn:test:x")).await {
                Ok(r) => Ok(text(&r.bytes)),
                Err(Error::Unresolved(_)) => Ok(text(b"default")),
                Err(e) => Err(e),
            }
        })
    });
    let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![
        Arc::new(declaration_space(None).bind(Exact::new("urn:test:y"), composite)),
        dynamic.clone(),
    ]));
    let unused = door("unused", Arc::new(AtomicU32::new(0)));
    let w = World {
        kernel: Arc::new(Kernel::new(root)),
        dynamic,
        a: unused.clone(),
        b: unused,
        runs_a: Arc::new(AtomicU32::new(0)),
    };
    w.edit(&declare(&[])).unwrap();
    for _ in 0..3 {
        assert_eq!(w.get("urn:test:y").unwrap(), b"default");
    }
    assert!(w.cached("urn:test:y"), "a caught miss stays cacheable");
    assert_eq!(runs.load(Ordering::SeqCst), 1, "served from the cache");

    w.edit(&declare(&[("urn:test:x", &x)])).unwrap();
    assert_eq!(w.get("urn:test:x").unwrap(), b"x-bound");
    assert_eq!(
        w.get("urn:test:y").unwrap(),
        b"x-bound",
        "the composite's cached default survived the swap that bound the name"
    );
}

fn limit_swap_test(mode: u8) {
    let x = door("x-bound", Arc::new(AtomicU32::new(0)));
    let runs = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&runs);
    let mut registry = Registry::new();
    registry.register(x.clone()).unwrap();
    let dynamic = Arc::new(DynamicSpace::new("test", iri(DECL), registry));
    let composite = AsyncFnEndpoint::new("composite", move |inv| {
        counted.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let bytes = match inv.source(&iri("urn:test:x")).await {
                Ok(r) => r.bytes,
                Err(Error::Unresolved(_)) => b"default".to_vec(),
                Err(e) => return Err(e),
            };
            Ok(Representation::new(ReprType::new("text/plain"), bytes).cacheable())
        })
    });
    let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![
        Arc::new(declaration_space(None).bind(Exact::new("urn:test:y"), composite)),
        dynamic.clone(),
        Arc::new(EndpointSpace::new().bind_arc(Exact::new("urn:test:x"), x.clone())),
    ]));
    let unused = door("unused", Arc::new(AtomicU32::new(0)));
    let w = World {
        kernel: Arc::new(Kernel::new(root)),
        dynamic,
        a: unused.clone(),
        b: unused,
        runs_a: Arc::new(AtomicU32::new(0)),
    };
    w.edit(&Limit::new("urn:test:x").topology().to_turtle())
        .unwrap();
    assert_eq!(w.get("urn:test:y").unwrap(), b"default");
    assert_eq!(w.get("urn:test:y").unwrap(), b"default");
    assert!(w.cached("urn:test:y"));
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    let next = match mode {
        0 => declare(&[("urn:test:x", &x)]),
        1 => declare(&[]),
        _ => Limit::new("urn:test:other").topology().to_turtle(),
    };
    w.edit(&next).unwrap();
    assert_eq!(w.get("urn:test:y").unwrap(), b"x-bound");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[test]
fn a_cached_fallback_over_a_limit_is_dropped_when_a_door_is_bound() {
    limit_swap_test(0);
}

#[test]
fn a_cached_fallback_over_a_limit_is_dropped_when_the_limit_is_removed() {
    limit_swap_test(1);
}

#[test]
fn a_cached_fallback_over_a_limit_is_dropped_when_its_family_changes() {
    limit_swap_test(2);
}

#[test]
fn an_expiring_failure_over_a_limit_is_dropped_by_the_swap() {
    use ikigai_core::{FixedClock, Time};
    let x = door("x-bound", Arc::new(AtomicU32::new(0)));
    let runs = Arc::new(AtomicU32::new(0));
    let counted = runs.clone();
    let composite = AsyncFnEndpoint::new("failing-composite", move |inv| {
        counted.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            match inv.source(&iri("urn:test:x")).await {
                Ok(answer) => Ok(answer),
                Err(Error::Unresolved(_)) => {
                    inv.failure_expires_at(Time::from_millis(60_000));
                    Err(Error::Unavailable("missing dependency".into()))
                }
                Err(e) => Err(e),
            }
        })
    });
    let mut registry = Registry::new();
    registry.register(x.clone()).unwrap();
    let dynamic = Arc::new(DynamicSpace::new("test", iri(DECL), registry));
    let root = Arc::new(Fallback::new(vec![
        Arc::new(declaration_space(None).bind(Exact::new("urn:test:y"), composite)),
        dynamic.clone(),
    ]));
    let unused = door("unused", Arc::new(AtomicU32::new(0)));
    let w = World {
        kernel: Arc::new(Kernel::new(root).with_clock(Arc::new(FixedClock::at(1_000)))),
        dynamic,
        a: unused.clone(),
        b: unused,
        runs_a: Arc::new(AtomicU32::new(0)),
    };
    w.edit(&Limit::new("urn:test:x").topology().to_turtle())
        .unwrap();
    assert!(unresolved(w.get("urn:test:x")));
    for _ in 0..2 {
        assert!(matches!(w.get("urn:test:y"), Err(Error::Unavailable(_))));
    }
    assert_eq!(runs.load(Ordering::SeqCst), 1, "failure was cached");
    w.edit(&declare(&[("urn:test:x", &x)])).unwrap();
    assert_eq!(w.get("urn:test:x").unwrap(), b"x-bound");
    assert_eq!(w.get("urn:test:y").unwrap(), b"x-bound");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[test]
fn a_composites_two_sub_requests_straddle_a_bind() {
    let (started_tx, started_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let started_tx = Mutex::new(Some(started_tx));
    let resume_rx = Arc::new(Mutex::new(resume_rx));
    let composite = Arc::new(AsyncFnEndpoint::new("composite", move |inv| {
        let started = started_tx.lock().unwrap().take();
        if let Some(started) = started {
            let resume_rx = resume_rx.clone();
            Box::pin(async move {
                let a = inv.source(&iri("urn:test:a")).await?.bytes;
                started.send(()).unwrap();
                resume_rx.lock().unwrap().recv().unwrap();
                let b = inv.source(&iri("urn:test:b")).await?.bytes;
                Ok(Representation::new(ReprType::new("text/plain"), [a, b].concat()).cacheable())
            }) as _
        } else {
            Box::pin(async move {
                let a = inv.source(&iri("urn:test:a")).await?.bytes;
                let b = inv.source(&iri("urn:test:b")).await?.bytes;
                Ok(Representation::new(ReprType::new("text/plain"), [a, b].concat()).cacheable())
            }) as _
        }
    }));
    let registered = composite.clone();
    let w = world(None, move |r| r.register(registered).unwrap());
    let declaration = |endpoint: &Arc<FnEndpoint>| {
        EndpointSpace::new()
            .bind_arc(Exact::new("urn:test:a"), endpoint.clone())
            .bind_arc(Exact::new("urn:test:b"), endpoint.clone())
            .bind_arc(Exact::new("urn:test:e"), composite.clone())
            .topology()
            .to_turtle()
    };
    w.edit(&declaration(&w.a)).unwrap();
    let kernel = w.kernel.clone();
    let running = std::thread::spawn(move || {
        block_on(kernel.issue(source("urn:test:e"), &Capability::root()))
            .unwrap()
            .bytes
    });
    started_rx.recv().unwrap();
    w.edit(&declaration(&w.b)).unwrap();
    resume_tx.send(()).unwrap();
    assert_eq!(running.join().unwrap(), b"ab");
    assert!(!w.cached("urn:test:e"));
    assert_eq!(w.get("urn:test:e").unwrap(), b"bb");
}

#[test]
fn swappable_a_swap_that_keeps_a_level_name_but_changes_its_door_drops_the_inner_answer() {
    let mount = Arc::new(Swappable::new("frame"));
    let kernel = Kernel::new(mount.clone());
    let composite = helper_composite(Arc::new(AtomicU32::new(0)));
    let level = |helper: Arc<FnEndpoint>| -> Arc<dyn Space> {
        let module = EndpointSpace::new()
            .bind_arc(Exact::new("urn:mod:public"), composite.clone())
            .bind_arc(Exact::new("urn:internal:helper"), helper);
        Arc::new(Mount::new(
            "urn:mod:",
            Arc::new(Level::new(
                iri("urn:test:level:mod"),
                mount.frame(Arc::new(module)),
            )),
        ))
    };
    let cap = Capability::root();
    let get = || {
        block_on(kernel.issue(source("urn:mod:public"), &cap))
            .unwrap()
            .bytes
    };
    mount.swap(
        &kernel,
        level(door("helper-v1", Arc::new(AtomicU32::new(0)))),
    );
    assert_eq!(get(), b"helper-v1");
    mount.swap(
        &kernel,
        level(door("helper-v2", Arc::new(AtomicU32::new(0)))),
    );
    assert_eq!(get(), b"helper-v2");
}

#[test]
fn observer_sees_successful_dynamic_binds_but_not_refusals() {
    let w = world(None, |_| {});
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = events.clone();
    w.kernel
        .set_swap_observer(Arc::new(move |event| captured.lock().unwrap().push(event)));
    w.edit(&declare(&[("urn:test:a", &w.a)])).unwrap();
    assert!(w.edit("not turtle").is_err());
    let refused = block_on(
        w.dynamic
            .install_topology(&w.kernel, &Swappable::new("refused").topology()),
    )
    .unwrap_err();
    assert_eq!(refused.node(), Some("urn:iki:space:swappable:refused"));
    w.edit(&declare(&[])).unwrap();
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].status.space, w.dynamic.status().space);
    assert_eq!(events[0].status.swaps, 1);
    assert_eq!(events[1].status.swaps, 2);
    assert_eq!(events[1].declaration_digest, w.dynamic.status().in_force);
    assert!(events[0].declaration_digest.is_some());
}

/// The kernel's clock stamps a swap (`SwapStatus::swapped_at`) but never the dynamic
/// space's own install instant: without `DynamicSpace::with_clock` the status has no
/// `installed_at` and its door prints no "installed at" line, as before `Swappable`.
#[test]
fn a_dynamic_space_without_a_clock_shows_no_install_instant_on_a_clocked_kernel() {
    use ikigai_core::FixedClock;
    let runs_a = Arc::new(AtomicU32::new(0));
    let a = door("a", Arc::clone(&runs_a));
    let mut registry = Registry::new();
    registry.register(a.clone()).unwrap();
    let dynamic = Arc::new(DynamicSpace::new("test", iri(DECL), registry));
    let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![
        Arc::new(declaration_space(None)),
        dynamic.clone(),
    ]));
    let w = World {
        kernel: Arc::new(
            Kernel::with_meta_renderer(root, Arc::new(IdRenderer))
                .with_clock(Arc::new(FixedClock::at(1_000))),
        ),
        dynamic,
        b: a.clone(),
        a,
        runs_a,
    };
    w.edit(&declare(&[("urn:test:a", &w.a)])).unwrap();
    assert_eq!(w.dynamic.status().installs, 1);
    assert_eq!(w.dynamic.status().installed_at, None);
    let text = w.status_text();
    assert!(text.contains("installs: 1"), "{text}");
    assert!(!text.contains("installed at"), "{text}");
}
