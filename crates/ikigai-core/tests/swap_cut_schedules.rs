//! Schedules: a change that does not cut; a plain hit between the swap and its cut;
//! a whole computation between the swap and its cut.
use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType,
    Representation, Request, Resolution, Scope, Space, Threaded, Verb,
};
use std::sync::{Arc, Mutex};

const THREAD: &str = "urn:test:space";
fn request(name: &str) -> Request {
    Request::new(Verb::Source, Iri::parse(name).unwrap())
}
#[derive(Default)]
struct Swap(Mutex<EndpointSpace>);
impl Space for Swap {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        self.0.lock().unwrap().resolve(request, scope)
    }
}
fn arrangement(a: &'static str, b: &'static str) -> EndpointSpace {
    let atom = |name: &'static str| {
        FnEndpoint::new(name, move |_| {
            Ok(
                Representation::new(ReprType::new("text/plain"), name.as_bytes().to_vec())
                    .cacheable(),
            )
        })
    };
    let e = AsyncFnEndpoint::new("e", |inv| {
        Box::pin(async move {
            let a = inv.source(&Iri::parse("urn:test:a").unwrap()).await?.bytes;
            let b = inv.source(&Iri::parse("urn:test:b").unwrap()).await?.bytes;
            Ok(Representation::new(
                ReprType::new("text/plain"),
                format!(
                    "e[{}, {}]",
                    String::from_utf8(a).unwrap(),
                    String::from_utf8(b).unwrap()
                )
                .into_bytes(),
            )
            .cacheable())
        })
    });
    EndpointSpace::new()
        .bind(Exact::new("urn:test:a"), atom(a))
        .bind(Exact::new("urn:test:b"), atom(b))
        .bind(Exact::new("urn:test:e"), e)
}
fn setup() -> (Kernel, Arc<Swap>) {
    let swap = Arc::new(Swap(Mutex::new(arrangement("a0", "b0"))));
    (
        Kernel::new(Arc::new(Threaded::new(swap.clone(), THREAD))),
        swap,
    )
}
fn read(k: &Kernel, name: &str) -> Vec<u8> {
    block_on(k.issue(request(name), &Capability::root()))
        .unwrap()
        .bytes
}
fn cached(k: &Kernel, name: &str) -> bool {
    k.is_cached(&request(name), &Capability::root())
}
fn swap(s: &Swap) {
    *s.0.lock().unwrap() = arrangement("a1", "b1");
}

#[test]
fn a_change_that_does_not_cut() {
    let (k, s) = setup();
    assert_eq!(read(&k, "urn:test:e"), b"e[a0, b0]");
    swap(&s);
    k.bindings_changed();
    // Kernel::cut documents the host's responsibility to cut external state changes.
    assert_eq!(read(&k, "urn:test:e"), b"e[a0, b0]");
}
#[test]
fn a_plain_hit_between_the_swap_and_its_cut() {
    let (k, s) = setup();
    assert_eq!(read(&k, "urn:test:a"), b"a0");
    swap(&s);
    // validate-and-retry.md section 6 counts this hit before the change.
    assert_eq!(read(&k, "urn:test:a"), b"a0");
    k.cut(THREAD);
    k.bindings_changed();
    assert_eq!(read(&k, "urn:test:a"), b"a1");
}
#[test]
fn a_whole_computation_between_the_swap_and_its_cut() {
    let (k, s) = setup();
    assert_eq!(read(&k, "urn:test:a"), b"a0");
    swap(&s);
    // Section 6's P2 is not met today: this half-change passes the store check.
    assert_eq!(read(&k, "urn:test:e"), b"e[a0, b1]");
    assert!(cached(&k, "urn:test:e"));
    k.cut(THREAD);
    k.bindings_changed();
    assert!(!cached(&k, "urn:test:e"));
    assert_eq!(read(&k, "urn:test:e"), b"e[a1, b1]");
}

#[test]
fn two_concurrent_misses_on_the_same_key_both_compute_and_both_store() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };
    let runs = Arc::new(AtomicUsize::new(0));
    let count = runs.clone();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (first_tx, first_rx) = mpsc::channel();
    let (second_tx, second_rx) = mpsc::channel();
    let first_rx = Mutex::new(first_rx);
    let second_rx = Mutex::new(second_rx);
    let endpoint = FnEndpoint::new("concurrent", move |_| {
        let n = count.fetch_add(1, Ordering::SeqCst);
        entered_tx.send(n).unwrap();
        if n == 0 {
            first_rx.lock().unwrap().recv().unwrap();
        } else {
            second_rx.lock().unwrap().recv().unwrap();
        }
        Ok(
            Representation::new(ReprType::new("text/plain"), n.to_string().into_bytes())
                .cacheable(),
        )
    });
    let k = Arc::new(Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:test:key"), endpoint),
    )));
    let k1 = k.clone();
    let first = std::thread::spawn(move || read(&k1, "urn:test:key"));
    assert_eq!(entered_rx.recv().unwrap(), 0);
    let k2 = k.clone();
    let second = std::thread::spawn(move || read(&k2, "urn:test:key"));
    assert_eq!(entered_rx.recv().unwrap(), 1);
    first_tx.send(()).unwrap();
    assert_eq!(first.join().unwrap(), b"0");
    assert!(cached(&k, "urn:test:key"));
    assert_eq!(read(&k, "urn:test:key"), b"0");
    second_tx.send(()).unwrap();
    assert_eq!(second.join().unwrap(), b"1");
    assert!(cached(&k, "urn:test:key"));
    assert_eq!(read(&k, "urn:test:key"), b"1");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}
