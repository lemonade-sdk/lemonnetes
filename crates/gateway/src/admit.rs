//! Which engine a request goes to, and its wait for one of that engine's slots: a session stays on
//! its last engine while that has room, and a request waits at most the slot wait.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use control::policy::Denial;
use control::{Candidate, ErrorCode, ErrorReply, KeyHash, Name, RequestOpened};
use http::StatusCode;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::Instant;

use crate::Gateway;
use crate::forward::Opened;
use crate::refusal::Refusal;

/// Requests that may wait for an engine, beyond those it works on, until the queue by band.
pub(crate) const ENGINE_WAITING: usize = 32;

/// Sessions whose last engine the gateway keeps; past this, it forgets the least recently used.
const STICKY_SESSIONS: usize = 1024;

/// Each session's last engine, with the order sessions last used theirs in, for forgetting the
/// least recently used without scanning on every request.
#[derive(Default)]
pub(crate) struct Sticky {
    /// By session: the engine, and the use that recorded it.
    engines: HashMap<String, (String, u64)>,
    /// Uses, oldest first; a use that a later one of its session replaced is skipped.
    uses: VecDeque<(String, u64)>,
    next: u64,
    /// By engine: how many sessions it's the last engine of.
    sessions: HashMap<String, usize>,
}

impl Sticky {
    fn engine(&self, session: &str) -> Option<&String> {
        self.engines.get(session).map(|(deployment, _)| deployment)
    }

    /// Records `deployment` as `session`'s engine, forgetting the least recently used sessions
    /// beyond `limit`.
    fn remember(&mut self, session: String, deployment: String, limit: usize) {
        let used = self.next;
        self.next += 1;
        *self.sessions.entry(deployment.clone()).or_default() += 1;
        if let Some((replaced, _)) = self.engines.insert(session.clone(), (deployment, used)) {
            self.leave(&replaced);
        }
        self.uses.push_back((session, used));
        while self.engines.len() > limit {
            let Some((oldest, at)) = self.uses.pop_front() else {
                break;
            };
            if self
                .engines
                .get(&oldest)
                .is_some_and(|(_, last)| *last == at)
                && let Some((deployment, _)) = self.engines.remove(&oldest)
            {
                self.leave(&deployment);
            }
        }
        // Replaced uses pile up while no session is forgotten; dropping them every `limit` uses
        // keeps the queue within twice the map.
        if self.uses.len() > 2 * limit {
            let engines = &self.engines;
            self.uses
                .retain(|(session, at)| engines.get(session).is_some_and(|(_, last)| last == at));
        }
    }

    /// Counts one session fewer on `deployment`.
    fn leave(&mut self, deployment: &str) {
        if let Some(sessions) = self.sessions.get_mut(deployment) {
            *sessions -= 1;
            if *sessions == 0 {
                self.sessions.remove(deployment);
            }
        }
    }
}

/// Admission to one engine: the first answers at once, the second those and the ones waiting.
pub(crate) type Admission = (Arc<Semaphore>, Arc<Semaphore>);

/// One engine's requests waiting for a slot now: when each began, with how many began then.
#[derive(Default)]
pub(crate) struct Waits {
    pub(crate) waiting: BTreeMap<Instant, usize>,
}

impl Waits {
    fn end(&mut self, began: Instant) {
        if let Some(count) = self.waiting.get_mut(&began) {
            *count -= 1;
            if *count == 0 {
                self.waiting.remove(&began);
            }
        }
    }

    /// The oldest waiting request's wait at `now`.
    pub(crate) fn longest(&self, now: Instant) -> Duration {
        self.waiting
            .keys()
            .next()
            .map_or(Duration::ZERO, |began| now - *began)
    }
}

/// A request's wait for a slot of `engine`, timed when it ends, however it ends: with a slot, at
/// the slot wait, or with its client gone.
struct Waiting<'a> {
    gateway: &'a Gateway,
    engine: &'a str,
    began: Instant,
}

impl<'a> Waiting<'a> {
    fn begin(gateway: &'a Gateway, engine: &'a str) -> Self {
        let began = Instant::now();
        *gateway
            .waits
            .lock()
            .entry(engine.to_owned())
            .or_default()
            .waiting
            .entry(began)
            .or_default() += 1;
        Self {
            gateway,
            engine,
            began,
        }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if let Some(waits) = self.gateway.waits.lock().get_mut(self.engine) {
            waits.end(self.began);
        }
        self.gateway
            .metrics
            .engine_wait(self.engine, self.began.elapsed());
    }
}

/// How a request's wait for an engine's slot ended.
enum Waited {
    Slot(OwnedSemaphorePermit),
    /// The engine no longer serves the request's model at its key's label.
    Gone,
    /// The slot wait ran out.
    Full,
}

/// A request admitted to its engine: control's request, the engine as dispatch authorized it, the
/// request's place in the engine's admission, and its slot.
pub(crate) struct Dispatched {
    pub(crate) guard: Opened,
    pub(crate) engine: Candidate,
    pub(crate) place: OwnedSemaphorePermit,
    pub(crate) slot: OwnedSemaphorePermit,
}

/// Where a request's candidates left it.
enum Placed {
    /// No engine serves the request.
    Nowhere,
    /// Every engine that does admits no more.
    Busy,
    /// An engine, with the request's place in its admission, and its slots to wait for.
    Admitted {
        candidate: Candidate,
        place: OwnedSemaphorePermit,
        running: Arc<Semaphore>,
    },
}

impl Gateway {
    /// The session's last engine while it has a free slot, since it holds the session's prompt
    /// cache, or while no engine has one and it admits more; otherwise the one with the most free
    /// slots, then the most free waiting places, then the fewest sessions whose last engine it is,
    /// so sessions that start one at a time spread across idle engines, then the first by name.
    fn choose(&self, session: &str, candidates: &[Candidate]) -> Option<Candidate> {
        let (stuck, sessions): (_, HashMap<&str, usize>) = {
            let sticky = self.sticky.lock();
            (
                sticky.engine(session).cloned(),
                candidates
                    .iter()
                    .filter_map(|c| {
                        Some((c.deployment.as_str(), *sticky.sessions.get(&c.deployment)?))
                    })
                    .collect(),
            )
        };
        let engines = self.engines.lock();
        let room = |deployment: &str| {
            engines.get(deployment).map_or(
                (
                    self.config.engine_parallel,
                    self.config.engine_parallel + ENGINE_WAITING,
                ),
                |(admitted, running)| (running.available_permits(), admitted.available_permits()),
            )
        };
        let none_free = candidates.iter().all(|c| room(&c.deployment).0 == 0);
        candidates
            .iter()
            .find(|c| {
                let (free, places) = room(&c.deployment);
                Some(&c.deployment) == stuck.as_ref() && places > 0 && (free > 0 || none_free)
            })
            .or_else(|| {
                candidates.iter().max_by(|a, b| {
                    room(&a.deployment)
                        .cmp(&room(&b.deployment))
                        .then_with(|| {
                            let held = sessions.get(a.deployment.as_str()).unwrap_or(&0);
                            sessions.get(b.deployment.as_str()).unwrap_or(&0).cmp(held)
                        })
                        .then_with(|| b.deployment.cmp(&a.deployment))
                })
            })
            .cloned()
    }

    /// The engine `choose` picks for `session`, with a place in its admission taken; if another
    /// request took that engine's last place in the meantime, the next choice among the rest.
    fn admit(&self, session: &str, candidates: &[Candidate]) -> Placed {
        if candidates.is_empty() {
            return Placed::Nowhere;
        }
        let mut left = candidates.to_vec();
        while let Some(candidate) = self.choose(session, &left) {
            let (admitted, running) = self
                .engines
                .lock()
                .entry(candidate.deployment.clone())
                .or_insert_with(|| {
                    (
                        Arc::new(Semaphore::new(self.config.engine_parallel + ENGINE_WAITING)),
                        Arc::new(Semaphore::new(self.config.engine_parallel)),
                    )
                })
                .clone();
            if let Ok(place) = admitted.try_acquire_owned() {
                return Placed::Admitted {
                    candidate,
                    place,
                    running,
                };
            }
            left.retain(|c| c.deployment != candidate.deployment);
        }
        Placed::Busy
    }

    pub(crate) fn remember(&self, session: String, deployment: String) {
        self.sticky
            .lock()
            .remember(session, deployment, STICKY_SESSIONS);
    }

    /// Opens the request, once one of its model's engines at the key's label is ready, waiting
    /// up to `hold` while they're all unready.
    pub(crate) async fn open_held(
        &self,
        key: &KeyHash,
        model: &Name,
    ) -> Result<RequestOpened, ErrorReply> {
        // The engines are read while it waits, and the request opened once, so a refusal writes one
        // audit line.
        let _ = self.ready_held(key, model).await;
        self.control.open_request(key, Some(model))
    }

    /// One of `running`'s slots for a request to `deployment`, by `until`, or `Gone` once that
    /// engine no longer serves `model` at the key's label, as `changes` from before the request
    /// read its candidates show; it may have gone already.
    async fn slot(
        &self,
        key: &KeyHash,
        model: &Name,
        deployment: &str,
        running: Arc<Semaphore>,
        until: Instant,
        mut changes: watch::Receiver<u64>,
    ) -> Waited {
        let acquired = tokio::time::timeout_at(until, running.acquire_owned());
        tokio::pin!(acquired);
        if !self.control.still_ready(key, model, deployment) {
            return Waited::Gone;
        }
        loop {
            tokio::select! {
                slot = &mut acquired => {
                    let Ok(Ok(slot)) = slot else {
                        tracing::warn!(
                            deployment,
                            seconds = self.config.slot_wait.as_secs(),
                            "a request waited the slot wait for an engine that stayed full"
                        );
                        return Waited::Full;
                    };
                    return Waited::Slot(slot);
                }
                Ok(()) = changes.changed() => {
                    if !self.control.still_ready(key, model, deployment) {
                        return Waited::Gone;
                    }
                }
            }
        }
    }

    /// The ready engines the key's session may use for `model`, read again for a request already
    /// open, once one is ready, waiting up to `hold` while they're all unready.
    async fn ready_held(&self, key: &KeyHash, model: &Name) -> Result<Vec<Candidate>, ErrorReply> {
        let held = Instant::now() + self.config.hold;
        let mut changes = self.control.updates();
        loop {
            match self.control.ready_now(key, model) {
                Err(reply) if reply.code == ErrorCode::NotReady && Instant::now() < held => {
                    if let Ok(Err(_)) = tokio::time::timeout_at(held, changes.changed()).await {
                        return Err(reply);
                    }
                }
                ready => return ready,
            }
        }
    }

    /// The ready engines read again for a request whose engine went, held as `ready_held` holds,
    /// but no later than `until`, the end of its slot wait.
    async fn reread(
        &self,
        key: &KeyHash,
        model: &Name,
        until: Instant,
    ) -> Result<Vec<Candidate>, Refusal> {
        match tokio::time::timeout_at(until, self.ready_held(key, model)).await {
            Ok(Ok(ready)) => Ok(ready),
            Ok(Err(reply)) => Err(reply.into()),
            Err(_) => Err(self.stayed_full(model)),
        }
    }

    /// The refusal of a request whose slot wait ran out, among however many engines.
    fn stayed_full(&self, model: &Name) -> Refusal {
        Refusal::new(
            StatusCode::TOO_MANY_REQUESTS,
            "engine_busy",
            format!(
                "the engine serving {model} at this key's label stayed full: this request waited {} s for one of its {} slots; try again shortly",
                self.config.slot_wait.as_secs(),
                self.config.engine_parallel
            ),
        )
    }

    /// Admits the opened request to one of its engines, waits for that engine's slot for at most
    /// the slot wait, and dispatches it there. An upgrade may replace the engine, or it may go
    /// unready, while the request waits: the same request then goes on among the engines that stand,
    /// within the same slot wait. A request that has to wait holds room for its `bytes` in the share
    /// the requests waiting at `tags` may hold, once, whichever engines it waits for. Every refusal
    /// ends the request through `guard`, which audits it.
    pub(crate) async fn dispatched(
        &self,
        key: &KeyHash,
        model: &Name,
        tags: &str,
        bytes: usize,
        opened: &mut RequestOpened,
        guard: Opened,
    ) -> Result<Dispatched, Refusal> {
        let busy =
            |message: String| Refusal::new(StatusCode::TOO_MANY_REQUESTS, "engine_busy", message);
        let until = Instant::now() + self.config.slot_wait;
        let mut room = None;
        loop {
            // One slot wait in all, however many engines the request waits for.
            if Instant::now() >= until {
                return Err(guard.refuse(self.stayed_full(model)));
            }
            // Before the candidates are read, so no change after they are goes unseen.
            let changes = self.control.updates();
            let (candidate, place, running) = match self.admit(&opened.session, &opened.candidates)
            {
                Placed::Nowhere => return Err(guard.refuse(Refusal::not_ready())),
                Placed::Busy => {
                    return Err(guard.refuse(busy(format!(
                        "every engine serving {model} at this key's label is full: each runs {} requests and has {ENGINE_WAITING} more waiting; try again shortly",
                        self.config.engine_parallel
                    ))));
                }
                Placed::Admitted {
                    candidate,
                    place,
                    running,
                } => (candidate, place, running),
            };
            let waiting = Waiting::begin(self, &candidate.deployment);
            let waited = if let Ok(slot) = Arc::clone(&running).try_acquire_owned() {
                Waited::Slot(slot)
            } else {
                if room.is_none() {
                    room = self.waiting_room(tags, bytes);
                    if room.is_none() {
                        return Err(guard.refuse(busy("too many requests are queued for this label's engines; try again shortly".to_owned())));
                    }
                }
                self.slot(key, model, &candidate.deployment, running, until, changes)
                    .await
            };
            drop(waiting);
            let slot = match waited {
                Waited::Slot(slot) => slot,
                Waited::Gone => {
                    drop(place);
                    opened.candidates = match self.reread(key, model, until).await {
                        Ok(ready) => ready,
                        Err(refusal) => return Err(guard.refuse(refusal)),
                    };
                    continue;
                }
                Waited::Full => return Err(guard.refuse(self.stayed_full(model))),
            };
            let Ok(deployment) = Name::new(candidate.deployment.as_str()) else {
                return Err(guard.refuse(Refusal::not_ready()));
            };
            // The engine as dispatch authorized it, which may have changed since the request opened.
            match self.control.dispatch(key, guard.request, &deployment) {
                Ok(engine) => {
                    return Ok(Dispatched {
                        guard,
                        engine,
                        place,
                        slot,
                    });
                }
                Err(ErrorReply {
                    denial:
                        Some(
                            Denial::UnknownDeployment
                            | Denial::DeploymentNotReady { .. }
                            | Denial::NodeNotReady { .. },
                        ),
                    ..
                }) => {
                    drop((place, slot));
                    opened.candidates = match self.reread(key, model, until).await {
                        Ok(ready) => ready,
                        Err(refusal) => return Err(guard.refuse(refusal)),
                    };
                }
                Err(reply) => return Err(reply.into()),
            }
        }
    }
}

#[cfg(test)]
mod tests;
