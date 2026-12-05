//! A retry storm for validate-and-retry (ledger #4696, `docs/design/validate-and-retry.md`
//! §7): a hot thread cut continuously while a composite reads it, and what a bounded retry
//! at the top would cost and buy. By default this program retries from the host, as it did
//! before the kernel could, through public API only, exactly where the design puts it: issue the top
//! request, and when its own store says `cut-in-flight`, issue it again, up to `bound`
//! more times. An answer still declined when the bound runs out is the one the design
//! returns marked.
//!
//! ```text
//! cargo run --release -p ikigai-core --example retry_storm
//! ```
//!
//! The composite `urn:storm:page` reads 100 items, then works for `work` (a spin, standing in
//! for the composite's own computation). Item 0 hangs from `urn:storm:hot`; another OS thread
//! cuts that thread every `gap`, or as fast as it can (`continuous`). One reader issues the
//! page in a loop for 300 ms per row. Per row: the cuts landed, the requests completed, the
//! share answered from the cache (a page stored in a gap between cuts and read before the next
//! one), the attempts per request, the share returned marked (the bound ran out), and the
//! latency of a request, retries included. A row starts at the cutter's first cut.
//!
//! With `IKIGAI_CUT_RETRIES=1` set, the kernel retries instead (`Kernel::with_cut_retries(bound)`,
//! ledger #4724) and the host issues each request once.
//!
//! Release builds only; single runs, so read the numbers within a few percent of noise.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::executor::block_on;
use ikigai_core::{
    AsyncFnEndpoint, Capability, EndpointSpace, Exact, Iri, Kernel, ReprType, Representation,
    Request, TraceEvent, Tracer, UriTemplate, Verb, UNCACHED_NOTE,
};

const PAGE: &str = "urn:storm:page";
const HOT: &str = "urn:storm:hot";
const ITEMS: u64 = 100;
const WINDOW: Duration = Duration::from_millis(300);

fn iri(text: &str) -> Iri {
    Iri::parse(text).expect("an IRI")
}

fn spin(for_: Duration) {
    let until = Instant::now() + for_;
    while Instant::now() < until {
        std::hint::spin_loop();
    }
}

fn kernel(work: Duration, retries: Option<u32>) -> Kernel {
    let item = AsyncFnEndpoint::new("item", |inv| {
        let i: u64 = inv
            .bindings
            .get("i")
            .and_then(|i| i.parse().ok())
            .expect("i");
        Box::pin(async move {
            let answer =
                Representation::new(ReprType::new("text/plain"), b"x".to_vec()).cacheable();
            Ok(if i == 0 {
                answer.depends_on(HOT)
            } else {
                answer
            })
        })
    });
    let page = AsyncFnEndpoint::new("page", move |inv| {
        Box::pin(async move {
            for i in 0..ITEMS {
                inv.source(&iri(&format!("urn:storm:item:{i}"))).await?;
            }
            spin(work);
            Ok(Representation::new(ReprType::new("text/plain"), b"page".to_vec()).cacheable())
        })
    });
    let space = EndpointSpace::new()
        .bind(
            UriTemplate::parse("urn:storm:item:{i}").expect("a template"),
            item,
        )
        .bind(Exact::new(PAGE), page);
    let kernel = Kernel::new(Arc::new(space));
    match retries {
        Some(n) => kernel.with_cut_retries(n),
        None => kernel,
    }
}

/// Whether the KERNEL retries (ledger #4724): with `IKIGAI_CUT_RETRIES=1` set, each row's
/// kernel is built with `with_cut_retries(bound)` and the host issues once; unset, the host
/// retries, as the design spike measured.
fn in_kernel() -> bool {
    std::env::var_os("IKIGAI_CUT_RETRIES").is_some()
}

/// What the top request's own event says: whether it was served from the cache, and
/// whether its store declined for a cut in flight.
#[derive(Default)]
struct TopNote(Mutex<(bool, bool, u32)>);

impl Tracer for TopNote {
    fn record(&self, event: TraceEvent) {
        if event.target == PAGE {
            let crossed = event
                .notes
                .iter()
                .any(|(key, value)| key == UNCACHED_NOTE && value.contains("cut-in-flight"));
            let mut note = self.0.lock().expect("note lock");
            *note = (event.cache_hit, crossed, note.2 + 1);
        }
    }
}

/// The page, retried by the kernel itself (`with_cut_retries`): one issue, its own attempts
/// counted from the page's events, the mark read off the answer.
fn kernel_validated(kernel: &Kernel) -> (u32, bool, bool) {
    let note = Arc::new(TopNote::default());
    let request = Request::new(Verb::Source, iri(PAGE));
    let answer = block_on(kernel.issue_traced(request, &Capability::root(), note.clone()))
        .expect("the page resolves");
    let (hit, _, attempts) = *note.0.lock().expect("note lock");
    (attempts, answer.crossed_cut(), hit && !answer.crossed_cut())
}

/// The page, retried at the top while its store says `cut-in-flight`, at most `bound` more
/// times: the attempts it took, whether it is returned marked, and whether the attempt
/// that answered was served from the cache.
fn validated(kernel: &Kernel, bound: u32) -> (u32, bool, bool) {
    let mut attempts = 0;
    loop {
        attempts += 1;
        let note = Arc::new(TopNote::default());
        let request = Request::new(Verb::Source, iri(PAGE));
        block_on(kernel.issue_traced(request, &Capability::root(), note.clone()))
            .expect("the page resolves");
        let (hit, crossed, _) = *note.0.lock().expect("note lock");
        if !crossed {
            return (attempts, false, hit);
        }
        if attempts > bound {
            return (attempts, true, false);
        }
    }
}

fn show(d: Duration) -> String {
    let nanos = d.as_nanos();
    if nanos >= 1_000_000 {
        format!("{:.2} ms", nanos as f64 / 1e6)
    } else {
        format!("{:.1} µs", nanos as f64 / 1e3)
    }
}

fn quantile(sorted: &[Duration], q: f64) -> String {
    let at = ((sorted.len() as f64 - 1.0) * q).round() as usize;
    sorted.get(at).map_or_else(|| "–".into(), |d| show(*d))
}

/// One row: `gap` between cuts (`None`: no cutter; `Some(ZERO)`: continuous).
fn row(work: Duration, gap: Option<Duration>, bound: u32) {
    let kernel = Arc::new(kernel(work, in_kernel().then_some(bound)));
    let issue = |kernel: &Kernel| {
        if in_kernel() {
            kernel_validated(kernel)
        } else {
            validated(kernel, bound)
        }
    };
    issue(&kernel);
    let stop = Arc::new(AtomicBool::new(false));
    let cutting = Arc::new(AtomicBool::new(false));
    let cutter = gap.map(|gap| {
        let (kernel, stop, cutting) =
            (Arc::clone(&kernel), Arc::clone(&stop), Arc::clone(&cutting));
        std::thread::spawn(move || {
            let mut cuts = 0u64;
            while !stop.load(Ordering::Relaxed) {
                kernel.cut(HOT);
                cuts += 1;
                cutting.store(true, Ordering::Release);
                if !gap.is_zero() {
                    spin(gap);
                }
            }
            cuts
        })
    });
    // The row starts at the storm's first cut, not before: the page stored above would
    // otherwise be served until the cutter's thread got going.
    while gap.is_some() && !cutting.load(Ordering::Acquire) {
        std::hint::spin_loop();
    }
    let mut latencies = Vec::new();
    let (mut attempts, mut marked, mut hits) = (0u64, 0u64, 0u64);
    let started = Instant::now();
    while started.elapsed() < WINDOW {
        let t = Instant::now();
        let (took, mark, hit) = issue(&kernel);
        latencies.push(t.elapsed());
        attempts += u64::from(took);
        marked += u64::from(mark);
        hits += u64::from(hit);
    }
    stop.store(true, Ordering::Relaxed);
    let cuts = cutter.map_or(0, |c| c.join().expect("the cutter"));
    latencies.sort();
    let requests = latencies.len() as u64;
    println!(
        "| {} | {} | {bound} | {} | {requests} | {:.1} % | {:.2} | {:.1} % | {} | {} |",
        show(work),
        match gap {
            None => "none".to_string(),
            Some(gap) if gap.is_zero() => "continuous".to_string(),
            Some(gap) => show(gap),
        },
        cuts,
        100.0 * hits as f64 / requests as f64,
        attempts as f64 / requests as f64,
        100.0 * marked as f64 / requests as f64,
        quantile(&latencies, 0.5),
        quantile(&latencies, 0.99),
    );
}

fn main() {
    println!("### retry storm (a page of 100 items, item 0 on a hot thread, 300 ms a row)\n");
    if in_kernel() {
        println!("retried by the kernel: with_cut_retries(bound) (IKIGAI_CUT_RETRIES)\n");
    }
    println!(
        "| page work | cut every | bound | cuts | requests | served from cache | attempts / request | marked | p50 | p99 |"
    );
    println!(
        "|----------:|----------:|------:|-----:|---------:|------------------:|-------------------:|-------:|----:|----:|"
    );
    for work in [Duration::ZERO, Duration::from_micros(200)] {
        for gap in [
            None,
            Some(Duration::from_millis(1)),
            Some(Duration::from_micros(500)),
            Some(Duration::from_micros(300)),
            Some(Duration::from_micros(100)),
            Some(Duration::from_micros(10)),
            Some(Duration::ZERO),
        ] {
            for bound in [0, 1, 2, 3, 8] {
                row(work, gap, bound);
            }
        }
    }
}
