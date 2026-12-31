//! **Listener resources**: a [`CutListener`] a client can create, drain and delete by
//! name, `urn:kernel:listener:id:{id}`, so a caller on any door can wait for a change
//! instead of polling (design note `docs/design/events-and-resources.md`, section 8.3
//! and section 9 item 1; `docs/design/push.md`, "Named resources and authority").
//!
//! | verb | target | does |
//! |---|---|---|
//! | `sink` | `urn:kernel:listener` with `exact=` and/or `prefix=` | creates one, answers its IRI |
//! | `source` | `urn:kernel:listener:id:{id}`, optional `wait={s}` | drains it, waiting up to `s` seconds for a cut |
//! | `delete` | `urn:kernel:listener:id:{id}` | removes it |
//!
//! # Authority
//!
//! Every verb requires [`CAP_LISTEN`]. A listener hears what [`Kernel::listen`] would
//! hear under its creator's capability: root hears every matching cut, any other
//! capability only cuts of threads that entries in its own partition rest on, and, for an
//! action shared by scope set ([`Sharing::ScopeSet`](crate::Sharing::ScopeSet), ledger
//! #5016), entries in its scope set's shared partition: those another principal with the
//! same scopes read included. Every one of them is an entry the creator's own capability
//! could read: the kernel keys a request in the shared partition only when the
//! principal-free capability itself passes the action's floor for it, so every holder of
//! that scope set passes it too (see "Hearing" below). That per-request rule is the
//! guard, not `Description::validate`.
//!
//! **The id is not a bearer token.** Holding it grants nothing: every drain and delete
//! is checked against the caller's own capability, and refused unless the caller holds
//! `urn:cap:kernel:listen` and its **scope set** equals the scope set of the capability
//! that created the listener. That scope set is what is compared, not a capability
//! value: it is the same key the cache partitions by. So every caller whose scope set
//! is equal shares a listener today: every root caller, two sessions of one role, and a
//! capability attenuated to the same set may drain and delete each other's listeners,
//! count against one [`LISTENERS_PER_CAPABILITY`] bound, and are all stopped by one
//! [`Kernel::revoke_listeners`] call. A listener that does not exist and one whose
//! creator's scope set differs are refused with the same sentence, so an id cannot be
//! probed. Whether identity should be something narrower a door supplies is an open
//! decision.
//!
//! **The grant is rechecked at every drain**, each wake and each re-arm, never only at
//! creation. A host that revokes a grant calls [`Kernel::revoke_listeners`]: every
//! listener created under that scope set stops hearing at once, a wait in progress
//! wakes and is refused. Later drains are refused as revoked until a create reclaims
//! the entry, after which its id is unknown.
//!
//! `exact` and `prefix` split on commas and whitespace. A name containing a comma
//! cannot be selected exactly; select it with a prefix ending before the comma instead.
//!
//! # Hearing, and the lost-change window
//!
//! A non-root listener hears a cut only while a cache entry in one of its partitions is
//! resident: one computed under its creator's capability, or, for an action shared by
//! scope set, one computed for any caller whose scopes are the creator's without the
//! principal, which the kernel stores there only when that principal-free capability
//! passes the action's floor, so the creator could read it too. A cut that lands while
//! the caller's re-read is still computing leaves no such entry behind, so that cut is
//! not heard, and neither is any later one until the caller reads again: the caller
//! would hold a stale value while every drain says `cuts 0`. A correct client therefore
//! **re-reads after every drain that names a cut and after every `cuts 0` deadline**:
//!
//! ```text
//! read
//! loop: drain wait=60; read
//! ```
//!
//! # Delivery is at most once
//!
//! A drain takes what it answers out of the listener. A drain whose answer is lost on
//! the way to the caller loses those cuts, and `dropped` does not count them; `dropped`
//! counts only cuts the bounded queue could not hold. Re-reading after every drain, as
//! above, is what makes a lost answer harmless.
//!
//! # Lifetime
//!
//! A listener leaves through `delete`, or is reclaimed: a revoked one at the next
//! create, and on a kernel with a [`Clock`](crate::Clock) ([`Kernel::with_clock`]) a
//! live one not drained for [`LISTENER_IDLE_SECS`] seconds, at the next create (a wait
//! in progress counts as use). The wall clock can step: a forward step can cause early
//! reclaim, while a backward step can delay it. Core has a [`MonotonicClock`](crate::MonotonicClock), but a kernel takes only a wall
//! [`Clock`](crate::Clock); a kernel given none reclaims nothing by idleness. A reclaimed listener's id is refused as unknown. `source
//! urn:kernel:listener` lists the caller's own listener IRIs, one per line, so a caller
//! that lost them can delete them. The registry lives in the [`Kernel`] value and is not
//! persisted: when the kernel is dropped or the process restarts, every
//! listener is gone, and a drain of an old id is refused as unknown. The caller then
//! creates a new listener and re-reads everything the old one covered.
//!
//! A drain's start and wake count as use; listing does not. Revoked entries are dropped
//! at anyone's next create; until then a drain says the grant was revoked, afterward it
//! is unknown. Lists omit revoked entries and sort by id text, not creation order.
//!
//! The total bound is first come, with no share per caller. One holder of six extra
//! scopes can attenuate to 64 scope sets, fill all 1,024 places, and leave every other
//! caller, root included, refused. `revoke_listeners` on one exact set frees only that
//! set's 16 places, not its other attenuations. Without a clock,
//! idle entries never leave; repeated drains can keep them alive with a clock. These
//! limits and the idle interval are constants, not kernel options.
//!
//! # A wake is a hint, never proof
//!
//! A drain says which threads were cut and how many cuts were dropped, nothing more.
//! The caller reads again to learn what changed, and must not treat a cut as proof
//! that anything did. A non-zero `dropped` means the history is incomplete: re-read
//! everything the listener covers.
//!
//! # Bounds
//!
//! At most [`LISTENERS_PER_CAPABILITY`] listeners per scope set, [`MAX_LISTENERS`] in
//! the whole kernel (every cut walks every listener), [`MAX_LISTENER_NAMES`] names per
//! listener, at most [`MAX_LISTENER_NAME_LEN`] bytes per name, and a wait of at most [`MAX_LISTENER_WAIT_SECS`] seconds; past any bound the request is refused with a
//! sentence naming the bound. Each listener's queue is bounded as every
//! [`CutListener`]'s is. A wait needs a host timer ([`Kernel::with_timer`]): a kernel
//! with none refuses a non-zero `wait=` rather than block without a deadline.
//! An elapsed `wait=` answers `cuts 0` when there are no cuts. If the run's own
//! deadline ends the wait, the drain answers a `timeout:` error and keeps the cuts.
//! A kernel with a timer but no clock refuses a waiting drain with a run deadline.

use std::collections::hash_map::RandomState;
use std::collections::BTreeMap;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::arg::ArgRef;
use crate::capability::Capability;
use crate::endpoint::BoxFuture;
use crate::error::{Error, Result};
use crate::kernel::{capability_key, Kernel};
use crate::listen::{CutBatch, CutListener, ListenSpec, CAP_LISTEN};
use crate::repr::{ReprType, Representation};
use crate::request::Request;
use crate::verb::Verb;

/// The collection: `sink` creates a listener.
pub const LISTENER_NS: &str = "urn:kernel:listener";

/// The prefix of one listener's IRI; the id follows it.
pub const LISTENER_ID_PREFIX: &str = "urn:kernel:listener:id:";

/// How many listeners one scope set may hold at once.
pub const LISTENERS_PER_CAPABILITY: usize = 16;

/// How many listeners the whole kernel holds at once, over every capability. Every cut
/// walks every registered listener, so this bounds what one cut costs.
pub const MAX_LISTENERS: usize = 1024;

/// How many thread names (`exact` plus `prefix`) one listener may name.
pub const MAX_LISTENER_NAMES: usize = 64;

/// Maximum length of one exact name or prefix, in bytes.
pub const MAX_LISTENER_NAME_LEN: usize = 4096;

/// How long a listener may go undrained before the kernel reclaims it, in seconds,
/// read on the kernel's [`Clock`](crate::Clock). Longer than the longest wait, so a
/// client that drains in a loop is never reclaimed.
pub const LISTENER_IDLE_SECS: u64 = 600;

/// The longest `wait=` a drain accepts, in seconds.
pub const MAX_LISTENER_WAIT_SECS: u64 = 60;

/// The longest id a listener IRI carries: the ikigai-events crate's `ListenerId` bound.
pub const MAX_LISTENER_ID_LEN: usize = 128;

/// A host-supplied timer, so a wait can end on a deadline. Runtime-free: the host
/// returns a future that resolves after `duration`, on whatever executor it runs.
pub trait Timer: Send + Sync {
    /// A future that resolves once `duration` has elapsed.
    fn sleep(&self, duration: Duration) -> BoxFuture<()>;
}

struct Entry {
    creator: u64,
    /// `None` once revoked: it hears nothing more, and every drain is refused.
    listener: Option<Arc<CutListener>>,
    /// Whether a wait is in progress; one at a time.
    waiting: bool,
    /// When it was created or last drained, in milliseconds on the kernel's clock;
    /// `None` on a kernel with no clock, which reclaims nothing by idleness.
    used: Option<u64>,
}

/// The kernel's listener resources, by id.
#[derive(Default)]
pub(crate) struct ListenerRegistry {
    entries: Mutex<BTreeMap<String, Entry>>,
    minted: AtomicU64,
    hasher: RandomState,
}

/// Whether `id` is a well-formed listener id: 1 to [`MAX_LISTENER_ID_LEN`] RFC 3986
/// unreserved characters (`A-Z a-z 0-9 - . _ ~`).
pub fn is_listener_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_LISTENER_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

const NOT_YOURS: &str = "this capability holds no listener with that id; a listener id is not a \
                         bearer token, and only a caller whose scope set equals its creator's \
                         may drain or delete it";
const REVOKED: &str =
    "this listener's grant was revoked; create a new one under the current capability and \
                       re-read what it covered; this one is removed at the next create";

impl ListenerRegistry {
    /// A fresh id: a sequence number and 64 bits from this process's random hasher
    /// keys, lowercase hex joined by `-`, all unreserved characters, well under 128.
    fn mint(&self) -> String {
        let n = self.minted.fetch_add(1, Ordering::Relaxed);
        format!("{n:x}-{:016x}", self.hasher.hash_one(n))
    }

    /// Reclaim what no one can use: a revoked listener at once, and a live one that has
    /// not been drained for [`LISTENER_IDLE_SECS`] (only on a kernel with a clock).
    fn reclaim(entries: &mut BTreeMap<String, Entry>, now: Option<u64>) {
        let idle_ms = LISTENER_IDLE_SECS * 1000;
        entries.retain(|_, e| {
            let idle = matches!((now, e.used), (Some(now), Some(used))
                if !e.waiting && now.saturating_sub(used) >= idle_ms);
            let keep = e.listener.is_some() && !idle;
            if !keep {
                if let Some(listener) = &e.listener {
                    listener.close();
                }
            }
            keep
        });
    }

    fn create(&self, listener: CutListener, creator: u64, now: Option<u64>) -> Result<String> {
        let mut entries = self.entries.lock().expect("listener registry");
        Self::reclaim(&mut entries, now);
        let held = entries.values().filter(|e| e.creator == creator).count();
        if held >= LISTENERS_PER_CAPABILITY {
            return Err(Error::Refused(format!(
                "this scope set already holds {held} listeners, the most one scope set may \
                 hold ({LISTENERS_PER_CAPABILITY}); delete one before creating another"
            )));
        }
        if entries.len() >= MAX_LISTENERS {
            return Err(Error::Refused(format!(
                "this kernel already holds {} listeners, the most it holds at once \
                 ({MAX_LISTENERS}); wait for an idle one to be reclaimed",
                entries.len()
            )));
        }
        let id = self.mint();
        debug_assert!(is_listener_id(&id));
        entries.insert(
            id.clone(),
            Entry {
                creator,
                listener: Some(Arc::new(listener)),
                waiting: false,
                used: now,
            },
        );
        Ok(id)
    }

    /// The caller's live listener, rechecked: refused when the id is unknown, another
    /// capability's, or revoked.
    fn check(&self, id: &str, caller: u64, now: Option<u64>) -> Result<Arc<CutListener>> {
        let mut entries = self.entries.lock().expect("listener registry");
        match entries.get_mut(id) {
            Some(entry) if entry.creator == caller => match &entry.listener {
                Some(listener) => {
                    entry.used = now;
                    Ok(listener.clone())
                }
                None => Err(Error::Denied(REVOKED.into())),
            },
            _ => Err(Error::Denied(NOT_YOURS.into())),
        }
    }

    /// The caller's live listener ids, in id order.
    fn list(&self, caller: u64) -> Vec<String> {
        let entries = self.entries.lock().expect("listener registry");
        entries
            .iter()
            .filter(|(_, e)| e.creator == caller && e.listener.is_some())
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn set_waiting(&self, id: &str, waiting: bool) -> bool {
        let mut entries = self.entries.lock().expect("listener registry");
        match entries.get_mut(id) {
            Some(entry) if waiting && entry.waiting => false,
            Some(entry) => {
                entry.waiting = waiting;
                true
            }
            None => !waiting,
        }
    }

    fn delete(&self, id: &str, caller: u64) -> Result<()> {
        let mut entries = self.entries.lock().expect("listener registry");
        match entries.get(id) {
            Some(entry) if entry.creator == caller => {
                if let Some(listener) = entries.remove(id).and_then(|e| e.listener) {
                    listener.close();
                }
                Ok(())
            }
            _ => Err(Error::Denied(NOT_YOURS.into())),
        }
    }

    fn revoke(&self, creator: u64) -> usize {
        let closed: Vec<Arc<CutListener>> = {
            let mut entries = self.entries.lock().expect("listener registry");
            entries
                .values_mut()
                .filter(|e| e.creator == creator)
                .filter_map(|e| e.listener.take())
                .collect()
        };
        // Woken only after the registry lock is released.
        for listener in &closed {
            listener.close();
        }
        closed.len()
    }
}

/// Clears an entry's `waiting` flag however the wait ends, a drop included.
struct WaitGuard<'a> {
    registry: &'a ListenerRegistry,
    id: &'a str,
}

impl Drop for WaitGuard<'_> {
    fn drop(&mut self) {
        self.registry.set_waiting(self.id, false);
    }
}

fn text(body: String) -> Representation {
    Representation::new(
        ReprType::new("text/plain").with_param("charset", "utf-8"),
        body.into_bytes(),
    )
}

fn arg<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    match request.args.get(name) {
        Some(ArgRef::Inline(bytes)) => std::str::from_utf8(bytes)
            .ok()
            .filter(|v| !v.trim().is_empty()),
        _ => None,
    }
}

fn names(value: Option<&str>) -> impl Iterator<Item = &str> {
    value
        .unwrap_or("")
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
}

/// The drained batch as text: a count line, a dropped line, then one `cut {sequence}
/// {thread}` line per cut, oldest first. Plain lines so a shell script can read it.
fn render(batch: &CutBatch) -> Representation {
    let mut body = format!("cuts {}\ndropped {}\n", batch.events.len(), batch.dropped);
    for event in &batch.events {
        body.push_str(&format!(
            "cut {} {}\n",
            event.sequence,
            event.thread.as_str()
        ));
    }
    text(body)
}

fn wait_secs(request: &Request) -> Result<u64> {
    let Some(ArgRef::Inline(bytes)) = request.args.get("wait") else {
        return Ok(0);
    };
    // The argument loop has already checked UTF-8. Trim as validate's args parser does.
    let value = std::str::from_utf8(bytes)
        .expect("checked wait argument")
        .trim();
    let secs = value
        .parse::<u64>()
        .ok()
        .filter(|secs| secs.to_string() == value)
        .ok_or_else(|| Error::InvalidArgument {
            name: "wait".to_string(),
            detail: format!(
                "use decimal seconds from 0 to {MAX_LISTENER_WAIT_SECS}, without a sign or leading zeroes; surrounding whitespace is ignored"
            ),
        })?;
    if secs > MAX_LISTENER_WAIT_SECS {
        return Err(Error::InvalidArgument {
            name: "wait".to_string(),
            detail: format!(
                "a wait of {secs} seconds is longer than the longest a drain waits \
                 ({MAX_LISTENER_WAIT_SECS} seconds); wait again after it answers"
            ),
        });
    }
    Ok(secs)
}

impl Kernel {
    /// Stop every listener resource created under `capability`'s scope set: each stops
    /// hearing at once, a wait in progress wakes and is refused, and every later drain
    /// is refused as revoked until a create reclaims it, then as unknown. The scope set is what is compared, so
    /// this also stops the listeners of every other capability with an equal scope set
    /// (every root caller, two sessions of one role); see the module's "Authority". The host calls this when it revokes the grant behind
    /// `capability`; the kernel has no other way to learn that a capability value is no
    /// longer good. Answers how many listeners were stopped.
    pub fn revoke_listeners(&self, capability: &Capability) -> usize {
        self.listener_registry().revoke(capability_key(capability))
    }

    /// The `urn:kernel:listener` arm of the kernel namespace. `op` is the suffix after
    /// `urn:kernel:`. The declared scope (`urn:cap:kernel:listen`) was already checked
    /// by the caller; it is checked again here, at every drain, as the module requires.
    pub(crate) async fn answer_listener(
        &self,
        op: &str,
        request: &Request,
        capability: &Capability,
    ) -> Result<Representation> {
        if !capability.allows(CAP_LISTEN) {
            return Err(Error::Denied(
                format!("capability does not grant `{CAP_LISTEN}`").into(),
            ));
        }
        let caller = capability_key(capability);
        let registry = self.listener_registry();
        let now = || self.clock().map(|clock| clock.now().0);
        let id = match op.strip_prefix("listener:id:") {
            Some(id) if is_listener_id(id) => Some(id),
            Some(_) => {
                return Err(Error::InvalidArgument {
                    name: "id".to_string(),
                    detail: format!(
                        "a listener id is 1 to {MAX_LISTENER_ID_LEN} unreserved characters \
                         (letters, digits, `-`, `.`, `_`, `~`)"
                    ),
                })
            }
            None if op == "listener" => None,
            None => return Err(Error::Unresolved(request.target.clone())),
        };
        // The listener's arguments are its declared contract (ledger #5328): the one rule
        // `ActionSpec::undeclared` refuses what the action does not take, with the
        // kernel's sentence, where a hand-written allow-list per verb used to.
        let spec = crate::kernel_ops::description(op)
            .and_then(|description| {
                description
                    .action_specs()
                    .into_iter()
                    .find(|spec| spec.verb == request.verb && request.verb != Verb::Meta)
            })
            .ok_or_else(|| Error::Unsupported {
                verb: Some(request.verb),
                detail: format!("{} does not answer this verb", request.target),
            })?;
        let undeclared = spec.undeclared(
            request
                .args
                .iter()
                .map(|(name, arg)| (name.as_str(), crate::kernel::arg_text(arg))),
            Some(self.transport_arguments()),
        );
        if !undeclared.is_empty() {
            return Err(crate::check::undeclared_refusal(
                &spec,
                request.verb,
                request.target.as_str(),
                &undeclared,
            ));
        }
        for (name, value) in &request.args {
            if !spec.inputs.iter().any(|input| input.name == *name) {
                // Accepted without being declared (`as`, a blank `content`, a registered
                // transport name): not the listener's to read.
                continue;
            }
            let ArgRef::Inline(bytes) = value else {
                return Err(Error::InvalidArgument {
                    name: name.clone(),
                    detail: format!("`{name}` must be given inline"),
                });
            };
            let text = std::str::from_utf8(bytes).map_err(|_| Error::InvalidArgument {
                name: name.clone(),
                detail: "value must be UTF-8".into(),
            })?;
            if name == "as" && text.trim() != "text/plain" {
                return Err(Error::InvalidArgument {
                    name: name.clone(),
                    detail: format!(
                        "`{}` is not a face of `{}` (text/plain)",
                        text.trim(),
                        request.target
                    ),
                });
            }
            if name == "content" && !text.trim().is_empty() {
                return Err(Error::InvalidArgument {
                    name: name.clone(),
                    detail: if request.verb == Verb::Sink {
                        "sink accepts only blank `content`; use `exact` or `prefix`".into()
                    } else {
                        "delete accepts only blank `content`; omit the body".into()
                    },
                });
            }
        }
        match (id, request.verb) {
            (None, Verb::Sink) => {
                let (exact, prefix) = (arg(request, "exact"), arg(request, "prefix"));
                let count = names(exact).count() + names(prefix).count();
                if count > MAX_LISTENER_NAMES {
                    return Err(Error::InvalidArgument {
                        name: if exact.is_some() { "exact" } else { "prefix" }.to_string(),
                        detail: format!(
                            "a listener naming {count} threads names more than one listener \
                             may ({MAX_LISTENER_NAMES}, exact and prefix together); use a \
                             prefix, or more listeners"
                        ),
                    });
                }
                for (argument, value) in [("exact", exact), ("prefix", prefix)] {
                    if names(value).any(|name| name.len() > MAX_LISTENER_NAME_LEN) {
                        return Err(Error::InvalidArgument {
                            name: argument.to_string(),
                            detail: format!(
                                "each listener name may have at most {MAX_LISTENER_NAME_LEN} bytes"
                            ),
                        });
                    }
                }
                let mut spec = ListenSpec::new();
                for name in names(exact) {
                    spec = spec.exact(name);
                }
                for name in names(prefix) {
                    spec = spec.prefix(name);
                }
                if count == 0 {
                    return Err(Error::MissingArgument(
                        "exact or prefix: the threads the listener hears".to_string(),
                    ));
                }
                let listener = self.listen(spec, capability)?;
                let id = registry.create(listener, caller, now())?;
                Ok(text(format!("{LISTENER_ID_PREFIX}{id}\n")))
            }
            (None, Verb::Source) => {
                let mut body = String::new();
                for id in registry.list(caller) {
                    body.push_str(&format!("{LISTENER_ID_PREFIX}{id}\n"));
                }
                Ok(text(body))
            }
            (Some(id), Verb::Delete) => {
                registry.delete(id, caller)?;
                Ok(text(format!("deleted {LISTENER_ID_PREFIX}{id}\n")))
            }
            (Some(id), Verb::Source) => {
                let secs = wait_secs(request)?;
                // Re-arm: the grant is checked before anything is taken.
                let listener = registry.check(id, caller, now())?;
                let batch = listener.drain();
                if !batch.is_empty() || secs == 0 {
                    return Ok(render(&batch));
                }
                let Some(timer) = self.timer() else {
                    return Err(Error::Unsupported {
                        verb: None,
                        detail: "this kernel has no timer, so a drain cannot wait with a \
                                 deadline; drain without wait=, or run a host that installs \
                                 one (Kernel::with_timer)"
                            .to_string(),
                    });
                };
                if !registry.set_waiting(id, true) {
                    return Err(Error::Conflict(
                        "another wait on this listener is in progress; one wait at a time"
                            .to_string(),
                    ));
                }
                let _guard = WaitGuard { registry, id };
                let woke = {
                    let wait = Box::pin(listener.wait());
                    let sleep = timer.sleep(Duration::from_secs(secs));
                    match futures_util::future::select(wait, sleep).await {
                        futures_util::future::Either::Left((batch, _)) => batch,
                        futures_util::future::Either::Right(((), _)) => CutBatch::default(),
                    }
                };
                // Wake: the grant is checked again before anything is disclosed.
                let listener = registry.check(id, caller, now())?;
                let mut batch = woke;
                let more = listener.drain();
                batch.events.extend(more.events);
                batch.dropped += more.dropped;
                Ok(render(&batch))
            }
            _ => unreachable!("unsupported listener verb refused before checking arguments"),
        }
    }
}
