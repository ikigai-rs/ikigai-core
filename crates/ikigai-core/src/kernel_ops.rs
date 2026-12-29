//! The kernel's own operations, as self-describing resources.
//!
//! `urn:kernel:*` is resolved *intrinsically* — [`Kernel::issue`](crate::Kernel::issue)
//! intercepts the prefix before the root space, which therefore never binds those
//! names. That is correct for dispatch and was wrong for **description**: the root
//! space is what every `entries → Meta → describe` walk enumerates, so the catalog,
//! the action manifold, describe-by-id and `urn:kernel:validate` all listed every
//! endpoint in the system except the kernel's own. The resources that make everything
//! else legible were the ones the system could not describe — `ikigai -c list`
//! returned 266 bindings and not one `urn:kernel:`.
//!
//! This module closes that by giving each operation a real [`Description`] and
//! wrapping them in a [`Space`] the kernel composes IN FRONT OF its root **for
//! description only** ([`Kernel::described`](crate::Kernel)). Dispatch is untouched:
//! `urn:kernel:*` still never reaches a space on the issue path, and [`KernelOp`]
//! refuses invocation precisely so that a future refactor which *did* route through
//! here would fail loudly instead of silently answering nothing.
//!
//! ## Declared = enforced, mechanically
//!
//! Each description's `requires` is the same scope its arm in
//! [`Kernel::issue_kernel`](crate::Kernel) passes to `require_cap`, and the kernel
//! gates on the declaration itself before dispatching, so a declaration cannot
//! over-offer. The converse — an arm enforcing a scope nobody declared — is what
//! `kernel_ops_declare_exactly_what_they_enforce` in `kernel.rs` pins.
//!
//! [`Verb::Meta`] is deliberately absent from every `requires`: `action_specs()`
//! filters Meta out (it is universal, never a selectable action), so describing a
//! kernel operation is ungated exactly as `describe urn:kernel:actions` has always
//! been. Reading a description discloses nothing the crate documentation does not.

use std::sync::Arc;

use async_trait::async_trait;

use crate::describe::{ActionSpec, ArgSpec, Description, InputGroup, ListSeparator, ValueNote};
use crate::endpoint::{Endpoint, Invocation};
use crate::error::{Error, Result};
use crate::grammar::Bindings;
use crate::kernel::KERNEL_NS;
use crate::repr::Representation;
use crate::request::Request;
use crate::space::{Resolution, Resolved, Scope, Space, SpaceEntry};
use crate::verb::Verb;

const TEXT_PLAIN_UTF8: &str = "text/plain;charset=utf-8";
const TEXT_TURTLE: &str = "text/turtle";

/// The capability gating the kernel's introspection operations.
const CAP_INSPECT: &str = "urn:cap:kernel:inspect";
/// The capability gating thread-cutting.
const CAP_CUT: &str = "urn:cap:kernel:cut";

/// Every operation the kernel serves under `urn:kernel:`, in listing order. The
/// single source of truth for what the kernel can be asked — enumerating the
/// namespace, not a hand-kept parallel list.
pub(crate) const OPS: &[&str] = &[
    "actions",
    "aliases",
    "cache",
    "cached",
    "catalog",
    "clock",
    "constraint",
    "cut",
    "dependents",
    "explain",
    "grant",
    "listener",
    "listener:id:{id}",
    "scheduler",
    "threads",
    "topology",
    "uncached",
    "validate",
];

/// Whether `op`'s answer is a function of the resolution chain it is asked in.
/// Every kernel operation is resolved ahead of the chain and answers the same in
/// any chain — keyed with scope `0` — except the topology, whose subject IS the
/// chain (corridors innermost first, then the root unless severed), so its entry
/// is keyed by the chain's fingerprint like any scoped resolution.
pub(crate) fn depends_on_chain(op: &str) -> bool {
    // The explanation walks the asker's chain too: what declines and what answers
    // is a property of the chain the name would be resolved in. So does `validate`
    // by `endpoint=`: the door it checks is the one the chain resolves (ledger #28).
    // And the clock: its subject is the chain's innermost temporal corridor (ledger
    // #4856). `grant` is not here: it is a function of the ISSUER, not of the chain, and
    // is keyed by the issuer's grant instead (`Kernel::answer_kernel_op`).
    op == "topology" || op == "explain" || op == "validate" || op == "clock"
}

/// The self-description of one kernel operation, or `None` for a name the kernel
/// does not serve.
pub(crate) fn description(op: &str) -> Option<Description> {
    Some(match op {
        "actions" => actions(),
        "aliases" => aliases(),
        "cache" => cache(),
        "cached" => cached(),
        "catalog" => catalog(),
        "clock" => clock(),
        "constraint" => constraint(),
        "cut" => cut(),
        "dependents" => dependents(),
        "explain" => explain(),
        "grant" => grant(),
        "listener" => listener(),
        op if op.starts_with("listener:id:") => listener_id(),
        "scheduler" => scheduler(),
        "threads" => threads(),
        "topology" => topology(),
        "uncached" => uncached(),
        "validate" => validate(),
        _ => return None,
    })
}

/// The capability scopes invoking `op` with `verb` requires, per its declaration.
/// Empty for an undeclared (op, verb) pair — including every `Meta`, which
/// `action_specs()` excludes by design.
pub(crate) fn required_scopes(op: &str, verb: Verb) -> Vec<String> {
    description(op)
        .map(|d| {
            d.action_specs()
                .into_iter()
                .filter(|spec| spec.verb == verb)
                .flat_map(|spec| spec.requires)
                .collect()
        })
        .unwrap_or_default()
}

/// Shared by the action contract and the kernel's direct request validation.
pub(crate) fn action_match_arg() -> ArgSpec {
    ArgSpec::new("match")
        .summary("include input-free actions by default, or return only fitted matches")
        .one_of(["all", "fitted"])
        .value("fitted", ValueNote::new().needs(["types"]))
        .default_value("all")
}

/// The description of `urn:kernel:actions` — the capability-scoped action manifold.
/// Declares `types` so the engine routes `types=` (it only names *declared* inputs)
/// and `describe urn:kernel:actions` works, surfacing typed action-selection like any
/// bound endpoint.
fn actions() -> Description {
    Description::new("kernel-actions")
        .title("Action selection")
        .summary(
            "With `types`, the default lists fitted matches first (actions with at least one \
             required input and all required inputs satisfied by those classes), then actions \
             that need no inputs. If nothing fits, return no matches. Use `match=fitted` with \
             at least one class in `types` to return only fitted matches. Without `types`, the \
             default lists all actions allowed by the other filters. The text face lists one \
             endpoint per line.",
        )
        .verb(Verb::Source)
        .verb(Verb::Meta)
        .input(
            ArgSpec::new("types")
                .summary("present RDF class IRIs, comma- or space-separated")
                .optional()
                .list(ListSeparator::CommaOrWhitespace),
        )
        .input(
            ArgSpec::new("verb")
                .summary("only actions answering this verb")
                .one_of(["source", "sink", "exists", "delete"])
                .optional(),
        )
        .input(
            ArgSpec::new("want")
                .summary("only actions that can produce this media type")
                .optional(),
        )
        .input(action_match_arg())
        .input(
            ArgSpec::new("as")
                .summary("response face")
                .one_of(["text/plain", TEXT_TURTLE])
                .default_value("text/plain"),
        )
        .output(TEXT_PLAIN_UTF8)
        .output(TEXT_TURTLE)
}

/// The description of `urn:kernel:validate` — stage four of the selection funnel.
fn validate() -> Description {
    Description::new("kernel-validate")
        .title("Validate a proposed invocation")
        .summary(
            "Stage four of the selection funnel: check a proposed invocation against the \
             action's declared contract BEFORE firing it — required inputs present, one_of \
             respected, XSD scalars plausible, input groups and dependencies held, no unknown \
             arguments, and the ambient \
             capability satisfying the action's requires. The answer is a SHACL validation \
             report: violations are data, and sh:resultPath joins each one back to the \
             catalog's input node.",
        )
        .verb(Verb::Source)
        .verb(Verb::Meta)
        .input(
            ArgSpec::new("action")
                .summary(
                    "the action: a match IRI from urn:kernel:actions \
                     (urn:ikigai:match:<verb>:<door>), a contract IRI \
                     (urn:ikigai:contract:<id>:<verb>:b3:<hex>), or the older catalog \
                     action IRI (urn:ikigai:endpoint:<id>:action:<verb>)",
                )
                .optional(),
        )
        .input(
            ArgSpec::new("endpoint")
                .summary("alternative: the bound endpoint IRI, with verb=")
                .optional()
                .needs(["verb"]),
        )
        .input(
            ArgSpec::new("verb")
                .summary("the verb, when addressing by endpoint=")
                .one_of(["source", "sink", "exists", "delete"])
                .optional(),
        )
        .input(
            ArgSpec::new("args")
                .summary("the proposed arguments: key=value pairs joined with & (or newlines)")
                .optional(),
        )
        .group(InputGroup::exactly_one(["action", "endpoint"]))
        .input(single_face("text/turtle"))
        .output(TEXT_TURTLE)
}

/// The description of `urn:kernel:catalog` — every bound endpoint's `describe()` as
/// one RDF graph.
fn catalog() -> Description {
    Description::new("kernel-catalog")
        .title("Endpoint catalog")
        .summary(
            "Every bound endpoint's self-description as one Turtle graph — the kernel made \
             queryable about itself with SPARQL, and renderable to HTML by transreption. \
             Says what EXISTS, for a caller with inspect authority; `urn:kernel:actions` is \
             the capability-scoped answer to what you MAY DO. An endpoint is named by its \
             description id (urn:ikigai:endpoint:{id}), not by the IRI it is bound at, so \
             searching this graph for a resolvable IRI finds an endpoint only when its id \
             happens to contain that IRI; the doors are in `urn:kernel:actions` (each match \
             IRI carries its pattern) and `urn:kernel:topology` (ik:pattern). Each distinct \
             description is rendered once; when different descriptions share an id, their \
             contracts stay separate and the shared endpoint node carries an rdfs:comment \
             saying its own triples are their union.",
        )
        .verb(Verb::Source)
        .verb(Verb::Meta)
        .requires(CAP_INSPECT)
        .input(single_face("text/turtle"))
        .output(TEXT_TURTLE)
}

/// The description of `urn:kernel:listener` — create and list listener resources.
fn listener() -> Description {
    Description::new("kernel-listener")
        .title("Listeners")
        .summary(format!(
            "Wait for a change instead of polling. Sink creates a listener for the threads named \
             by exact= and prefix= (comma- or space-separated) and answers its IRI, \
             urn:kernel:listener:id:{{id}}. A listener hears what its creator's capability may \
             hear: root every matching cut, any other capability only cuts of threads its own \
             cached reads rest on. At most {} listeners per scope set, {} in the kernel and \
             {} names per listener, at most {} bytes per name; one not drained for {} seconds is reclaimed at the next \
             create on a kernel with a clock. Source lists the caller's own listener IRIs, one per line.",
            crate::listener::LISTENERS_PER_CAPABILITY, crate::listener::MAX_LISTENERS,
            crate::listener::MAX_LISTENER_NAMES, crate::listener::MAX_LISTENER_NAME_LEN, crate::listener::LISTENER_IDLE_SECS,
        ))
        .action(
            ActionSpec::new(Verb::Source)
                .summary("list the caller's own listener IRIs, one per line")
                .input(single_face("text/plain"))
                .requires(crate::listen::CAP_LISTEN)
                .output(TEXT_PLAIN_UTF8)
                .refuses_undeclared(),
        )
        .action(
            ActionSpec::new(Verb::Sink)
                .summary("create a listener and answer its IRI")
                .requires(crate::listen::CAP_LISTEN)
                .input(
                    ArgSpec::new("exact")
                        .summary("thread names to hear exactly, comma- or space-separated; a name containing a comma cannot be selected exactly")
                        .class("http://www.w3.org/2001/XMLSchema#string")
                        .optional()
                        .list(ListSeparator::CommaOrWhitespace),
                )
                .input(
                    ArgSpec::new("prefix")
                        .summary("thread-name prefixes to hear, comma- or space-separated")
                        .class("http://www.w3.org/2001/XMLSchema#string")
                        .optional()
                        .list(ListSeparator::CommaOrWhitespace),
                )
                .input(listener_blank_content())
                .input(single_face("text/plain"))
                .group(InputGroup::at_least_one(["exact", "prefix"]))
                .output(TEXT_PLAIN_UTF8)
                .refuses_undeclared(),
        )
        .verb(Verb::Meta)
        .requires(crate::listen::CAP_LISTEN)
}

fn listener_blank_content() -> ArgSpec {
    ArgSpec::new("content")
        .summary("ignored when blank")
        .one_of([""])
        .optional()
}

/// The description of `urn:kernel:listener:id:{id}` — drain or delete one listener.
fn listener_id() -> Description {
    Description::new("kernel-listener-id")
        .title("One listener")
        .summary(
            "Source drains the listener: a `cuts N` line, a `dropped N` line, then one \
             `cut {sequence} {thread}` line per cut. With wait={s} (at most 60) it waits up \
             to s seconds for a cut, and answers `cuts 0` if that wait elapses. If the run's \
             deadline ends the wait, it answers a `timeout:` error without draining cuts. A cut is a hint, \
             never proof: read again after every drain, a `cuts 0` deadline included, because \
             a cut that lands while a re-read computes is not heard; re-read everything \
             when dropped is not 0. Delivery is at most once: a drain whose answer is lost \
             loses its cuts. Delete removes the listener. The id is not a bearer token: a \
             drain or delete is allowed only to a caller whose scope set equals the \
             creator's, so every caller with that scope set shares the listener, its bound \
             and its revocation; the grant is checked again at every drain. Listeners do \
             not survive a kernel restart.",
        )
        .action(
            ActionSpec::new(Verb::Source)
                .requires(crate::listen::CAP_LISTEN)
                .input(
                    ArgSpec::new("id")
                        .class("http://www.w3.org/2001/XMLSchema#string")
                        .binding(),
                )
                .input(
                    ArgSpec::new("wait")
                        .summary("decimal seconds from 0 to 60, without a sign or leading zeroes; surrounding whitespace is ignored and 0 drains at once")
                        .class("http://www.w3.org/2001/XMLSchema#integer")
                        .one_of(
                            (0..=crate::listener::MAX_LISTENER_WAIT_SECS).map(|n| n.to_string()),
                        )
                        .default_value("0"),
                )
                .input(single_face("text/plain"))
                .output(TEXT_PLAIN_UTF8)
                .refuses_undeclared(),
        )
        .action(
            ActionSpec::new(Verb::Delete)
                .requires(crate::listen::CAP_LISTEN)
                .input(
                    ArgSpec::new("id")
                        .class("http://www.w3.org/2001/XMLSchema#string")
                        .binding(),
                )
                .input(listener_blank_content())
                .input(single_face("text/plain"))
                .output(TEXT_PLAIN_UTF8)
                .refuses_undeclared(),
        )
        .verb(Verb::Meta)
        .requires(crate::listen::CAP_LISTEN)
}

/// The description of `urn:kernel:dependents` — what a cut would recompute.
fn dependents() -> Description {
    Description::new("kernel-dependents")
        .title("What a cut would recompute")
        .summary(
            "The cached entries hanging from one golden thread that a read would be served \
             from right now — exactly what cutting it would make stale, so the next read of \
             each recomputes it. One line per entry, as `urn:kernel:cache` prints it, after \
             how many times the thread has been cut. An entry already stale (cut by another \
             thread, or expired) is not listed: it recomputes whatever happens to this one. \
             Read-only — it evicts nothing and counts no hit — and live, so never cached.",
        )
        .verb(Verb::Source)
        .verb(Verb::Meta)
        .requires(CAP_INSPECT)
        .input(ArgSpec::new("thread").summary(
            "the golden thread, by name: a resource's IRI (every cacheable read hangs from \
             its own target), or `urn:kernel:bindings`",
        ))
        .input(face())
        .output(TEXT_PLAIN_UTF8)
        .output(TEXT_TURTLE)
}

/// The `as` input of an operation with only one response face. Declaring it
/// lets callers route an explicit face through the same contract as other inputs.
fn single_face(media_type: &str) -> ArgSpec {
    ArgSpec::new("as")
        .summary("response face")
        .one_of([media_type])
        .default_value(media_type)
}

/// The `as` input of an operation with a text face and a Turtle face.
fn face() -> ArgSpec {
    ArgSpec::new("as")
        .summary("response face")
        .one_of(["text/plain", TEXT_TURTLE])
        .default_value("text/plain")
}

/// The description of `urn:kernel:explain` — a dry run of resolution.
fn explain() -> Description {
    Description::new("kernel-explain")
        .title("Explain a resolution")
        .summary(
            "A dry run of resolving `target` with `verb`, in the asker's chain, without \
             invoking anything: the kernel's own rewrites that would fire and onto what; each \
             member of the chain in the order it is consulted, and whether it would answer, \
             decline, limit the name or be passed by (a member that reports no structure is \
             marked opaque — what happens inside it cannot be shown); the endpoint that would \
             answer, its grammar bindings and the door it is bound at; the capability scopes \
             its declaration requires for that verb, and which of them the capability lacks \
             (the scopes a real request would be Denied for); and what decides cacheability. \
             Answered for the asker's capability, or for `scopes`, attenuated from it and \
             never wider. Says WHAT each space did, not why it declined. Cacheable under \
             `urn:kernel:bindings`, per capability and chain.",
        )
        .verb(Verb::Source)
        .verb(Verb::Meta)
        .requires(CAP_INSPECT)
        .input(ArgSpec::new("target").summary("the IRI whose resolution to explain"))
        .input(
            ArgSpec::new("verb")
                .summary("the verb of the explained request")
                .one_of(["source", "sink", "exists", "delete", "meta"])
                .default_value("source"),
        )
        .input(
            ArgSpec::new("scopes")
                .summary(
                    "answer for a capability attenuated from the asker's to these scopes \
                     (comma- or space-separated); a scope the asker does not hold is refused",
                )
                .optional()
                .list(ListSeparator::CommaOrWhitespace),
        )
        .input(
            ArgSpec::new("arguments")
                .summary(
                    "the arguments the explained request would carry, each `name` or \
                     `name=value` (comma- or space-separated; `content=` is a blank content): \
                     the text face says which of them the action does not accept and what \
                     this kernel would do with them (refuse, note as `undeclared`, or ignore)",
                )
                .optional()
                .list(ListSeparator::CommaOrWhitespace),
        )
        .input(face())
        .output(TEXT_PLAIN_UTF8)
        .output(TEXT_TURTLE)
}

/// The description of `urn:kernel:topology` — the arrangement as a resource.
fn topology() -> Description {
    Description::new("kernel-topology")
        .title("Resolution topology")
        .summary(
            "The arrangement resolution walks, as one Turtle graph: the chain this request \
             is resolved in (its corridors innermost first, then the root unless severed), \
             entered at the ik:Chain node urn:ikigai:chain:root for the empty chain and \
             urn:ikigai:chain:{fingerprint} (sixteen hex digits) otherwise, \
             each space as an ik:Fallback (ordered ik:layers), ik:Mount (ik:prefix, ik:space), \
             ik:Limit (ik:family, ik:matchKind), ik:EndpointSpace (ik:pattern, and ordered \
             ik:doors naming each door's endpoint), ik:Alias (ik:rewrites, ik:maxHops), \
             ik:Level, ik:Rewrite or ik:OpaqueSpace, named by its own IRI or skolemized. What the \
             catalog lists flat, this states as structure — so whether a family is \
             reachable without passing a limiter is a path query, not a request.",
        )
        .verb(Verb::Source)
        .verb(Verb::Meta)
        .requires(CAP_INSPECT)
        .input(single_face("text/turtle"))
        .output(TEXT_TURTLE)
}

/// The description of `urn:kernel:clock`: the innermost temporal corridor of the chain
/// it is asked in (ledger #4856), what `Invocation::pinned_now` and `clock_pinned` read
/// without a sub-request. Ungated, as those accessors are: it states the asker's own
/// chain.
fn clock() -> Description {
    Description::new("kernel-clock")
        .title("Pinned clock")
        .summary(
            "The innermost temporal corridor of the chain this request is resolved in: its \
             name, the instant its clock read when it was injected (milliseconds since the \
             Unix epoch) and its kind, fixed or ticking; or live, with no instant, when no \
             corridor in the chain pinned time. The same facts an endpoint reads with \
             Invocation::pinned_now and clock_pinned, as a sub-request: visible on the \
             trace, and keyed by the chain. A fixed corridor's answer is cached under that \
             chain; a ticking or live one is never cached. The Turtle face states one \
             ik:ClockReading.",
        )
        .verb(Verb::Source)
        .verb(Verb::Meta)
        .input(face())
        .output(TEXT_PLAIN_UTF8)
        .output(TEXT_TURTLE)
}

/// The description of `urn:kernel:grant`: the host grant of the endpoint that issued the
/// request (ledger #4856), what `Invocation::grant` returns. Ungated, as that accessor is,
/// and it takes no argument naming an endpoint: the kernel answers from the issuer's own
/// grant, carried on the sub-request, so no request can read another endpoint's.
fn grant() -> Description {
    Description::new("kernel-grant")
        .title("Issuer's grant")
        .summary(
            "The authority the host delegated to the endpoint that issued this request \
             (Kernel::with_grants): the target prefix the grant was declared for and its \
             capability scopes, the same facts Invocation::grant returns. Always the \
             issuer's own: no argument names an endpoint. A request from outside any \
             endpoint, from an endpoint no grant covers, or from one a confinement \
             answered reads no grant, which is an answer and not an error. Cached per \
             grant, never across two. The Turtle face states one ik:GrantReading.",
        )
        .verb(Verb::Source)
        .verb(Verb::Meta)
        .input(face())
        .output(TEXT_PLAIN_UTF8)
        .output(TEXT_TURTLE)
}

/// The description of `urn:kernel:cut` — the thread-cutting Sink.
fn cut() -> Description {
    Description::new("kernel-cut")
        .title("Cut a golden thread")
        .summary(
            "Invalidate every cached representation depending on a golden thread, by \
             resolving rather than through a special method — so an endpoint, a filesystem \
             watcher or a remote peer all invalidate the same way. Name the thread in \
             `thread`, or sink it as content (`sink urn:kernel:cut <thread>`); exactly one \
             of the two, and a blank one counts as neither. A name the kernel's alias table \
             renames cuts its canonical thread too, as a request to it would resolve there.",
        )
        .verb(Verb::Sink)
        .verb(Verb::Meta)
        .requires(CAP_CUT)
        .input(
            ArgSpec::new("thread")
                .summary(
                    "the golden thread to cut; `urn:kernel:bindings` is the well-known one \
                     meaning the binding set changed, and recomputes every self-description face",
                )
                .optional(),
        )
        .input(
            ArgSpec::new("content")
                .summary("the thread as sunk content — the `sink urn:kernel:cut <thread>` form")
                .optional(),
        )
        .group(InputGroup::exactly_one(["thread", "content"]).pipe("content"))
        .input(single_face("text/plain"))
        .output(TEXT_PLAIN_UTF8)
}

/// The description of `urn:kernel:cache`.
fn cache() -> Description {
    Description::new("kernel-cache")
        .title("Cache readout")
        .summary(
            "What the representation cache holds: a count (and how many of those are stale), \
             then one line per entry — the IRI it was resolved from, whether a read would be \
             served from it (`live`) or it is resident but stale (`cut` by a golden thread, or \
             `expired`), its representation type and size, how many golden threads it depends \
             on (cut any of them and the entry recomputes), and the resolution chain it was \
             computed in. A cut is lazy: a stale entry stays resident until a read evicts it, \
             and this readout marks it rather than evicting it. The Turtle face states the \
             same entries as ik:CacheEntry nodes, each hanging from its ik:GoldenThread \
             nodes by name and naming the ik:Chain it was computed in.",
        )
        .verb(Verb::Source)
        .verb(Verb::Meta)
        .requires(CAP_INSPECT)
        .input(face())
        .output(TEXT_PLAIN_UTF8)
        .output(TEXT_TURTLE)
}

/// The description of `urn:kernel:cached` — the read-only probe as a resource.
fn cached() -> Description {
    Description::new("kernel-cached")
        .title("Is this name cached for me?")
        .summary(
            "Whether a read of `target` by the ASKER would be served from the cache right \
             now — under the asker's own capability and in the asker's own resolution chain, \
             the same key the read would use — without issuing it: `true` or `false`. \
             Read-only: it resolves nothing, evicts nothing and counts no hit. Live, so never \
             cached. Probes an argument-free request; a read with arguments is a different \
             entry and is not addressable here.",
        )
        .verb(Verb::Source)
        .verb(Verb::Meta)
        .requires(CAP_INSPECT)
        .input(ArgSpec::new("target").summary("the IRI whose cached read to probe"))
        .input(
            ArgSpec::new("verb")
                .summary("the verb of the probed read")
                .one_of(["source", "exists"])
                .default_value("source"),
        )
        .input(single_face("text/plain"))
        .output(TEXT_PLAIN_UTF8)
}

/// The description of `urn:kernel:uncached`.
fn uncached() -> Description {
    Description::new("kernel-uncached")
        .title("Why reads were not cached")
        .summary(
            "The last few resources the kernel computed and did NOT cache, most recent first: \
             the IRI, how many times it has been computed uncached, the reason (the endpoint \
             declared no caching or a mounted peer's cuts do not reach this kernel; a named dependency, refusal or failure made it volatile; a \
             volatile piped input; a deadline with no clock or already past; a cut while it \
             computed; the cache policy), and the chain it was computed in. Needs no tracer \
             installed. `target=` keeps only that name's rows, so a caller asking about one \
             name never parses the list to find it. The Turtle face gives the same rows as \
             ik:UncachedEntry nodes and the cached failure footer as ik:CachedFailure nodes.",
        )
        .verb(Verb::Source)
        .verb(Verb::Meta)
        .requires(CAP_INSPECT)
        .input(
            ArgSpec::new("target")
                .summary(
                    "keep only this IRI's rows: as asked, and under the name the kernel's \
                     rewrite table resolves it as",
                )
                .optional(),
        )
        .input(face())
        .output(TEXT_PLAIN_UTF8)
        .output(TEXT_TURTLE)
}

/// The description of `urn:kernel:threads`.
fn threads() -> Description {
    Description::new("kernel-threads")
        .title("Golden threads")
        .summary(
            "The golden threads that have been cut and their current generations — a cached \
             representation is valid only while every thread it depends on still stands at \
             the generation it was stored under. The Turtle face states each as an \
             ik:GoldenThread with its ik:cutCount.",
        )
        .verb(Verb::Source)
        .verb(Verb::Meta)
        .requires(CAP_INSPECT)
        .input(face())
        .output(TEXT_PLAIN_UTF8)
        .output(TEXT_TURTLE)
}

/// The description of `urn:kernel:aliases`.
fn aliases() -> Description {
    Description::new("kernel-aliases")
        .title("Logical rewrite table")
        .summary(
            "The installed logical-rewrite table as a resource: which logical names are \
             rewritten, to what, and — the part that matters when something is mysteriously \
             not resolving — how often each rule has fired, and how often it fired onto a \
             name nothing was bound to. Needs no tracer installed.",
        )
        .verb(Verb::Source)
        .verb(Verb::Meta)
        .requires(CAP_INSPECT)
        .input(single_face("text/plain"))
        .output(TEXT_PLAIN_UTF8)
}

/// The description of `urn:kernel:scheduler`.
fn scheduler() -> Description {
    Description::new("kernel-scheduler")
        .title("Scheduler readout")
        .summary(
            "The host scheduler as the kernel sees it — backend, threads, live task counts. \
             A kernel with no scheduler injected reports the runtime-free single-threaded \
             default. The Turtle face states it as one ik:Scheduler, its known rows as \
             typed properties and any other row as an ik:Reading.",
        )
        .verb(Verb::Source)
        .verb(Verb::Meta)
        .requires(CAP_INSPECT)
        .input(face())
        .output(TEXT_PLAIN_UTF8)
        .output(TEXT_TURTLE)
}

/// The description of `urn:kernel:constraint`.
fn constraint() -> Description {
    Description::new("kernel-constraint")
        .title("Throughput constraint")
        .summary(
            "Where the constraint is right now: the resources that consumed the most \
             *uncached* compute over the recent window, heaviest first. Cache hits are \
             excluded — they cost nothing — so the leader is the bottleneck (Goldratt step \
             one). A resolution that failed spent capacity too: it counts as uncached, \
             ranks with computed time, and is shown as failed. Both faces state the \
             window's span on the kernel's clock. The Turtle face states the \
             ik:ConstraintWindow and each listed target as an ik:ConstraintTarget in rank \
             order. With `over=start`, the totals since the kernel started instead: every \
             row, one per endpoint and target shape (each captured template value replaced \
             by its variable's name, never the value), with computed, stored, failed and \
             cached counts, uncached and failed milliseconds, and a count per reason an \
             answer was not stored; the kernel's start time and total resolutions; at most \
             256 rows, then one (other) row. Every count only grows, so two readings \
             subtract. The Turtle face states an ik:ConstraintTotals.",
        )
        .verb(Verb::Source)
        .verb(Verb::Meta)
        .requires(CAP_INSPECT)
        .input(face())
        .input(
            ArgSpec::new("over")
                .summary("span: the recent window, or since the kernel started")
                .one_of(["window", "start"])
                .default_value("window"),
        )
        .output(TEXT_PLAIN_UTF8)
        .output(TEXT_TURTLE)
}

/// One kernel operation as an [`Endpoint`], for description only.
///
/// It answers `describe()` and nothing else. `invoke` is unreachable on every path
/// that exists — [`KernelOps`] is composed in front of the root space only for the
/// description walks, never installed as a kernel's root — and it refuses loudly
/// rather than returning an empty representation, so a refactor that accidentally
/// routed dispatch through here fails instead of silently answering nothing.
struct KernelOp {
    description: Description,
}

#[async_trait]
impl Endpoint for KernelOp {
    async fn invoke(&self, _inv: &Invocation<'_>) -> Result<Representation> {
        Err(Error::Endpoint(format!(
            "`{}` is served intrinsically by the kernel, not through a space — this endpoint \
             describes it and cannot invoke it",
            self.description.id
        )))
    }

    fn name(&self) -> &str {
        &self.description.id
    }

    fn describe(&self) -> Description {
        self.description.clone()
    }
}

/// A [`Space`] over the kernel's own `urn:kernel:*` operations.
///
/// Enumerable and `Meta`-resolvable, which is all any description walk needs. The
/// kernel composes it in FRONT of the root space (mirroring the intercept order on
/// the issue path, where the root space cannot shadow `urn:kernel:*` either), but
/// only for those walks — resolution proper never consults it.
pub(crate) struct KernelOps;

impl Space for KernelOps {
    fn resolve(&self, request: &Request, _scope: &Scope) -> Resolution {
        let Some(op) = crate::kernel::kernel_op(request.target.as_str()) else {
            return Resolution::Miss;
        };
        match description(op) {
            Some(description) => Resolution::Hit(Resolved::new(
                Arc::new(KernelOp { description }),
                Bindings::new(),
            )),
            None => Resolution::Miss,
        }
    }

    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        Some(
            OPS.iter()
                .map(|op| {
                    let id = description(op)
                        .expect("every listed op describes itself")
                        .id;
                    SpaceEntry::new(format!("{KERNEL_NS}{op}"), id)
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listener_inputs_declare_classes_and_wait_default() {
        let create = listener()
            .action_specs()
            .into_iter()
            .find(|a| a.verb == Verb::Sink)
            .unwrap();
        let drain = listener_id()
            .action_specs()
            .into_iter()
            .find(|a| a.verb == Verb::Source)
            .unwrap();
        for name in ["exact", "prefix"] {
            let input = create.inputs.iter().find(|i| i.name == name).unwrap();
            assert_eq!(
                input.class.as_deref(),
                Some("http://www.w3.org/2001/XMLSchema#string"),
                "{name}"
            );
        }
        let wait = drain.inputs.iter().find(|i| i.name == "wait").unwrap();
        assert_eq!(
            wait.class.as_deref(),
            Some("http://www.w3.org/2001/XMLSchema#integer")
        );
        assert_eq!(wait.default.as_deref(), Some("0"));
    }

    #[test]
    fn every_listed_op_describes_itself_with_a_safe_id() {
        for op in OPS {
            let description = description(op).expect("listed op has a description");
            assert!(
                description.validate().is_ok(),
                "`{op}` description is not IRI-safe: {:?}",
                description.validate()
            );
            assert!(
                description.id.starts_with("kernel-"),
                "`{op}` id `{}` is not namespaced to the kernel",
                description.id
            );
            assert!(
                description.verbs.contains(&Verb::Meta),
                "`{op}` must answer Meta — it is how the catalog describes it"
            );
            assert!(
                !description.title.is_empty() && !description.summary.is_empty(),
                "`{op}` needs a title and a summary — it is a published tool contract"
            );
        }
    }

    #[test]
    fn the_space_enumerates_and_resolves_exactly_the_listed_ops() {
        let space = KernelOps;
        let entries = space.entries().expect("enumerable");
        assert_eq!(entries.len(), OPS.len());
        for entry in &entries {
            let probe = entry.pattern.replace("{id}", "probe");
            let iri = crate::iri::Iri::parse(&probe).expect("op pattern expands to an IRI");
            let Resolution::Hit(resolved) =
                space.resolve(&Request::new(Verb::Meta, iri), &Scope::empty())
            else {
                panic!("`{}` enumerated but did not resolve", entry.pattern);
            };
            assert_eq!(resolved.endpoint.name(), entry.endpoint);
        }
        // A name outside the namespace, and an unserved name inside it, both miss.
        for miss in ["urn:example:to-upper", "urn:kernel:nonesuch"] {
            let iri = crate::iri::Iri::parse(miss).expect("valid IRI");
            assert!(
                matches!(
                    space.resolve(&Request::new(Verb::Meta, iri), &Scope::empty()),
                    Resolution::Miss
                ),
                "`{miss}` must not resolve in the kernel-op space"
            );
        }
    }

    #[test]
    fn meta_is_never_a_gated_action() {
        // `action_specs()` drops Meta, so no `requires` can attach to it — which is
        // why describing a kernel operation is ungated. Pin it: the day Meta became
        // selectable, every one of these descriptions would start claiming authority
        // the Meta arm does not enforce.
        for op in OPS {
            assert!(
                required_scopes(op, Verb::Meta).is_empty(),
                "`{op}` declares a capability for Meta, which is never enforced"
            );
        }
    }
}
