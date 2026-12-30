//! The queue for engines' slots: people before agents, each waiting request to whichever of its
//! engines frees a slot first, and each engine's slots leased to as many agents' sessions at once,
//! so that others' prompts don't take an agent's slot between its turns.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use control::KeyHash;
use control::crd::Class;
use parking_lot::Mutex;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// Whether someone waits for the answers of `class`, so they may take the slots kept for people.
fn waited_for(class: Class) -> bool {
    class <= Class::Completion
}

/// How the queue admits requests, the same for every engine.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Requests an engine works on at once.
    pub slots: usize,
    /// Slots of those only people's requests take, on an engine with more slots than that.
    pub kept: usize,
    /// Requests of one class that may wait at one engine, so agents never fill people's places.
    pub waiting: usize,
    /// How long a request waits to be served as the class before its own.
    pub aging: Duration,
    /// How long a session keeps its lease on an engine once its last request there ends.
    pub lease: Duration,
}

impl Limits {
    /// The slots a request of `class` may take while `running` are taken.
    fn free(&self, running: Running, class: Class) -> usize {
        let free = self.slots.saturating_sub(running.all);
        if waited_for(class) || self.slots <= self.kept {
            return free;
        }
        // Not all that are free but the kept: while people fill the kept slot and more, each slot
        // they free would look like the kept one, and nothing else would ever run.
        free.min((self.slots - self.kept).saturating_sub(running.unattended))
    }
}

/// The slots of an engine that are taken.
#[derive(Clone, Copy, Debug, Default)]
struct Running {
    all: usize,
    /// Those of them by requests nobody waits for.
    unattended: usize,
}

/// When a request joined: it keeps its turn when its engine goes and it joins again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Turn {
    number: u64,
    since: Instant,
}

/// A session's request for a slot.
#[derive(Clone, Debug)]
pub struct Claim {
    pub class: Class,
    /// The Session's UID.
    pub session: String,
    /// The Session's key, by which a revoked one's leases end.
    pub key: KeyHash,
    /// The bytes of its body, so the smaller of two fresh requests of a class goes first.
    pub footprint: usize,
}

/// A session's place among the `slots` an engine serves at once: while it holds one, no other
/// session's prompt evicts its own from the engine's cache.
struct Lease {
    key: KeyHash,
    class: Class,
    /// The turn that took it, so a slot granted under a lease since taken leaves the new one alone.
    id: u64,
    running: usize,
    idle_since: Instant,
}

/// What a session's leases let it do on an engine.
enum Leasing {
    /// Run without a lease, as people's requests do.
    Unleased,
    /// Run, under the lease it holds or one still free.
    Held,
    /// Run, taking this session's lease.
    Takes(String),
    Full,
}

struct Waiter {
    claim: Claim,
    turn: Turn,
    /// The engine whose place it holds and whose metrics count it.
    home: String,
    /// The engines that may serve it, the preferred first.
    engines: Vec<String>,
    /// Whether no other engine may, as its prompt is cached on this one.
    stays: bool,
    grant: oneshot::Sender<Slot>,
}

struct State {
    limits: Limits,
    /// By engine, those that run any request.
    running: HashMap<String, Running>,
    /// By engine, then session.
    leases: HashMap<String, HashMap<String, Lease>>,
    /// By turn number.
    waiters: BTreeMap<u64, Waiter>,
    next: u64,
}

impl State {
    fn free(&self, engine: &str, class: Class) -> usize {
        let running = self.running.get(engine).copied().unwrap_or_default();
        self.limits.free(running, class)
    }

    fn waiting(&self, engine: &str, class: Class) -> usize {
        self.waiters
            .values()
            .filter(|w| w.home == engine && w.claim.class == class)
            .count()
    }

    /// Ends the leases idle for `lease`.
    fn expire(&mut self, now: Instant) {
        let lease = self.limits.lease;
        for leases in self.leases.values_mut() {
            leases.retain(|_, l| l.running > 0 || now.saturating_duration_since(l.idle_since) < lease);
        }
        self.leases.retain(|_, leases| !leases.is_empty());
    }

    /// Whether a request of `class` from `session` may run on `engine` as `rank`, its class less
    /// one for each aging waited, and the session whose lease it takes, if any: an idle one of a
    /// worse class. People's requests take none. With as many leases as slots, a free slot means
    /// an idle lease, so a waiter's aging always reaches one.
    fn leasable(&self, engine: &str, class: Class, session: &str, rank: u32) -> Leasing {
        if waited_for(class) {
            return Leasing::Unleased;
        }
        let Some(leases) = self.leases.get(engine) else {
            return Leasing::Held;
        };
        if leases.len() < self.limits.slots || leases.contains_key(session) {
            return Leasing::Held;
        }
        leases
            .iter()
            .filter(|(_, l)| l.running == 0 && l.class as u32 > rank)
            .max_by_key(|(_, l)| (l.class, Reverse(l.idle_since)))
            .map_or(Leasing::Full, |(taken, _)| Leasing::Takes(taken.clone()))
    }

    /// The slots of `engine` a new request of `class` from `session` may take now.
    fn open(&self, engine: &str, class: Class, session: &str) -> usize {
        match self.leasable(engine, class, session, class as u32) {
            Leasing::Full => 0,
            Leasing::Unleased | Leasing::Held | Leasing::Takes(_) => self.free(engine, class),
        }
    }

    /// When the waiter numbered `number` may take a lease it can't now: at its next aging, or as
    /// an idle lease ends. A lease that ended already wakes it at once, and the pass that follows
    /// drops it.
    fn wake(&self, number: u64, now: Instant) -> Option<Instant> {
        let waiter = self.waiters.get(&number)?;
        let aging = self.limits.aging.max(Duration::from_millis(1));
        let steps = now.saturating_duration_since(waiter.turn.since).as_millis() / aging.as_millis() + 1;
        let aged = u32::try_from(steps)
            .ok()
            .and_then(|steps| aging.checked_mul(steps))
            .and_then(|waited| waiter.turn.since.checked_add(waited));
        let ends = self
            .leases
            .values()
            .flat_map(HashMap::values)
            .filter(|l| l.running == 0)
            .filter_map(|l| l.idle_since.checked_add(self.limits.lease))
            .min();
        aged.into_iter().chain(ends).min()
    }

    /// Lets `new` serve every request waiting for one of `had` too, but those that stay: an engine
    /// serves one model at one label, so requests that share one share them all.
    fn offer(&mut self, had: &[String], new: &[String]) {
        for waiter in self.waiters.values_mut() {
            if waiter.stays || !waiter.engines.iter().any(|e| had.contains(e)) {
                continue;
            }
            for engine in new {
                if !waiter.engines.contains(engine) {
                    waiter.engines.push(engine.clone());
                }
            }
        }
    }

    /// Gives every free slot to the first request that may take it: by class, one class better for
    /// each `aging` waited, then, among those that haven't waited one, the smallest first, then by
    /// turn. One pass is enough, since a grant only takes slots and leases.
    fn grant(&mut self, queue: &Queue, now: Instant) {
        self.expire(now);
        let aging = self.limits.aging.as_millis().max(1);
        let mut order: Vec<(u32, usize, u64)> = self
            .waiters
            .iter()
            .map(|(number, w)| {
                let aged = now.saturating_duration_since(w.turn.since).as_millis() / aging;
                let aged = u32::try_from(aged).unwrap_or(u32::MAX);
                let footprint = if aged == 0 { w.claim.footprint } else { 0 };
                ((w.claim.class as u32).saturating_sub(aged), footprint, *number)
            })
            .collect();
        order.sort_unstable();
        for (rank, _, number) in order {
            let Some((engine, leasing)) = self.waiters.get(&number).and_then(|w| {
                w.engines.iter().find_map(|engine| {
                    if self.free(engine, w.claim.class) == 0 {
                        return None;
                    }
                    match self.leasable(engine, w.claim.class, &w.claim.session, rank) {
                        Leasing::Full => None,
                        leasing => Some((engine.clone(), leasing)),
                    }
                })
            }) else {
                continue;
            };
            let Some(waiter) = self.waiters.remove(&number) else {
                continue;
            };
            let unattended = !waited_for(waiter.claim.class);
            if let Leasing::Takes(taken) = &leasing
                && let Some(leases) = self.leases.get_mut(&engine)
            {
                leases.remove(taken);
            }
            let lease = match leasing {
                Leasing::Unleased => None,
                _ => Some(
                    self.leases
                        .get(&engine)
                        .and_then(|leases| leases.get(&waiter.claim.session))
                        .map_or(number, |l| l.id),
                ),
            };
            let slot = Slot {
                engine: engine.clone(),
                unattended,
                session: waiter.claim.session.clone(),
                lease,
                forfeit: false,
                queue: Some(queue.clone()),
            };
            match waiter.grant.send(slot) {
                Ok(()) => {
                    if lease.is_some() {
                        let leases = self.leases.entry(engine.clone()).or_default();
                        let held = leases.entry(waiter.claim.session).or_insert(Lease {
                            key: waiter.claim.key,
                            class: waiter.claim.class,
                            id: number,
                            running: 0,
                            idle_since: now,
                        });
                        held.class = waiter.claim.class;
                        held.running += 1;
                    }
                    let running = self.running.entry(engine).or_default();
                    running.all += 1;
                    running.unattended += usize::from(unattended);
                }
                // Its ticket leaves the queue before it goes, so this doesn't happen; the slot was
                // never counted, and giving it back here would take the lock again.
                Err(mut slot) => slot.queue = None,
            }
        }
    }
}

/// The queue for every engine's slots.
#[derive(Clone)]
pub struct Queue(Arc<Mutex<State>>);

impl Queue {
    pub fn new(limits: Limits) -> Self {
        Self(Arc::new(Mutex::new(State {
            limits,
            running: HashMap::new(),
            leases: HashMap::new(),
            waiters: BTreeMap::new(),
            next: 0,
        })))
    }

    /// For each of `engines`, the slots a request of `class` from `session` may take now, and the
    /// places it may take, running or waiting.
    pub fn room<'a>(
        &self,
        engines: impl Iterator<Item = &'a str>,
        class: Class,
        session: &str,
    ) -> HashMap<&'a str, (usize, usize)> {
        let mut state = self.0.lock();
        state.expire(Instant::now());
        engines
            .map(|engine| {
                let free = state.open(engine, class, session);
                let waiting = state.waiting(engine, class);
                let places = free + state.limits.waiting.saturating_sub(waiting);
                (engine, (free, places))
            })
            .collect()
    }

    /// By engine: the requests it runs, and those waiting that it counts.
    pub fn loads(&self) -> BTreeMap<String, (usize, usize)> {
        let state = self.0.lock();
        let mut loads: BTreeMap<String, (usize, usize)> = state
            .running
            .iter()
            .map(|(engine, running)| (engine.clone(), (running.all, 0)))
            .collect();
        for waiter in state.waiters.values() {
            loads.entry(waiter.home.clone()).or_default().1 += 1;
        }
        loads
    }

    /// By engine, the sessions holding a lease on it.
    pub fn leases(&self) -> BTreeMap<String, usize> {
        let mut state = self.0.lock();
        state.expire(Instant::now());
        state
            .leases
            .iter()
            .map(|(engine, leases)| (engine.clone(), leases.len()))
            .collect()
    }

    /// Ends the leases that `revoked` says no longer open, by key and Session UID, so others take
    /// their places at once.
    pub fn revoke(&self, revoked: impl Fn(&KeyHash, &str) -> bool) {
        let mut state = self.0.lock();
        for leases in state.leases.values_mut() {
            leases.retain(|session, l| !revoked(&l.key, session));
        }
        state.grant(self, Instant::now());
    }

    /// Joins the queue for a slot of any of `engines`, the preferred first, at `turn` if the
    /// request had one already; or `None` when none of them has a slot or a place left. One that
    /// `stays` waits for the first alone while it has room, and is served by no engine that gets
    /// ready later; once it has none, the others serve it as if it didn't stay.
    pub fn join(&self, claim: &Claim, mut engines: Vec<String>, turn: Option<Turn>, stays: bool) -> Option<Ticket> {
        let now = Instant::now();
        let class = claim.class;
        let mut state = self.0.lock();
        state.expire(now);
        let open = |state: &State, engine: &str| state.open(engine, class, &claim.session);
        let room = |state: &State, engine: &str| {
            open(state, engine) > 0 || state.waiting(engine, class) < state.limits.waiting
        };
        let stays = stays && engines.first().is_some_and(|first| room(&state, first));
        if stays {
            engines.truncate(1);
        }
        let home = engines
            .iter()
            .find(|engine| open(&state, engine) > 0)
            .or_else(|| {
                engines
                    .iter()
                    .find(|engine| state.waiting(engine, class) < state.limits.waiting)
            })?
            .clone();
        let turn = turn.unwrap_or_else(|| {
            let number = state.next;
            state.next += 1;
            Turn { number, since: now }
        });
        state.offer(&engines, &engines);
        let (grant, granted) = oneshot::channel();
        state.waiters.insert(
            turn.number,
            Waiter {
                claim: claim.clone(),
                turn,
                home: home.clone(),
                engines,
                stays,
                grant,
            },
        );
        state.grant(self, now);
        drop(state);
        Some(Ticket {
            queue: self.clone(),
            turn,
            home,
            granted,
        })
    }
}

/// A request's place in the queue, which it leaves when this is dropped.
pub struct Ticket {
    queue: Queue,
    turn: Turn,
    home: String,
    granted: oneshot::Receiver<Slot>,
}

impl Ticket {
    pub fn turn(&self) -> Turn {
        self.turn
    }

    /// The engine whose metrics count the request while it waits.
    pub fn home(&self) -> &str {
        &self.home
    }

    /// The slot, if it's been granted.
    pub fn try_slot(&mut self) -> Option<Slot> {
        self.granted.try_recv().ok()
    }

    /// The slot granted, if it's on one of `engines`; one on another goes back, with its lease.
    pub fn slot_on(&mut self, engines: &[&str]) -> Option<Slot> {
        let slot = self.try_slot()?;
        if engines.contains(&slot.engine()) {
            return Some(slot);
        }
        slot.forfeit();
        None
    }

    /// The slot, once it's granted. Cancelled, it loses nothing.
    pub async fn slot(&mut self) -> Option<Slot> {
        loop {
            let wake = self.queue.0.lock().wake(self.turn.number, Instant::now());
            let Some(wake) = wake else {
                return (&mut self.granted).await.ok();
            };
            if let Ok(granted) = tokio::time::timeout_at(wake, &mut self.granted).await {
                return granted.ok();
            }
            self.queue.0.lock().grant(&self.queue, Instant::now());
        }
    }

    /// Lets exactly `engines` serve the request, those it had already in the order it had them,
    /// unless it stays on its own; those of its engines that went serve no one waiting. The new ones serve those waiting with it too, so whichever
    /// hears of an engine first doesn't take it from one served before it.
    pub fn serve(&self, engines: &[&str]) {
        let mut state = self.queue.0.lock();
        let Some(waiter) = state.waiters.get_mut(&self.turn.number) else {
            return;
        };
        if waiter.stays {
            return;
        }
        let had = waiter.engines.clone();
        let gone: Vec<String> = had.iter().filter(|e| !engines.contains(&e.as_str())).cloned().collect();
        let new: Vec<String> = engines
            .iter()
            .filter(|engine| !had.iter().any(|e| e == *engine))
            .map(|engine| (*engine).to_owned())
            .collect();
        // Each change to the cluster wakes every waiting request, few of them with news.
        if gone.is_empty() && new.is_empty() {
            return;
        }
        // Its own may all have gone, as another heard, so it takes the new ones itself.
        if let Some(waiter) = state.waiters.get_mut(&self.turn.number) {
            waiter.engines.extend(new.iter().cloned());
        }
        // Before those go, so a request that had only them is offered the new ones too.
        state.offer(&had, &new);
        // An engine that went serves none of those waiting, whoever hears of it first.
        for waiter in state.waiters.values_mut() {
            waiter.engines.retain(|e| !gone.contains(e));
        }
        if !new.is_empty() {
            state.grant(&self.queue, Instant::now());
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        // Out of the queue first; a slot granted already goes back unlocked, with its lease.
        self.queue.0.lock().waiters.remove(&self.turn.number);
        if let Ok(slot) = self.granted.try_recv() {
            slot.forfeit();
        }
    }
}

/// One of an engine's slots, given to the next request when this is dropped.
pub struct Slot {
    engine: String,
    unattended: bool,
    session: String,
    /// The id of the lease it runs under; people's requests run under none.
    lease: Option<u64>,
    /// Whether its lease ends with it, rather than idling, if no other request runs under it.
    forfeit: bool,
    queue: Option<Queue>,
}

impl Slot {
    pub fn engine(&self) -> &str {
        &self.engine
    }

    /// Gives the slot back, and its lease too, for a request refused once it had them.
    pub fn forfeit(mut self) {
        self.forfeit = true;
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let Some(queue) = self.queue.take() else {
            return;
        };
        let mut state = queue.0.lock();
        if let Some(running) = state.running.get_mut(&self.engine) {
            running.all -= 1;
            running.unattended -= usize::from(self.unattended);
            if running.all == 0 {
                state.running.remove(&self.engine);
            }
        }
        let now = Instant::now();
        if let Some(leases) = state.leases.get_mut(&self.engine)
            && let Some(lease) = leases.get_mut(&self.session).filter(|l| Some(l.id) == self.lease)
        {
            lease.running -= 1;
            lease.idle_since = now;
            if self.forfeit && lease.running == 0 {
                leases.remove(&self.session);
            }
        }
        state.grant(&queue, now);
    }
}

#[cfg(test)]
mod tests;
