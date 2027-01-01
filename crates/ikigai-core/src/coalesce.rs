//! **Coalescing concurrent misses on one chain key** (ledger #5124, build item B1 of
//! `docs/design/cut-in-flight-and-coalescing.md`). Opt-in with
//! [`Kernel::with_coalescing`](crate::Kernel::with_coalescing); off by default, and with it
//! off nothing here is allocated, locked or counted.
//!
//! One computation at a time per [`CacheKey`] (request id, capability fingerprint and scope
//! fingerprint, note §3.1 and §3.2). A miss under the lookup's lock either becomes the
//! **leader** (no flight yet) or **joins** the leader's flight as a waiter. When the leader
//! ends, however it ends (an answer, a failure, a panic, a dropped future), its drop guard
//! publishes how it ended and wakes every waiter.
//!
//! A woken waiter does not take the leader's answer from the flight. It looks the key up
//! again, so it is served only what the cache itself would serve it at that moment: an
//! answer the leader **stored**, under the cache's own validity rules. That is the note's
//! §2.2 in its cheap case: an answer cut in flight (any cut on its dependency set since the
//! leader's snapshot) is declined by the store and so never served, a one-shot body and an
//! `Always` answer are never stored and so never shared, and a failure is shared only when
//! it was stored with a stated expiry (§3.5).
//!
//! A waiter whose second lookup misses is **released** and computes alone, never behind a
//! new leader, so an unshared failure releases every waiter at once (§3.5). The one
//! exception is a leader that was **abandoned** (its future dropped, or a panic, before it
//! settled): its waiters look again and the first to miss becomes the new leader (§3.4).

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};

use crate::cache::{CacheCounts, CacheKey, ReprCache};
use crate::repr::Time;

/// The [`TraceEvent::notes`](crate::TraceEvent::notes) key on the event of a request
/// served from the cache after it waited on another caller's computation of the same answer
/// (ledger #5124), paired with [`COALESCED_NOTE_TEXT`]. The event is a hit, as a cache hit's is.
pub const COALESCED_NOTE: &str = "coalesced";

/// The value of [`COALESCED_NOTE`].
pub const COALESCED_NOTE_TEXT: &str = "served after waiting for another caller's computation of it";

/// The `Timeout` of a waiter whose deadline passed first. Out of line, like [`note`].
#[inline(never)]
pub(crate) fn waited_past() -> crate::Error {
    crate::Error::Timeout(WAITED_PAST.into())
}

#[inline(never)]
pub(crate) fn note() -> (String, String) {
    (COALESCED_NOTE.to_string(), COALESCED_NOTE_TEXT.to_string())
}

/// The `Timeout` a waiter returns when its run's deadline passes before the computation it
/// joined ends.
pub(crate) const WAITED_PAST: &str =
    "the run's deadline passed while it waited for the same request computed by another caller";

/// How a leader's computation ended, as its waiters are told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    /// The answer (or a failure with a stated expiry) was stored: look again.
    Stored,
    /// The store declined it as cut in flight (note §2.2).
    Cut,
    /// A failure that was not stored (§3.5).
    Failure,
    /// An answer that cannot be shared: a one-shot body, an `Always` answer, or one the
    /// store declined for any reason but a cut (§3.6).
    OneShot,
    /// The leader's future was dropped, or it panicked, before it settled (§3.4).
    Abandoned,
}

impl Ended {
    /// How a computed answer's store ended: stored, declined as cut in flight, or not
    /// shareable.
    pub(crate) fn of(stored: bool, why: &crate::uncached::Uncached) -> Self {
        if stored {
            Ended::Stored
        } else if why.declined == Some(crate::uncached::Declined::CutInFlight) {
            Ended::Cut
        } else {
            Ended::OneShot
        }
    }

    /// How a failure ended: stored with its stated expiry, or not shared.
    pub(crate) fn failed(stored: bool) -> Self {
        if stored {
            Ended::Stored
        } else {
            Ended::Failure
        }
    }
}

/// How many keys the hint remembers (§3.6), the bound `evicted_keys` has. Past it the hint
/// starts over: forgetting one costs a key one wait for nothing.
const HINTS: usize = 4096;

/// The flights in progress, by key, and the hint: present only on a kernel that opted in.
#[derive(Default)]
pub(crate) struct Flights {
    pub(crate) map: HashMap<CacheKey, Flight>,
    /// Keys whose last computation ended with nothing to share: a one-shot body, an
    /// `Always` answer, a failure with no expiry (§3.6). A miss on one computes alone
    /// instead of waiting for nothing, until a computation of the key stores again.
    hint: HashSet<CacheKey>,
}

/// One key's computation in progress: its leader's deadline and what its waiters share.
pub(crate) struct Flight {
    deadline: Option<Time>,
    /// The leader's nesting depth. A miss joins only a leader at its own depth or deeper:
    /// every sub-request is one deeper than its issuer, so a chain of waits that closed
    /// into a cycle (a computation waiting, through its own sub-requests, on itself) would
    /// have to climb forever. Such a miss computes alone, as it would today, and meets the
    /// nesting budget.
    depth: u32,
    shared: Arc<Shared>,
}

#[derive(Default)]
pub(crate) struct Shared {
    state: Mutex<SharedState>,
}

#[derive(Default)]
struct SharedState {
    /// What the leader's store said, first word wins.
    settled: Option<Ended>,
    /// Set once, by the leader's drop guard: the flight is over.
    ended: Option<Ended>,
    /// The waiters still waiting, each under its own id so a dropped waiter removes only
    /// its own entry.
    wakers: Vec<(u64, Waker)>,
    next: u64,
}

/// What a request is to its key's flight.
#[derive(Default)]
pub(crate) enum Role<'a> {
    /// Not in a flight: coalescing is off, or the path is not eligible.
    #[default]
    None,
    /// Computing for the waiters that joined.
    Leader(#[allow(dead_code)] Leader<'a>), // held for its drop guard only
    /// Joined a leader and not yet woken.
    Waiter(Arc<Shared>, u64),
    /// Woken, about to look again.
    Woke(Ended),
    /// Released (or refused a short leader): computes on its own, joins nothing.
    Alone,
}

impl Role<'_> {
    #[cfg(test)]
    pub(crate) fn is_waiting(&self) -> bool {
        matches!(self, Role::Waiter(..))
    }

    pub(crate) fn woke(&self) -> bool {
        matches!(self, Role::Woke(_))
    }
}

/// Whether a leader with deadline `leader` can outlast a waiter with deadline `own` (§3.3):
/// no deadline, or one at or after the waiter's.
fn outlasts(leader: Option<Time>, own: Option<Time>) -> bool {
    match (leader, own) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(leader), Some(own)) => leader >= own,
    }
}

/// Register a miss under the lookup's lock: lead, join, or compute alone.
#[inline(never)]
pub(crate) fn register<'a>(
    cache: &'a ReprCache,
    key: &'a CacheKey,
    (role, deadline, depth): (&mut Role<'a>, Option<Time>, u32),
    flights: &mut Flights,
    counts: &mut CacheCounts,
) {
    match std::mem::take(role) {
        Role::None => {}
        Role::Woke(Ended::Abandoned) => counts.released_abandoned += 1,
        Role::Woke(ended) => {
            match ended {
                // Stored, yet not served to this waiter: cut (or evicted) since.
                Ended::Stored | Ended::Cut => counts.released_cut += 1,
                Ended::Failure => counts.released_failure += 1,
                Ended::OneShot | Ended::Abandoned => counts.released_one_shot += 1,
            }
            *role = Role::Alone;
            return;
        }
        other => {
            // A leader, a waiter or a released request looks only once more: as it was.
            *role = other;
            return;
        }
    }
    if flights.hint.contains(key) {
        *role = Role::Alone;
        return;
    }
    match flights.map.get(key) {
        None => {
            let shared = Arc::new(Shared::default());
            flights.map.insert(
                *key,
                Flight {
                    deadline,
                    depth,
                    shared: Arc::clone(&shared),
                },
            );
            *role = Role::Leader(Leader { cache, key, shared });
        }
        Some(flight) if depth > flight.depth => *role = Role::Alone,
        Some(flight) if outlasts(flight.deadline, deadline) => {
            let mut state = flight
                .shared
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let id = state.next;
            state.next += 1;
            drop(state);
            *role = Role::Waiter(Arc::clone(&flight.shared), id);
        }
        Some(_) => {
            counts.released_budget += 1;
            *role = Role::Alone;
        }
    }
}

/// Record how a computation of `key` ended, as its store decided: for its flight's
/// waiters (the first word wins), and in the hint.
pub(crate) fn settle(flights: &mut Flights, key: &CacheKey, ended: Ended) {
    match ended {
        Ended::Stored => {
            flights.hint.remove(key);
        }
        Ended::Failure | Ended::OneShot => {
            if flights.hint.len() >= HINTS {
                flights.hint.clear();
            }
            flights.hint.insert(*key);
        }
        Ended::Cut | Ended::Abandoned => {}
    }
    if let Some(flight) = flights.map.get(key) {
        let mut state = flight
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.settled.get_or_insert(ended);
    }
}

/// The leader's drop guard: ends the flight on every path, a canceled future and a panic
/// included, and wakes every waiter.
pub(crate) struct Leader<'a> {
    cache: &'a ReprCache,
    key: &'a CacheKey,
    shared: Arc<Shared>,
}

impl Drop for Leader<'_> {
    #[inline(never)]
    fn drop(&mut self) {
        // No new waiter can join once the flight leaves the map, and this guard can itself
        // be dropped during unwinding, so a poisoned lock is taken as it is.
        self.cache.end_flight(self.key, &self.shared);
        let wakers = {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.ended = Some(state.settled.unwrap_or(Ended::Abandoned));
            std::mem::take(&mut state.wakers)
        };
        for (_, waker) in wakers {
            waker.wake();
        }
    }
}

impl Flight {
    pub(crate) fn is(&self, shared: &Arc<Shared>) -> bool {
        Arc::ptr_eq(&self.shared, shared)
    }
}

/// What bounds a waiter's wait (§3.3): a sleep on the kernel's timer until the run's
/// deadline, when the kernel has a timer, a clock and the run a deadline. Without one of
/// them, the wait is bounded by the leader, whose deadline is none or at or after the
/// waiter's own (a waiter joins no other).
pub(crate) fn sleep_until(
    timer: Option<Arc<dyn crate::listener::Timer>>,
    now: Option<Time>,
    deadline: Option<Time>,
) -> Option<crate::BoxFuture<()>> {
    let (timer, now, deadline) = (timer?, now?, deadline?);
    let left = deadline.as_millis().saturating_sub(now.as_millis());
    Some(timer.sleep(std::time::Duration::from_millis(left)))
}

/// Wait for the leader, or for `sleep` to end first: `None` when the deadline came first,
/// and the waiter then leaves the flight (its [`Wait`] is dropped, removing its entry).
pub(crate) async fn within(wait: Wait, sleep: Option<crate::BoxFuture<()>>) -> Option<Ended> {
    match sleep {
        None => Some(wait.await),
        Some(sleep) => match futures_util::future::select(wait, sleep).await {
            futures_util::future::Either::Left((ended, _)) => Some(ended),
            futures_util::future::Either::Right(_) => None,
        },
    }
}

/// A waiter's wait for its leader to end. Dropped while waiting, it removes only its own
/// entry.
pub(crate) struct Wait {
    shared: Arc<Shared>,
    id: u64,
}

impl Wait {
    pub(crate) fn new(shared: Arc<Shared>, id: u64) -> Self {
        Wait { shared, id }
    }
}

impl Future for Wait {
    type Output = Ended;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Ended> {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(ended) = state.ended {
            return Poll::Ready(ended);
        }
        let id = self.id;
        match state.wakers.iter_mut().find(|(own, _)| *own == id) {
            Some((_, waker)) => waker.clone_from(cx.waker()),
            None => state.wakers.push((id, cx.waker().clone())),
        }
        Poll::Pending
    }
}

impl Drop for Wait {
    fn drop(&mut self) {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let id = self.id;
        state.wakers.retain(|(own, _)| *own != id);
    }
}
