//! `Narrow`: a space whose endpoints run under only the scopes given to it (ledger #5674).
//!
//! A host that mounts several sources in one kernel gives a caller one capability, and
//! without this every scope in it counts at every source. A `Narrow` around a source
//! says which scopes count there: every endpoint resolved through it runs with the
//! caller's capability attenuated to that fixed list, inside the one request, so the
//! contexts, the deadline, the depth count, the trace and the dependencies go on as
//! they are.
//!
//! The narrowing is reported on the hit ([`Resolved`]) and applied by the kernel right
//! after resolution, before the declared-capability floor, so everything after it (the
//! floor and its refusal, `Meta`, the cache key, the endpoint's invocation, its
//! sub-requests and a host grant it acts under) sees the narrowed capability and
//! nothing else. What the kernel keeps for each narrowed capability:
//!
//! - **The caller's principal and its exclusions.** [`Capability::attenuate`] drops a
//!   principal unless it is asked for by name; the narrowing asks for the caller's own,
//!   so the caller stays who it is. Exclusions are never dropped by narrowing.
//! - **Never more than the caller holds.** A scope on the list that the caller does not
//!   hold is not granted; a root caller narrows to exactly the list.
//! - **Nested wrappers only narrow further**: a name bound under two of them runs under
//!   the scopes both allow.
//!
//! Scopes on the list are matched exactly, as [`Capability::attenuate`] matches them: a
//! list entry ending in `*` keeps only a held scope spelled with that `*`, not every
//! scope under the prefix.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::capability::{Capability, PRINCIPAL_SCOPE_PREFIX};
use crate::iri::Iri;
use crate::request::Request;
use crate::space::{answered, Resolution, Resolved, Scope, Space, SpaceEntry};
use crate::topology::{SpaceKind, Topology};

/// Run every endpoint found under `inner` with the caller's capability narrowed to a
/// fixed list of scopes.
///
/// A host gives each source it mounts only the scopes meant for it. The two spaces
/// below answer to the same scope; the caller was given it for the local notes, so the
/// host narrows the notes to it and the other machine's files to nothing. The caller
/// reads the first and is denied at the second, with the sentence the floor always
/// uses, naming the scope that source's grant lacks:
///
/// ```
/// use std::sync::Arc;
/// use futures::executor::block_on;
/// use ikigai_core::{
///     Capability, Description, EndpointSpace, Error, Exact, Fallback, FnEndpoint, Iri, Kernel,
///     Mount, Narrow, ReprType, Representation, Request, Verb,
/// };
///
/// let files = |id: &'static str| {
///     FnEndpoint::new(id, move |_| {
///         Ok(Representation::new(ReprType::new("text/plain"), id.as_bytes().to_vec()))
///     })
///     .with_description(Description::new(id).verb(Verb::Source).requires("urn:cap:fs:read:."))
/// };
/// let notes = EndpointSpace::new().bind(Exact::new("urn:notes:today"), files("notes"));
/// let office = EndpointSpace::new().bind(Exact::new("urn:office:salary"), files("office"));
/// let caller = Capability::scoped(["urn:cap:fs:read:."]);
/// let kernel = Kernel::new(Arc::new(Fallback::new(vec![
///     Arc::new(Narrow::new(["urn:cap:fs:read:."], Arc::new(Mount::new("urn:notes:", Arc::new(notes))))),
///     Arc::new(Narrow::new(Vec::<String>::new(), Arc::new(Mount::new("urn:office:", Arc::new(office))))),
/// ])));
/// let read = |name: &str| Request::new(Verb::Source, Iri::parse(name).unwrap());
/// assert_eq!(block_on(kernel.issue(read("urn:notes:today"), &caller)).unwrap().bytes, b"notes");
/// let err = block_on(kernel.issue(read("urn:office:salary"), &caller)).unwrap_err();
/// assert!(matches!(err, Error::Denied(_)));
/// ```
///
/// The list is the host's, fixed when it builds the space, as a [`Mount`](crate::Mount)'s
/// prefix is. A host serving several callers builds a kernel for each, as a caller's
/// grant for each source differs.
pub struct Narrow {
    scopes: Arc<BTreeSet<String>>,
    inner: Arc<dyn Space>,
    id: Option<Iri>,
}

impl Narrow {
    /// Narrow every endpoint found under `inner` to `scopes`.
    pub fn new<I, S>(scopes: I, inner: Arc<dyn Space>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Narrow {
            scopes: Arc::new(scopes.into_iter().map(Into::into).collect()),
            inner,
            id: None,
        }
    }

    /// Claim an identity for this space (builder): what a hit through it reports as
    /// [`answered_by`](Resolved::answered_by) when nothing inside named itself, and the
    /// IRI its topology node is named by.
    pub fn named(mut self, id: Iri) -> Self {
        self.id = Some(id);
        self
    }

    /// The scopes an endpoint under this space may run with, sorted.
    pub fn scopes(&self) -> impl Iterator<Item = &str> + '_ {
        self.scopes.iter().map(String::as_str)
    }
}

impl Space for Narrow {
    fn resolve(&self, request: &Request, scope: &Scope) -> Resolution {
        match answered(self.inner.resolve(request, scope), &self.id) {
            Resolution::Hit(hit) => Resolution::Hit(hit.narrowed_to(Arc::clone(&self.scopes))),
            Resolution::Miss => Resolution::Miss,
        }
    }

    fn entries(&self) -> Option<Vec<SpaceEntry>> {
        self.inner.entries()
    }

    fn enumerate(&self) -> crate::Enumeration {
        self.inner.enumerate()
    }

    fn id(&self) -> Option<Iri> {
        self.id.clone()
    }

    fn topology(&self) -> Topology {
        Topology::new(SpaceKind::Narrow {
            scopes: self.scopes.iter().cloned().collect(),
        })
        .with_id(self.id.clone())
        .child(self.inner.topology())
    }
}

/// The lists a hit was narrowed by, one per [`Narrow`] on its path. Empty, and so
/// unallocated, on every path without one.
#[derive(Clone, Debug, Default)]
pub(crate) struct Narrowing(Vec<Arc<BTreeSet<String>>>);

impl Narrowing {
    /// Add one more list: the capability is narrowed by every list it holds.
    pub(crate) fn push(&mut self, scopes: Arc<BTreeSet<String>>) {
        if !self.0.iter().any(|held| Arc::ptr_eq(held, &scopes)) {
            self.0.push(scopes);
        }
    }

    /// `capability` narrowed by every list: attenuated to each in turn, with the
    /// caller's own principal asked for by name, so it stays; exclusions stay as
    /// attenuation always keeps them. `None` when there is nothing to narrow.
    pub(crate) fn apply(&self, capability: &Capability) -> Option<Capability> {
        let (first, rest) = self.0.split_first()?;
        let mut narrowed = narrow_once(capability, first);
        for scopes in rest {
            narrowed = narrow_once(&narrowed, scopes);
        }
        Some(narrowed)
    }
}

/// `capability` attenuated to `scopes` and its own principal, asked for by name.
fn narrow_once(capability: &Capability, scopes: &BTreeSet<String>) -> Capability {
    let principal = capability
        .principal()
        .map(|principal| format!("{PRINCIPAL_SCOPE_PREFIX}{principal}"));
    capability.attenuate(scopes.iter().cloned().chain(principal))
}

impl Resolved {
    /// Report that this resolution was found under a [`Narrow`] allowing `scopes`.
    pub(crate) fn narrowed_to(mut self, scopes: Arc<BTreeSet<String>>) -> Self {
        self.narrowing.push(scopes);
        self
    }

    /// The narrowing found on this resolution's path.
    pub(crate) fn narrowing(&self) -> &Narrowing {
        &self.narrowing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lists(lists: &[&[&str]]) -> Narrowing {
        let mut narrowing = Narrowing::default();
        for list in lists {
            narrowing.push(Arc::new(list.iter().map(|s| s.to_string()).collect()));
        }
        narrowing
    }

    #[test]
    fn nothing_to_narrow_is_none() {
        assert!(Narrowing::default()
            .apply(&Capability::scoped(["urn:cap:a"]))
            .is_none());
    }

    #[test]
    fn the_principal_and_the_exclusions_stay_and_nothing_is_added() {
        let caller = Capability::scoped(["urn:cap:a", "urn:cap:b", "urn:cap:fs:read:-/secret"])
            .with_principal("urn:example:alice")
            .unwrap();
        let narrowed = lists(&[&[
            "urn:cap:a",
            "urn:cap:c",
            "urn:cap:principal:urn:example:bob",
        ]])
        .apply(&caller)
        .unwrap();
        assert_eq!(narrowed.principal(), Some("urn:example:alice"));
        assert!(narrowed.allows("urn:cap:a"));
        assert!(!narrowed.allows("urn:cap:b"));
        assert!(!narrowed.allows("urn:cap:c"));
        assert!(narrowed
            .scopes()
            .unwrap()
            .contains("urn:cap:fs:read:-/secret"));
    }

    #[test]
    fn root_narrows_to_the_list_and_nested_lists_intersect() {
        let narrowed = lists(&[&["urn:cap:a", "urn:cap:b"], &["urn:cap:b", "urn:cap:c"]])
            .apply(&Capability::root())
            .unwrap();
        assert_eq!(narrowed, Capability::scoped(["urn:cap:b"]));
    }
}
