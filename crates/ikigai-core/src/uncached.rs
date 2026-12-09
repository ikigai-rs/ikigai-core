//! **Why a read was not cached** (NetKernel News 2.47).
//!
//! Effective expiry propagates: a composite is no fresher than its most volatile
//! part, so joining one uncacheable source into an expensive cached composite makes
//! the composite uncacheable too — on every read, with identical types and every
//! test still green. That is how cms-web's books graph went from ~20 µs to ~1 s per
//! read (2026-08-13), and until this module nothing said so. The kernel now names
//! the cause on the computed event ([`UNCACHED_NOTE`](crate::UNCACHED_NOTE)) and
//! remembers the last few uncached resources, with that reason, for
//! `urn:kernel:uncached` — which needs no tracer installed, because the question
//! "why is this slow" arrives unannounced.
//!
//! The reason is **structured here and text at the edges**: the kernel compares
//! reasons structurally (an unchanged reason costs no string), and renders the one
//! grammar documented on [`UNCACHED_NOTE`](crate::UNCACHED_NOTE) for the trace and
//! the readout alike.

use std::collections::HashMap;
use std::fmt::{self, Write as _};

use crate::cache::FailureRow;
use crate::cache_graph::chain_iri;
use crate::iri::{escape_iri_fragment, Iri};
use crate::repr::{Time, UncachedReason};
use crate::request::RequestId;
use crate::topology::escape_literal;

/// How many sub-request names one reason carries before it counts the rest. A
/// fan-out over a thousand volatile names would otherwise make a thousand-name note;
/// the count says the list is not whole, so nothing reads as complete that is not.
pub(crate) const NAMED_DEPENDENCIES: usize = 8;

/// How many resources `urn:kernel:uncached` remembers. The least recently computed
/// is forgotten first.
pub(crate) const UNCACHED_LOG: usize = 64;

/// How a sub-request made its issuer uncacheable.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DepKind {
    /// It answered, and its answer was `Always`.
    Volatile,
    /// It was refused on capability ([`Error::Denied`](crate::Error::Denied)): a
    /// grant change has no thread, so a result built on a refusal is never cached.
    Denied,
    /// It failed with any other error but a miss (`Unresolved` / `NotFound` hang a
    /// thread instead), and its endpoint stated no expiry the kernel could cache the
    /// failure until (ledger #2657): the kernel cannot name what would make the failure
    /// go away.
    Failed,
    /// It is a body handed over by a content id that is not the bytes' digest (a
    /// one-shot or unhashed body a plan attached, ledger #2239): a request carrying it
    /// never repeats, so nothing built on it is stored.
    OneShot,
}

impl DepKind {
    /// This kind's bit in an [`Uncached::kinds`] mask.
    fn bit(self) -> u16 {
        1 << match self {
            DepKind::Volatile => 2,
            DepKind::Denied => 3,
            DepKind::Failed => 4,
            DepKind::OneShot => 5,
        }
    }

    fn word(self) -> &'static str {
        match self {
            DepKind::Volatile => "dependency",
            DepKind::Denied => "denied",
            DepKind::Failed => "failed",
            DepKind::OneShot => "one-shot content",
        }
    }
}

/// The sub-requests that made an invocation uncacheable, by the name the endpoint
/// requested, first seen first, each named once; past [`NAMED_DEPENDENCIES`] only
/// counted.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub(crate) struct VolatileDeps {
    names: Vec<(DepKind, Iri)>,
    more: usize,
    /// The kinds of the ones only counted, as [`Uncached::kinds`] bits, so a kind that
    /// first appears past the named ones is still counted as a kind.
    more_kinds: u16,
}

impl VolatileDeps {
    pub(crate) fn note(&mut self, kind: DepKind, requested: &Iri) {
        if self
            .names
            .iter()
            .any(|(k, name)| *k == kind && name == requested)
        {
            return;
        }
        if self.names.len() < NAMED_DEPENDENCIES {
            self.names.push((kind, requested.clone()));
        } else {
            self.more += 1;
            self.more_kinds |= kind.bit();
        }
    }

    fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

/// Why a computed, cacheable-verb result was not stored though its expiry allowed
/// it — the store's side of the question, after the expiry's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Declined {
    /// An `At` deadline on a kernel with no clock: nothing could ever tell when it
    /// expired.
    NoClock,
    /// An `At` deadline already past on the kernel's clock when the result came back.
    Expired(Time),
    /// A thread the result depends on was cut while it was computed, so it was
    /// already stale.
    CutInFlight,
    /// The cache policy did not admit it.
    Policy,
}

/// Why one computed result was not cached. Every field that is set is a cause; the
/// rendering lists them in a fixed order (see [`UNCACHED_NOTE`](crate::UNCACHED_NOTE)).
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub(crate) struct Uncached {
    /// Why the endpoint's own answer was `Always`.
    pub(crate) reason: Option<UncachedReason>,
    /// Sub-requests that were `Always`, refused or failed.
    pub(crate) deps: VolatileDeps,
    /// The piped input the stage folded in was `Always`.
    pub(crate) upstream: bool,
    /// The invocation read world time not covered by the cache key.
    pub(crate) live_clock: bool,
    /// The answer's body is a one-shot stream (ledger #2237): it can be read once, so
    /// it is never stored, whatever its expiry says.
    pub(crate) one_shot: bool,
    /// The expiry allowed storing and the store did not.
    pub(crate) declined: Option<Declined>,
    /// The attempt this was, on a kernel that validates at the top (ledger #4724): a
    /// `cut-in-flight` decline then reads `cut-in-flight after N attempts`.
    pub(crate) attempts: Option<u32>,
}

impl Uncached {
    /// Whether nothing was found to blame — never true of a result the kernel
    /// reports, and the guard that keeps an empty note off an event.
    pub(crate) fn is_empty(&self) -> bool {
        self.reason.is_none()
            && self.deps.is_empty()
            && !self.upstream
            && !self.live_clock
            && !self.one_shot
            && self.declined.is_none()
    }
}

const LIVE_CLOCK: &str = "read the live clock";

/// The kinds of reason a computed answer was not stored, in the order the rendering
/// lists them: the words `urn:kernel:uncached` already uses, without the names and
/// deadlines it attaches (`dependency urn:x:clock` is the kind `dependency`). The
/// constraint totals (`urn:kernel:constraint over=start`) count each kind, never the text.
pub(crate) const REASON_KINDS: [&str; 13] = [
    "declared",
    "mounted",
    "dependency",
    "denied",
    "failed",
    "one-shot content",
    "upstream",
    "one-shot body",
    "no-clock",
    "expired",
    "cut-in-flight",
    "policy",
    LIVE_CLOCK,
];

impl Uncached {
    /// Which [`REASON_KINDS`] this reason names, as a mask: bit `i` set for kind `i`.
    /// Every cause, as the rendering lists every cause.
    pub(crate) fn kinds(&self) -> u16 {
        let mut mask = match self.reason {
            Some(UncachedReason::Declared) => 1 << 0,
            Some(UncachedReason::Mounted) => 1 << 1,
            None => 0,
        };
        for (kind, _) in &self.deps.names {
            mask |= kind.bit();
        }
        mask |= self.deps.more_kinds;
        if self.upstream {
            mask |= 1 << 6;
        }
        if self.one_shot {
            mask |= 1 << 7;
        }
        mask |= match self.declined {
            None => 0,
            Some(Declined::NoClock) => 1 << 8,
            Some(Declined::Expired(_)) => 1 << 9,
            Some(Declined::CutInFlight) => 1 << 10,
            Some(Declined::Policy) => 1 << 11,
        };
        if self.live_clock {
            mask |= 1 << 12;
        }
        mask
    }
}

impl fmt::Display for Uncached {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut clauses: Vec<String> = Vec::new();
        if let Some(reason) = self.reason {
            clauses.push(
                match reason {
                    UncachedReason::Declared => "declared",
                    UncachedReason::Mounted => "mounted",
                }
                .to_string(),
            );
        }
        for kind in [
            DepKind::Volatile,
            DepKind::Denied,
            DepKind::Failed,
            DepKind::OneShot,
        ] {
            let names: Vec<&str> = self
                .deps
                .names
                .iter()
                .filter(|(k, _)| *k == kind)
                .map(|(_, name)| name.as_str())
                .collect();
            if !names.is_empty() {
                clauses.push(format!("{} {}", kind.word(), names.join(" ")));
            }
        }
        if self.deps.more > 0 {
            clauses.push(format!("+{} more", self.deps.more));
        }
        if self.upstream {
            clauses.push("upstream".to_string());
        }
        if self.one_shot {
            clauses.push("one-shot body".to_string());
        }
        match self.declined {
            None => {}
            Some(Declined::NoClock) => clauses.push("no-clock".to_string()),
            Some(Declined::Expired(at)) => clauses.push(format!("expired {}", at.as_millis())),
            Some(Declined::CutInFlight) => clauses.push(match self.attempts {
                Some(1) => "cut-in-flight after 1 attempt".to_string(),
                Some(n) => format!("cut-in-flight after {n} attempts"),
                None => "cut-in-flight".to_string(),
            }),
            Some(Declined::Policy) => clauses.push("policy".to_string()),
        }
        if self.live_clock {
            clauses.push(LIVE_CLOCK.to_string());
        }
        f.write_str(&clauses.join("; "))
    }
}

/// One remembered resource: the last reason it was not cached, how many times it
/// has been computed uncached since it entered the log, and when last.
struct Row {
    target: String,
    scope: String,
    reason: Uncached,
    count: u64,
    tick: u64,
}

/// The last [`UNCACHED_LOG`] resources computed and not cached, keyed by request
/// identity and chain — the memory behind `urn:kernel:uncached`.
#[derive(Default)]
pub(crate) struct UncachedLog {
    rows: HashMap<(RequestId, u64), Row>,
    tick: u64,
}

impl UncachedLog {
    /// Record one uncached computation. `scope` renders the chain only when the row
    /// is new, so a repeat costs a hash lookup and a structural compare.
    pub(crate) fn record(
        &mut self,
        id: RequestId,
        scope_fingerprint: u64,
        target: &str,
        scope: impl FnOnce() -> String,
        reason: Uncached,
    ) {
        self.tick += 1;
        let tick = self.tick;
        if let Some(row) = self.rows.get_mut(&(id, scope_fingerprint)) {
            if row.reason != reason {
                row.reason = reason;
            }
            row.count += 1;
            row.tick = tick;
            return;
        }
        if self.rows.len() >= UNCACHED_LOG {
            // Track only the key and tick. Carrying the row reference as well
            // can spill the running minimum to the stack on each iteration.
            let (oldest, _) = self.rows.iter().fold((None, u64::MAX), |min, (key, row)| {
                if row.tick < min.1 || min.0.is_none() {
                    (Some(key), row.tick)
                } else {
                    min
                }
            });
            if let Some(oldest) = oldest.copied() {
                self.rows.remove(&oldest);
            }
        }
        self.rows.insert(
            (id, scope_fingerprint),
            Row {
                target: target.to_string(),
                scope: scope(),
                reason,
                count: 1,
                tick,
            },
        );
    }

    /// The readout: a header, then one line per remembered resource, most recently
    /// computed first — its target, how many times it was computed uncached, the
    /// reason, and the chain it was computed in, bracketed last (a chain and a reason
    /// both contain spaces; the brackets keep them apart).
    ///
    /// `target` keeps only the rows whose target is one of the names given (ledger
    /// #967): the asked name and the name the kernel resolves it under. The filter is
    /// here so a consumer asking about one name never parses rows to find it, and a
    /// change to the row grammar cannot make it silently find nothing. The header then
    /// names what was asked, and an empty answer says so for that name.
    pub(crate) fn render(&self, target: Option<&[&str]>) -> String {
        let rows = self.rows_for(target);
        let asked = target.and_then(|names| names.first());
        let mut body = match asked {
            None => format!(
                "uncached (why a computed read was not cached; the last {UNCACHED_LOG}, most recent first)\n"
            ),
            Some(name) => format!(
                "uncached {name} (why a computed read was not cached; of the last {UNCACHED_LOG}, most recent first)\n"
            ),
        };
        if rows.is_empty() {
            match asked {
                None => body.push_str("  (nothing computed uncached)\n"),
                Some(name) => body.push_str(&format!(
                    "  ({name} not computed uncached among the last {UNCACHED_LOG})\n"
                )),
            }
            return body;
        }
        let width = rows
            .iter()
            .map(|(_, row)| row.target.chars().count())
            .max()
            .unwrap_or(0)
            .min(48);
        for (_, row) in rows {
            let (target, count, scope, reason) = (&row.target, row.count, &row.scope, &row.reason);
            let count = format!("×{count}");
            body.push_str(&format!(
                "  {target:<width$}  {count:>6}  {reason}  [{scope}]\n"
            ));
        }
        body
    }

    fn rows_for(&self, target: Option<&[&str]>) -> Vec<(&(RequestId, u64), &Row)> {
        let mut rows: Vec<_> = self
            .rows
            .iter()
            .filter(|(_, row)| target.is_none_or(|names| names.contains(&row.target.as_str())))
            .collect();
        rows.sort_by_key(|(_, row)| std::cmp::Reverse(row.tick));
        rows
    }

    /// The same bounded log snapshot, with stable identities even when a target
    /// has separate rows for different requests or chains.
    pub(crate) fn render_turtle(&self, target: Option<&[&str]>) -> String {
        let mut out = String::from(
            "@prefix ik: <https://ikigai-rs.dev/ns#> .\n\
             @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n",
        );
        for (index, (&(id, scope), row)) in self.rows_for(target).into_iter().enumerate() {
            let _ = write!(
                out,
                "\n<urn:ikigai:uncached:entry:{id}:{scope:016x}> a ik:UncachedEntry ;\n    \
                 ik:resolvedFrom <{}> ;\n    ik:count \"{}\"^^xsd:nonNegativeInteger ;\n    \
                 ik:uncachedReason \"{}\" ;\n    ik:chain <{}> ;\n    ik:order {}",
                escape_iri_fragment(&row.target),
                row.count,
                escape_literal(&row.reason.to_string()),
                chain_iri(scope),
                index + 1,
            );
            for (_, name) in &row.reason.deps.names {
                let _ = write!(
                    out,
                    " ;\n    ik:uncachedDependency <{}>",
                    escape_iri_fragment(name.as_str())
                );
            }
            let more = row.reason.deps.more;
            if more > 0 {
                let _ = write!(
                    out,
                    " ;\n    ik:omittedDependencyCount \"{more}\"^^xsd:nonNegativeInteger"
                );
            }
            out.push_str(" .\n");
        }
        out
    }
}

/// The same cached failure footer as the text readout. It is not filtered by
/// `target=`, just as in text.
pub(crate) fn write_failures_turtle(out: &mut String, mut rows: Vec<FailureRow>) {
    // The text sorts by expiry and target. Break ties by identity for stable
    // Turtle bytes, without changing the order that the text face prints.
    rows.sort_by(|a, b| {
        let tie = |key: crate::CacheKey| {
            (
                *key.request.content_id().as_bytes(),
                key.scope,
                key.capability,
            )
        };
        a.until
            .cmp(&b.until)
            .then_with(|| a.target.cmp(&b.target))
            .then_with(|| tie(a.key).cmp(&tie(b.key)))
    });
    for (index, row) in rows.into_iter().enumerate() {
        let mut hash = blake3::Hasher::new();
        crate::hashing::feed_str(&mut hash, "ikigai.uncached.failure.v0");
        hash.update(row.key.request.content_id().as_bytes());
        hash.update(&row.key.scope.to_le_bytes());
        hash.update(&row.key.capability.to_le_bytes());
        let id = hash.finalize();
        let _ = writeln!(
            out,
            "\n<urn:ikigai:uncached:failure:{id}> a ik:CachedFailure ;\n    \
             ik:resolvedFrom <{}> ;\n    ik:entryState \"{}\" ;\n    \
             ik:cachedUntilMillis \"{}\"^^xsd:nonNegativeInteger ;\n    ik:failureKind \"{}\" ;\n    \
             ik:order {} .",
            escape_iri_fragment(&row.target),
            row.state.word(),
            row.until.as_millis(),
            row.error.kind(),
            index + 1,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Request, Verb};

    #[test]
    fn full_log_forgets_the_least_recently_computed_row() {
        let mut log = UncachedLog::default();
        let mut record = |n| {
            let target = Iri::parse(format!("urn:uncached:{n}")).unwrap();
            let id = Request::new(Verb::Source, target.clone()).id();
            log.record(id, 0, target.as_str(), String::new, Uncached::default());
            (id, 0)
        };
        record(0);
        let oldest = record(1);
        for n in 2..UNCACHED_LOG {
            record(n);
        }
        // Refreshing the first row makes the second row the oldest.
        let refreshed = record(0);
        let added = record(UNCACHED_LOG);
        assert_eq!(log.rows.len(), UNCACHED_LOG);
        assert_eq!(log.rows[&refreshed].count, 2);
        assert!(log.rows.contains_key(&added));
        assert!(!log.rows.contains_key(&oldest));
    }
}
