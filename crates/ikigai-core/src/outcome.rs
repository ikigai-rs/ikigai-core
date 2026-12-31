//! The result for one listed door, separate from gaps in the listing itself.

use crate::{ContractCaching, Description, EntryDescription, FailureClass, SpaceEntry};

/// The endpoint's answer before the walk adds template variables.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
#[allow(clippy::large_enum_variant)] // The common described case stays allocation-free.
pub enum DescribeOutcome {
    /// A confirmed contract.
    Described(Description),
    /// The contract could not be obtained.
    Unresolved(Unresolved),
    /// A confirmed miss and its authority's bound.
    Absent(Absence, Persistence),
}

/// What an enumeration walk learned about one entry.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
#[allow(clippy::large_enum_variant)] // The common described case stays allocation-free.
pub enum EntryOutcome {
    /// A confirmed contract.
    Described(EntryDescription),
    /// The contract could not be obtained.
    Unresolved(Unresolved),
    /// A confirmed miss and its authority's bound.
    Absent(Absence, Persistence),
}

impl EntryOutcome {
    /// Keep only a confirmed description.
    pub fn described(self) -> Option<EntryDescription> {
        match self {
            Self::Described(value) => Some(value),
            _ => None,
        }
    }

    /// How long a face built from this outcome may stand.
    pub(crate) fn caching(&self) -> ContractCaching {
        match self {
            Self::Described(row) => row.description.contract_caching,
            Self::Unresolved(failure) => failure.caching(),
            Self::Absent(_, persistence) => persistence.caching(),
        }
    }
}

impl DescribeOutcome {
    /// How long a verdict drawn from this outcome may stand.
    pub(crate) fn caching(&self) -> ContractCaching {
        match self {
            Self::Described(description) => description.contract_caching,
            Self::Unresolved(failure) => failure.caching(),
            Self::Absent(_, persistence) => persistence.caching(),
        }
    }

    pub(crate) fn map(self, f: impl FnOnce(Description) -> Description) -> Self {
        match self {
            Self::Described(value) => Self::Described(f(value)),
            other => other,
        }
    }
}

/// An unresolved contract and its derived cache bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Unresolved {
    /// The classified reason, without peer error text.
    pub reason: UnresolvedReason,
    /// How long this outcome may stand.
    pub persistence: Persistence,
}

impl Unresolved {
    /// Classify a failure and derive its persistence from the reason.
    pub fn new(reason: UnresolvedReason) -> Self {
        Self {
            reason,
            persistence: reason.persistence(),
        }
    }

    /// The error a request for `target` answers when the door's contract could not be
    /// obtained and nothing was run (ledger #5554): of the reason's class, in the kernel's
    /// own words, never carrying text from a peer.
    ///
    /// ```
    /// use ikigai_core::{FailureClass, Iri, Unresolved, UnresolvedReason};
    ///
    /// let door = Iri::parse("urn:peer:door").unwrap();
    /// let timeout = Unresolved::new(UnresolvedReason::Timeout).error(&door);
    /// assert_eq!(
    ///     timeout.to_string(),
    ///     "timeout: the contract of urn:peer:door could not be obtained in time, so nothing was run"
    /// );
    /// let failed = Unresolved::new(UnresolvedReason::Failed(FailureClass::Permanent));
    /// assert_eq!(failed.error(&door).class(), FailureClass::Permanent);
    /// ```
    pub fn error(&self, target: &crate::Iri) -> crate::Error {
        use crate::Error;
        let detail =
            || format!("the contract of {target} could not be obtained, so nothing was run");
        match self.reason {
            UnresolvedReason::Timeout => Error::Timeout(format!(
                "the contract of {target} could not be obtained in time, so nothing was run"
            )),
            UnresolvedReason::Failed(FailureClass::Transient) => Error::Unavailable(detail()),
            UnresolvedReason::Failed(FailureClass::RetryAfter) => Error::RetryAfter {
                delay: None,
                detail: detail(),
            },
            UnresolvedReason::Failed(FailureClass::OverBudget) => {
                Error::OverBudget { detail: detail() }
            }
            UnresolvedReason::Failed(FailureClass::Denied) => Error::Denied(detail().into()),
            UnresolvedReason::Failed(FailureClass::Refused) => Error::Refused(detail()),
            UnresolvedReason::Failed(FailureClass::Unknown) => Error::Endpoint(detail()),
            UnresolvedReason::Failed(FailureClass::Permanent) | UnresolvedReason::Unprobeable => {
                Error::Conflict(detail())
            }
        }
    }

    /// The tighter of the stated bound and the reason's own: `persistence` is a public
    /// field, and an adapter cannot use it to keep a transient failure.
    pub(crate) fn caching(&self) -> ContractCaching {
        self.persistence
            .caching()
            .most_restrictive(self.reason.persistence().caching())
    }
}

/// Why a listed contract remains unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum UnresolvedReason {
    /// The metadata fetch or listing passed its deadline.
    Timeout,
    /// A classified failure other than a timeout or confirmed miss.
    Failed(FailureClass),
    /// The probe cannot establish which contract the pattern offers: the template refused
    /// the probe name, or the name reached another door.
    Unprobeable,
}

impl UnresolvedReason {
    /// A transient failure must be retried on the next walk.
    pub fn persistence(self) -> Persistence {
        match self {
            Self::Unprobeable | Self::Failed(FailureClass::Permanent) => Persistence::UntilRebind,
            Self::Timeout | Self::Failed(_) => Persistence::ThisWalk,
        }
    }
}

/// Why the walk excludes a pattern without making the answer incomplete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Absence {
    /// No binding at this exact name. A listed template that misses the probe name is
    /// [`Unprobeable`](UnresolvedReason::Unprobeable) instead: it may answer other names.
    Unbound,
    /// A limiter removed the name.
    Limited,
    /// Neither an IRI nor a template with variables.
    Malformed,
}

/// How long evidence from a walk may stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Persistence {
    /// Depends only on the bindings.
    UntilRebind,
    /// Bounded by the authority that supplied the answer.
    For(ContractCaching),
    /// Retry on every walk.
    ThisWalk,
}

impl Persistence {
    /// The persistence that keeps nothing longer than `bound`.
    pub(crate) fn within(bound: ContractCaching) -> Self {
        match bound {
            ContractCaching::UntilRebind => Self::UntilRebind,
            ContractCaching::Volatile => Self::ThisWalk,
            bound => Self::For(bound),
        }
    }

    pub(crate) fn caching(self) -> ContractCaching {
        match self {
            Self::UntilRebind => ContractCaching::UntilRebind,
            Self::For(bound) => bound,
            Self::ThisWalk => ContractCaching::Volatile,
        }
    }
}

/// Why a space could not list all its doors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GapReason {
    /// The space does not support enumeration.
    Opaque,
    /// The space supports enumeration but this listing failed.
    Failed(UnresolvedReason),
}

/// A gap in enumeration. Its location is for authorized inspection only.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Gap {
    /// The listing's failure, independent of any particular row.
    pub reason: GapReason,
    /// How long this gap may stand.
    pub persistence: Persistence,
    /// The space's identity or origin, when known.
    pub at: Option<String>,
}

impl Gap {
    /// Record a missing part of the listing.
    pub fn new(reason: GapReason, at: Option<String>) -> Self {
        let persistence = match reason {
            GapReason::Opaque => Persistence::UntilRebind,
            GapReason::Failed(reason) => reason.persistence(),
        };
        Self {
            reason,
            persistence,
            at,
        }
    }

    /// How long this gap may stand.
    pub fn persistence(&self) -> Persistence {
        self.persistence
    }

    /// The tighter of the stated bound and the reason's own, as for [`Unresolved`].
    pub(crate) fn caching(&self) -> ContractCaching {
        let stated = self.persistence.caching();
        match self.reason {
            GapReason::Opaque => stated,
            GapReason::Failed(reason) => stated.most_restrictive(reason.persistence().caching()),
        }
    }
}

/// Patterns plus evidence of any spaces that could not list all their doors.
/// A complete listing can still contain unresolved descriptions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Enumeration {
    /// In the space's enumeration order.
    pub entries: Vec<SpaceEntry>,
    /// Empty for a complete listing.
    pub gaps: Vec<Gap>,
}

impl Enumeration {
    /// A complete listing, possibly empty.
    pub fn complete(entries: Vec<SpaceEntry>) -> Self {
        Self {
            entries,
            gaps: Vec::new(),
        }
    }

    /// Add a gap, retaining any rows the space did obtain.
    pub fn with_gap(mut self, gap: Gap) -> Self {
        self.gaps.push(gap);
        self
    }

    pub(crate) fn extend(&mut self, other: Self) {
        self.entries.extend(other.entries);
        self.gaps.extend(other.gaps);
    }
}

/// Check that a transparent space overlay forwards listing gaps as well as entries.
///
/// `wrap` constructs the overlay around the supplied fixture. This panics if the
/// overlay drops its failed-listing gap, as an implementation that forwards only
/// `entries` does. Use it for overlays whose enumeration should be unchanged.
pub fn assert_enumerate_forwarded(
    wrap: impl FnOnce(std::sync::Arc<dyn crate::Space>) -> std::sync::Arc<dyn crate::Space>,
) {
    struct Fixture;
    impl crate::Space for Fixture {
        fn resolve(&self, _: &crate::Request, _: &crate::Scope) -> crate::Resolution {
            crate::Resolution::Miss
        }
        fn entries(&self) -> Option<Vec<SpaceEntry>> {
            Some(vec![SpaceEntry::new("urn:conformance:door", "fixture")])
        }
        fn enumerate(&self) -> Enumeration {
            Enumeration::complete(self.entries().unwrap()).with_gap(Gap::new(
                GapReason::Failed(UnresolvedReason::Timeout),
                Some("urn:conformance:space".into()),
            ))
        }
    }
    use crate::Space;
    let expected = Fixture.enumerate();
    assert_eq!(
        wrap(std::sync::Arc::new(Fixture)).enumerate(),
        expected,
        "overlay must forward enumeration entries and gaps"
    );
}
