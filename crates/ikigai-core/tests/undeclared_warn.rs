//! **A warning mode that names each argument the kernel would refuse** (ledger #5329, step 2
//! of `docs/design/undeclared-arguments.md`).
//!
//! The reproduction (the first test, which passes on main at 290431f as it does here): a
//! Sink that declares `content`, `if_digest` and `priority` is handed the typos `if_digst`
//! and `priorty`, runs the write unguarded, and nothing in the trace a host already has
//! says so. A host cannot find such a caller before a refusing kernel breaks it.
//!
//! What these pin, for `Kernel::with_undeclared_arguments(Undeclared::Warn)`:
//!
//! 1. the request runs as before, and the `undeclared` note names every undeclared argument,
//!    in name order, and nothing else: not a declared input, a registered transport
//!    name, `as` or a blank `content` (a non-blank `content` is named);
//! 2. `Ignore`, the default, adds nothing;
//! 3. an action that opted in still refuses under `Warn`;
//! 4. one rule decides the note and the refusal: for each case the note names exactly what
//!    the opted-in twin refuses, and the request is refused exactly when a note is written;
//! 5. where the rule does not apply, nothing is noted: an open set, an endpoint that
//!    declares no action, an undeclared verb, a `Meta`, an endpoint checked by its peer; an
//!    undeclared `Exists` is judged by `Source`'s inputs, as the refusal is;
//! 6. a cached answer carries the note, as it carries `defaulted`.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::executor::block_on;
use ikigai_core::{
    ActionSpec, ArgRef, ArgSpec, Capability, Description, Endpoint, EndpointSpace, Error, Exact,
    Invocation, Iri, Kernel, ReprType, Representation, Request, Result, TraceEvent, Tracer,
    TransportArguments, Undeclared, Verb, UNDECLARED_NOTE,
};

const ITEM: &str = "urn:test:item";

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

/// An endpoint that counts its invocations and keeps the argument names it was handed.
struct Recorder {
    description: Description,
    remote: bool,
    entered: AtomicU32,
    seen: Mutex<Vec<String>>,
}

impl Recorder {
    fn with(description: Description, remote: bool) -> Arc<Self> {
        Arc::new(Recorder {
            description,
            remote,
            entered: AtomicU32::new(0),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn new(description: Description) -> Arc<Self> {
        Self::with(description, false)
    }

    fn entered(&self) -> u32 {
        self.entered.load(Ordering::SeqCst)
    }
}

struct Shared(Arc<Recorder>);

#[async_trait]
impl Endpoint for Shared {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        self.0.entered.fetch_add(1, Ordering::SeqCst);
        *self.0.seen.lock().unwrap() = inv.request.args.keys().cloned().collect();
        Ok(Representation::new(ReprType::new("text/plain"), b"done".to_vec()).cacheable())
    }
    fn describe(&self) -> Description {
        self.0.description.clone()
    }
    fn checks_arguments_remotely(&self) -> bool {
        self.0.remote
    }
}

#[derive(Default)]
struct Collect(Mutex<Vec<TraceEvent>>);

impl Tracer for Collect {
    fn record(&self, event: TraceEvent) {
        self.0.lock().unwrap().push(event);
    }
}

impl Collect {
    /// Every note on the events for `target`.
    fn notes(&self, target: &str) -> Vec<(String, String)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.target == target)
            .flat_map(|e| e.notes.clone())
            .collect()
    }

    /// The `undeclared` note on the events for `target`, when there is one.
    fn undeclared(&self, target: &str) -> Option<String> {
        self.notes(target)
            .into_iter()
            .find(|(key, _)| key == UNDECLARED_NOTE)
            .map(|(_, value)| value)
    }
}

fn guarded_sink() -> ActionSpec {
    ActionSpec::new(Verb::Sink)
        .input(ArgSpec::new("content"))
        .input(ArgSpec::new("if_digest").optional())
        .input(ArgSpec::new("priority").optional())
}

fn item(actions: Vec<ActionSpec>) -> Description {
    actions
        .into_iter()
        .fold(Description::new("item"), |d, a| d.action(a))
}

fn doors() -> TransportArguments {
    TransportArguments::new("web door").on_writes(["received", "client"])
}

fn kernel_of(recorder: &Arc<Recorder>, mode: Undeclared) -> Kernel {
    Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new(ITEM), Shared(Arc::clone(recorder))),
    ))
    .with_transport_arguments(doors())
    .with_undeclared_arguments(mode)
}

fn request(verb: Verb, args: &[(&str, &str)]) -> Request {
    args.iter()
        .fold(Request::new(verb, iri(ITEM)), |r, (n, v)| {
            r.with_arg(*n, ArgRef::Inline(v.as_bytes().to_vec()))
        })
}

fn traced(kernel: &Kernel, request: Request) -> (Result<Representation>, Arc<Collect>) {
    let tracer = Arc::new(Collect::default());
    let result = block_on(kernel.issue_traced(request, &Capability::root(), tracer.clone()));
    (result, tracer)
}

/// The typos, a declared input, and every name the rule accepts without a declaration.
const MIXED: &[(&str, &str)] = &[
    ("content", "a body"),
    ("if_digst", "sha256:00"),
    ("as", "text/plain"),
    ("received", "2026-12-28T00:00:00Z"),
    ("priorty", "high"),
    ("if_digest", "sha256:11"),
    ("client", "203.0.113.9"),
];

// ------------------------------------------------------------- the reproduction

#[test]
fn today_a_typo_runs_unguarded_and_the_trace_says_nothing() {
    let recorder = Recorder::new(item(vec![guarded_sink()]));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new(ITEM), Shared(Arc::clone(&recorder))),
    ));
    let (result, tracer) = traced(
        &kernel,
        request(
            Verb::Sink,
            &[("content", "x"), ("if_digst", "y"), ("priorty", "z")],
        ),
    );
    assert!(result.is_ok());
    assert_eq!(recorder.entered(), 1, "the write ran, unguarded");
    let notes = tracer.notes(ITEM);
    assert!(
        !notes
            .iter()
            .any(|(k, v)| k.contains("if_digst") || v.contains("if_digst")),
        "nothing names the typo: {notes:?}"
    );
}

// ------------------------------------------------------------- 1. Warn names them

#[test]
fn warn_runs_the_request_and_names_every_undeclared_argument_and_nothing_else() {
    let recorder = Recorder::new(item(vec![guarded_sink()]));
    let kernel = kernel_of(&recorder, Undeclared::Warn);
    let (result, tracer) = traced(&kernel, request(Verb::Sink, MIXED));
    assert_eq!(result.unwrap().bytes, b"done");
    assert_eq!(recorder.entered(), 1, "Warn runs it, as Ignore does");
    let mut handed = recorder.seen.lock().unwrap().clone();
    handed.sort();
    let mut given: Vec<String> = MIXED.iter().map(|(n, _)| n.to_string()).collect();
    given.sort();
    assert_eq!(
        handed, given,
        "the endpoint is handed every argument, as before"
    );
    assert_eq!(
        tracer.undeclared(ITEM).as_deref(),
        Some("if_digst,priorty"),
        "in name order; no declared input, transport name or `as`"
    );
    let count = tracer
        .notes(ITEM)
        .iter()
        .filter(|(k, _)| k == UNDECLARED_NOTE)
        .count();
    assert_eq!(count, 1, "one note per event");
}

#[test]
fn no_note_for_a_transport_name_as_or_a_blank_content() {
    // A Sink that does not declare `content`: a door's blank one is the core's.
    let recorder = Recorder::new(item(vec![
        ActionSpec::new(Verb::Sink).input(ArgSpec::new("if_digest").optional())
    ]));
    let kernel = kernel_of(&recorder, Undeclared::Warn);
    for blank in ["", "  ", "\n"] {
        let (result, tracer) = traced(
            &kernel,
            request(
                Verb::Sink,
                &[
                    ("content", blank),
                    ("as", "text/html"),
                    ("received", "now"),
                    ("client", "203.0.113.9"),
                    ("if_digest", "sha256:00"),
                ],
            ),
        );
        assert!(result.is_ok());
        assert_eq!(tracer.undeclared(ITEM), None, "blank content {blank:?}");
    }
    // A body nobody reads is noted, as a refusing kernel would refuse it.
    let (_, tracer) = traced(&kernel, request(Verb::Sink, &[("content", "a body")]));
    assert_eq!(tracer.undeclared(ITEM).as_deref(), Some("content"));
    // A transport name registered for writes is not accepted on a read.
    let reader = Recorder::new(item(vec![ActionSpec::new(Verb::Source)]));
    let kernel = kernel_of(&reader, Undeclared::Warn);
    let (_, tracer) = traced(
        &kernel,
        request(Verb::Source, &[("as", "text/plain"), ("received", "now")]),
    );
    assert_eq!(tracer.undeclared(ITEM).as_deref(), Some("received"));
}

/// A caller chooses the names, and a host may print the note as it is: a line break or a
/// terminal escape in a name arrives as text. The names are in name order, not the
/// caller's, because a request keeps its arguments sorted.
#[test]
fn the_note_is_printable_and_in_name_order() {
    let recorder = Recorder::new(item(vec![guarded_sink()]));
    let kernel = kernel_of(&recorder, Undeclared::Warn);
    let (_, tracer) = traced(
        &kernel,
        request(
            Verb::Sink,
            &[("zz", "1"), ("a\nERROR forged", "1"), ("b\u{1b}[31m", "1")],
        ),
    );
    assert_eq!(
        tracer.undeclared(ITEM).as_deref(),
        Some("a\\nERROR forged,b\\u{1b}[31m,zz")
    );
}

// ------------------------------------------------------------- 2. Ignore

#[test]
fn ignore_is_the_default_and_adds_nothing() {
    let recorder = Recorder::new(item(vec![guarded_sink()]));
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new(ITEM), Shared(Arc::clone(&recorder))),
    ));
    assert_eq!(kernel.undeclared_arguments(), Undeclared::Ignore);
    let (result, tracer) = traced(&kernel, request(Verb::Sink, MIXED));
    assert!(result.is_ok());
    assert_eq!(tracer.undeclared(ITEM), None);

    let explicit = kernel_of(&recorder, Undeclared::Ignore);
    let (result, ignored) = traced(&explicit, request(Verb::Sink, MIXED));
    assert!(result.is_ok());
    assert_eq!(ignored.undeclared(ITEM), None);
    assert_eq!(
        ignored.notes(ITEM),
        tracer.notes(ITEM),
        "an explicit Ignore traces as the default does"
    );
    assert_eq!(recorder.entered(), 2);
}

// ------------------------------------------------------------- 3. opted in still refuses

#[test]
fn an_action_that_opted_in_still_refuses_under_warn() {
    let recorder = Recorder::new(item(vec![guarded_sink().refuses_undeclared()]));
    let kernel = kernel_of(&recorder, Undeclared::Warn);
    let (result, tracer) = traced(&kernel, request(Verb::Sink, MIXED));
    match result {
        Err(Error::InvalidArgument { name, detail }) => {
            assert_eq!(name, "if_digst");
            assert!(detail.contains("`if_digst` or `priorty`"), "{detail}");
        }
        other => panic!("expected the refusal, got {other:?}"),
    }
    assert_eq!(recorder.entered(), 0, "never entered");
    assert_eq!(tracer.undeclared(ITEM), None, "refused, not noted");
}

// ------------------------------------------------------------- 4. one rule

#[test]
fn the_same_rule_decides_the_note_and_the_refusal() {
    let warned = Recorder::new(item(vec![guarded_sink(), ActionSpec::new(Verb::Source)]));
    let refusing = Recorder::new(item(vec![
        guarded_sink().refuses_undeclared(),
        ActionSpec::new(Verb::Source).refuses_undeclared(),
    ]));
    let warn = kernel_of(&warned, Undeclared::Warn);
    let refuse = kernel_of(&refusing, Undeclared::Ignore);
    let cases: &[(Verb, &[(&str, &str)])] = &[
        (Verb::Sink, MIXED),
        (Verb::Sink, &[("content", "x")]),
        (Verb::Sink, &[("content", ""), ("as", "x"), ("client", "y")]),
        (
            Verb::Sink,
            &[("received", "now"), ("zzz", "1"), ("aaa", "")],
        ),
        (Verb::Source, &[("as", "text/plain")]),
        (Verb::Source, &[("received", "now"), ("content", "")]),
        (Verb::Source, &[("q", "1"), ("as", "text/plain")]),
        (Verb::Exists, &[("probe", "1")]),
        (Verb::Exists, &[]),
    ];
    for (verb, args) in cases {
        let (_, tracer) = traced(&warn, request(*verb, args));
        let noted: Vec<String> = tracer
            .undeclared(ITEM)
            .map(|v| v.split(',').map(str::to_string).collect())
            .unwrap_or_default();
        let refused = block_on(refuse.issue(request(*verb, args), &Capability::root()));
        match refused {
            Err(Error::InvalidArgument { name, detail }) => {
                assert_eq!(noted.first(), Some(&name), "{verb:?} {args:?}");
                for each in &noted {
                    assert!(
                        detail.contains(&format!("`{each}`")),
                        "{verb:?} {args:?}: the refusal names {each}: {detail}"
                    );
                }
            }
            Ok(_) => assert!(
                noted.is_empty(),
                "{verb:?} {args:?}: noted {noted:?} but not refused"
            ),
            Err(other) => panic!("{verb:?} {args:?}: {other:?}"),
        }
    }
}

// ------------------------------------------------------------- 5. where it does not apply

#[test]
fn nothing_is_noted_where_the_rule_does_not_apply() {
    let typo: &[(&str, &str)] = &[("if_digst", "y")];

    let open = Recorder::new(item(vec![
        ActionSpec::new(Verb::Sink).open_arguments("each is a field")
    ]));
    let (_, tracer) = traced(
        &kernel_of(&open, Undeclared::Warn),
        request(Verb::Sink, typo),
    );
    assert_eq!(tracer.undeclared(ITEM), None, "an open set");

    let undescribed = Recorder::new(Description::new("item"));
    let (_, tracer) = traced(
        &kernel_of(&undescribed, Undeclared::Warn),
        request(Verb::Sink, typo),
    );
    assert_eq!(tracer.undeclared(ITEM), None, "no action declared");

    let reader = Recorder::new(item(vec![ActionSpec::new(Verb::Source)]));
    let kernel = kernel_of(&reader, Undeclared::Warn);
    let (_, tracer) = traced(&kernel, request(Verb::Sink, typo));
    assert_eq!(tracer.undeclared(ITEM), None, "an undeclared verb");
    let (_, tracer) = traced(&kernel, request(Verb::Meta, typo));
    assert_eq!(tracer.undeclared(ITEM), None, "a Meta");
    let (_, tracer) = traced(&kernel, request(Verb::Exists, typo));
    assert_eq!(
        tracer.undeclared(ITEM).as_deref(),
        Some("if_digst"),
        "an undeclared Exists is judged by Source"
    );

    let remote = Recorder::with(item(vec![guarded_sink()]), true);
    let (result, tracer) = traced(
        &kernel_of(&remote, Undeclared::Warn),
        request(Verb::Sink, typo),
    );
    assert!(result.is_ok());
    assert_eq!(tracer.undeclared(ITEM), None, "the peer checks a mount");
}

// ------------------------------------------------------------- 6. a cached answer

#[test]
fn a_cached_answer_carries_the_note() {
    let reader = Recorder::new(item(vec![
        ActionSpec::new(Verb::Source).input(ArgSpec::new("q").optional())
    ]));
    let kernel = kernel_of(&reader, Undeclared::Warn);
    let read = || request(Verb::Source, &[("q", "1"), ("qq", "2")]);
    let (_, first) = traced(&kernel, read());
    let (_, second) = traced(&kernel, read());
    assert_eq!(reader.entered(), 1, "the second was served from the cache");
    assert!(second.0.lock().unwrap().iter().any(|e| e.cache_hit));
    assert_eq!(first.undeclared(ITEM).as_deref(), Some("qq"));
    assert_eq!(second.undeclared(ITEM).as_deref(), Some("qq"));
}

// ------------------------------------------------------------- 7. urn:kernel:explain

fn explain(kernel: &Kernel, verb: &str, arguments: Option<&str>) -> String {
    let mut ask = Request::new(Verb::Source, iri("urn:kernel:explain"))
        .with_arg("target", ArgRef::Inline(ITEM.as_bytes().to_vec()))
        .with_arg("verb", ArgRef::Inline(verb.as_bytes().to_vec()));
    if let Some(arguments) = arguments {
        ask = ask.with_arg("arguments", ArgRef::Inline(arguments.as_bytes().to_vec()));
    }
    let answer = block_on(kernel.issue(ask, &Capability::root())).unwrap();
    String::from_utf8(answer.bytes).unwrap()
}

fn undeclared_line(explanation: &str) -> Option<&str> {
    explanation
        .lines()
        .find(|line| line.trim_start().starts_with("undeclared "))
        .map(str::trim)
}

#[test]
fn explain_names_what_the_kernel_would_do_with_each_argument() {
    let given = "content=body,if_digst=x as=text/plain received=now priorty client";
    let recorder = Recorder::new(item(vec![guarded_sink()]));

    let warn = kernel_of(&recorder, Undeclared::Warn);
    let out = explain(&warn, "sink", Some(given));
    assert_eq!(
        undeclared_line(&out),
        Some(
            "undeclared  if_digst,priorty: run, with the trace note undeclared = \
             if_digst,priorty (this kernel warns)"
        ),
        "{out}"
    );
    // The dry run and the request agree.
    let (_, tracer) = traced(
        &warn,
        request(
            Verb::Sink,
            &[
                ("content", "a body"),
                ("if_digst", "x"),
                ("as", "text/plain"),
                ("received", "now"),
                ("priorty", "1"),
                ("client", "1"),
            ],
        ),
    );
    assert_eq!(tracer.undeclared(ITEM).as_deref(), Some("if_digst,priorty"));

    let ignore = kernel_of(&recorder, Undeclared::Ignore);
    let out = explain(&ignore, "sink", Some(given));
    assert!(
        undeclared_line(&out).is_some_and(
            |l| l.starts_with("undeclared  if_digst,priorty: run and ignored by this kernel")
        ),
        "{out}"
    );
    assert_eq!(
        undeclared_line(&explain(&ignore, "sink", None)),
        None,
        "no line unless asked"
    );
    assert_eq!(
        undeclared_line(&explain(&warn, "sink", Some("content=,as,client"))),
        Some("undeclared  none: the action accepts every argument given")
    );
    assert_eq!(
        undeclared_line(&explain(&warn, "meta", Some("if_digst"))),
        Some(
            "undeclared  not checked: the kernel answers meta from the description and never \
             enters the endpoint"
        )
    );

    let refusing = Recorder::new(item(vec![guarded_sink().refuses_undeclared()]));
    let out = explain(&kernel_of(&refusing, Undeclared::Warn), "sink", Some(given));
    assert!(
        undeclared_line(&out).is_some_and(|l| l
            .starts_with("undeclared  if_digst,priorty: refused before the endpoint is entered")),
        "{out}"
    );
    assert_eq!(recorder.entered(), 1, "explain enters nothing");
}
