//! Compute the handler capability vectors through the kernel (ledger #4393).
//! Regenerate with `cargo test -p ikigai-vocab --test handler_capability_vectors -- --ignored`.

use futures::executor::block_on;
use ikigai_core::{
    ArgRef, Capability, Description, EndpointSpace, Error, Exact, FnEndpoint, Iri, Kernel,
    ReprType, Representation, Request, Verb,
};
use serde_json::{json, Map, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

const PREFIX: &str = "urn:cap:docs:read:";
const FLOOR: &str = "urn:cap:docs:read:*";
const TARGET: &str = "urn:vector:handler";
const CASES: &str = include_str!("vectors/handler_capability_cases.json");
const VECTORS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/vectors/handler_capability_vectors.json"
);

fn capability(value: &Value) -> Capability {
    if value.is_null() {
        Capability::root()
    } else {
        Capability::scoped(
            value
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned()),
        )
    }
}

fn scopes(cap: &Capability) -> Option<Vec<String>> {
    cap.scopes().map(|s| s.iter().cloned().collect())
}

// Compare nonempty slash-separated components without resolving the path.
fn allowed(cap: &Capability, path: &str) -> bool {
    if cap.is_root() {
        return true;
    }
    let names: Vec<_> = path.split('/').filter(|part| !part.is_empty()).collect();
    if names.iter().any(|&part| matches!(part, "." | "..")) {
        return false;
    }
    let mut best: Option<(usize, bool)> = None;
    for scope in cap.scopes().unwrap() {
        if let Some(rule) = scope.strip_prefix(PREFIX) {
            let deny = rule.starts_with('-');
            let parts: Vec<_> = rule
                .trim_start_matches('-')
                .split('/')
                .filter(|part| !part.is_empty())
                .collect();
            if names.starts_with(&parts) {
                let candidate = (parts.len(), deny);
                if best.is_none_or(|old| candidate > old) {
                    best = Some(candidate);
                }
            }
        }
    }
    matches!(best, Some((_, false)))
}

fn run(cap: &Capability, mode: &str, arg: &str) -> (Result<Value, Error>, bool) {
    let entered = Arc::new(AtomicBool::new(false));
    let seen = entered.clone();
    let is_rule = mode == "rules";
    let mode = mode.to_owned();
    let endpoint = FnEndpoint::new("handler-vector", move |inv| {
        seen.store(true, Ordering::SeqCst);
        let arg = inv.inline_str("arg")?;
        let output = match mode.as_str() {
            "sees" => json!(scopes(inv.capability)),
            "under" => json!(scopes(inv.capability)
                .unwrap_or_default()
                .into_iter()
                .filter(|s| s.starts_with(arg))
                .collect::<Vec<_>>()),
            "rules" if allowed(inv.capability, arg) => json!("resolved"),
            "rules" => {
                return Err(Error::Denied(
                    format!("capability does not grant `read` on `{arg}`").into(),
                ))
            }
            _ => unreachable!(),
        };
        Ok(Representation::new(
            ReprType::new("application/json"),
            serde_json::to_vec(&output).unwrap(),
        ))
    });
    let description = Description::new("handler-vector").verb(Verb::Source);
    let endpoint = endpoint.with_description(if is_rule {
        description.requires(FLOOR)
    } else {
        description
    });
    let kernel = Kernel::new(Arc::new(
        EndpointSpace::new().bind(Exact::new(TARGET), endpoint),
    ));
    let request = Request::new(Verb::Source, Iri::parse(TARGET).unwrap())
        .with_arg("arg", ArgRef::Inline(arg.as_bytes().to_vec()));
    let result =
        block_on(kernel.issue(request, cap)).map(|r| serde_json::from_slice(&r.bytes).unwrap());
    (result, entered.load(Ordering::SeqCst))
}

fn sorted(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(k, v)| (k, sorted(v)))
                    .collect::<Map<_, _>>(),
            )
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}

fn compute() -> String {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let mut doc = json!({"about": "Handler capability vectors computed by ikigai-core through a kernel; null capability or sees means root. See handler_capability_cases.json and handler_capability_vectors.rs.", "acl": {"prefix": PREFIX, "floor": FLOOR}, "sees": [], "under": [], "rules": []});
    for section in ["sees", "under", "rules"] {
        for case in cases[section].as_array().unwrap() {
            let mut row = case.clone();
            let cap = if section == "sees" && case["call"] == "Issue" {
                Capability::root()
            } else {
                capability(&case["capability"])
            };
            let arg = match section {
                "under" => case["prefix"].as_str().unwrap(),
                "rules" => case["path"].as_str().unwrap(),
                _ => "",
            };
            let (result, entered) = run(&cap, section, arg);
            if section == "rules" {
                row["expect"] = match result {
                    Ok(value) => {
                        assert!(entered);
                        json!({"resolved": value})
                    }
                    Err(Error::Denied(denial)) if entered => {
                        json!({"denied": denial.into_message()})
                    }
                    Err(e @ Error::Denied(_)) => json!({"floor": e.lacking(), "entered": entered}),
                    Err(e) => panic!("unexpected kernel result: {e:?}"),
                };
            } else {
                assert!(entered);
                row[section] = result.unwrap();
            }
            doc[section].as_array_mut().unwrap().push(row);
        }
    }
    let mut out = serde_json::to_string_pretty(&sorted(doc)).unwrap();
    out.push('\n');
    out
}

#[test]
fn reference_rule_is_observed_through_the_kernel() {
    let cap = capability(&json!([
        "urn:cap:docs:read:/home",
        "urn:cap:docs:read:-/home/secret"
    ]));
    assert_eq!(run(&cap, "rules", "/home/a").0.unwrap(), json!("resolved"));
    assert!(matches!(
        run(&cap, "rules", "/home/secret/key").0,
        Err(Error::Denied(_))
    ));
    assert!(matches!(
        run(&cap, "rules", "/home2/a"),
        (Err(Error::Denied(_)), true)
    ));
    let tied = capability(&json!([
        "urn:cap:docs:read:/home",
        "urn:cap:docs:read:-/home"
    ]));
    assert!(matches!(
        run(&tied, "rules", "/home/a"),
        (Err(Error::Denied(_)), true)
    ));
    assert_eq!(
        run(&Capability::root(), "rules", "/home/a").0.unwrap(),
        json!("resolved")
    );
    let exclusion = capability(&json!(["urn:cap:docs:read:-/home"]));
    assert!(matches!(
        run(&exclusion, "rules", "/home/a"),
        (Err(Error::Denied(_)), true)
    ));
    assert!(matches!(
        run(&capability(&json!(["urn:cap:other"])), "rules", "/home/a"),
        (Err(Error::Denied(_)), false)
    ));
}

#[test]
fn parent_components_cannot_escape_a_grant_or_bypass_an_exclusion() {
    let cap = capability(&json!([
        "urn:cap:docs:read:/home",
        "urn:cap:docs:read:-/home/secret"
    ]));
    let paths = ["/home/../etc/passwd", "/home/x/../secret/key"];
    let results = paths.map(|path| run(&cap, "rules", path));
    assert!(
        results
            .iter()
            .all(|result| matches!(result, (Err(Error::Denied(_)), true))),
        "{results:?}"
    );
}

#[test]
fn shared_handler_capability_vectors_match_core() {
    let committed = std::fs::read_to_string(VECTORS).unwrap_or_default();
    assert_eq!(
        committed,
        compute(),
        "regenerate handler capability vectors with the ignored test"
    );
}

#[test]
#[ignore = "writes handler_capability_vectors.json"]
fn regenerate_handler_capability_vectors() {
    std::fs::write(VECTORS, compute()).unwrap();
}
