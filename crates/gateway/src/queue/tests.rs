use super::*;
use crate::harness::claim;
use Class::{Agent, Background, Completion, Interactive};

const AGING: Duration = Duration::from_secs(30);
const LEASE: Duration = Duration::from_secs(30);

fn queue(slots: usize, kept: usize, waiting: usize) -> Queue {
    Queue::new(Limits {
        slots,
        kept,
        waiting,
        aging: AGING,
        lease: LEASE,
    })
}

fn on(engines: &[&str]) -> Vec<String> {
    engines.iter().map(|e| (*e).to_owned()).collect()
}

fn join(queue: &Queue, class: Class, engines: &[&str]) -> Ticket {
    queue.join(&claim(class), on(engines), None, false, None).unwrap()
}

/// Frees `slot`, and returns which of `waiting` got it.
fn next(slot: Slot, waiting: &mut [Ticket]) -> (usize, Slot) {
    drop(slot);
    let mut got = waiting
        .iter_mut()
        .enumerate()
        .filter_map(|(i, t)| Some((i, t.try_slot()?)));
    let first = got.next().expect("a waiting request gets the slot");
    assert!(got.next().is_none(), "one slot goes to one request");
    first
}

#[tokio::test(start_paused = true)]
async fn requests_of_one_class_are_served_in_the_order_they_came() {
    let queue = queue(1, 1, 8);
    let mut slot = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let mut waiting: Vec<_> = (0..4).map(|_| join(&queue, Interactive, &["a"])).collect();
    for expected in 0..4 {
        let (i, granted) = next(slot, &mut waiting);
        assert_eq!(i, expected);
        slot = granted;
    }
}

#[tokio::test(start_paused = true)]
async fn a_better_class_is_served_first_however_late_it_came() {
    let queue = queue(1, 0, 8);
    let mut slot = join(&queue, Agent, &["a"]).try_slot().unwrap();
    let mut waiting: Vec<_> = [Background, Agent, Completion, Interactive]
        .map(|class| join(&queue, class, &["a"]))
        .into();
    for expected in [3, 2, 1, 0] {
        let (i, granted) = next(slot, &mut waiting);
        assert_eq!(i, expected);
        slot = granted;
    }
}

#[tokio::test(start_paused = true)]
async fn a_waiting_request_rises_one_class_each_aging_so_it_never_starves() {
    let queue = queue(1, 0, 8);
    let slot = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let mut waiting = vec![join(&queue, Background, &["a"])];
    tokio::time::advance(AGING * 2).await;
    waiting.push(join(&queue, Interactive, &["a"]));
    let (i, slot) = next(slot, &mut waiting);
    assert_eq!(i, 1, "after 2 agings it's still behind a person");
    waiting.push(join(&queue, Interactive, &["a"]));
    tokio::time::advance(AGING).await;
    let (i, _slot) = next(slot, &mut waiting);
    assert_eq!(i, 0, "after 3 it goes ahead of a person who came later");
}

#[tokio::test(start_paused = true)]
async fn agents_leave_the_kept_slot_to_people_even_once_aged() {
    let queue = queue(2, 1, 8);
    let _agent = join(&queue, Agent, &["a"]).try_slot().unwrap();
    let mut second = join(&queue, Agent, &["a"]);
    assert!(second.try_slot().is_none());
    tokio::time::advance(AGING * 10).await;
    let person = join(&queue, Interactive, &["a"]).try_slot();
    assert!(person.is_some(), "a person takes the kept slot at once");
    drop(person);
    assert!(second.try_slot().is_none(), "aging doesn't unlock it");
}

#[tokio::test(start_paused = true)]
async fn an_engine_with_no_slot_to_spare_keeps_none() {
    let queue = queue(1, 1, 8);
    assert!(join(&queue, Agent, &["a"]).try_slot().is_some());
}

#[tokio::test(start_paused = true)]
async fn a_waiting_request_takes_the_first_slot_that_frees_on_any_of_its_engines() {
    let queue = queue(1, 0, 8);
    let _a = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let b = join(&queue, Interactive, &["b"]).try_slot().unwrap();
    let c = join(&queue, Interactive, &["c"]).try_slot().unwrap();
    let mut waiting = join(&queue, Interactive, &["a", "b"]);
    assert_eq!(waiting.home(), "a");
    drop(c);
    assert!(waiting.try_slot().is_none(), "c isn't one of its engines");
    drop(b);
    assert_eq!(waiting.try_slot().unwrap().engine(), "b");
}

#[tokio::test(start_paused = true)]
async fn a_full_class_is_refused_while_another_still_waits() {
    let queue = queue(1, 0, 2);
    let _slot = join(&queue, Agent, &["a"]).try_slot().unwrap();
    let _agents = [join(&queue, Agent, &["a"]), join(&queue, Agent, &["a"])];
    assert!(queue.join(&claim(Agent), on(&["a"]), None, false, None).is_none());
    assert!(queue.join(&claim(Interactive), on(&["a"]), None, false, None).is_some());
    let spilled = join(&queue, Agent, &["a", "b"]);
    assert_eq!(spilled.home(), "b", "another engine still has a slot");
}

#[tokio::test(start_paused = true)]
async fn a_request_that_leaves_gives_back_its_place_and_a_slot_it_never_took() {
    let queue = queue(1, 0, 1);
    let slot = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    drop(join(&queue, Interactive, &["a"]));
    let granted = join(&queue, Interactive, &["a"]);
    drop(slot);
    assert_eq!(queue.loads()["a"], (1, 0), "granted, though not yet taken");
    drop(granted);
    assert!(queue.loads().is_empty());
    assert!(join(&queue, Interactive, &["a"]).try_slot().is_some());
}

#[tokio::test(start_paused = true)]
async fn a_request_that_joins_again_keeps_its_turn() {
    let queue = queue(1, 0, 8);
    let slot = join(&queue, Interactive, &["b"]).try_slot().unwrap();
    let gone = join(&queue, Interactive, &["b"]);
    let turn = gone.turn();
    let mut waiting = vec![join(&queue, Interactive, &["b"])];
    drop(gone);
    waiting.push(
        queue
            .join(&claim(Interactive), on(&["b"]), Some(turn), false, None)
            .expect("it joins again"),
    );
    assert_eq!(next(slot, &mut waiting).0, 1);
}

#[tokio::test(start_paused = true)]
async fn a_waiting_request_takes_an_engine_that_became_ready_and_not_one_that_went() {
    let queue = queue(1, 0, 8);
    let a = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let _b = join(&queue, Interactive, &["b"]).try_slot().unwrap();
    let mut waiting = join(&queue, Interactive, &["b", "a"]);
    waiting.serve(&["b"]);
    drop(a);
    assert!(waiting.try_slot().is_none(), "a went");
    waiting.serve(&["b", "c"]);
    assert_eq!(waiting.try_slot().unwrap().engine(), "c");
}

#[tokio::test(start_paused = true)]
async fn a_failed_engine_is_passed_over_twice_as_long_each_time_until_it_answers() {
    let queue = queue(1, 0, 8);
    let takes = |queue: &Queue| {
        let mut ticket = join(queue, Interactive, &["a", "b"]);
        ticket.try_slot().unwrap().engine().to_owned()
    };
    for seconds in [2, 4, 8, 16, 30, 30] {
        queue.failed("a");
        tokio::time::advance(Duration::from_secs(seconds - 1)).await;
        assert_eq!(takes(&queue), "b", "{seconds}");
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(takes(&queue), "a", "{seconds}");
    }
    queue.failed("a");
    queue.answered("a");
    assert_eq!(takes(&queue), "a");
    queue.failed("a");
    tokio::time::advance(SUSPECT_FIRST).await;
    assert_eq!(takes(&queue), "a", "its answer started the count again");
}

#[tokio::test(start_paused = true)]
async fn a_failed_engine_is_forgotten_a_while_after_its_back() {
    let queue = queue(1, 0, 8);
    let suspects = |queue: &Queue| {
        let mut names: Vec<String> = queue.0.lock().suspects.keys().cloned().collect();
        names.sort();
        names
    };
    queue.failed("gone");
    tokio::time::advance(SUSPECT_MOST + Duration::from_secs(1)).await;
    queue.failed("a");
    assert_eq!(suspects(&queue), ["a", "gone"]);
    tokio::time::advance(Duration::from_secs(1)).await;
    queue.failed("b");
    assert_eq!(suspects(&queue), ["a", "b"]);
}

#[tokio::test(start_paused = true)]
async fn a_moved_request_isnt_given_the_engine_that_failed_it_when_others_hear_of_it() {
    let queue = queue(1, 0, 8);
    let _b = join(&queue, Interactive, &["b"]).try_slot().unwrap();
    let mut moved = queue
        .join(&claim(Interactive), on(&["b"]), None, false, Some("a"))
        .unwrap();
    let mut next = join(&queue, Interactive, &["b", "a"]);
    assert!(moved.try_slot().is_none());
    assert_eq!(next.try_slot().unwrap().engine(), "a");
}

#[tokio::test(start_paused = true)]
async fn a_failed_engine_still_serves_what_no_other_may_and_what_waits_once_its_back() {
    let queue = queue(1, 0, 8);
    queue.failed("a");
    assert!(join(&queue, Interactive, &["a"]).try_slot().is_some());
    let _b = join(&queue, Interactive, &["b"]).try_slot().unwrap();
    let mut waiting = join(&queue, Interactive, &["a", "b"]);
    assert!(waiting.try_slot().is_none());
    let slot = tokio::time::timeout(SUSPECT_FIRST * 2, waiting.slot()).await;
    assert_eq!(slot.unwrap().unwrap().engine(), "a");
}

#[tokio::test(start_paused = true)]
async fn room_counts_the_slots_and_places_a_class_may_take() {
    let queue = queue(2, 1, 4);
    let _slot = join(&queue, Agent, &["a"]).try_slot().unwrap();
    let _waiting = join(&queue, Agent, &["a"]);
    assert_eq!(queue.loads(), BTreeMap::from([("a".to_owned(), (1, 1))]));
    let room = |class| queue.room(["a", "b"].into_iter(), class, "uid-session");
    assert_eq!(room(Agent), HashMap::from([("a", (0, 3)), ("b", (1, 5))]));
    assert_eq!(room(Interactive), HashMap::from([("a", (1, 5)), ("b", (2, 6))]));
}

#[tokio::test(start_paused = true)]
async fn a_request_that_stays_on_its_engine_takes_no_other_that_became_ready() {
    let queue = queue(1, 0, 8);
    let slot = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let mut stays = queue.join(&claim(Interactive), on(&["a"]), None, true, None).unwrap();
    stays.serve(&["a", "b"]);
    assert!(stays.try_slot().is_none());
    drop(slot);
    assert_eq!(stays.try_slot().unwrap().engine(), "a");
}

#[tokio::test(start_paused = true)]
async fn an_aged_agent_runs_though_people_keep_every_slot_busy() {
    let queue = queue(2, 1, 8);
    let mut people: Vec<_> = (0..2)
        .map(|_| join(&queue, Interactive, &["a"]).try_slot().unwrap())
        .collect();
    let mut agent = join(&queue, Agent, &["a"]);
    tokio::time::advance(AGING * 2).await;
    let mut person = join(&queue, Interactive, &["a"]);
    drop(people.pop());
    let agents = agent.try_slot().expect("it came first, and is as urgent now");
    assert!(person.try_slot().is_none());
    // One agent and one person run; the person's slot is the kept one.
    let mut second = join(&queue, Agent, &["a"]);
    tokio::time::advance(AGING * 2).await;
    drop(people.pop());
    assert!(second.try_slot().is_none());
    assert!(person.try_slot().is_some());
    drop(agents);
    assert!(second.try_slot().is_some());
}

#[tokio::test]
async fn a_change_to_the_cluster_that_brings_a_request_no_engine_costs_it_no_pass_of_the_queue() {
    let queue = queue(1, 0, 2000);
    let _slot = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let waiting: Vec<_> = (0..2000).map(|_| join(&queue, Interactive, &["a"])).collect();
    let started = std::time::Instant::now();
    for ticket in &waiting {
        ticket.serve(&["a"]);
    }
    let took = started.elapsed();
    // Some milliseconds, against seconds for 2,000 passes over 2,000 requests.
    assert!(took < Duration::from_millis(500), "{took:?}");
}

#[tokio::test(start_paused = true)]
async fn an_engine_that_became_ready_goes_to_the_first_served_whoever_hears_of_it_first() {
    // Engine b joins a, or replaces it, and with it the cached prompt that kept one there.
    for (ready, replaced) in [(&["a", "b"][..], false), (&["b"], true)] {
        let queue = queue(1, 0, 8);
        let _a = join(&queue, Interactive, &["a"]).try_slot().unwrap();
        let mut stays = queue.join(&claim(Interactive), on(&["a"]), None, true, None).unwrap();
        let mut person = join(&queue, Interactive, &["a"]);
        let mut agent = join(&queue, Agent, &["a"]);
        agent.serve(ready);
        assert!(agent.try_slot().is_none(), "{ready:?}");
        let first = if replaced { &mut stays } else { &mut person };
        assert_eq!(first.try_slot().unwrap().engine(), "b", "{ready:?}");
    }
    let queue = queue(1, 0, 8);
    let _a = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let mut person = join(&queue, Interactive, &["a"]);
    let mut agent = join(&queue, Agent, &["a", "b"]);
    assert!(agent.try_slot().is_none(), "one that joins hears first too");
    assert_eq!(person.try_slot().unwrap().engine(), "b");
}

/// On real threads: requests of each class join, hear of engines, give up, or run, all at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn requests_that_join_wait_leave_and_run_at_once_all_end_and_no_engine_runs_too_many() {
    const SLOTS: usize = 3;
    let queue = Queue::new(Limits {
        slots: SLOTS,
        kept: 1,
        waiting: 1000,
        aging: Duration::from_millis(10),
        lease: Duration::from_millis(5),
    });
    let most = |queue: &Queue| {
        let state = queue.0.lock();
        for (engine, running) in &state.running {
            assert!(running.all <= SLOTS, "{engine}: {running:?}");
            assert!(running.unattended < SLOTS, "{engine}: {running:?}");
        }
        for (engine, leases) in &state.leases {
            assert!(leases.len() <= SLOTS, "{engine}: {} leases", leases.len());
        }
    };
    let requests = (0..600_usize).map(|i| {
        let queue = queue.clone();
        tokio::spawn(async move {
            let class = [Interactive, Completion, Agent, Background][i % 4];
            let claim = Claim {
                session: format!("session-{}", i % 6),
                ..claim(class)
            };
            let mut ticket = match i % 5 {
                0 => queue.join(&claim, on(&["a"]), None, true, None).unwrap(),
                1 => queue.join(&claim, on(&["b"]), None, false, None).unwrap(),
                _ => queue.join(&claim, on(&["a", "b"]), None, false, None).unwrap(),
            };
            tokio::task::yield_now().await;
            ticket.serve(&["a", "b", "c"]);
            most(&queue);
            if i % 7 == 0 {
                return;
            }
            let slot = ticket.slot().await.expect("a waiting request is served");
            most(&queue);
            tokio::task::yield_now().await;
            drop(slot);
        })
    });
    let requests = futures::future::join_all(requests.collect::<Vec<_>>());
    let ended = tokio::time::timeout(Duration::from_secs(20), requests).await;
    for request in ended.expect("a request waits though slots are free") {
        request.unwrap();
    }
    let state = queue.0.lock();
    assert!(state.running.is_empty(), "{:?}", state.running);
    assert!(state.waiters.is_empty());
    assert!(state.leases.values().flatten().all(|(_, l)| l.running == 0));
}

#[tokio::test(start_paused = true)]
async fn an_engine_that_went_serves_no_one_waiting_whoever_hears_of_it_first() {
    let queue = queue(1, 0, 8);
    let on_a = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let _on_b = join(&queue, Interactive, &["b"]).try_slot().unwrap();
    let mut person = join(&queue, Interactive, &["a", "b"]);
    let agent = join(&queue, Agent, &["a", "b"]);
    agent.serve(&["b"]);
    drop(on_a);
    assert!(person.try_slot().is_none(), "a went, so its slot serves no one");
}

#[tokio::test(start_paused = true)]
async fn a_request_whose_engines_went_while_it_slept_takes_them_again_once_back() {
    let queue = queue(1, 0, 8);
    let on_a = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let mut slept = join(&queue, Interactive, &["a"]);
    let heard = join(&queue, Interactive, &["a"]);
    heard.serve(&[]);
    drop(heard);
    drop(on_a);
    // It hears only once a is back.
    slept.serve(&["a"]);
    assert_eq!(slept.try_slot().expect("a is ready and free").engine(), "a");
}

/// A request of `class` from `session`, with a body of `footprint` bytes, on engine a.
fn ask(queue: &Queue, session: &str, class: Class, footprint: usize) -> Ticket {
    let claim = Claim {
        session: session.to_owned(),
        footprint,
        ..claim(class)
    };
    queue.join(&claim, on(&["a"]), None, false, None).unwrap()
}

fn leased(lease: Duration) -> Queue {
    Queue::new(Limits {
        slots: 1,
        kept: 0,
        waiting: 8,
        aging: AGING,
        lease,
    })
}

#[tokio::test(start_paused = true)]
async fn a_sessions_next_turn_within_its_lease_goes_ahead_of_a_newcomer_who_waits_at_most_the_lease() {
    let queue = leased(LEASE);
    drop(ask(&queue, "alice", Agent, 1).try_slot().unwrap());
    let mut bob = ask(&queue, "bob", Agent, 1);
    assert!(bob.try_slot().is_none(), "alice's lease holds the free slot");
    tokio::time::advance(LEASE / 2).await;
    let alice = ask(&queue, "alice", Agent, 1).try_slot();
    assert!(alice.is_some(), "alice's next turn finds her prompt cached");
    drop(alice);
    let started = Instant::now();
    let slot = tokio::time::timeout(LEASE * 2, bob.slot()).await;
    assert_eq!(slot.unwrap().expect("bob gets the slot").engine(), "a");
    assert!(started.elapsed() <= LEASE, "{:?}", started.elapsed());
    assert_eq!(queue.leases(), BTreeMap::from([("a".to_owned(), 1)]));
}

#[tokio::test(start_paused = true)]
async fn a_better_class_takes_an_idle_lease_at_once_and_the_session_that_held_it_waits() {
    let queue = leased(LEASE);
    drop(ask(&queue, "batch", Background, 1).try_slot().unwrap());
    let agent = ask(&queue, "agent", Agent, 1).try_slot();
    assert!(agent.is_some(), "the batch's idle lease yields to an agent");
    drop(agent);
    let mut batch = ask(&queue, "batch", Background, 1);
    assert!(batch.try_slot().is_none(), "its lease went to the agent");
}

#[tokio::test(start_paused = true)]
async fn a_waiter_aged_past_an_idle_leases_class_takes_it_before_the_lease_ends() {
    let queue = leased(AGING * 4);
    drop(ask(&queue, "alice", Agent, 1).try_slot().unwrap());
    let mut bob = ask(&queue, "bob", Background, 1);
    let started = Instant::now();
    let slot = tokio::time::timeout(AGING * 8, bob.slot()).await;
    assert!(slot.unwrap().is_some(), "bob gets the slot");
    assert_eq!(
        started.elapsed(),
        AGING * 2,
        "background rises past agent after two agings"
    );
}

#[tokio::test(start_paused = true)]
async fn a_session_that_always_has_a_request_waiting_starves_no_one_of_its_class() {
    let queue = leased(LEASE);
    let mut running = ask(&queue, "alice", Agent, 1).try_slot().unwrap();
    let mut bob = ask(&queue, "bob", Agent, 1);
    let mut next = ask(&queue, "alice", Agent, 1);
    for _ in 0..4 {
        tokio::time::advance(AGING / 4).await;
        let again = ask(&queue, "alice", Agent, 1);
        drop(running);
        if bob.try_slot().is_some() {
            assert_eq!(Instant::now(), bob.turn().since + AGING, "bob waits an aging, no more");
            return;
        }
        running = next.try_slot().expect("alice's lease runs her next turn");
        next = again;
    }
    panic!("bob waited past an aging while alice always had a turn waiting");
}

#[tokio::test(start_paused = true)]
async fn within_a_class_the_smaller_request_goes_first_until_the_larger_has_waited_an_aging() {
    let queue = queue(1, 0, 8);
    let slot = ask(&queue, "a", Interactive, 1).try_slot().unwrap();
    let mut waiting = vec![
        ask(&queue, "a", Agent, 10),
        ask(&queue, "a", Interactive, 10_000),
        ask(&queue, "a", Interactive, 100),
    ];
    let (i, slot) = next(slot, &mut waiting);
    assert_eq!(i, 2, "class first, then the smaller");
    waiting.push(ask(&queue, "a", Interactive, 10));
    let (i, slot) = next(slot, &mut waiting);
    assert_eq!(i, 3, "a smaller one that came later");
    tokio::time::advance(AGING).await;
    waiting.push(ask(&queue, "a", Interactive, 10));
    let (i, slot) = next(slot, &mut waiting);
    assert_eq!(
        i, 1,
        "once it has waited an aging, by turn, though people can't rise a class"
    );
    let (i, _slot) = next(slot, &mut waiting);
    assert_eq!(i, 4);
}

#[tokio::test(start_paused = true)]
async fn people_run_at_once_beyond_the_leases_and_leave_agents_theirs() {
    let queue = Queue::new(Limits {
        slots: 2,
        kept: 0,
        waiting: 8,
        aging: AGING,
        lease: LEASE,
    });
    drop(ask(&queue, "agent", Agent, 1).try_slot().unwrap());
    drop(ask(&queue, "alice", Interactive, 1).try_slot().unwrap());
    let people: Vec<_> = ["bob", "carol"]
        .map(|person| ask(&queue, person, Interactive, 1).try_slot())
        .into();
    assert!(
        people.iter().all(Option::is_some),
        "people beyond the leases run at once"
    );
    drop(people);
    assert!(
        ask(&queue, "agent", Agent, 1).try_slot().is_some(),
        "the agent kept its lease"
    );
    assert_eq!(queue.leases(), BTreeMap::from([("a".to_owned(), 1)]));
}

#[tokio::test(start_paused = true)]
async fn a_request_that_leaves_with_its_slot_untaken_leaves_no_lease() {
    let queue = Queue::new(Limits {
        slots: 2,
        kept: 0,
        waiting: 8,
        aging: AGING,
        lease: LEASE,
    });
    let _alice = ask(&queue, "alice", Agent, 1).try_slot().unwrap();
    drop(ask(&queue, "bob", Agent, 1));
    assert_eq!(
        queue.leases(),
        BTreeMap::from([("a".to_owned(), 1)]),
        "bob's went with him"
    );
}

#[tokio::test(start_paused = true)]
async fn a_second_session_takes_a_lease_still_free_at_once_and_a_busy_lease_outlasts_the_lease_time() {
    let queue = Queue::new(Limits {
        slots: 2,
        kept: 0,
        waiting: 8,
        aging: AGING,
        lease: LEASE,
    });
    let _alice = ask(&queue, "alice", Agent, 1).try_slot().unwrap();
    tokio::time::advance(LEASE * 2).await;
    drop(ask(&queue, "bob", Agent, 1).try_slot().expect("a lease is still free"));
    assert_eq!(queue.leases(), BTreeMap::from([("a".to_owned(), 2)]), "alice's runs on");
    assert!(ask(&queue, "carol", Agent, 1).try_slot().is_none(), "both leases held");
}

#[tokio::test(start_paused = true)]
async fn an_idle_lease_ends_exactly_at_the_lease_time_and_wakes_who_waits_for_it() {
    let lease = AGING / 2;
    let queue = leased(lease);
    drop(ask(&queue, "alice", Agent, 1).try_slot().unwrap());
    let mut bob = ask(&queue, "bob", Agent, 1);
    let started = Instant::now();
    let slot = tokio::time::timeout(AGING * 2, bob.slot()).await;
    assert!(slot.unwrap().is_some());
    assert_eq!(started.elapsed(), lease, "at the lease's end, before an aging");
}

#[tokio::test(start_paused = true)]
async fn a_lease_idles_only_once_every_request_under_it_has_ended() {
    let queue = Queue::new(Limits {
        slots: 3,
        kept: 0,
        waiting: 8,
        aging: AGING,
        lease: LEASE,
    });
    let first = ask(&queue, "batch", Background, 1).try_slot().unwrap();
    let second = ask(&queue, "batch", Background, 1).try_slot().unwrap();
    drop(ask(&queue, "alice", Agent, 1).try_slot().unwrap());
    drop(ask(&queue, "carol", Agent, 1).try_slot().unwrap());
    let mut bob = ask(&queue, "bob", Agent, 1);
    drop(first);
    assert!(bob.try_slot().is_none(), "the batch still runs under its lease");
    drop(second);
    assert!(bob.try_slot().is_some(), "now idle, it yields to bob's better class");
}

#[tokio::test(start_paused = true)]
async fn a_request_waits_at_the_engine_it_may_lease_on_and_joins_with_no_place_to_wait_if_it_runs_at_once() {
    let queue = leased(LEASE);
    drop(ask(&queue, "alice", Agent, 1).try_slot().unwrap());
    let bob = Claim {
        session: "bob".to_owned(),
        ..claim(Agent)
    };
    let mut both = queue.join(&bob, on(&["a", "b"]), None, false, None).unwrap();
    assert_eq!(both.home(), "b", "a's one lease is alice's");
    assert_eq!(both.try_slot().unwrap().engine(), "b");
    let placeless = Queue::new(Limits {
        slots: 1,
        kept: 0,
        waiting: 0,
        aging: AGING,
        lease: LEASE,
    });
    assert!(placeless.join(&bob, on(&["a"]), None, false, None).is_some());
}

#[tokio::test(start_paused = true)]
async fn a_slot_granted_on_an_engine_no_longer_ready_goes_back_with_its_lease() {
    let queue = leased(LEASE);
    let mut alice = ask(&queue, "alice", Agent, 1);
    assert!(alice.slot_on(&["b"]).is_none(), "a isn't ready");
    assert!(queue.leases().is_empty(), "{:?}", queue.leases());
    assert_eq!(ask(&queue, "bob", Agent, 1).slot_on(&["a"]).unwrap().engine(), "a");
}

#[tokio::test(start_paused = true)]
async fn a_request_that_stays_is_served_though_its_engine_went_and_came_back_while_it_slept() {
    let queue = queue(1, 0, 8);
    let on_a = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let _on_b = join(&queue, Interactive, &["b"]).try_slot().unwrap();
    let mut slept = queue.join(&claim(Interactive), on(&["a"]), None, true, None).unwrap();
    let heard = join(&queue, Interactive, &["a", "b"]);
    heard.serve(&["b"]);
    drop(heard);
    drop(on_a);
    slept.serve(&["a", "b"]);
    assert_eq!(slept.try_slot().expect("a is ready and free").engine(), "a");
}

#[tokio::test(start_paused = true)]
async fn a_request_that_stays_gets_its_engines_replacement_before_an_agent_that_hears_first() {
    for agent_stays in [false, true] {
        let queue = queue(1, 0, 8);
        let _on_a = join(&queue, Interactive, &["a"]).try_slot().unwrap();
        let mut person = queue.join(&claim(Interactive), on(&["a"]), None, true, None).unwrap();
        let mut agent = queue.join(&claim(Agent), on(&["a"]), None, agent_stays, None).unwrap();
        agent.serve(&["b"]);
        assert!(agent.try_slot().is_none(), "agent stays: {agent_stays}");
        let slot = person.try_slot().expect("it's served first");
        assert_eq!(slot.engine(), "b", "agent stays: {agent_stays}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_moved_request_isnt_given_the_engine_that_failed_it_as_its_new_one_goes() {
    let queue = queue(1, 0, 8);
    let _b = join(&queue, Interactive, &["b"]).try_slot().unwrap();
    for stays in [false, true] {
        let mut moved = queue
            .join(&claim(Interactive), on(&["b"]), None, stays, Some("a"))
            .unwrap();
        let mut heard = join(&queue, Interactive, &["b"]);
        heard.serve(&["a"]);
        assert!(moved.try_slot().is_none(), "stays: {stays}");
        assert_eq!(heard.try_slot().unwrap().engine(), "a", "stays: {stays}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_left_only_a_passed_over_engine_as_another_goes_takes_its_free_slot_at_once() {
    let queue = queue(1, 0, 8);
    let _busy = join(&queue, Interactive, &["b"]).try_slot().unwrap();
    let lost = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    queue.failed("a");
    drop(lost);
    let mut waiting = join(&queue, Interactive, &["a", "b"]);
    assert!(waiting.try_slot().is_none(), "it waits for b while a is passed over");
    waiting.serve(&["a"]);
    assert_eq!(waiting.try_slot().map(|s| s.engine().to_owned()).as_deref(), Some("a"));
}

#[tokio::test(start_paused = true)]
async fn a_request_kept_on_its_cache_engine_goes_to_another_once_that_engine_fails() {
    let queue = queue(1, 0, 8);
    let lost = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let busy = join(&queue, Interactive, &["b"]).try_slot().unwrap();
    let mut cached = queue
        .join(&claim(Interactive), on(&["a", "b"]), None, true, None)
        .unwrap();
    queue.failed("a");
    drop(lost);
    assert!(cached.try_slot().is_none(), "it went back to the engine that failed");
    drop(busy);
    assert_eq!(cached.try_slot().map(|s| s.engine().to_owned()).as_deref(), Some("b"));

    let alone = join(&queue, Interactive, &["c"]).try_slot().unwrap();
    let mut only = queue.join(&claim(Interactive), on(&["c"]), None, true, None).unwrap();
    queue.failed("c");
    drop(alone);
    assert!(
        only.try_slot().is_some(),
        "an engine no other can stand for still serves"
    );
}

/// An agent's request from `session`, for any of `engines`.
fn agent(queue: &Queue, session: &str, engines: &[&str]) -> Ticket {
    let claim = Claim {
        session: session.to_owned(),
        ..claim(Agent)
    };
    queue.join(&claim, on(engines), None, false, None).unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_blip_within_the_cooldown_keeps_the_lease_and_its_session_returns_to_the_engine() {
    let queue = leased(LEASE);
    drop(agent(&queue, "alice", &["a"]).try_slot().unwrap());
    queue.failed("a");
    let mut alice = agent(&queue, "alice", &["a", "b"]);
    assert!(alice.try_slot().is_none(), "alice waits for her leased engine, not b");
    assert_eq!(queue.leases(), BTreeMap::from([("a".to_owned(), 1)]));
    let slot = tokio::time::timeout(SUSPECT_FIRST * 2, alice.slot()).await;
    assert_eq!(slot.unwrap().expect("a is back").engine(), "a");
}

#[tokio::test(start_paused = true)]
async fn a_second_failure_while_suspect_revokes_the_lease() {
    let queue = leased(LEASE);
    drop(agent(&queue, "alice", &["a"]).try_slot().unwrap());
    queue.failed("a");
    assert_eq!(queue.leases(), BTreeMap::from([("a".to_owned(), 1)]));
    queue.failed("a");
    assert!(queue.leases().is_empty(), "{:?}", queue.leases());
}

#[tokio::test(start_paused = true)]
async fn an_engine_still_suspect_at_the_deadline_loses_its_leases() {
    let queue = leased(Duration::from_secs(10));
    drop(agent(&queue, "alice", &["a"]).try_slot().unwrap());
    // Each failure after the last cooldown ended, so none comes while it's suspect.
    let mut at = 0;
    for next in [0, 3, 8, 17] {
        tokio::time::advance(Duration::from_secs(next - at)).await;
        at = next;
        queue.failed("a");
    }
    tokio::time::advance(Duration::from_secs(29 - at)).await;
    assert_eq!(
        queue.leases(),
        BTreeMap::from([("a".to_owned(), 1)]),
        "kept through the cooldown, past its own idle time"
    );
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert!(queue.leases().is_empty(), "{:?}", queue.leases());
}

#[tokio::test(start_paused = true)]
async fn a_revoked_sessions_waiting_request_moves_to_another_engine() {
    let queue = leased(LEASE);
    drop(agent(&queue, "alice", &["a"]).try_slot().unwrap());
    queue.failed("a");
    let mut alice = agent(&queue, "alice", &["a", "b"]);
    assert!(alice.try_slot().is_none(), "alice waits for her leased engine");
    queue.failed("a");
    assert_eq!(alice.try_slot().expect("b serves it").engine(), "b");
}

#[tokio::test(start_paused = true)]
async fn a_persons_request_from_a_leased_session_takes_another_engine_while_its_lease_s_is_suspect() {
    let queue = leased(LEASE);
    drop(agent(&queue, "alice", &["a"]).try_slot().unwrap());
    queue.failed("a");
    let claim = Claim {
        session: "alice".to_owned(),
        ..claim(Interactive)
    };
    let mut person = queue.join(&claim, on(&["a", "b"]), None, false, None).unwrap();
    assert_eq!(person.try_slot().expect("b is idle").engine(), "b");
}

#[tokio::test(start_paused = true)]
async fn requests_that_wake_at_once_as_a_lease_ends_take_one_pass_of_the_queue() {
    let queue = leased(LEASE);
    drop(agent(&queue, "alice", &["a"]).try_slot().unwrap());
    let mut waiting: Vec<Ticket> = (0..8).map(|i| agent(&queue, &format!("agent-{i}"), &["a"])).collect();
    let woken: Vec<_> = waiting
        .iter_mut()
        .map(|ticket| tokio::time::timeout(LEASE / 2 * 3, ticket.slot()))
        .collect();
    let before = queue.0.lock().passes;
    let granted = futures::future::join_all(woken).await;
    assert_eq!(
        granted.iter().filter(|g| matches!(g, Ok(Some(_)))).count(),
        1,
        "one slot"
    );
    let passes = queue.0.lock().passes - before;
    assert!(passes <= 3, "{passes} passes as the lease ended");
}

#[tokio::test(start_paused = true)]
async fn a_request_doesnt_stay_on_a_cache_engine_that_failed_before_it_joined() {
    let queue = queue(1, 0, 8);
    let lost = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let busy = join(&queue, Interactive, &["b"]).try_slot().unwrap();
    queue.failed("a");
    let mut cached = queue
        .join(&claim(Interactive), on(&["a", "b"]), None, true, None)
        .unwrap();
    drop(lost);
    assert!(cached.try_slot().is_none(), "it stayed on the engine that failed");
    drop(busy);
    assert_eq!(cached.try_slot().map(|s| s.engine().to_owned()).as_deref(), Some("b"));
}

#[tokio::test(start_paused = true)]
async fn a_request_kept_on_its_cache_engine_goes_to_one_that_got_ready_since_once_its_own_fails() {
    let queue = queue(1, 0, 8);
    let lost = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let mut cached = queue.join(&claim(Interactive), on(&["a"]), None, true, None).unwrap();
    cached.serve(&["a", "b"]);
    assert!(
        cached.try_slot().is_none(),
        "it stays for its cache while that engine stands"
    );
    queue.failed("a");
    drop(lost);
    assert_eq!(cached.try_slot().map(|s| s.engine().to_owned()).as_deref(), Some("b"));
}

#[tokio::test(start_paused = true)]
async fn a_leased_request_already_waiting_when_its_engine_fails_waits_for_it_not_another() {
    let queue = leased(LEASE);
    drop(agent(&queue, "alice", &["a"]).try_slot().unwrap());
    let person = |engine: &str| {
        let claim = Claim {
            session: format!("person-{engine}"),
            ..claim(Interactive)
        };
        queue
            .join(&claim, on(&[engine]), None, false, None)
            .unwrap()
            .try_slot()
            .unwrap()
    };
    let (on_a, on_b) = (person("a"), person("b"));
    let mut alice = agent(&queue, "alice", &["a", "b"]);
    assert!(alice.try_slot().is_none(), "both engines are busy");
    queue.failed("a");
    drop(on_b);
    assert!(alice.try_slot().is_none(), "alice took b, with her lease still on a");
    drop(on_a);
    let slot = tokio::time::timeout(SUSPECT_FIRST * 2, alice.slot()).await;
    assert_eq!(slot.unwrap().expect("a is back").engine(), "a");
    assert_eq!(queue.leases(), BTreeMap::from([("a".to_owned(), 1)]));
}

#[tokio::test(start_paused = true)]
async fn a_request_rejoining_with_its_aged_turn_takes_an_idle_lease_its_class_alone_couldn_t() {
    let queue = Queue::new(Limits {
        slots: 1,
        kept: 0,
        waiting: 1,
        aging: AGING,
        lease: LEASE * 10,
    });
    drop(agent(&queue, "alice", &["a"]).try_slot().unwrap());
    let background = |session: &str, engine: &str, turn: Option<Turn>| {
        let claim = Claim {
            session: session.to_owned(),
            ..claim(Background)
        };
        queue.join(&claim, on(&[engine]), turn, false, None)
    };
    let carol = background("carol", "b", None).expect("b has room");
    let turn = carol.turn();
    tokio::time::advance(AGING * 2).await;
    let _bob = background("bob", "a", None).expect("a has a place for one background request");
    // b went, so carol joins a again at her turn, two classes better by now than background.
    drop(carol);
    let mut again = background("carol", "a", Some(turn)).expect("an aged request takes alice's idle lease");
    assert_eq!(again.try_slot().expect("at once").engine(), "a");
}
