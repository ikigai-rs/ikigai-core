//! **A forwarding endpoint is described by its TARGET** (ledger #2513, #2065, #2080).
//!
//! A view ([`ResolveAt::Root`](crate::ResolveAt::Root)) and a named request forward every
//! request they get to another name, from the root, under the caller's own capability. Its
//! own [`describe`](crate::Endpoint::describe) cannot say what it forwards to — `describe()`
//! takes no invocation, and the target lives in the root the view is part of — so before
//! this, `Meta` of a view showed a generic forwarder with no inputs and no outputs, the
//! catalog never listed one, and the manifold never offered one. Worse, an engine routing
//! by that empty contract sent `in=hello` to a view as a positional VALUE, which the fail-open
//! rule then handed whole to `in`: `IN=HELLO`, a wrong answer rather than a refusal.
//!
//! So a forwarding endpoint says what it forwards to ([`Endpoint::forwards`]), and the
//! kernel follows it wherever it describes anything, through ONE helper applied at two
//! places: probes (including the fallible catalog and action walks) and the
//! `Meta` arm of the issue path. The projection is the target's contract:
//!
//! - **id**: the bound name (the rule's logical name, or its template);
//! - **verbs**: the bound verb with `Exists`, else the target's; `Meta` always;
//! - **inputs**: the target's for that verb, the fixed ones LISTED and marked
//!   [`fixed`](crate::ArgSpec::fixed) (never omitted: an engine must name them, so a caller
//!   who gives one reaches the refusal), a template's captures as required bindings, and
//!   the binding's declared inputs in place of the target's of the same name;
//! - **capabilities an input adds** ([`ArgSpec::requires`]): the scopes of an input the
//!   name always gives (a fixed one, or a declared one that is `required` or has a
//!   `default`) are LIFTED onto the projected action's own `requires` and cleared from the
//!   input, once each, since the input is present on every call; a name's own declaration
//!   of an input carries the union of its scopes and the target's, so replacing the
//!   target's input never drops a scope; an optional input keeps them on the input;
//! - **outputs, failures, the action's requires, existence sensitivity**: the target's for that verb —
//!   declared = enforced holds transitively, since the forward is checked at the target;
//! - **fallback** (ledger #5555): each walk counts the first forward toward the eight it
//!   follows. The next forwarder keeps its own contract and explains the limit or possible
//!   cycle. A missing target keeps the existing absence sentence, including a peer's
//!   absence (for as long as it stands) and a target hidden from the caller of `Meta`.
//!   When a template target misses the walk's test name, the view keeps its row and says
//!   why the contract could not be read. The walk is incomplete.
//!
//! Computed live from the probe, so it is never staler than the description memo already
//! allows, and that memo is cut by `urn:kernel:bindings` (a target rebind, a dynamic
//! space's swap). The capability floor is NOT projected: the forwarder declares nothing
//! and grants nothing, and the target's floor refuses at the target, as it always did.
//!
//! [`Endpoint::forwards`]: crate::Endpoint::forwards
//! [`Kernel::describe`]: crate::Kernel::describe

use std::sync::Arc;

use async_trait::async_trait;

use crate::alias::{FixedArgument, FixedValue};
use crate::describe::{ArgSpec, Description};
use crate::endpoint::{Endpoint, Invocation};
use crate::error::Result;
use crate::iri::Iri;
use crate::repr::Representation;
use crate::topology::Topology;
use crate::verb::Verb;

/// How many forwards a description follows before it stops: a view onto a view onto … is
/// described through at most this many, and a cycle stops at the same bound.
pub(crate) const MAX_FORWARDS: usize = 8;

/// What a forwarding endpoint forwards to (ledger #2513): what
/// [`Endpoint::forwards`](crate::Endpoint::forwards) answers, and what the kernel reads to
/// describe the endpoint by its target's contract.
///
/// `#[non_exhaustive]`: build one with [`new`](Self::new) and the builders.
///
/// ```
/// use ikigai_core::{FixedArgument, Forward, Iri, Verb};
///
/// let forward = Forward::new("urn:example:count", Iri::parse("urn:example:sparql").unwrap())
///     .verb(Verb::Source)
///     .fixing(FixedArgument::value("graph", "urn:example:graph"));
/// assert_eq!(forward.target.as_str(), "urn:example:sparql");
/// assert_eq!(forward.fixed[0].value.to_string(), "urn:example:graph");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Forward {
    /// The name the forwarder is bound under: an exact name, or a URI template. The
    /// projected description's id.
    pub name: String,
    /// The name it forwards to.
    pub target: Iri,
    /// The target name carries part of the name asked for: a template's captures, or the
    /// rest of a name under a prefix. A template view can also forward to a fixed name,
    /// using captures only as arguments.
    pub(crate) target_from_captures: bool,
    /// The one verb it forwards beside `Exists`, or `None` for every verb.
    pub verb: Option<Verb>,
    /// The arguments it fixes, in the order it applies them. A capture names a variable
    /// of [`name`](Self::name)'s template.
    pub fixed: Vec<FixedArgument>,
    /// The variables its template name captures, in order: required bindings of the
    /// projected contract.
    pub captures: Vec<String>,
    /// The inputs it declares itself: the caller's to give, defaults filled.
    pub inputs: Vec<ArgSpec>,
}

impl Forward {
    /// A forward of every verb from `name` to `target`, fixing nothing.
    pub fn new(name: impl Into<String>, target: Iri) -> Self {
        Forward {
            name: name.into(),
            target,
            target_from_captures: false,
            verb: None,
            fixed: Vec::new(),
            captures: Vec::new(),
            inputs: Vec::new(),
        }
    }

    /// Bind the one verb forwarded (builder).
    pub fn verb(mut self, verb: Verb) -> Self {
        self.verb = Some(verb);
        self
    }

    /// Fix one argument (builder).
    pub fn fixing(mut self, argument: FixedArgument) -> Self {
        self.fixed.push(argument);
        self
    }

    /// Name a variable the bound name's template captures (builder).
    pub fn capturing(mut self, var: impl Into<String>) -> Self {
        self.captures.push(var.into());
        self
    }

    /// Declare one input of the name itself (builder).
    pub fn input(mut self, input: ArgSpec) -> Self {
        self.inputs.push(input);
        self
    }
}

/// Why the forwarder speaks for itself.
#[derive(Clone, Copy)]
pub(crate) enum NoTarget {
    Missing,
    TooManyForwards,
    Unprobeable,
}

/// Charge the forward before resolving its target, including the very first one.
pub(crate) fn after_forward(remaining: usize) -> std::result::Result<usize, NoTarget> {
    remaining.checked_sub(1).ok_or(NoTarget::TooManyForwards)
}

/// The target's projected contract, or the forwarder's own with the reason.
pub(crate) fn project(
    forward: &Forward,
    mut own: Description,
    target: std::result::Result<Description, NoTarget>,
) -> Description {
    let target = match target {
        Ok(target) => target,
        Err(reason) => {
            own.forward_target = Some(forward.target.clone());
            own.forward_verb = forward.verb;
            let why = match reason {
                NoTarget::Missing => {
                    format!("Its target <{}> resolves to nothing here", forward.target)
                }
                NoTarget::TooManyForwards => {
                    format!("The chain is longer than {MAX_FORWARDS} forwards or contains a cycle")
                }
                NoTarget::Unprobeable => format!(
                    "The test name <{}> could not be used to read the target's contract",
                    forward.target
                ),
            };
            own.summary
                .push_str(&format!(" {why}, so this is the forwarder's own contract."));
            return own;
        }
    };
    let fixed_names: Vec<&str> = forward.fixed.iter().map(|a| a.name.as_str()).collect();
    let mut words: Vec<String> = Vec::new();
    for argument in &forward.fixed {
        words.push(format!("{}={}", argument.name, argument.value));
    }
    let verb = forward.verb.map_or(String::new(), |v| format!("{v:?} "));
    let mut summary = format!(
        "{} = {verb}{}{}{}",
        forward.name,
        forward.target.as_str(),
        if words.is_empty() { "" } else { " " },
        words.join(" ")
    );
    if !target.summary.is_empty() {
        summary.push_str(". ");
        summary.push_str(&target.summary);
    }
    let title = if target.title.is_empty() {
        forward.name.clone()
    } else {
        target.title.clone()
    };
    let mut description = Description::new(forward.name.clone())
        .title(title)
        .summary(summary);
    description.forward_target = Some(forward.target.clone());
    description.forward_verb = forward.verb;
    let specs = target.action_specs();
    let verbs: Vec<Verb> = match forward.verb {
        Some(bound) => vec![bound, Verb::Exists],
        None => specs
            .iter()
            .map(|s| s.verb)
            .filter(|v| *v != Verb::Meta)
            .collect(),
    };
    for verb in verbs {
        // An undeclared `Exists` runs what a reader runs (the floor's table), so it is
        // described by the target's `Source`.
        let Some(mut spec) = specs.iter().find(|s| s.verb == verb).cloned().or_else(|| {
            (verb == Verb::Exists)
                .then(|| specs.iter().find(|s| s.verb == Verb::Source).cloned())
                .flatten()
        }) else {
            continue;
        };
        spec.verb = verb;
        // The forwarder does not declare the target's sharing level (ledger #5016): the
        // kernel keys the forwarder itself per capability, and the target's own entry is
        // the shared one. Saying it here would give the forwarder the shared contract IRI
        // for a behavior it does not have.
        spec.sharing = None;
        if verb != Verb::Source {
            spec.append_only = false;
        }
        for argument in &forward.fixed {
            // A fixed input is given on every call, so the scopes it adds are the
            // projected action's own (ledger #4814): lifted, once each, after the action's.
            if let Some(input) = spec.inputs.iter_mut().find(|i| i.name == argument.name) {
                for scope in std::mem::take(&mut input.requires) {
                    if !spec.requires.contains(&scope) {
                        spec.requires.push(scope);
                    }
                }
            }
            // A capture whose name is its own variable is stated once: as the binding.
            if matches!(&argument.value, FixedValue::Capture(var) if *var == argument.name) {
                continue;
            }
            let spelled = argument.value.to_string();
            match spec.inputs.iter_mut().find(|i| i.name == argument.name) {
                Some(input) => {
                    input.fixed = Some(spelled);
                    input.required = false;
                    // A default would invite a caller to think it applies.
                    input.default = None;
                }
                None => spec
                    .inputs
                    .push(ArgSpec::new(argument.name.clone()).fixed_to(spelled)),
            }
        }
        for var in &forward.captures {
            spec.inputs.retain(|i| i.name != *var);
            spec.inputs.push(
                ArgSpec::new(var.clone())
                    .binding()
                    .summary(format!("captured by the name {}", forward.name)),
            );
        }
        for declared in &forward.inputs {
            // The name's own declaration of an input replaces the target's, but the scopes
            // the target's adds are still the call's (declared = enforced): the projected
            // input's are the union of the name's and the target's, once each.
            let mut input = declared.clone();
            if let Some(target_input) = spec.inputs.iter().find(|i| i.name == input.name) {
                for scope in &target_input.requires {
                    if !input.requires.contains(scope) {
                        input.requires.push(scope.clone());
                    }
                }
            }
            spec.inputs.retain(|i| i.name != input.name);
            // An input the caller always supplies or never chooses (`required`, a
            // `default`, fixed) is given on every call, so its scopes are the projected
            // action's own: lifted off the input, as for a fixed one.
            if input.required || input.default.is_some() || input.fixed.is_some() {
                for scope in std::mem::take(&mut input.requires) {
                    if !spec.requires.contains(&scope) {
                        spec.requires.push(scope);
                    }
                }
            }
            spec.inputs.push(input);
        }
        // A relation between inputs one of which the binding fixes no longer holds for
        // the caller, who gives none of the fixed ones: it is left out, never misstated.
        spec.groups
            .retain(|g| !g.members.iter().any(|m| fixed_names.contains(&m.as_str())));
        description = description.verb(verb).action(spec);
    }
    description = description.verb(Verb::Meta);
    description.outputs = target.outputs;
    description.existence_sensitive = target.existence_sensitive;
    description.contract_caching = own
        .contract_caching
        .most_restrictive(target.contract_caching);
    description
}

/// A forwarder, described by its projection: what a walk that describes it hands on in
/// place of the forwarder itself. Everything else is the forwarder's.
pub(crate) struct Projected {
    pub(crate) inner: Arc<dyn Endpoint>,
    pub(crate) description: Description,
}

#[async_trait]
impl Endpoint for Projected {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        self.inner.invoke(inv).await
    }

    async fn invoke_body(&self, inv: &Invocation<'_>) -> Result<Representation<crate::Body>> {
        self.inner.invoke_body(inv).await
    }

    fn name(&self) -> &str {
        self.inner.name()
    }

    fn describe(&self) -> Description {
        self.description.clone()
    }

    fn describe_outcome(&self) -> crate::DescribeOutcome {
        self.inner
            .describe_outcome()
            .map(|_| self.description.clone())
    }

    fn forwards(&self) -> Option<Forward> {
        self.inner.forwards()
    }

    fn meta_failure(&self) -> Option<crate::Error> {
        self.inner.meta_failure()
    }

    fn checks_arguments_remotely(&self) -> bool {
        self.inner.checks_arguments_remotely()
    }

    fn confinement(&self) -> Option<Topology> {
        self.inner.confinement()
    }
}
