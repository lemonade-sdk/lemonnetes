//! The queue for engines' slots: people before agents, and each waiting request to whichever of its
//! engines frees a slot first.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use control::crd::Class;
use parking_lot::Mutex;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// Whether someone waits for the answers of `class`, so they may take the slots kept for people.
fn waited_for(class: Class) -> bool {
    class <= Class::Completion
}

/// How the queue admits requests, the same for every engine but its slots.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Requests an engine works on at once, unless it says its own.
    pub slots: usize,
    /// Slots of those only people's requests take, on an engine with more slots than that.
    pub kept: usize,
    /// Requests of one class that may wait at one engine, so agents never fill people's places.
    pub waiting: usize,
    /// How long a request waits to be served as the class before its own.
    pub aging: Duration,
}

impl Limits {
    /// The slots a request of `class` may take of an engine's `slots` while `running` are taken.
    fn free(&self, slots: usize, running: Running, class: Class) -> usize {
        let free = slots.saturating_sub(running.all);
        if waited_for(class) || slots <= self.kept {
            return free;
        }
        // Not all that are free but the kept: while people fill the kept slot and more, each slot
        // they free would look like the kept one, and nothing else would ever run.
        free.min((slots - self.kept).saturating_sub(running.unattended))
    }
}

/// The slots of an engine that are taken.
#[derive(Clone, Copy, Debug, Default)]
struct Running {
    all: usize,
    /// Those of them by requests nobody waits for.
    unattended: usize,
}

/// How long a failed engine is passed over the first time, doubling with each failure in a row.
const SUSPECT_FIRST: Duration = Duration::from_secs(2);
const SUSPECT_MOST: Duration = Duration::from_secs(30);

/// An engine that failed requests, passed over while another may serve them.
struct Suspect {
    failures: u32,
    until: Instant,
}

/// When a request joined: it keeps its turn when its engine goes and it joins again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Turn {
    number: u64,
    since: Instant,
}

struct Waiter {
    class: Class,
    turn: Turn,
    /// The engine whose place it holds and whose metrics count it.
    home: String,
    /// The engines that may serve it, the preferred first.
    engines: Vec<String>,
    /// Whether no other engine may, as its prompt is cached on this one.
    stays: bool,
    /// The engines that may serve one that stays once its own fails.
    others: Vec<String>,
    /// The engine that failed it, which never serves it again.
    failed: Option<String>,
    grant: oneshot::Sender<Slot>,
}

struct State {
    limits: Limits,
    /// By engine, the slots of those that say their own.
    slots: HashMap<String, usize>,
    /// By engine, those that run any request.
    running: HashMap<String, Running>,
    /// By engine, those whose last request failed.
    suspects: HashMap<String, Suspect>,
    /// By turn number.
    waiters: BTreeMap<u64, Waiter>,
    next: u64,
}

impl State {
    fn free(&self, engine: &str, class: Class) -> usize {
        let running = self.running.get(engine).copied().unwrap_or_default();
        self.limits.free(self.slots(engine), running, class)
    }

    fn slots(&self, engine: &str) -> usize {
        self.slots.get(engine).copied().unwrap_or(self.limits.slots)
    }

    fn suspect(&self, engine: &str, now: Instant) -> bool {
        self.suspects.get(engine).is_some_and(|s| now < s.until)
    }

    /// The first of `engines` a request of `class` may take a slot of now: a suspect one only if
    /// they all are.
    fn open<'a>(&self, engines: &'a [String], class: Class, now: Instant) -> Option<&'a String> {
        let all = engines.iter().all(|e| self.suspect(e, now));
        engines
            .iter()
            .find(|e| self.free(e, class) > 0 && (all || !self.suspect(e, now)))
    }

    fn waiting(&self, engine: &str, class: Class) -> usize {
        self.waiters
            .values()
            .filter(|w| w.home == engine && w.class == class)
            .count()
    }

    /// Lets `new` serve every request waiting for one of `had` too, one that stays once its own engine
    /// fails: an engine serves one model at one label, so requests that share one share them all.
    fn offer(&mut self, had: &[String], new: &[String]) {
        for waiter in self.waiters.values_mut() {
            if !waiter.engines.iter().any(|e| had.contains(e)) {
                continue;
            }
            for engine in new {
                if !waiter.engines.contains(engine) && waiter.failed.as_ref() != Some(engine) {
                    // One that stays is served by them only once its own engine fails.
                    let to = if waiter.stays {
                        &mut waiter.others
                    } else {
                        &mut waiter.engines
                    };
                    if !to.contains(engine) {
                        to.push(engine.clone());
                    }
                }
            }
        }
    }

    /// Gives every free slot to the first request that may take it: by class, one class better for
    /// each `aging` waited, then by turn. One pass is enough, since a grant only takes slots.
    fn grant(&mut self, queue: &Queue, now: Instant) {
        let aging = self.limits.aging.as_millis().max(1);
        let mut order: Vec<(u32, u64)> = self
            .waiters
            .iter()
            .map(|(number, w)| {
                let aged = now.saturating_duration_since(w.turn.since).as_millis() / aging;
                let aged = u32::try_from(aged).unwrap_or(u32::MAX);
                ((w.class as u32).saturating_sub(aged), *number)
            })
            .collect();
        order.sort_unstable();
        for (_, number) in order {
            let Some(engine) = self
                .waiters
                .get(&number)
                .and_then(|w| self.open(&w.engines, w.class, now).cloned())
            else {
                continue;
            };
            let Some(waiter) = self.waiters.remove(&number) else {
                continue;
            };
            let unattended = !waited_for(waiter.class);
            let slot = Slot {
                engine: engine.clone(),
                unattended,
                queue: Some(queue.clone()),
            };
            match waiter.grant.send(slot) {
                Ok(()) => {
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
            slots: HashMap::new(),
            running: HashMap::new(),
            suspects: HashMap::new(),
            waiters: BTreeMap::new(),
            next: 0,
        })))
    }

    /// Notes the slots of each of `candidates` that says its own, as a replica does.
    pub fn size(&self, candidates: &[control::Candidate]) {
        let mut state = self.0.lock();
        for candidate in candidates {
            match candidate.slots {
                Some(slots) => state.slots.insert(candidate.deployment.clone(), slots),
                None => state.slots.remove(&candidate.deployment),
            };
        }
    }

    /// An engine's slots, its own or the gateway's.
    pub fn slots_of(&self, engine: &str) -> usize {
        self.0.lock().slots(engine)
    }

    /// For each of `engines`, the slots a request of `class` may take now, and the places it may
    /// take, running or waiting.
    pub fn room<'a>(&self, engines: impl Iterator<Item = &'a str>, class: Class) -> HashMap<&'a str, (usize, usize)> {
        let state = self.0.lock();
        engines
            .map(|engine| {
                let free = state.free(engine, class);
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

    /// Passes `engine` over for a while, as it failed a request, for those another may serve.
    pub fn failed(&self, engine: &str) {
        let now = Instant::now();
        let mut state = self.0.lock();
        let failures = state.suspects.get(engine).map_or(0, |s| s.failures);
        let passed = SUSPECT_FIRST.saturating_mul(1 << failures.min(8)).min(SUSPECT_MOST);
        let until = now + passed;
        // An engine that's gone leaves nothing behind for long.
        state.suspects.retain(|_, s| now < s.until + SUSPECT_MOST);
        state.suspects.insert(
            engine.to_owned(),
            Suspect {
                failures: failures + 1,
                until,
            },
        );
        // A failed engine's cache is no reason to wait for it while another may serve.
        for waiter in state.waiters.values_mut() {
            if waiter.stays && waiter.engines.iter().any(|e| e == engine) {
                waiter.stays = false;
                waiter.engines.append(&mut waiter.others);
            }
        }
        // Requests may wait for it alone by now, so its slots are given out once it's back.
        let queue = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep_until(until).await;
            queue.0.lock().grant(&queue, Instant::now());
        });
    }

    /// Whether `engine` is passed over now.
    pub fn suspects(&self, engine: &str) -> bool {
        self.0.lock().suspect(engine, Instant::now())
    }

    /// Takes `engine` as sound, as it answered a request.
    pub fn answered(&self, engine: &str) {
        let mut state = self.0.lock();
        if state.suspects.remove(engine).is_some() {
            state.grant(self, Instant::now());
        }
    }

    /// Joins the queue for a slot of any of `engines`, the preferred first, at `turn` if the
    /// request had one already, and never of `failed`; or `None` when none of them has a slot or a
    /// place left. One that `stays` waits for the first alone while it has room and it hasn't failed,
    /// and is served by no engine that gets ready later; otherwise the others serve it as if it didn't
    /// stay.
    pub fn join(
        &self,
        class: Class,
        mut engines: Vec<String>,
        turn: Option<Turn>,
        stays: bool,
        failed: Option<&str>,
    ) -> Option<Ticket> {
        let now = Instant::now();
        let mut state = self.0.lock();
        let room = |state: &State, engine: &str| {
            state.free(engine, class) > 0 || state.waiting(engine, class) < state.limits.waiting
        };
        // Under the lock, as its engine may have failed since the request chose it.
        let stays = stays
            && engines
                .first()
                .is_some_and(|first| room(&state, first) && !state.suspect(first, now));
        let others = if stays { engines.split_off(1) } else { Vec::new() };
        let home = state
            .open(&engines, class, now)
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
                class,
                turn,
                home: home.clone(),
                engines,
                stays,
                others,
                failed: failed.map(str::to_owned),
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

    /// The slot, once it's granted. Cancelled, it loses nothing.
    pub async fn slot(&mut self) -> Option<Slot> {
        (&mut self.granted).await.ok()
    }

    /// Lets exactly `engines` serve the request, those it had already in the order it had them,
    /// unless it stays on its own while that stands; those of its engines that went serve no one
    /// waiting. The new ones serve those waiting with it too, so whichever hears of an engine first
    /// doesn't take it from one served before it.
    pub fn serve(&self, engines: &[&str]) {
        let mut state = self.queue.0.lock();
        let Some(waiter) = state.waiters.get_mut(&self.turn.number) else {
            return;
        };
        if waiter.stays && waiter.engines.iter().all(|e| engines.contains(&e.as_str())) {
            waiter.others = engines
                .iter()
                .filter(|e| !waiter.engines.iter().any(|own| own == *e) && waiter.failed.as_deref() != Some(**e))
                .map(|e| (*e).to_owned())
                .collect();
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
        // A prompt's cache goes with its engine, so those that stayed on one that went take any.
        for waiter in state.waiters.values_mut() {
            if waiter.stays && waiter.engines.iter().any(|e| gone.contains(e)) {
                waiter.stays = false;
                waiter.engines = engines.iter().map(|e| (*e).to_owned()).collect();
                waiter.others.clear();
            }
        }
        // Before those go, so a request that had only them is offered the new ones too.
        state.offer(&had, &new);
        // An engine that went serves none of those waiting, whoever hears of it first.
        for waiter in state.waiters.values_mut() {
            let failed = waiter.failed.as_ref();
            waiter.engines.retain(|e| !gone.contains(e) && Some(e) != failed);
            waiter.others.retain(|e| !gone.contains(e));
        }
        // Even one that only went may leave a request a passed-over engine as all it has.
        state.grant(&self.queue, Instant::now());
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        // Out of the queue first; a slot granted already goes back as `granted` drops, unlocked.
        self.queue.0.lock().waiters.remove(&self.turn.number);
    }
}

/// One of an engine's slots, given to the next request when this is dropped.
pub struct Slot {
    engine: String,
    unattended: bool,
    queue: Option<Queue>,
}

impl Slot {
    pub fn engine(&self) -> &str {
        &self.engine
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
        state.grant(&queue, Instant::now());
    }
}

#[cfg(test)]
mod tests;
