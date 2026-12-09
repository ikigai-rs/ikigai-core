//! **The capabilities an argument adds** (ledger #4814; design:
//! `docs/design/argument-capabilities.md`).
//!
//! An input that declares [`ArgSpec::requires`] adds those scopes to its action's when the
//! request GIVES it. The kernel's floor enforces them before the cache and before dispatch;
//! `urn:kernel:validate` refuses the same call; `urn:kernel:actions` shows the input as
//! unavailable to a caller that lacks them. The endpoints here are shaped like
//! `urn:email:send`, and none of them checks a scope in `invoke`: only the kernel can refuse.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use futures::executor::block_on;
use ikigai_core::{
    ActionSpec, AliasTable, ArgRef, ArgSpec, AsyncFnEndpoint, Capability, Description,
    EndpointSpace, Error, Exact, Expiry, FixedArgument, FnEndpoint, Iri, Kernel, ReprType,
    Representation, Request, TopologyRule, Verb,
};

const SEND: &str = "urn:cap:email:send";
const ATTACH: &str = "urn:cap:email:attach";
const DENIED: &str = "denied: capability does not grant `urn:cap:email:attach` \
                      (declared by `urn:email:send` for the input `attach`)";

fn iri(s: &str) -> Iri {
    Iri::parse(s).unwrap()
}

fn holding(scopes: &[&str]) -> Capability {
    Capability::scoped(scopes.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

fn ok() -> Representation {
    Representation::new(ReprType::new("text/plain"), b"sent".to_vec())
}

/// The email example's description, authored as an explicit action.
fn email_action() -> Description {
    Description::new("email-send").action(
        ActionSpec::new(Verb::Sink)
            .requires(SEND)
            .input(ArgSpec::new("to").summary("recipient"))
            .input(
                ArgSpec::new("attach")
                    .summary("a file to attach")
                    .optional()
                    .requires(ATTACH),
            ),
    )
}

/// The same contract authored as the flat form.
fn email_flat() -> Description {
    Description::new("email-send")
        .verb(Verb::Sink)
        .requires(SEND)
        .input(ArgSpec::new("to").summary("recipient"))
        .input(
            ArgSpec::new("attach")
                .summary("a file to attach")
                .optional()
                .requires(ATTACH),
        )
}

/// An endpoint that checks NOTHING in `invoke`, and counts how often it is entered.
fn mailer(description: Description, runs: &Arc<AtomicUsize>) -> FnEndpoint {
    let runs = Arc::clone(runs);
    FnEndpoint::new("email-send", move |_| {
        runs.fetch_add(1, Ordering::SeqCst);
        Ok(ok())
    })
    .with_description(description)
}

fn kernel_of(description: Description) -> (Kernel, Arc<AtomicUsize>) {
    let runs = Arc::new(AtomicUsize::new(0));
    let space = EndpointSpace::new().bind(Exact::new("urn:email:send"), mailer(description, &runs));
    (Kernel::new(Arc::new(space)), runs)
}

fn send(kernel: &Kernel, args: &[&str], capability: &Capability) -> Result<Representation, Error> {
    let mut request = Request::new(Verb::Sink, iri("urn:email:send"));
    for name in args {
        request = request.with_arg(*name, ArgRef::Inline(b"x".to_vec()));
    }
    block_on(kernel.issue(request, capability))
}

#[test]
fn a_holder_of_the_actions_scope_alone_is_denied_for_a_gated_input_and_invoke_never_runs() {
    for description in [email_action(), email_flat()] {
        let (kernel, runs) = kernel_of(description);
        let err = send(&kernel, &["to", "attach"], &holding(&[SEND])).unwrap_err();
        assert!(matches!(err, Error::Denied(_)), "{err:?}");
        assert_eq!(err.to_string(), DENIED);
        assert_eq!(err.lacking(), [ATTACH]);
        assert_eq!(
            runs.load(Ordering::SeqCst),
            0,
            "the endpoint is never entered"
        );
    }
}

#[test]
fn without_the_input_the_same_holder_succeeds_and_with_both_scopes_both_calls_do() {
    let (kernel, runs) = kernel_of(email_action());
    send(&kernel, &["to"], &holding(&[SEND])).expect("no gated input given");
    let both = holding(&[SEND, ATTACH]);
    send(&kernel, &["to"], &both).expect("both scopes, no input");
    send(&kernel, &["to", "attach"], &both).expect("both scopes, input");
    assert_eq!(runs.load(Ordering::SeqCst), 3);
}

#[test]
fn a_holder_of_neither_scope_lacks_the_actions_scope_then_the_inputs() {
    let (kernel, runs) = kernel_of(email_action());
    let err = send(&kernel, &["to", "attach"], &holding(&["urn:cap:other"])).unwrap_err();
    assert_eq!(err.lacking(), [SEND, ATTACH]);
    // The sentence names the first scope, which is the action's: byte for byte as before.
    assert_eq!(
        err.to_string(),
        "denied: capability does not grant `urn:cap:email:send` (declared by `urn:email:send`)"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[test]
fn a_family_scope_on_an_input_is_a_presence_test() {
    let description = Description::new("fs").action(
        ActionSpec::new(Verb::Source).input(
            ArgSpec::new("path")
                .optional()
                .requires("urn:cap:fs:read:*"),
        ),
    );
    let (kernel, _) = kernel_of(description);
    let get = |capability: &Capability, with: bool| {
        let mut request = Request::new(Verb::Source, iri("urn:email:send"));
        if with {
            request = request.with_arg("path", ArgRef::Inline(b"/tmp/x".to_vec()));
        }
        block_on(kernel.issue(request, capability))
    };
    get(&holding(&[]), false).expect("not given");
    get(&holding(&["urn:cap:fs:read:/tmp"]), true).expect("any grant under the family");
    let err = get(&holding(&["urn:cap:other"]), true).unwrap_err();
    assert_eq!(
        err.to_string(),
        "denied: capability does not grant `urn:cap:fs:read:*` (declared by `urn:email:send` \
         for the input `path`; any grant under `urn:cap:fs:read:` satisfies it)"
    );
    assert_eq!(err.lacking(), ["urn:cap:fs:read:*"]);
}

#[test]
fn a_list_input_is_given_once_however_many_items_it_carries() {
    let description = Description::new("list").action(
        ActionSpec::new(Verb::Sink).requires(SEND).input(
            ArgSpec::new("attach")
                .optional()
                .list(ikigai_core::ListSeparator::Comma)
                .requires(ATTACH),
        ),
    );
    let (kernel, _) = kernel_of(description);
    let request = Request::new(Verb::Sink, iri("urn:email:send"))
        .with_arg("attach", ArgRef::Inline(b"a,b,c".to_vec()));
    let err = block_on(kernel.issue(request, &holding(&[SEND]))).unwrap_err();
    assert_eq!(err.lacking(), [ATTACH], "three items, one scope, once");
}

#[test]
fn an_input_a_named_request_fixes_is_given_and_its_caller_needs_the_scope() {
    let runs = Arc::new(AtomicUsize::new(0));
    let doors =
        EndpointSpace::new().bind(Exact::new("urn:email:send"), mailer(email_action(), &runs));
    let table = AliasTable::new()
        .with_rule(
            TopologyRule::named_request("urn:email:send-report", "urn:email:send")
                .verb(Verb::Sink)
                .fixing(FixedArgument::value("attach", "report.pdf")),
        )
        .unwrap();
    let kernel = Kernel::new(Arc::new(doors)).with_aliases(Arc::new(table));
    let call = |capability: &Capability| {
        let request = Request::new(Verb::Sink, iri("urn:email:send-report"))
            .with_arg("to", ArgRef::Inline(b"a@example.org".to_vec()));
        block_on(kernel.issue(request, capability))
    };
    let err = call(&holding(&[SEND])).unwrap_err();
    assert_eq!(err.lacking(), [ATTACH], "{err}");
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    call(&holding(&[SEND, ATTACH])).expect("the caller holds the input's scope");
}

#[test]
fn a_sub_request_with_an_attenuated_capability_is_refused_for_a_gated_input() {
    let runs = Arc::new(AtomicUsize::new(0));
    let forwarder = AsyncFnEndpoint::new("forwarder", |inv| {
        Box::pin(async move {
            let request = Request::new(Verb::Sink, Iri::parse("urn:email:send").unwrap())
                .with_arg("to", ArgRef::Inline(b"a@example.org".to_vec()))
                .with_arg("attach", ArgRef::Inline(b"x".to_vec()));
            inv.issue_attenuated(request, [SEND]).await
        })
    })
    .with_description(Description::new("forwarder").action(ActionSpec::new(Verb::Source)));
    let space = EndpointSpace::new()
        .bind(Exact::new("urn:email:send"), mailer(email_action(), &runs))
        .bind(Exact::new("urn:t:forward"), forwarder);
    let kernel = Kernel::new(Arc::new(space));
    // The caller holds both scopes; the endpoint narrowed what it passes along.
    let err = block_on(kernel.issue(
        Request::new(Verb::Source, iri("urn:t:forward")),
        &holding(&[SEND, ATTACH]),
    ))
    .unwrap_err();
    assert_eq!(err.lacking(), [ATTACH], "{err}");
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

/// The verbs the endpoints above do not declare (they declare only `Sink`): a malformed
/// declaration anywhere refuses them too, since "every scope declared anywhere" no longer
/// holds the malformed input's scope. Never `Meta`.
fn assert_undeclared_verbs_refused(kernel: &Kernel, target: &str, capability: &Capability) {
    for verb in [Verb::Source, Verb::Exists, Verb::Delete] {
        let err = block_on(kernel.issue(Request::new(verb, iri(target)), capability)).unwrap_err();
        let Error::InvalidArgument { name, detail } = &err else {
            panic!("{verb:?}: {err:?}");
        };
        assert_eq!(name, "attach", "{verb:?}");
        assert!(detail.contains("`email-send`"), "{verb:?}: {detail}");
    }
}

#[test]
fn both_malformed_declarations_are_refused_for_both_authoring_forms() {
    let by_default = |input: ArgSpec| input.default_value("a").requires(ATTACH);
    let by_required = |input: ArgSpec| input.requires(ATTACH); // `ArgSpec::new` is required
    let by_binding = |input: ArgSpec| input.binding().requires(ATTACH);
    type Make = fn(ArgSpec) -> ArgSpec;
    let forms: [(&str, Make, &str); 3] = [
        ("default", by_default, "a `default`"),
        ("required", by_required, "is `required`"),
        ("binding", by_binding, "is a binding"),
    ];
    for (rule, make, words) in forms {
        let gated = || make(ArgSpec::new("attach"));
        for description in [
            Description::new("email-send")
                .verb(Verb::Sink)
                .requires(SEND)
                .input(gated()),
            Description::new("email-send")
                .action(ActionSpec::new(Verb::Sink).requires(SEND).input(gated())),
        ] {
            let (kernel, runs) = kernel_of(description.clone());
            // Even the holder of everything is refused, for the verb concerned, and the
            // sentence names the endpoint, the input and the rule.
            let err = send(&kernel, &["attach"], &Capability::root()).unwrap_err();
            let Error::InvalidArgument { name, detail } = &err else {
                panic!("{rule}: {err:?}");
            };
            assert_eq!(name, "attach");
            assert!(
                detail.contains("`email-send`")
                    && detail.contains("`attach`")
                    && detail.contains(words),
                "{rule}: {detail}"
            );
            assert!(!detail.contains('\n'), "one sentence: {detail}");
            // Without the input too: the description is refused, not the call.
            assert!(send(&kernel, &[], &Capability::root()).is_err(), "{rule}");
            assert_eq!(runs.load(Ordering::SeqCst), 0);
            for capability in [holding(&[SEND]), Capability::root()] {
                assert_undeclared_verbs_refused(&kernel, "urn:email:send", &capability);
            }
            assert_eq!(runs.load(Ordering::SeqCst), 0, "{rule}: undeclared verbs");
            // Meta is not refused as a malformed call: it is the description's own face.
            let meta = block_on(kernel.issue(
                Request::new(Verb::Meta, iri("urn:email:send")),
                &Capability::root(),
            ));
            assert!(
                !matches!(meta, Err(Error::InvalidArgument { .. })),
                "{meta:?}"
            );
            // And the description's own check refuses it where it is authored.
            assert!(description.validate().is_err(), "{rule}");
        }
    }
}

/// A binding is present whenever the template matches, so `requires` on one is the action's
/// authority: the description is refused as malformed, and the endpoint never runs, even
/// for a caller that holds only the action's scope (which the input's scope would not let
/// through if it were enforced, and which an unenforced declaration would let through).
#[test]
fn requires_on_a_binding_is_refused_as_malformed_and_never_run() {
    for description in [
        Description::new("email-send")
            .verb(Verb::Sink)
            .requires(SEND)
            .input(ArgSpec::new("attach").binding().requires(ATTACH)),
        Description::new("email-send").action(
            ActionSpec::new(Verb::Sink)
                .requires(SEND)
                .input(ArgSpec::new("attach").binding().requires(ATTACH)),
        ),
    ] {
        assert!(description.validate().is_err());
        let runs = Arc::new(AtomicUsize::new(0));
        let space = EndpointSpace::new().bind(
            ikigai_core::UriTemplate::parse("urn:email:send:{attach}").unwrap(),
            mailer(description, &runs),
        );
        let kernel = Kernel::new(Arc::new(space));
        for capability in [holding(&[SEND]), holding(&[SEND, ATTACH])] {
            let err = block_on(kernel.issue(
                Request::new(Verb::Sink, iri("urn:email:send:report.pdf")),
                &capability,
            ))
            .unwrap_err();
            let Error::InvalidArgument { name, detail } = &err else {
                panic!("{err:?}");
            };
            assert_eq!(name, "attach");
            assert!(
                detail.contains("`email-send`")
                    && detail.contains("is a binding")
                    && detail.contains("declare the scope on the action"),
                "{detail}"
            );
        }
        // The verbs the endpoint does not declare are refused too, with the same sentence,
        // for a holder of the send scope alone.
        assert_undeclared_verbs_refused(&kernel, "urn:email:send:report.pdf", &holding(&[SEND]));
        assert_eq!(runs.load(Ordering::SeqCst), 0, "the endpoint never runs");
    }
}

#[test]
fn an_undeclared_mutating_verb_needs_the_inputs_scope_too() {
    let (kernel, _) = kernel_of(email_action());
    let delete = |capability: &Capability| {
        block_on(kernel.issue(
            Request::new(Verb::Delete, iri("urn:email:send")),
            capability,
        ))
    };
    let err = delete(&holding(&[SEND])).unwrap_err();
    assert_eq!(err.lacking(), [ATTACH], "{err}");
    delete(&holding(&[SEND, ATTACH])).expect("every scope declared anywhere");
    let description = email_action();
    assert_eq!(description.required_scopes(Verb::Delete), [SEND, ATTACH]);
    assert_eq!(description.required_scopes(Verb::Sink), [SEND]);
    assert_eq!(
        description.required_scopes_for(Verb::Sink, &["attach"]),
        [SEND, ATTACH]
    );
    assert_eq!(
        description.unsatisfied_scopes_for(Verb::Sink, &["attach"], &holding(&[SEND])),
        [ATTACH]
    );
    assert!(description
        .unsatisfied_scopes(Verb::Sink, &holding(&[SEND]))
        .is_empty());
}

#[test]
fn a_stronger_holders_cached_answer_is_never_served_to_a_holder_without_the_scope() {
    let runs = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&runs);
    let read = FnEndpoint::new("read", move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(ok().with_expiry(Expiry::Never))
    })
    .with_description(
        Description::new("read").action(
            ActionSpec::new(Verb::Source)
                .requires("urn:cap:t:read")
                .input(ArgSpec::new("q").optional().requires("urn:cap:t:detail")),
        ),
    );
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new("urn:t:read"), read),
    ));
    let ask = |capability: &Capability| {
        let request = Request::new(Verb::Source, iri("urn:t:read"))
            .with_arg("q", ArgRef::Inline(b"title".to_vec()));
        block_on(kernel.issue(request, capability))
    };
    let strong = holding(&["urn:cap:t:read", "urn:cap:t:detail"]);
    ask(&strong).unwrap();
    ask(&strong).unwrap();
    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "the second call was a cache hit"
    );
    let err = ask(&holding(&["urn:cap:t:read"])).unwrap_err();
    assert_eq!(err.lacking(), ["urn:cap:t:detail"]);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

// validate ───────────────────────────────────────────────────────────────────────

fn validate(kernel: &Kernel, args: &str, capability: &Capability) -> String {
    let request = Request::new(Verb::Source, iri("urn:kernel:validate"))
        .with_arg("endpoint", ArgRef::Inline(b"urn:email:send".to_vec()))
        .with_arg("verb", ArgRef::Inline(b"sink".to_vec()))
        .with_arg("args", ArgRef::Inline(args.as_bytes().to_vec()));
    String::from_utf8(block_on(kernel.issue(request, capability)).unwrap().bytes).unwrap()
}

#[test]
fn validate_refuses_a_gated_input_the_caller_lacks_at_the_inputs_path() {
    let (kernel, _) = kernel_of(email_action());
    let report = validate(&kernel, "to=a&attach=x", &holding(&[SEND]));
    assert!(report.contains("sh:conforms false"), "{report}");
    assert!(
        report.contains(
            "sh:resultMessage \"the capability does not grant `urn:cap:email:attach`, \
             which the input `attach` requires\""
        ),
        "{report}"
    );
    assert!(report.contains(":input:attach>"), "{report}");
    assert!(!report.contains("sourceConstraintComponent"), "{report}");
    let path = report.split("sh:resultPath <").nth(1).expect("a path");
    assert!(
        path.starts_with("urn:ikigai:contract:email-send:sink:b3:"),
        "{path}"
    );
    // The same arguments without the gated input conform.
    let without = validate(&kernel, "to=a", &holding(&[SEND]));
    assert!(without.contains("sh:conforms true"), "{without}");
}

#[test]
fn validate_conforms_iff_the_floor_admits_the_call_for_gated_inputs() {
    let (kernel, _) = kernel_of(email_action());
    let caps = [
        holding(&[]),
        holding(&[SEND]),
        holding(&[ATTACH]),
        holding(&[SEND, ATTACH]),
        Capability::root(),
    ];
    for capability in &caps {
        for given in [&["to"][..], &["to", "attach"][..]] {
            let report = validate(
                &kernel,
                &given
                    .iter()
                    .map(|g| format!("{g}=x"))
                    .collect::<Vec<_>>()
                    .join("&"),
                capability,
            );
            let admitted = !matches!(send(&kernel, given, capability), Err(Error::Denied(_)));
            assert_eq!(
                report.contains("sh:conforms true"),
                admitted,
                "{capability:?} giving {given:?}:\n{report}"
            );
        }
    }
}

// the manifold ───────────────────────────────────────────────────────────────────

fn manifold(kernel: &Kernel, capability: &Capability) -> String {
    let request = Request::new(Verb::Source, iri("urn:kernel:actions"))
        .with_arg("as", ArgRef::Inline(b"text/turtle".to_vec()));
    String::from_utf8(block_on(kernel.issue(request, capability)).unwrap().bytes).unwrap()
}

/// A contract IRI's digest, which differs between a gated and an ungated description.
fn without_digests(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(":b3:") {
        out.push_str(&rest[..at + 4]);
        let tail = &rest[at + 4..];
        let hex = tail.chars().take_while(char::is_ascii_hexdigit).count();
        out.push('#');
        rest = &tail[hex..];
    }
    out.push_str(rest);
    out
}

#[test]
fn the_manifold_shows_a_gated_input_unavailable_to_the_partial_holder() {
    let (kernel, _) = kernel_of(email_action());
    let partial = manifold(&kernel, &holding(&[SEND]));
    assert!(partial.contains("a ik:ActionMatch"), "{partial}");
    let contract = partial
        .split("ik:contract <")
        .nth(1)
        .and_then(|t| t.split('>').next())
        .expect("a contract");
    assert!(
        partial.contains(&format!("ik:unavailableInput <{contract}:input:attach>")),
        "{partial}"
    );
    assert!(
        partial.contains(&format!(
            "<{contract}:input:attach>\n    ik:lacks <{ATTACH}> ."
        )),
        "{partial}"
    );
    // The contract IRI does not depend on the caller.
    let full = manifold(&kernel, &holding(&[SEND, ATTACH]));
    assert!(
        full.contains(&format!("ik:contract <{contract}>")),
        "{full}"
    );
}

#[test]
fn the_full_holders_manifold_is_what_an_ungated_contract_would_say() {
    let (kernel, _) = kernel_of(email_action());
    let full = manifold(&kernel, &holding(&[SEND, ATTACH]));
    assert!(
        !full.contains("unavailableInput") && !full.contains("ik:lacks"),
        "{full}"
    );
    let ungated = Description::new("email-send").action(
        ActionSpec::new(Verb::Sink)
            .requires(SEND)
            .input(ArgSpec::new("to").summary("recipient"))
            .input(
                ArgSpec::new("attach")
                    .summary("a file to attach")
                    .optional(),
            ),
    );
    let (plain, _) = kernel_of(ungated);
    assert_eq!(
        without_digests(&full),
        without_digests(&manifold(&plain, &holding(&[SEND, ATTACH]))),
        "byte for byte, beside the contract's digest"
    );
}

#[test]
fn a_holder_of_neither_scope_is_not_offered_the_action() {
    let (kernel, _) = kernel_of(email_action());
    let none = manifold(&kernel, &holding(&["urn:cap:other"]));
    assert!(
        !none.contains("urn:email:send") && !none.contains("unavailableInput"),
        "{none}"
    );
}

/// A named request that FIXES a gated input gives it on every call, so the input's scopes
/// are its action's own: `urn:kernel:validate` and `urn:kernel:actions` say so for the
/// name, as the floor already refuses every call to it from a caller without the scope.
#[test]
fn a_named_request_that_fixes_a_gated_input_is_offered_and_conforms_only_with_its_scope() {
    let runs = Arc::new(AtomicUsize::new(0));
    let doors =
        EndpointSpace::new().bind(Exact::new("urn:email:send"), mailer(email_action(), &runs));
    let table = AliasTable::new()
        .with_rule(
            TopologyRule::named_request("urn:email:send-report", "urn:email:send")
                .verb(Verb::Sink)
                .fixing(FixedArgument::value("attach", "report.pdf")),
        )
        .unwrap();
    let kernel = Kernel::new(Arc::new(doors)).with_aliases(Arc::new(table));
    let validate_name = |capability: &Capability| {
        let request = Request::new(Verb::Source, iri("urn:kernel:validate"))
            .with_arg(
                "endpoint",
                ArgRef::Inline(b"urn:email:send-report".to_vec()),
            )
            .with_arg("verb", ArgRef::Inline(b"sink".to_vec()))
            .with_arg("args", ArgRef::Inline(b"to=a".to_vec()));
        String::from_utf8(block_on(kernel.issue(request, capability)).unwrap().bytes).unwrap()
    };
    let offered = |capability: &Capability| {
        manifold(&kernel, capability).contains("<urn:ikigai:match:sink:urn:email:send-report>")
    };

    let sender = holding(&[SEND]);
    let report = validate_name(&sender);
    assert!(report.contains("sh:conforms false"), "{report}");
    assert!(
        report.contains("the capability does not grant `urn:cap:email:attach`"),
        "{report}"
    );
    assert!(!offered(&sender), "{}", manifold(&kernel, &sender));
    // The call itself agrees: Denied, and the endpoint is never entered.
    let call = Request::new(Verb::Sink, iri("urn:email:send-report"))
        .with_arg("to", ArgRef::Inline(b"a".to_vec()));
    assert!(matches!(
        block_on(kernel.issue(call, &sender)),
        Err(Error::Denied(_))
    ));
    assert_eq!(runs.load(Ordering::SeqCst), 0);

    let both = holding(&[SEND, ATTACH]);
    let report = validate_name(&both);
    assert!(report.contains("sh:conforms true"), "{report}");
    assert!(offered(&both), "{}", manifold(&kernel, &both));
}

/// `fixed_to` and `requires` on one input are refused, as `default` and `required` are: a
/// fixed input is given on every call, so its scope is the action's. The projection of a
/// named request moves such scopes to its action, so it never produces this declaration.
#[test]
fn an_input_that_is_both_fixed_and_gated_is_refused() {
    let gated = ArgSpec::new("attach")
        .fixed_to("report.pdf")
        .requires(ATTACH);
    for description in [
        Description::new("email-send")
            .verb(Verb::Sink)
            .requires(SEND)
            .input(gated.clone()),
        Description::new("email-send").action(
            ActionSpec::new(Verb::Sink)
                .requires(SEND)
                .input(gated.clone()),
        ),
    ] {
        let Err(Error::InvalidArgument { detail, .. }) = description.validate() else {
            panic!("refused where it is authored");
        };
        assert!(detail.contains("is fixed"), "{detail}");
        let (kernel, runs) = kernel_of(description);
        let err = send(&kernel, &["to"], &Capability::root()).unwrap_err();
        assert!(matches!(err, Error::InvalidArgument { .. }), "{err:?}");
        assert_eq!(runs.load(Ordering::SeqCst), 0);
    }
}

// serialization ──────────────────────────────────────────────────────────────────

#[test]
fn the_field_round_trips_through_json_and_turtle_and_is_absent_when_empty() {
    let arg = ArgSpec::new("attach")
        .optional()
        .requires(ATTACH)
        .requires("urn:cap:x");
    let json = serde_json::to_value(&arg).unwrap();
    assert_eq!(json["requires"], serde_json::json!([ATTACH, "urn:cap:x"]));
    let back: ArgSpec = serde_json::from_value(json).unwrap();
    assert_eq!(back, arg);
    assert!(serde_json::to_value(ArgSpec::new("to"))
        .unwrap()
        .get("requires")
        .is_none());
}

// a name that declares the gated input itself ────────────────────────────────────

/// A name that declares `attach` itself replaces the target's declaration of it, but the
/// target's scopes stay the call's: lifted onto the name's action when the name always gives
/// the input (`required`, a `default`), kept on the input when it is optional. The call,
/// `urn:kernel:validate` and `urn:kernel:actions` agree for a holder without and with the
/// scope.
#[test]
fn a_name_that_declares_the_gated_input_itself_keeps_the_targets_scopes() {
    type Declare = fn() -> ArgSpec;
    let cases: [(&str, Declare, bool); 4] = [
        ("optional", || ArgSpec::new("attach").optional(), false),
        ("required", || ArgSpec::new("attach"), true),
        (
            "default",
            || ArgSpec::new("attach").optional().default_value("a.pdf"),
            true,
        ),
        // An alias rule that states the scope itself too: the union holds it once.
        (
            "alias rule with a default and requires",
            || {
                ArgSpec::new("attach")
                    .optional()
                    .default_value("a.pdf")
                    .requires(ATTACH)
            },
            true,
        ),
    ];
    for (case, declare, always_given) in cases {
        let runs = Arc::new(AtomicUsize::new(0));
        let doors =
            EndpointSpace::new().bind(Exact::new("urn:email:send"), mailer(email_action(), &runs));
        let table = AliasTable::new()
            .with_rule(
                TopologyRule::named_request("urn:email:alias-view", "urn:email:send")
                    .verb(Verb::Sink)
                    .input(declare()),
            )
            .unwrap_or_else(|e| panic!("{case}: {e}"));
        let kernel = Kernel::new(Arc::new(doors)).with_aliases(Arc::new(table));
        let validate_name = |args: &str, capability: &Capability| {
            let request = Request::new(Verb::Source, iri("urn:kernel:validate"))
                .with_arg("endpoint", ArgRef::Inline(b"urn:email:alias-view".to_vec()))
                .with_arg("verb", ArgRef::Inline(b"sink".to_vec()))
                .with_arg("args", ArgRef::Inline(args.as_bytes().to_vec()));
            let report = block_on(kernel.issue(request, capability)).unwrap();
            String::from_utf8(report.bytes).unwrap()
        };
        let call = |given: &[&str], capability: &Capability| {
            let mut request = Request::new(Verb::Sink, iri("urn:email:alias-view"));
            for name in given {
                request = request.with_arg(*name, ArgRef::Inline(b"x".to_vec()));
            }
            block_on(kernel.issue(request, capability))
        };
        let offered = |capability: &Capability| {
            manifold(&kernel, capability).contains("<urn:ikigai:match:sink:urn:email:alias-view>")
        };
        // A required input is the caller's to give; the others are given only by choice.
        let mut checks: Vec<(&[&str], &str)> = if case == "required" {
            vec![(&["to", "attach"], "to=x&attach=x")]
        } else {
            vec![(&["to"], "to=x")]
        };
        if !always_given {
            checks.push((&["to", "attach"], "to=x&attach=x"));
        }
        for capability in [holding(&[SEND]), holding(&[SEND, ATTACH])] {
            let has_scope = capability.satisfies(ATTACH);
            for (given, args) in &checks {
                let outcome = call(given, &capability);
                let denied = matches!(outcome, Err(Error::Denied(_)));
                let report = validate_name(args, &capability);
                assert_eq!(
                    denied,
                    !has_scope && (always_given || given.contains(&"attach")),
                    "{case}: call giving {given:?}, scope {has_scope}"
                );
                assert_eq!(
                    report.contains("sh:conforms true"),
                    !denied,
                    "{case}: validate {args} scope {has_scope}:\n{report}"
                );
            }
            // Offered unless every call is refused (lifted to the action); an optional
            // input stays offered, and the manifold names it unavailable.
            assert_eq!(offered(&capability), has_scope || !always_given, "{case}");
            if !always_given && !has_scope {
                assert!(
                    manifold(&kernel, &capability).contains("ik:unavailableInput"),
                    "{case}"
                );
            }
        }
    }
}
