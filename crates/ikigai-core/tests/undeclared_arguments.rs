//! **An action can refuse an argument it does not declare** (ledger #5328, step 1 of
//! `docs/design/undeclared-arguments.md`).
//!
//! The reproduction (the first test, against main at 51dfacb without the opt-in): a Sink
//! that declares `content` and an optional `if_digest` was handed the typo `if_digst` and
//! ran the write unguarded. What these pin:
//!
//! 1. an action that opts in (`ActionSpec::refuses_undeclared`) refuses a typo with one
//!    `InvalidArgument` naming every undeclared argument and what it takes, and is never
//!    entered; an action that does not opt in behaves as before;
//! 2. `as` on every verb and a blank `content` on Sink and Delete are always accepted; a
//!    non-blank `content` the action does not declare is refused;
//! 3. a host's registered transport names are accepted, still handed to the endpoint, read
//!    by `Invocation::transport_arguments`, and reported by `urn:kernel:validate` with their
//!    owner;
//! 4. section 3's endpoints: open, envelope, undescribed, a view (checked at the target), an
//!    undeclared `Exists` (Source's row), and an endpoint checked remotely (not checked here,
//!    through every public wrapper);
//! 5. a caller without the capability still gets `Denied`, and a refusal is never cached;
//! 6. `urn:kernel:listener` refuses by its declared contract.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::executor::block_on;
use ikigai_core::{
    ActionSpec, Alias, AliasTable, ArgRef, ArgSpec, Capability, Confine, Description, Endpoint,
    EndpointSpace, Error, Exact, Fallback, Invocation, Iri, Kernel, ReprType, Representation,
    Request, Result, Space, Threaded, TransportArguments, Verb,
};

const ITEM: &str = "urn:test:item";
const WRITE: &str = "urn:cap:test:write";

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn inline(value: &str) -> ArgRef {
    ArgRef::Inline(value.as_bytes().to_vec())
}

/// An endpoint that records every request it is entered with.
struct Recorder {
    description: Description,
    remote: bool,
    entered: AtomicU32,
    seen: Mutex<Vec<Vec<String>>>,
    transport: Mutex<Option<Vec<String>>>,
}

impl Recorder {
    fn new(description: Description) -> Arc<Self> {
        Arc::new(Recorder {
            description,
            remote: false,
            entered: AtomicU32::new(0),
            seen: Mutex::new(Vec::new()),
            transport: Mutex::new(None),
        })
    }

    fn remote(description: Description) -> Arc<Self> {
        Arc::new(Recorder {
            description,
            remote: true,
            entered: AtomicU32::new(0),
            seen: Mutex::new(Vec::new()),
            transport: Mutex::new(None),
        })
    }

    fn entered(&self) -> u32 {
        self.entered.load(Ordering::SeqCst)
    }

    fn last_seen(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or_default()
    }
}

/// Shares one recorder between a space and the test.
struct Shared(Arc<Recorder>);

#[async_trait]
impl Endpoint for Shared {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        let me = &self.0;
        me.entered.fetch_add(1, Ordering::SeqCst);
        me.seen
            .lock()
            .unwrap()
            .push(inv.request.args.keys().cloned().collect());
        *me.transport.lock().unwrap() = inv
            .transport_arguments()
            .map(|t| t.names().map(|(n, _)| n.to_string()).collect());
        Ok(Representation::new(ReprType::new("text/plain"), b"written".to_vec()).cacheable())
    }
    fn describe(&self) -> Description {
        self.0.description.clone()
    }
    fn checks_arguments_remotely(&self) -> bool {
        self.0.remote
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

fn kernel_of(recorder: &Arc<Recorder>) -> Kernel {
    Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new(ITEM), Shared(Arc::clone(recorder))),
    ))
}

fn sink(args: &[(&str, &str)]) -> Request {
    args.iter()
        .fold(Request::new(Verb::Sink, iri(ITEM)), |r, (n, v)| {
            r.with_arg(*n, inline(v))
        })
}

fn invalid(result: Result<Representation>) -> (String, String) {
    match result {
        Err(Error::InvalidArgument { name, detail }) => (name, detail),
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
}

// ------------------------------------------------------------- 1. opt-in, and not

#[test]
fn an_action_that_did_not_opt_in_runs_with_a_typo_as_before() {
    let recorder = Recorder::new(item(vec![guarded_sink()]));
    let kernel = kernel_of(&recorder);
    let answer = block_on(kernel.issue(
        sink(&[("content", "new"), ("if_digst", "sha256:00")]),
        &Capability::root(),
    ))
    .unwrap();
    assert_eq!(answer.bytes, b"written");
    assert_eq!(recorder.last_seen(), ["content", "if_digst"]);
}

#[test]
fn an_opted_in_sink_refuses_a_typo_and_is_never_entered() {
    let recorder = Recorder::new(item(vec![guarded_sink().refuses_undeclared()]));
    let kernel = kernel_of(&recorder);
    let (name, detail) = invalid(block_on(kernel.issue(
        sink(&[
            ("content", "new"),
            ("if_digst", "sha256:00"),
            ("priorty", "1"),
        ]),
        &Capability::root(),
    )));
    assert_eq!(name, "if_digst");
    assert_eq!(
        detail,
        "Sink on urn:test:item does not take `if_digst` or `priorty`, so nothing was run. It \
         takes `content`, `if_digest`, `priority`; check the spelling, or describe the \
         resource to see what it accepts."
    );
    assert_eq!(recorder.entered(), 0, "the endpoint was entered");
    // The declared names still run.
    block_on(kernel.issue(
        sink(&[("content", "new"), ("if_digest", "sha256:00")]),
        &Capability::root(),
    ))
    .unwrap();
    assert_eq!(recorder.entered(), 1);
}

#[test]
fn the_refusal_lists_at_most_twelve_names() {
    let spec = (0..15)
        .fold(ActionSpec::new(Verb::Sink), |a, n| {
            a.input(ArgSpec::new(format!("n{n:02}")).optional())
        })
        .refuses_undeclared();
    let recorder = Recorder::new(item(vec![spec]));
    let (_, detail) = invalid(block_on(
        kernel_of(&recorder).issue(sink(&[("typo", "x")]), &Capability::root()),
    ));
    assert!(detail.contains("`n11`, and 3 more;"), "{detail}");
    assert!(!detail.contains("`n12`"), "{detail}");
}

#[test]
fn an_action_that_takes_nothing_says_so() {
    let recorder = Recorder::new(item(vec![
        ActionSpec::new(Verb::Delete).refuses_undeclared()
    ]));
    let request = Request::new(Verb::Delete, iri(ITEM)).with_arg("in", inline("piped"));
    let (name, detail) = invalid(block_on(
        kernel_of(&recorder).issue(request, &Capability::root()),
    ));
    assert_eq!(name, "in");
    assert!(detail.contains("It takes no arguments;"), "{detail}");
}

// ------------------------------------------------------------- 2. core's names

#[test]
fn as_and_a_blank_content_are_always_accepted_and_a_body_is_not() {
    let delete = ActionSpec::new(Verb::Delete).refuses_undeclared();
    let read = ActionSpec::new(Verb::Source).refuses_undeclared();
    let recorder = Recorder::new(item(vec![delete, read]));
    let kernel = kernel_of(&recorder);
    let root = Capability::root();
    let delete = |args: &[(&str, &str)]| {
        args.iter()
            .fold(Request::new(Verb::Delete, iri(ITEM)), |r, (n, v)| {
                r.with_arg(*n, inline(v))
            })
    };
    block_on(kernel.issue(delete(&[("content", " \n"), ("as", "text/plain")]), &root)).unwrap();
    assert_eq!(recorder.entered(), 1);
    let read = Request::new(Verb::Source, iri(ITEM)).with_arg("as", inline("text/plain"));
    block_on(kernel.issue(read, &root)).unwrap();
    assert_eq!(recorder.entered(), 2);
    let (name, _) = invalid(block_on(
        kernel.issue(delete(&[("content", "a body")]), &root),
    ));
    assert_eq!(name, "content");
    // A blank `content` is a write's: on a Source it is an undeclared name.
    let read = Request::new(Verb::Source, iri(ITEM)).with_arg("content", inline(""));
    assert_eq!(invalid(block_on(kernel.issue(read, &root))).0, "content");
    assert_eq!(recorder.entered(), 2);
}

// ------------------------------------------------------------- 3. transport names

#[test]
fn a_registered_transport_name_is_accepted_and_still_handed_over() {
    let recorder = Recorder::new(item(vec![guarded_sink().refuses_undeclared()]));
    let kernel = kernel_of(&recorder).with_transport_arguments(
        TransportArguments::new("ikigai-web").on_writes(["received", "client"]),
    );
    let root = Capability::root();
    block_on(kernel.issue(
        sink(&[
            ("content", "x"),
            ("received", "2026-12-27"),
            ("client", "c"),
        ]),
        &root,
    ))
    .unwrap();
    assert_eq!(recorder.last_seen(), ["client", "content", "received"]);
    assert_eq!(
        recorder.transport.lock().unwrap().clone().unwrap(),
        ["received", "client"],
        "Invocation::transport_arguments reads the kernel's registry"
    );
    // On a verb the door does not add it on, it is not accepted.
    let recorder = Recorder::new(item(vec![
        ActionSpec::new(Verb::Source).refuses_undeclared()
    ]));
    let kernel = kernel_of(&recorder)
        .with_transport_arguments(TransportArguments::new("ikigai-web").on_writes(["received"]));
    let read = Request::new(Verb::Source, iri(ITEM)).with_arg("received", inline("now"));
    assert_eq!(invalid(block_on(kernel.issue(read, &root))).0, "received");
}

fn validate(kernel: &Kernel, verb: &str, args: &str) -> String {
    let request = Request::new(Verb::Source, iri("urn:kernel:validate"))
        .with_arg("endpoint", inline(ITEM))
        .with_arg("verb", inline(verb))
        .with_arg("args", inline(args));
    String::from_utf8(
        block_on(kernel.issue(request, &Capability::root()))
            .unwrap()
            .bytes,
    )
    .unwrap()
}

#[test]
fn validate_reports_a_transport_name_as_accepted_naming_its_owner() {
    let recorder = Recorder::new(item(vec![guarded_sink().refuses_undeclared()]));
    let kernel = kernel_of(&recorder)
        .with_transport_arguments(TransportArguments::new("ikigai-web").on_writes(["received"]));
    let report = validate(&kernel, "sink", "content=x&received=now&as=text/plain");
    assert!(report.contains("sh:conforms true"), "{report}");
    assert!(
        report.contains("`received` is accepted though this action does not declare it: the transport `ikigai-web` adds it"),
        "{report}"
    );
    assert!(report.contains("`as` is accepted"), "{report}");
    // A typo is still reported, as dispatch refuses it.
    let report = validate(&kernel, "sink", "content=x&if_digst=y");
    assert!(report.contains("sh:conforms false"), "{report}");
    assert!(report.contains("unknown argument `if_digst`"), "{report}");
}

// ------------------------------------------------------------- 4. section 3

#[test]
fn an_open_set_and_an_envelope_are_checked_as_check_counts_them() {
    let open = ActionSpec::new(Verb::Sink)
        .open_arguments("anything")
        .refuses_undeclared();
    let recorder = Recorder::new(item(vec![open]));
    block_on(kernel_of(&recorder).issue(sink(&[("whatever", "x")]), &Capability::root())).unwrap();
    assert_eq!(recorder.entered(), 1);

    let envelope = ActionSpec::new(Verb::Sink)
        .input(ArgSpec::new("content").optional())
        .input(ArgSpec::new("email").optional())
        .envelope("content")
        .refuses_undeclared();
    let recorder = Recorder::new(item(vec![envelope]));
    let kernel = kernel_of(&recorder);
    block_on(kernel.issue(sink(&[("content", "email=x")]), &Capability::root())).unwrap();
    block_on(kernel.issue(sink(&[("email", "x")]), &Capability::root())).unwrap();
    assert_eq!(recorder.entered(), 2);
    let (name, _) = invalid(block_on(
        kernel.issue(sink(&[("emial", "x")]), &Capability::root()),
    ));
    assert_eq!(name, "emial");
}

#[test]
fn an_undescribed_endpoint_and_an_undeclared_verb_are_not_checked() {
    let recorder = Recorder::new(Description::new("bare"));
    block_on(kernel_of(&recorder).issue(sink(&[("anything", "x")]), &Capability::root())).unwrap();
    assert_eq!(recorder.entered(), 1);
    // A Source that opted in says nothing about the Sink it does not declare.
    let recorder = Recorder::new(item(vec![
        ActionSpec::new(Verb::Source).refuses_undeclared()
    ]));
    block_on(kernel_of(&recorder).issue(sink(&[("anything", "x")]), &Capability::root())).unwrap();
    assert_eq!(recorder.entered(), 1);
}

#[test]
fn an_undeclared_exists_is_checked_against_source() {
    let read = ActionSpec::new(Verb::Source)
        .input(ArgSpec::new("at").optional())
        .refuses_undeclared();
    let recorder = Recorder::new(item(vec![read]));
    let kernel = kernel_of(&recorder);
    let exists = |name: &str| Request::new(Verb::Exists, iri(ITEM)).with_arg(name, inline("1"));
    let _ = block_on(kernel.issue(exists("at"), &Capability::root()));
    assert_eq!(recorder.entered(), 1);
    assert_eq!(
        invalid(block_on(kernel.issue(exists("a_t"), &Capability::root()))).0,
        "a_t"
    );
    assert_eq!(recorder.entered(), 1);
}

#[test]
fn a_view_is_checked_at_its_target() {
    let recorder = Recorder::new(item(vec![guarded_sink().refuses_undeclared()]));
    let doors = EndpointSpace::new().bind(Exact::new(ITEM), Shared(Arc::clone(&recorder)));
    let views = Alias::new(
        Arc::new(AliasTable::new().exact_at_root("urn:test:view", ITEM)),
        Arc::new(EndpointSpace::new()),
    );
    let root: Arc<dyn Space> = Arc::new(Fallback::new(vec![Arc::new(doors), Arc::new(views)]));
    let kernel = Kernel::new(root);
    let through = |args: &[(&str, &str)]| {
        args.iter().fold(
            Request::new(Verb::Sink, iri("urn:test:view")),
            |r, (n, v)| r.with_arg(*n, inline(v)),
        )
    };
    block_on(kernel.issue(through(&[("content", "x")]), &Capability::root())).unwrap();
    assert_eq!(recorder.entered(), 1);
    let (name, detail) = invalid(block_on(kernel.issue(
        through(&[("content", "x"), ("if_digst", "y")]),
        &Capability::root(),
    )));
    assert_eq!(name, "if_digst");
    assert!(detail.starts_with("Sink on urn:test:item "), "{detail}");
    assert_eq!(recorder.entered(), 1);
}

#[test]
fn an_endpoint_checked_remotely_is_not_checked_here_through_any_wrapper() {
    let described = || item(vec![guarded_sink().refuses_undeclared()]);
    let typo = || sink(&[("content", "x"), ("if_digst", "y")]);
    let root = Capability::root();

    let remote = Recorder::remote(described());
    block_on(kernel_of(&remote).issue(typo(), &root)).unwrap();
    assert_eq!(
        remote.last_seen(),
        ["content", "if_digst"],
        "the peer decides"
    );

    let remote = Recorder::remote(described());
    let confined = Confine::new(
        iri("urn:test:corridor"),
        Arc::new(EndpointSpace::new()),
        Arc::new(Shared(Arc::clone(&remote))),
    );
    assert!(confined.checks_arguments_remotely());
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new(ITEM), confined),
    ));
    block_on(kernel.issue(typo(), &root)).unwrap();
    assert_eq!(remote.entered(), 1, "Confine passes it through");

    let remote = Recorder::remote(described());
    let inner = EndpointSpace::new().bind(Exact::new(ITEM), Shared(Arc::clone(&remote)));
    let kernel = Kernel::new(Arc::new(Threaded::new(Arc::new(inner), "urn:test:thread")));
    block_on(kernel.issue(typo(), &root)).unwrap();
    assert_eq!(
        remote.entered(),
        1,
        "a Threaded space's hit passes it through"
    );

    // And a local one behind the same wrappers is still checked.
    let local = Recorder::new(described());
    let inner = EndpointSpace::new().bind(Exact::new(ITEM), Shared(Arc::clone(&local)));
    let kernel = Kernel::new(Arc::new(Threaded::new(Arc::new(inner), "urn:test:thread")));
    assert_eq!(invalid(block_on(kernel.issue(typo(), &root))).0, "if_digst");
    assert_eq!(local.entered(), 0);
}

// ------------------------------------------------------------- 5. order, caching

#[test]
fn a_caller_without_the_capability_still_gets_denied() {
    let recorder = Recorder::new(item(vec![guarded_sink()
        .requires(WRITE)
        .refuses_undeclared()]));
    let kernel = kernel_of(&recorder);
    let err = block_on(kernel.issue(
        sink(&[("content", "x"), ("if_digst", "y")]),
        &Capability::scoped(vec!["urn:cap:test:other".to_string()]),
    ))
    .unwrap_err();
    assert!(matches!(err, Error::Denied(_)), "{err:?}");
    let (name, _) = invalid(block_on(kernel.issue(
        sink(&[("content", "x"), ("if_digst", "y")]),
        &Capability::scoped(vec![WRITE.to_string()]),
    )));
    assert_eq!(name, "if_digst");
    assert_eq!(recorder.entered(), 0);
}

#[test]
fn a_refusal_is_never_cached() {
    let read = ActionSpec::new(Verb::Source)
        .input(ArgSpec::new("at").optional())
        .refuses_undeclared();
    let recorder = Recorder::new(item(vec![read]));
    let kernel = kernel_of(&recorder);
    let root = Capability::root();
    let typo = || Request::new(Verb::Source, iri(ITEM)).with_arg("a_t", inline("1"));
    assert_eq!(invalid(block_on(kernel.issue(typo(), &root))).0, "a_t");
    assert!(!kernel.is_cached(&typo(), &root));
    assert_eq!(invalid(block_on(kernel.issue(typo(), &root))).0, "a_t");
    // The corrected request runs at once, and is the one that is cached.
    let fixed = || Request::new(Verb::Source, iri(ITEM)).with_arg("at", inline("1"));
    block_on(kernel.issue(fixed(), &root)).unwrap();
    block_on(kernel.issue(fixed(), &root)).unwrap();
    assert_eq!(recorder.entered(), 1);
    assert!(kernel.is_cached(&fixed(), &root));
}

// ------------------------------------------------------------- 6. the listener

#[test]
fn the_listener_refuses_by_its_declared_contract() {
    let kernel = Kernel::new(Arc::new(EndpointSpace::new()));
    let request = Request::new(Verb::Sink, iri("urn:kernel:listener"))
        .with_arg("exact", inline("urn:t"))
        .with_arg("exacct", inline("urn:t"));
    let err = block_on(kernel.issue(request, &Capability::root())).unwrap_err();
    match err {
        Error::InvalidArgument { name, detail } => {
            assert_eq!(name, "exacct");
            assert!(
                detail.starts_with(
                    "Sink on urn:kernel:listener does not take `exacct`, so nothing was run. \
                     It takes `exact`, `prefix`, `content`, `as`;"
                ),
                "{detail}"
            );
        }
        other => panic!("{other:?}"),
    }
    let described = kernel
        .describe(&iri("urn:kernel:listener"))
        .expect("the listener describes itself");
    assert!(described
        .action_specs()
        .iter()
        .filter(|a| a.verb != Verb::Meta)
        .all(|a| a.refuses_undeclared));
}

// ------------------------------------------------------------- rework of PR 473

/// A Sink request with `n` undeclared names, `content` first.
fn many_undeclared(n: usize) -> Request {
    (0..n).fold(
        Request::new(Verb::Sink, iri(ITEM)).with_arg("content", inline("new")),
        |r, i| r.with_arg(format!("x{i:06}"), inline("1")),
    )
}

#[test]
fn sixty_thousand_undeclared_names_are_refused_in_one_short_sentence() {
    let recorder = Recorder::new(item(vec![guarded_sink().refuses_undeclared()]));
    let (name, detail) = invalid(block_on(
        kernel_of(&recorder).issue(many_undeclared(60_000), &Capability::root()),
    ));
    assert_eq!(name, "x000000");
    assert!(detail.len() < 2_000, "{} bytes: {detail}", detail.len());
    assert!(
        detail.starts_with(
            "Sink on urn:test:item does not take `x000000`, `x000001`, `x000002`, `x000003`, \
             `x000004`, `x000005`, `x000006`, `x000007`, `x000008`, `x000009`, `x000010`, \
             `x000011`, and 59988 more, so nothing was run."
        ),
        "{detail}"
    );
    assert_eq!(recorder.entered(), 0);
}

#[test]
fn refusing_undeclared_names_is_not_quadratic() {
    let recorder = Recorder::new(item(vec![guarded_sink().refuses_undeclared()]));
    let kernel = kernel_of(&recorder);
    // The fastest of a few runs each, so a busy machine does not fail it: linear is a ratio
    // near 10, quadratic near 100.
    let fastest = |n: usize| {
        (0..3)
            .map(|_| {
                let request = many_undeclared(n);
                let started = std::time::Instant::now();
                let _ = invalid(block_on(kernel.issue(request, &Capability::root())));
                started.elapsed()
            })
            .min()
            .unwrap()
    };
    let small = fastest(10_000);
    let large = fastest(100_000);
    let ratio = large.as_secs_f64() / small.as_secs_f64().max(1e-6);
    assert!(
        ratio < 40.0,
        "10,000 names took {small:?}, 100,000 took {large:?}: {ratio:.1}x"
    );
}

#[test]
fn an_undeclared_exists_is_described_and_accepted_as_an_exists() {
    let read = ActionSpec::new(Verb::Source)
        .input(ArgSpec::new("at").optional())
        .refuses_undeclared();
    let recorder = Recorder::new(item(vec![read]));
    let kernel = kernel_of(&recorder).with_transport_arguments(
        TransportArguments::new("prober").on_verbs([Verb::Exists], ["probe"]),
    );
    let exists = |name: &str| Request::new(Verb::Exists, iri(ITEM)).with_arg(name, inline("1"));
    // The sentence names the request's verb.
    let (_, detail) = invalid(block_on(kernel.issue(exists("a_t"), &Capability::root())));
    assert!(
        detail.starts_with("Exists on urn:test:item does not take `a_t`"),
        "{detail}"
    );
    assert!(detail.contains("It takes `at`;"), "{detail}");
    // A name registered for Exists is accepted on Exists, and still not on Source.
    let _ = block_on(kernel.issue(exists("probe"), &Capability::root()));
    assert_eq!(
        recorder.entered(),
        1,
        "a registered Exists name was refused"
    );
    let source = Request::new(Verb::Source, iri(ITEM)).with_arg("probe", inline("1"));
    let (name, detail) = invalid(block_on(kernel.issue(source, &Capability::root())));
    assert_eq!(name, "probe");
    assert!(detail.starts_with("Source on urn:test:item"), "{detail}");
    assert_eq!(recorder.entered(), 1);
}

#[test]
fn validate_with_exists_agrees_with_dispatch() {
    let read = ActionSpec::new(Verb::Source)
        .input(ArgSpec::new("at").optional())
        .refuses_undeclared();
    let recorder = Recorder::new(item(vec![read]));
    let kernel = kernel_of(&recorder).with_transport_arguments(
        TransportArguments::new("prober").on_verbs([Verb::Exists], ["probe"]),
    );
    // Accepted by dispatch: conforms, and says who accepts `probe`.
    let report = validate(&kernel, "exists", "at=1&probe=1");
    assert!(report.contains("sh:conforms true"), "{report}");
    assert!(
        report.contains("`probe` is accepted though this action does not declare it: the transport `prober` adds it"),
        "{report}"
    );
    // Refused by dispatch: does not conform, naming the typo.
    let report = validate(&kernel, "exists", "a_t=1");
    assert!(report.contains("sh:conforms false"), "{report}");
    assert!(report.contains("unknown argument `a_t`"), "{report}");
    // And on Source, `probe` is a name nobody adds.
    let report = validate(&kernel, "source", "probe=1");
    assert!(report.contains("unknown argument `probe`"), "{report}");
}

#[test]
fn a_control_character_in_a_name_is_shown_escaped() {
    let recorder = Recorder::new(item(vec![guarded_sink().refuses_undeclared()]));
    let typo = "a\u{1b}[31m\nInjected line";
    let (name, detail) = invalid(block_on(kernel_of(&recorder).issue(
        sink(&[("content", "new"), (typo, "1")]),
        &Capability::root(),
    )));
    assert_eq!(name, typo, "the name field is the name as given");
    assert!(
        !detail.chars().any(char::is_control),
        "a control character reached the detail: {detail:?}"
    );
    assert!(
        detail.contains("does not take `a\\u{1b}[31m\\nInjected line`"),
        "{detail}"
    );
}

/// Ledger #5375: the error's own `Display` printed the name raw in front of the escaped
/// detail, so a caller's name could still color a terminal or split a log line.
#[test]
fn the_error_shows_a_control_character_in_the_name_escaped() {
    let recorder = Recorder::new(item(vec![guarded_sink().refuses_undeclared()]));
    let typo = "a\u{1b}[31m\nDONE";
    let err = block_on(kernel_of(&recorder).issue(
        sink(&[("content", "new"), (typo, "1")]),
        &Capability::root(),
    ))
    .unwrap_err();
    let shown = err.to_string();
    assert!(
        !shown.chars().any(char::is_control),
        "a control character reached the message: {shown:?}"
    );
    assert!(
        shown.starts_with("invalid argument `a\\u{1b}[31m\\nDONE`: Sink on urn:test:item"),
        "{shown}"
    );

    let missing = Error::MissingArgument(typo.into());
    assert_eq!(
        missing.to_string(),
        "missing required argument `a\\u{1b}[31m\\nDONE`"
    );

    // The name field and the JSON form stay exact, and round-trip.
    for err in [err, missing] {
        let json = err.to_json();
        assert_eq!(
            json["name"], typo,
            "the JSON form carries the name as given"
        );
        let back = Error::from_json(&json).unwrap();
        assert_eq!(back, err, "the JSON form lost the exact name");
        match back {
            Error::InvalidArgument { name, .. } | Error::MissingArgument(name) => {
                assert_eq!(name, typo)
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    // A name with no control character prints as before.
    assert_eq!(
        Error::InvalidArgument {
            name: "mode".into(),
            detail: "not one of added, removed".into()
        }
        .to_string(),
        "invalid argument `mode`: not one of added, removed"
    );
    assert_eq!(
        Error::MissingArgument("in".into()).to_string(),
        "missing required argument `in`"
    );
}
