//! The result for one listed door, separate from gaps in the listing itself.

use crate::{ContractCaching, Description, EntryDescription, FailureClass, SpaceEntry};

/// What a description walk learned about one door.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Outcome<T> {
    /// A confirmed contract.
    Described(T),
    /// The contract could not be obtained. No peer error text is carried.
    Unresolved(UnresolvedReason),
    /// A confirmed miss or a pattern excluded by the walk.
    Absent(Absence),
}

/// The endpoint's answer before the walk adds template variables.
pub type DescribeOutcome = Outcome<Description>;
/// The result for an enumerated pattern.
pub type EntryOutcome = Outcome<EntryDescription>;

impl<T> Outcome<T> {
    /// Keep only a confirmed description.
    pub fn described(self) -> Option<T> {
        match self {
            Self::Described(value) => Some(value),
            _ => None,
        }
    }

    pub(crate) fn map<U>(self, f: impl FnOnce(T) -> U) -> Outcome<U> {
        match self {
            Self::Described(value) => Outcome::Described(f(value)),
            Self::Unresolved(reason) => Outcome::Unresolved(reason),
            Self::Absent(reason) => Outcome::Absent(reason),
        }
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
    /// The probe cannot establish which contract the pattern offers.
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
    /// No binding at this exact name.
    Unbound,
    /// A peer confirmed absence for at most the given lifetime.
    PeerMissing(ContractCaching),
    /// A limiter removed the name.
    Limited,
    /// Neither an IRI nor a template with variables.
    Malformed,
}

impl Absence {
    /// Only a remote miss can have a shorter lifetime than the bindings.
    pub fn persistence(self) -> Persistence {
        match self {
            Self::PeerMissing(bound) => Persistence::For(bound),
            _ => Persistence::UntilRebind,
        }
    }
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
    /// The space's identity or origin, when known.
    pub at: Option<String>,
}

impl Gap {
    /// Record a missing part of the listing.
    pub fn new(reason: GapReason, at: Option<String>) -> Self {
        Self { reason, at }
    }

    /// How long this gap may stand.
    pub fn persistence(&self) -> Persistence {
        match self.reason {
            GapReason::Opaque => Persistence::UntilRebind,
            GapReason::Failed(reason) => reason.persistence(),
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
