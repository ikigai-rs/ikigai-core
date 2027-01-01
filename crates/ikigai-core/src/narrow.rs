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
//!   hold is not granted; a root caller narrows to exactly the list. A principal scope
//!   on the list is dropped when the `Narrow` is built, so no caller, root included,
//!   takes on a principal it was not given.
//! - **Wherever the endpoint was found from.** A sibling that an endpoint inside a
//!   [`Level`](crate::Level) asks for is found in the level's own space, not through the
//!   `Narrow`s around the level. The level's frame remembers them, so the sibling, its
//!   `Meta` and a host grant it acts under are narrowed by them too.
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
///
/// # How an outer space keeps it
///
/// The narrowing rides on the hit ([`Resolved`]), as the found levels do. A space that
/// finds its answer in another passes that hit on, changed only through
/// [`Resolution::map_endpoint`](crate::Resolution::map_endpoint),
/// [`Resolved::with_endpoint`] and the other builders, and never builds a new `Resolved`
/// from its parts: one built anew carries no narrowing. An overlay that holds several
/// hits and chooses between them belongs INSIDE the `Narrow`, not around one, since the
/// hit it hands on carries only the narrowing found on its own path.
///
/// An endpoint outside the wrapper that has its own host grant
/// ([`Kernel::with_grants`](crate::Kernel::with_grants)) acts under that grant when an
/// endpoint under the wrapper asks it something, as it does for any caller: the wrapper
/// narrows what is found under it, not what the endpoints it asks were granted.
pub struct Narrow {
    scopes: Arc<BTreeSet<String>>,
    inner: Arc<dyn Space>,
    id: Option<Iri>,
}

impl Narrow {
    /// Narrow every endpoint found under `inner` to `scopes`.
    ///
    /// A principal scope on the list (`urn:cap:principal:…`) is dropped here: the
    /// caller's own principal always stays, and a `Narrow` never names another one, so
    /// even a root caller, which holds every scope, does not become a principal under
    /// it. An empty list (or one of principals only) leaves an endpoint under it only
    /// the caller's principal and exclusions: a door that requires a scope is refused,
    /// and one that requires none still runs.
    pub fn new<I, S>(scopes: I, inner: Arc<dyn Space>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Narrow {
            scopes: Arc::new(
                scopes
                    .into_iter()
                    .map(Into::into)
                    .filter(|scope: &String| !scope.starts_with(PRINCIPAL_SCOPE_PREFIX))
                    .collect(),
            ),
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

    /// Whether it holds no list: the hit was found under no [`Narrow`].
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Feed the lists' contents, in order, each with its length and the count of lists
    /// first, so two different sets of lists never feed alike (ledger #5674, third round):
    /// part of the identity of a scope whose level was found under them.
    pub(crate) fn feed(&self, hasher: &mut blake3::Hasher) {
        crate::hashing::feed_u64(hasher, self.0.len() as u64);
        for list in &self.0 {
            crate::hashing::feed_u64(hasher, list.len() as u64);
            for scope in list.iter() {
                crate::hashing::feed_str(hasher, scope);
            }
        }
    }

    /// Whether the two hold the same lists, by identity, in the same order.
    pub(crate) fn same_as(&self, other: &Narrowing) -> bool {
        self.0.len() == other.0.len() && self.0.iter().zip(&other.0).all(|(a, b)| Arc::ptr_eq(a, b))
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
    /// Report that this resolution was found under a [`Narrow`] allowing `scopes`:
    /// the endpoint runs under it, and so does a sibling found later in the space of
    /// any level already on the found path, since that level lies inside the `Narrow`
    /// too (ledger #5674).
    pub(crate) fn narrowed_to(mut self, scopes: Arc<BTreeSet<String>>) -> Self {
        self.levels.narrowed_outside(&scopes);
        self.narrowing.push(scopes);
        self
    }

    /// Report every list of `narrowing` as [`narrowed_to`](Self::narrowed_to) does, in
    /// place: what a hit found in a level's own space is narrowed by, the narrowing that
    /// level was found under.
    pub(crate) fn narrowed_by(&mut self, narrowing: &Narrowing) {
        for scopes in &narrowing.0 {
            self.levels.narrowed_outside(scopes);
            self.narrowing.push(Arc::clone(scopes));
        }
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
