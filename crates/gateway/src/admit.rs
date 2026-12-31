//! Which engine a request goes to, and its wait for one of that engine's slots: a session stays on
//! its last engine while that has room, people's requests go before agents', and a request waits at
//! most the slot wait.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use control::crd::Class;
use control::{Candidate, ErrorCode, ErrorReply, KeyHash, Name, RequestOpened, TraceId};
use http::StatusCode;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::Gateway;
use crate::fields::PromptCache;
use crate::forward::Opened;
use crate::queue::{Claim, Slot, Ticket, Turn};
use crate::refusal::Refusal;

/// Requests of one class that may wait for an engine, beyond those it works on.
pub(crate) const ENGINE_WAITING: usize = 32;

/// Slots an engine with more than this keeps for people's requests.
pub(crate) const KEPT_SLOTS: usize = 1;

/// How long a request waits to be served as the class before its own, so no class starves.
pub(crate) const CLASS_AGING: Duration = Duration::from_secs(30);

/// How long an agent's session keeps its lease on an engine once its last request there ends:
/// longer than most tool calls, and no longer than a waiting request's aging.
pub(crate) const SESSION_LEASE: Duration = Duration::from_secs(30);

const STICKY_SESSIONS: usize = 1024;

/// Each session's last engine, with `uses` so forgetting the least recently used needs no scan.
#[derive(Default)]
pub(crate) struct Sticky {
    /// By session: the engine, and the use that recorded it.
    engines: HashMap<String, (String, u64)>,
    /// Uses, oldest first; a use that a later one of its session replaced is skipped.
    uses: VecDeque<(String, u64)>,
    next: u64,
    sessions: HashMap<String, usize>,
    /// By session, the use and prompt tokens of its latest request sent whose answer said what the
    /// cache served.
    prompts: HashMap<String, (u64, u64)>,
}

impl Sticky {
    fn engine(&self, session: &str) -> Option<&String> {
        self.engines.get(session).map(|(deployment, _)| deployment)
    }

    /// Records `session`'s request sent to `deployment`, and returns its use.
    fn remember(&mut self, session: String, deployment: String, limit: usize) -> u64 {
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
            if self.engines.get(&oldest).is_some_and(|(_, last)| *last == at)
                && let Some((deployment, _)) = self.engines.remove(&oldest)
            {
                self.prompts.remove(&oldest);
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
        used
    }

    /// Whether the cache served under half of the prompt `session` sent before its request `used`,
    /// so the engine read it again; and keeps this one's for the next. An answer that ends after a
    /// later request's counts neither.
    pub(crate) fn read_again(&mut self, session: &str, used: u64, counted: PromptCache) -> bool {
        if !self.engines.contains_key(session) {
            return false;
        }
        let last = self.prompts.get(session).copied();
        if last.is_some_and(|(at, _)| at > used) {
            return false;
        }
        self.prompts.insert(session.to_owned(), (used, counted.prompt));
        last.is_some_and(|(_, last)| counted.cached.saturating_mul(2) < last)
    }

    fn leave(&mut self, deployment: &str) {
        if let Some(sessions) = self.sessions.get_mut(deployment) {
            *sessions -= 1;
            if *sessions == 0 {
                self.sessions.remove(deployment);
            }
        }
    }
}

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

    pub(crate) fn longest(&self, now: Instant) -> Duration {
        self.waiting.keys().next().map_or(Duration::ZERO, |began| now - *began)
    }
}

/// Timed on drop, however the wait ends: with a slot, at the slot wait, or with its client gone.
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
        Self { gateway, engine, began }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if let Some(waits) = self.gateway.waits.lock().get_mut(self.engine) {
            waits.end(self.began);
        }
        self.gateway.metrics.engine_wait(self.engine, self.began.elapsed());
    }
}

enum Waited {
    Slot(Slot),
    /// The engine no longer serves the request's model at its key's label.
    Gone,
    /// The slot wait ran out.
    Full,
}

/// Whose request it is, and what it's for.
pub(crate) struct Caller<'a> {
    /// The `User`'s UID.
    pub(crate) user: &'a str,
    /// The key's label.
    pub(crate) tags: &'a str,
    pub(crate) class: Class,
}

pub(crate) struct Dispatched {
    pub(crate) guard: Opened,
    pub(crate) engine: Candidate,
    pub(crate) slot: Slot,
    pub(crate) turn: Turn,
}

/// A request taken off an engine that failed before it answered.
pub(crate) struct Moved {
    pub(crate) turn: Turn,
    /// The engine, which it doesn't go back to.
    pub(crate) from: String,
    /// Its slot there, held until the request joins again, so none that joined later goes first.
    pub(crate) slot: Slot,
}

enum Placed {
    Nowhere,
    Busy,
    Admitted(Ticket),
}

impl Gateway {
    /// The session's last engine holds its prompt cache; fewest sessions breaks ties so sessions
    /// that start one at a time spread across idle engines.
    fn choose(&self, session: &str, class: Class, candidates: &[Candidate]) -> Option<Candidate> {
        let (stuck, sessions): (_, HashMap<&str, usize>) = {
            let sticky = self.sticky.lock();
            (
                sticky.engine(session).cloned(),
                candidates
                    .iter()
                    .filter_map(|c| Some((c.deployment.as_str(), *sticky.sessions.get(&c.deployment)?)))
                    .collect(),
            )
        };
        let room = self
            .queue
            .room(candidates.iter().map(|c| c.deployment.as_str()), class, session);
        let room = |deployment: &str| room.get(deployment).copied().unwrap_or_default();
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

    /// A ticket for a slot of the session's last engine if `choose` picks it and it still has room
    /// as the request joins, or else of any of `candidates`, preferred in the order it picks them,
    /// at `turn` if the request had one, and never of `failed`.
    fn admit(&self, claim: &Claim, candidates: &[Candidate], turn: Option<Turn>, failed: Option<&str>) -> Placed {
        if candidates.is_empty() {
            return Placed::Nowhere;
        }
        let (session, class) = (claim.session.as_str(), claim.class);
        let cached = self.sticky.lock().engine(session).cloned();
        let cached = cached.filter(|engine| !self.queue.suspects(engine));
        let mut stays = false;
        let mut left = candidates.to_vec();
        let mut engines = Vec::with_capacity(left.len());
        for _ in candidates {
            let Some(next) = self.choose(session, class, &left) else {
                break;
            };
            left.retain(|c| c.deployment != next.deployment);
            // Reading its prompt again elsewhere takes longer than most waits for its own engine.
            stays |= engines.is_empty() && Some(&next.deployment) == cached.as_ref();
            engines.push(next.deployment);
        }
        self.queue
            .join(claim, engines, turn, stays, failed)
            .map_or(Placed::Busy, Placed::Admitted)
    }

    /// At each change to control's caches, ends the leases of sessions that no longer open.
    pub async fn revoke_leases(self: Arc<Self>) {
        let mut changes = self.control.updates();
        while changes.changed().await.is_ok() {
            if self.control.current().is_ok() {
                self.queue.revoke(|key, session| {
                    self.control
                        .check_key(key)
                        .map_or(true, |holder| holder.session != session)
                });
            }
        }
    }

    pub(crate) fn remember(&self, session: String, deployment: String) -> u64 {
        self.sticky.lock().remember(session, deployment, STICKY_SESSIONS)
    }

    pub(crate) async fn open_held(
        &self,
        key: &KeyHash,
        trace_id: TraceId,
        model: &Name,
        class: Class,
    ) -> Result<RequestOpened, ErrorReply> {
        // The engines are read while it waits, and the request opened once, so a refusal writes one
        // audit line.
        let _ = self.ready_held(key, model).await;
        self.control.open_request(key, trace_id, Some(model), class)
    }

    /// On any engine that's ready, or `Gone` once the one whose place `ticket` holds isn't.
    /// `changes` predates the read of the candidates, so that engine may have gone already.
    async fn slot(
        &self,
        key: &KeyHash,
        model: &Name,
        ticket: &mut Ticket,
        until: Instant,
        mut changes: watch::Receiver<u64>,
        from: Option<&str>,
    ) -> Waited {
        loop {
            let read = self.control.ready_now(key, model).map(|mut ready| {
                ready.retain(|c| Some(c.deployment.as_str()) != from);
                ready
            });
            // First, so its engine's replacement goes to whoever waited longest; but not for a
            // refusal of this key alone, as for its closed key, which says nothing of the engines.
            let ready: Vec<&str> = read.iter().flatten().map(|c| c.deployment.as_str()).collect();
            if read.is_ok() {
                ticket.serve(&ready);
            }
            if !ready.contains(&ticket.home()) {
                // Another engine may have given it a slot meanwhile.
                return ticket.slot_on(&ready).map_or(Waited::Gone, Waited::Slot);
            }
            tokio::select! {
                slot = tokio::time::timeout_at(until, ticket.slot()) => {
                    let Ok(Some(slot)) = slot else {
                        tracing::warn!(
                            deployment = ticket.home(),
                            seconds = self.config.slot_wait.as_secs(),
                            "a request waited the slot wait for engines that stayed full"
                        );
                        return Waited::Full;
                    };
                    return Waited::Slot(slot);
                }
                Ok(()) = changes.changed() => {}
            }
        }
    }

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

    async fn reread(&self, key: &KeyHash, model: &Name, until: Instant) -> Result<Vec<Candidate>, Refusal> {
        match tokio::time::timeout_at(until, self.ready_held(key, model)).await {
            Ok(Ok(ready)) => Ok(ready),
            Ok(Err(reply)) => Err(reply.into()),
            Err(_) => Err(self.stayed_full(model)),
        }
    }

    fn stayed_full(&self, model: &Name) -> Refusal {
        Refusal::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "engine_busy",
            format!(
                "the engine serving {model} at this key's label stayed full: this request waited {} s for one of its {} slots",
                self.config.slot_wait.as_secs(),
                self.config.engine_parallel
            ),
        )
        .hint("try again shortly")
    }

    /// An upgrade may replace the engine, or it may go unready, while the request waits: it then
    /// goes on among the engines that stand, at the turn it had, within the same slot wait and its
    /// one waiting share. One that `moved` joins again at its turn.
    pub(crate) async fn dispatched(
        &self,
        model: &Name,
        caller: &Caller<'_>,
        bytes: usize,
        opened: &mut RequestOpened,
        guard: Opened,
        moved: Option<Moved>,
    ) -> Result<Dispatched, Refusal> {
        let key = &guard.key.clone();
        let busy = |message: String| {
            Refusal::new(StatusCode::SERVICE_UNAVAILABLE, "engine_busy", message).hint("try again shortly")
        };
        let until = Instant::now() + self.config.slot_wait;
        let claim = Claim {
            class: caller.class,
            session: opened.session.clone(),
            key: *key,
            footprint: bytes,
        };
        let mut room = None;
        let (mut turn, from, mut left) = match moved {
            Some(Moved { turn, from, slot }) => (Some(turn), Some(from), Some(slot)),
            None => (None, None, None),
        };
        let from = from.as_deref();
        loop {
            // One slot wait in all, however many engines the request waits for.
            if Instant::now() >= until {
                return Err(guard.refuse(self.stayed_full(model)));
            }
            // Before the candidates are read, so no change after they are goes unseen.
            let changes = self.control.updates();
            let mut ticket = match self.admit(&claim, &opened.candidates, turn, from) {
                Placed::Nowhere => return Err(guard.refuse(Refusal::not_ready())),
                Placed::Busy => {
                    return Err(guard.refuse(busy(format!(
                        "every engine serving {model} at this key's label is full: each runs {} requests and has {ENGINE_WAITING} more waiting",
                        self.config.engine_parallel
                    ))));
                }
                Placed::Admitted(ticket) => ticket,
            };
            drop(left.take());
            let joined = ticket.turn();
            turn = Some(joined);
            let home = ticket.home().to_owned();
            let waiting = Waiting::begin(self, &home);
            let waited = if let Some(slot) = ticket.try_slot() {
                Waited::Slot(slot)
            } else {
                if room.is_none() {
                    room = self.waiting_room(caller.tags, bytes);
                    if room.is_none() {
                        return Err(
                            guard.refuse(busy("too many requests are queued for this label's engines".to_owned()))
                        );
                    }
                }
                self.slot(key, model, &mut ticket, until, changes, from).await
            };
            drop(waiting);
            drop(ticket);
            let slot = match waited {
                Waited::Slot(slot) => slot,
                Waited::Gone => {
                    opened.candidates = match self.reread(key, model, until).await {
                        Ok(ready) => ready,
                        Err(refusal) => return Err(guard.refuse(refusal)),
                    };
                    opened.candidates.retain(|c| Some(c.deployment.as_str()) != from);
                    continue;
                }
                Waited::Full => return Err(guard.refuse(self.stayed_full(model))),
            };
            let Ok(deployment) = Name::new(slot.engine()) else {
                return Err(guard.refuse(Refusal::not_ready()));
            };
            // The engine as dispatch authorized it, which may have changed since the request opened.
            match self.control.dispatch(key, guard.request, &deployment) {
                Ok(engine) => {
                    return Ok(Dispatched {
                        guard,
                        engine,
                        slot,
                        turn: joined,
                    });
                }
                Err(ErrorReply {
                    denial: Some(denial), ..
                }) if denial.engine_unavailable() => {
                    slot.forfeit();
                    opened.candidates = match self.reread(key, model, until).await {
                        Ok(ready) => ready,
                        Err(refusal) => return Err(guard.refuse(refusal)),
                    };
                    opened.candidates.retain(|c| Some(c.deployment.as_str()) != from);
                }
                Err(reply) => {
                    slot.forfeit();
                    return Err(reply.into());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
