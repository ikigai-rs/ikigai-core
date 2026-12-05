//! **The concurrency cases** (ledger #4724): what each of the kernel's three safeguards is
//! for, one schedule per case. `docs/design/validate-and-retry.md` states the guarantee and
//! `docs/design/cone-lock-hold.md` §5 the bracket these tests lean on.
//!
//! The setting, in every case: a composite `e` reads `a`, then `b`, and answers
//! `e[<a>, <b>]`. One change swaps `a0, b0` for `a1, b1`. A sequential evaluation can only
//! answer `e[a0, b0]` or `e[a1, b1]`. The kernel runs requests concurrently and takes no
//! snapshot of the arrangement or the world, so a computation that straddles the change can
//! read one input before it and one after. The three safeguards:
//!
//! 1. **A change cuts the threads it touches.**
//! 2. **The decline rule**: an answer is not stored when a thread it carries was cut, or
//!    has a change open, during its computation.
//! 3. **Validation at the top** (`Kernel::with_cut_retries`): the outermost request's answer
//!    is checked the same way and computed again, and returned marked
//!    (`Representation::crossed_cut`) when the retries run out.
//!
//! And their premise: **a change and its cut are one event to validation.** The kernel meets
//! it with open changes: the change's threads are opened before the change and closed once
//! its cut has propagated, and validation refuses an answer while a thread it carries is
//! open.
//!
//! | Case | Test | Negative control |
//! |------|------|------------------|
//! | 1. the decline rule | `case_1_…` | none: the rule has no switch (see the test) |
//! | 2. a change must cut | `case_2_…` | `case_2_negative_control_…`: a change that does not cut |
//! | 3. a marked answer can be from neither side | `case_3_with_retries_…` (first written as `cut_retries.rs`, `exhausted_retries_can_return_an_answer_from_neither_arrangement`) | `case_3_negative_control_…`: the same schedule with retries off |
//! | 4. a space swap (`bind`) | `src/dynamic.rs`, `case_4_a_computation_between_a_binds_swap_and_its_cut_is_refused_under_the_marker` | the same file, `case_4_negative_control_…` |
//! | 4. a world write | `case_4_a_reader_inside_a_two_part_write_is_refused_under_the_marker` | `case_4_negative_control_…`: retries off |
//!
//! Every schedule is driven by hooks inside `e` (or inside the write), never by sleeps.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use futures::executor::block_on;
use ikigai_core::{
    ArgRef, AsyncFnEndpoint, BoxFuture, Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel,
    ReprType, Representation, Request, Resolution, Scope, Space, Threaded, Verb,
};

const THREAD: &str = "urn:test:space";

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn source(target: &str) -> Request {
    Request::new(Verb::Source, iri(target))
}

fn text(body: &str) -> Representation {
    Representation::new(ReprType::new("text/plain"), body.as_bytes().to_vec())
}

fn body(r: &Representation) -> String {
    String::from_utf8(r.bytes.clone()).unwrap()
}

/// What runs inside `e` at one point of its computation, given which run of `e` this is
/// (0 for the first).
type Hook = Arc<dyn Fn(usize) -> BoxFuture<()> + Send + Sync>;

/// The points inside `e` a schedule can use: after it read `a`, and after it read `b`.
#[derive(Default)]
struct Hooks {
    runs: AtomicUsize,
    after_a: OnceLock<Hook>,
    after_b: OnceLock<Hook>,
}

fn e_endpoint(hooks: Arc<Hooks>) -> AsyncFnEndpoint {
    AsyncFnEndpoint::new("e", move |inv| {
        let hooks = Arc::clone(&hooks);
        Box::pin(async move {
            let run = hooks.runs.fetch_add(1, Ordering::SeqCst);
            let a = inv.source(&iri("urn:test:a")).await?;
            if let Some(hook) = hooks.after_a.get() {
                hook(run).await;
            }
            let b = inv.source(&iri("urn:test:b")).await?;
            if let Some(hook) = hooks.after_b.get() {
                hook(run).await;
            }
            Ok(text(&format!("e[{}, {}]", body(&a), body(&b))).cacheable())
        })
    })
}

/// The arrangement `X`: `a` and `b` behind one host-held space, hung from one thread.
#[derive(Default)]
struct Held(Mutex<EndpointSpace>);

impl Space for Held {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        self.0.lock().unwrap().resolve(request, scope)
    }
}

fn atoms(a: &'static str, b: &'static str, hooks: &Arc<Hooks>) -> EndpointSpace {
    let atom = |name: &'static str| FnEndpoint::new(name, move |_| Ok(text(name).cacheable()));
    EndpointSpace::new()
        .bind(Exact::new("urn:test:a"), atom(a))
        .bind(Exact::new("urn:test:b"), atom(b))
        .bind(Exact::new("urn:test:e"), e_endpoint(Arc::clone(hooks)))
}

struct World {
    kernel: Arc<Kernel>,
    held: Arc<Held>,
    hooks: Arc<Hooks>,
}

/// A kernel over arrangement 0, validating at the top with `retries` when given.
fn world(retries: Option<u32>) -> World {
    let hooks = Arc::new(Hooks::default());
    let held = Arc::new(Held::default());
    *held.0.lock().unwrap() = atoms("a0", "b0", &hooks);
    let kernel = Kernel::new(Arc::new(Threaded::new(held.clone(), THREAD)));
    let kernel = Arc::new(match retries {
        Some(n) => kernel.with_cut_retries(n),
        None => kernel,
    });
    World {
        kernel,
        held,
        hooks,
    }
}

/// How a change of `X` is made.
#[derive(Clone, Copy)]
enum Change {
    /// The bracket a kernel change uses (`Kernel::changing`, as a `DynamicSpace` bind and a
    /// write do inside): open the thread, swap, and cut and close when the guard drops.
    Bracketed,
    /// Swap, and cut nothing: a host that breaks the first safeguard.
    WithoutCut,
}

/// A hook that changes `X` with `change`: to arrangement 1, or with `alternate` to 1 on even
/// runs and back to 0 on odd ones; with `only_first`, on the first run only.
fn change_hook(w: &World, change: Change, only_first: bool, alternate: bool) -> Hook {
    let (kernel, held, hooks) = (
        Arc::downgrade(&w.kernel),
        Arc::downgrade(&w.held),
        Arc::downgrade(&w.hooks),
    );
    Arc::new(move |run| {
        let (kernel, held, hooks) = (kernel.upgrade(), held.upgrade(), hooks.upgrade());
        Box::pin(async move {
            if only_first && run > 0 {
                return;
            }
            let (kernel, held, hooks) = (kernel.unwrap(), held.unwrap(), hooks.unwrap());
            let (a, b) = if alternate && run % 2 == 1 {
                ("a0", "b0")
            } else {
                ("a1", "b1")
            };
            match change {
                Change::Bracketed => {
                    let _changing = kernel.changing(THREAD);
                    *held.0.lock().unwrap() = atoms(a, b, &hooks);
                }
                Change::WithoutCut => *held.0.lock().unwrap() = atoms(a, b, &hooks),
            }
        })
    })
}

fn read(w: &World) -> Representation {
    block_on(w.kernel.issue(source("urn:test:e"), &Capability::root())).unwrap()
}

fn stored(w: &World) -> bool {
    w.kernel
        .is_cached(&source("urn:test:e"), &Capability::root())
}

// ---- Case 1: the decline rule ----

#[test]
fn case_1_an_answer_computed_wholly_before_a_change_is_not_stored_after_it() {
    // `e` reads `a0` and `b0`; then the change lands, cut and all, before `e` returns.
    // `e[a0, b0]` is a sequential answer (before the change), so it may be handed back;
    // what the decline rule forbids is STORING it, where it would outlive the cut that was
    // meant to remove it and be served after the change forever.
    //
    // No negative control: the rule has no switch. Without it, `stored(&w)` below would be
    // true, and the read after it would answer `e[a0, b0]` with `a1, b1` in force.
    let w = world(None);
    w.hooks
        .after_b
        .set(change_hook(&w, Change::Bracketed, true, false))
        .ok()
        .unwrap();
    let e = read(&w);
    assert_eq!(body(&e), "e[a0, b0]");
    assert!(
        !stored(&w),
        "declined: its thread was cut during its computation"
    );
    let after = read(&w);
    assert_eq!(body(&after), "e[a1, b1]");
    assert!(stored(&w));

    // Validating at the top, the stale answer is not even handed back: it is recomputed.
    let w = world(Some(2));
    w.hooks
        .after_b
        .set(change_hook(&w, Change::Bracketed, true, false))
        .ok()
        .unwrap();
    let e = read(&w);
    assert_eq!(body(&e), "e[a1, b1]");
    assert!(!e.crossed_cut());
    assert!(stored(&w));
}

// ---- Case 2: a change must cut ----

#[test]
fn case_2_a_mixed_answer_across_a_change_that_cuts_does_not_pass() {
    // `e` reads `a0`; the change lands; `e` reads `b1`. The answer `e[a0, b1]` is from
    // neither arrangement.
    let w = world(Some(0));
    w.hooks
        .after_a
        .set(change_hook(&w, Change::Bracketed, true, false))
        .ok()
        .unwrap();
    let e = read(&w);
    assert_eq!(body(&e), "e[a0, b1]");
    assert!(e.crossed_cut(), "it does not pass validation");
    assert!(!stored(&w), "and it is not kept");
    assert_eq!(body(&read(&w)), "e[a1, b1]");

    // With retries, the caller gets the new arrangement's answer.
    let w = world(Some(2));
    w.hooks
        .after_a
        .set(change_hook(&w, Change::Bracketed, true, false))
        .ok()
        .unwrap();
    let e = read(&w);
    assert_eq!(body(&e), "e[a1, b1]");
    assert!(!e.crossed_cut());
}

#[test]
fn case_2_negative_control_a_change_that_does_not_cut_lets_the_mixed_answer_stay() {
    // The same schedule, but the host swaps without a cut. Nothing in the kernel can see the
    // change, so `e[a0, b1]` passes validation, is stored, and is served from then on.
    // (`Kernel::cut` documents a host's duty to cut; `swap_cut_schedules.rs`,
    // `a_change_that_does_not_cut`, pins the plain form.)
    let w = world(Some(2));
    w.hooks
        .after_a
        .set(change_hook(&w, Change::WithoutCut, true, false))
        .ok()
        .unwrap();
    let e = read(&w);
    assert_eq!(body(&e), "e[a0, b1]");
    assert!(!e.crossed_cut(), "it passes validation");
    assert!(stored(&w), "and stays in the cache");
    assert_eq!(body(&read(&w)), "e[a0, b1]", "served again: for good");
}

// ---- Case 3: a marked answer can be from neither side ----
//
// First written as `cut_retries.rs`, `exhausted_retries_can_return_an_answer_from_neither_arrangement`,
// which also shows the next quiet read answering `e[a1, b1]`.

#[test]
fn case_3_negative_control_with_retries_off_the_mixed_answer_is_handed_back_unmarked() {
    // The same alternating schedule, on a kernel that does not validate at the top. The store
    // still declines (the decline rule needs no opt-in), but the caller is handed `e[a0, b1]`
    // with nothing to say it equals no sequential evaluation. The mark is what tells it.
    let w = world(None);
    w.hooks
        .after_a
        .set(change_hook(&w, Change::Bracketed, false, true))
        .ok()
        .unwrap();
    let e = read(&w);
    assert_eq!(body(&e), "e[a0, b1]");
    assert!(!e.crossed_cut(), "unmarked");
    assert!(!stored(&w), "but not stored");
}

#[test]
fn case_3_with_retries_the_marked_answer_is_from_neither_arrangement() {
    // The same schedule as the negative control above, validating with one retry: attempt 1
    // reads `a0`, the change to arrangement 1, `b1`; attempt 2 reads `a1`, the change back to
    // arrangement 0, `b0`. Neither arrangement answers `e[a1, b0]`.
    let w = world(Some(1));
    w.hooks
        .after_a
        .set(change_hook(&w, Change::Bracketed, false, true))
        .ok()
        .unwrap();
    let e = read(&w);
    assert_eq!(body(&e), "e[a1, b0]");
    assert!(e.crossed_cut());
    assert_eq!(e.crossed_cut_attempts(), Some(2));
    assert!(!stored(&w));
}

// ---- Case 4: the change and its cut are one event to validation ----
//
// The space swap (`DynamicSpace::bind`) is in `src/dynamic.rs`'s tests, because its window
// between the swap and the cut has no seam outside the crate. The host's own bracket around
// a swap is `cut_retries.rs`, `pin_seven_flips_a_whole_computation_between_the_swap_and_its_cut_is_marked`.

/// One write changes both parts, `a` then `b`, and reads `e` at the top between the two:
/// after the change has started and before its cut. The reader's answer, and whether the
/// cache held it at that moment.
fn e_inside_a_two_part_write(retries: Option<u32>) -> (Representation, bool) {
    let parts = Arc::new(Mutex::new(("a0", "b0")));
    let seen: Arc<Mutex<Option<(Representation, bool)>>> = Arc::default();
    let handle: Arc<OnceLock<Arc<Kernel>>> = Arc::new(OnceLock::new());
    let write = {
        let (parts, seen, handle) = (Arc::clone(&parts), Arc::clone(&seen), Arc::clone(&handle));
        AsyncFnEndpoint::new("x", move |_| {
            let (parts, seen, handle) =
                (Arc::clone(&parts), Arc::clone(&seen), Arc::clone(&handle));
            Box::pin(async move {
                parts.lock().unwrap().0 = "a1";
                let kernel = handle.get().unwrap();
                let e = kernel
                    .issue(source("urn:test:e"), &Capability::root())
                    .await
                    .unwrap();
                let stored = kernel.is_cached(&source("urn:test:e"), &Capability::root());
                *seen.lock().unwrap() = Some((e, stored));
                parts.lock().unwrap().1 = "b1";
                Ok(text("ok"))
            })
        })
    };
    let part = |which: usize| {
        let parts = Arc::clone(&parts);
        FnEndpoint::new("part", move |_| {
            let (a, b) = *parts.lock().unwrap();
            Ok(text(if which == 0 { a } else { b })
                .cacheable()
                .depends_on("urn:test:x"))
        })
    };
    let space = EndpointSpace::new()
        .bind(Exact::new("urn:test:x"), write)
        .bind(Exact::new("urn:test:a"), part(0))
        .bind(Exact::new("urn:test:b"), part(1))
        .bind(
            Exact::new("urn:test:e"),
            e_endpoint(Arc::new(Hooks::default())),
        );
    let kernel = Kernel::new(Arc::new(space));
    let kernel = Arc::new(match retries {
        Some(n) => kernel.with_cut_retries(n),
        None => kernel,
    });
    handle.set(Arc::clone(&kernel)).ok().unwrap();
    let change = Request::new(Verb::Sink, iri("urn:test:x"))
        .with_arg("content", ArgRef::Inline(b"1".to_vec()));
    block_on(kernel.issue(change, &Capability::root())).unwrap();
    assert_eq!(kernel.open_changes(), 0);
    let quiet = block_on(kernel.issue(source("urn:test:e"), &Capability::root())).unwrap();
    assert_eq!(body(&quiet), "e[a1, b1]");
    assert!(!quiet.crossed_cut());
    let seen = seen.lock().unwrap().take();
    seen.unwrap()
}

#[test]
fn case_4_a_reader_inside_a_two_part_write_is_refused_under_the_marker() {
    // The write opened `urn:test:x` before its endpoint ran; every attempt sees it open.
    let (e, stored) = e_inside_a_two_part_write(Some(2));
    assert_eq!(body(&e), "e[a1, b0]", "half the write");
    assert!(e.crossed_cut(), "never returned unmarked");
    assert_eq!(e.crossed_cut_attempts(), Some(3));
    assert!(!stored, "never stored");
}

#[test]
fn case_4_negative_control_without_the_marker_half_a_write_passes_and_is_stored() {
    // The same schedule today (`validate_and_retry.rs`,
    // `a_reader_entirely_inside_a_write_sees_half_of_it_and_passes_the_check`): the write's
    // cut lands only after its endpoint returns, so the reader passes in between. The late
    // cut evicts it from the cache, but the caller keeps it.
    let (e, stored) = e_inside_a_two_part_write(None);
    assert_eq!(body(&e), "e[a1, b0]");
    assert!(!e.crossed_cut());
    assert!(stored, "it passed the store's check");
}
