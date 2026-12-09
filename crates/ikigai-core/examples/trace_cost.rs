//! Run with `cargo run -p ikigai-core --release --example trace_cost`.
use std::{hint::black_box, sync::Arc, time::Instant};

use futures::executor::block_on;
use ikigai_core::{
    Capability, EndpointSpace, Exact, FnEndpoint, Iri, Kernel, ReprType, Representation, Request,
    TraceEvent, Tracer, Verb,
};

struct Discard<const DEPENDENCIES: bool>;

impl<const DEPENDENCIES: bool> Tracer for Discard<DEPENDENCIES> {
    fn wants_dependencies(&self) -> bool {
        DEPENDENCIES
    }

    fn record(&self, event: TraceEvent) {
        black_box(event);
    }
}

fn main() {
    let cap = Capability::root();
    for cacheable in [false, true] {
        let kernel = Kernel::new(Arc::new(EndpointSpace::new().bind(
            Exact::new("urn:bench:answer"),
            FnEndpoint::new("answer", move |_| {
                let answer = Representation::new(ReprType::new("text/plain"), b"ok".to_vec())
                    .depends_on("urn:bench:dependency-a")
                    .depends_on("urn:bench:dependency-b");
                Ok(if cacheable {
                    answer.cacheable()
                } else {
                    answer
                })
            }),
        )));
        let request = Request::new(Verb::Source, Iri::parse("urn:bench:answer").unwrap());
        let cases: [(_, Option<Arc<dyn Tracer>>); 3] = [
            ("none", None),
            ("no dependencies", Some(Arc::new(Discard::<false>))),
            ("dependencies", Some(Arc::new(Discard::<true>))),
        ];
        let mut samples = [[0.0; 9]; 3];
        let iterations = 100_000;
        for round in 0..10 {
            // Rotate the order and discard the first round as warmup.
            for offset in 0..3 {
                let i = (round + offset) % 3;
                if let Some(tracer) = &cases[i].1 {
                    kernel.set_tracer(Arc::clone(tracer));
                } else {
                    kernel.clear_tracer();
                }
                let start = Instant::now();
                for _ in 0..iterations {
                    black_box(block_on(kernel.issue(black_box(request.clone()), &cap)).unwrap());
                }
                if round > 0 {
                    samples[i][round - 1] =
                        start.elapsed().as_nanos() as f64 / f64::from(iterations);
                }
            }
        }
        for ((label, _), mut values) in cases.into_iter().zip(samples) {
            values.sort_by(f64::total_cmp);
            println!(
                "{} / {label}: {:.1} ns/op ({:.1}–{:.1})",
                if cacheable { "hit" } else { "computed" },
                values[4],
                values[0],
                values[8],
            );
        }
    }
}
