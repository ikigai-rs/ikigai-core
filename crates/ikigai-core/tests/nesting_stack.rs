//! How deep a chain of nested sub-requests fits on a 2 MiB thread, the size of a tokio worker's
//! (ledger #4670).
//!
//! A stack overflow ABORTS the whole process, on any thread, and nothing can catch it. A door
//! serves each request on a 2 MiB worker, so the nesting budget a kernel starts with,
//! `DEFAULT_MAX_DEPTH` (64), is only safe while that many nested resolutions fit on that stack.
//!
//! Measured on macOS aarch64 with rustc 1.100.1, with the probe below (one endpoint per level,
//! each issuing one sub-request, or two: a leaf and then the next level), bisecting the deepest
//! nesting that fits:
//!
//! | ikigai-core | debug | release |
//! |---|---|---|
//! | 0.4.3 | 68 | 419 |
//! | 0.5.7 | 62 | 372 |
//! | 0.5.8 | 62 | 372 |
//! | 0.5.10 (main, before ledger #4672) | 58 | 355 |
//! | 0.5.10, with ledger #4672 | 79 | 406 |
//!
//! Both shapes gave the same numbers. The 0.5.7 to 0.5.8 rows are the earlier measurements,
//! kept as history; the last two were measured on the rebased tree, on the same machine. Ledger
//! #4672 moved the cold and synchronous parts of `Kernel::issue_answer` out of its async body
//! (its debug frame went from 17,824 bytes on 0.5.10 to 9,328), so a level now costs
//! about 26 KiB in debug and a debug build fits `DEFAULT_MAX_DEPTH` on 2 MiB with a quarter to
//! spare, with endpoints that do nothing; with endpoints of their own weight, it overflows
//! sooner. In release a level costs about 5.0 KiB, so the default budget fits with six times
//! margin. `Kernel::with_max_depth` documents the stack a host must give its workers.
//!
//! These tests pin floors under those numbers, so the next growth of the resolution path's
//! frame fails here first: in release, `RELEASE_FLOOR` levels must fit (the measured 406, less
//! margin for compilers and platforms); in debug, `DEBUG_FLOOR`.
//!
//! Every probe runs in a CHILD PROCESS (this test binary re-executed with one probe named in
//! its environment) on a 2 MiB thread, so an abort kills the child and reads here as a failure
//! with the signal named. The pattern is `ikigai-jsonld`'s `tests/json_depth.rs`.

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, Capability, EndpointSpace, Exact, Iri, Kernel, ReprType, Representation,
    Request, Verb,
};
use std::process::Command;
use std::sync::Arc;

const PROBE: &str = "IKIGAI_CORE_NESTING_STACK_PROBE";
/// The stack a tokio worker gets, and a door serves each request on.
const STACK: usize = 2 << 20;
/// The nesting a release build must fit on `STACK`: four times `DEFAULT_MAX_DEPTH`. Measured
/// 406 on macOS aarch64 (0.5.10, ledger #4672).
#[cfg(not(debug_assertions))]
const RELEASE_FLOOR: usize = 4 * ikigai_core::DEFAULT_MAX_DEPTH as usize;
/// The nesting a debug build must fit on `STACK`: the default budget, `DEFAULT_MAX_DEPTH`.
/// Measured 79 on macOS aarch64 (0.5.10, ledger #4672).
#[cfg(debug_assertions)]
const DEBUG_FLOOR: usize = ikigai_core::DEFAULT_MAX_DEPTH as usize;

fn level(k: usize) -> Iri {
    Iri::parse(format!("urn:nest:{k}")).unwrap()
}

fn text(bytes: &[u8]) -> Representation {
    Representation::new(ReprType::new("text/plain"), bytes.to_vec())
}

/// `depth` nested invocations below the host's request: `urn:nest:depth` sources
/// `urn:nest:depth-1`, and so on to `urn:nest:0`, which answers. With `two`, each level first
/// sources a leaf, then the next level.
fn nest(depth: usize, two: bool) -> ikigai_core::Result<Representation> {
    let mut space = EndpointSpace::new().bind(
        Exact::new("urn:nest:leaf"),
        AsyncFnEndpoint::new("leaf", |_inv| Box::pin(async { Ok(text(b"l")) })),
    );
    for k in 0..=depth {
        space = space.bind(
            Exact::new(format!("urn:nest:{k}")),
            AsyncFnEndpoint::new("level", move |inv| {
                Box::pin(async move {
                    if k == 0 {
                        return Ok(text(b"0"));
                    }
                    if two {
                        let leaf = Iri::parse("urn:nest:leaf").unwrap();
                        let mut bytes = inv.source(&leaf).await?.bytes.to_vec();
                        bytes.extend(inv.source(&level(k - 1)).await?.bytes.iter());
                        Ok(text(&bytes))
                    } else {
                        inv.source(&level(k - 1)).await
                    }
                })
            }),
        );
    }
    // The budget is lifted so the stack, not the counter, is what is measured.
    let kernel = Kernel::new(Arc::new(space)).with_max_depth(100_000);
    block_on(kernel.issue(
        Request::new(Verb::Source, level(depth)),
        &Capability::root(),
    ))
}

/// The child's half: inert unless a parent named a probe. Runs it on a 2 MiB thread, prints
/// the outcome, and exits before the harness can.
#[test]
fn probe_child() {
    let Ok(spec) = std::env::var(PROBE) else {
        return;
    };
    let (depth, shape) = spec.split_once(':').unwrap();
    let depth: usize = depth.parse().unwrap();
    let two = shape == "two";
    let outcome = std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || match nest(depth, two) {
            Ok(rep) => format!("ok {}", rep.bytes.len()),
            Err(e) => format!("err {}", e.to_string().replace('\n', " ")),
        })
        .unwrap()
        .join()
        .unwrap();
    println!("\nOUTCOME {outcome}");
    std::process::exit(0);
}

/// The parent's half: run one probe in a child, and panic naming how it died if it did.
fn fits(depth: usize, shape: &str) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "probe_child", "--nocapture", "--test-threads=1"])
        .env(PROBE, format!("{depth}:{shape}"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "{depth} nested sub-requests ({shape} a level) did not fit a 2 MiB thread: {} — {}",
        out.status,
        stderr
            .lines()
            .find(|l| l.contains("overflow"))
            .unwrap_or(&stderr)
    );
    let at = stdout
        .find("\nOUTCOME ")
        .unwrap_or_else(|| panic!("the {depth}-deep probe reported nothing: {stdout}"));
    let outcome = stdout[at + "\nOUTCOME ".len()..]
        .lines()
        .next()
        .unwrap_or("");
    assert!(
        outcome.starts_with("ok "),
        "{depth} nested ({shape}): {outcome}"
    );
}

#[cfg(not(debug_assertions))]
#[test]
fn a_release_build_fits_four_default_budgets_on_a_2_mib_thread() {
    for shape in ["one", "two"] {
        fits(RELEASE_FLOOR, shape);
    }
}

#[cfg(debug_assertions)]
#[test]
fn a_debug_build_fits_the_default_budget_on_a_2_mib_thread() {
    for shape in ["one", "two"] {
        fits(DEBUG_FLOOR, shape);
    }
}
