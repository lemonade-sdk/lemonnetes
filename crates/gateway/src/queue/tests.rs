use super::*;
use Class::{Agent, Background, Completion, Interactive};

const AGING: Duration = Duration::from_secs(30);

fn queue(slots: usize, kept: usize, waiting: usize) -> Queue {
    Queue::new(Limits {
        slots,
        kept,
        waiting,
        aging: AGING,
    })
}

fn on(engines: &[&str]) -> Vec<String> {
    engines.iter().map(|e| (*e).to_owned()).collect()
}

fn join(queue: &Queue, class: Class, engines: &[&str]) -> Ticket {
    queue.join(class, on(engines), None, false, None).unwrap()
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
    assert!(queue.join(Agent, on(&["a"]), None, false, None).is_none());
    assert!(queue.join(Interactive, on(&["a"]), None, false, None).is_some());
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
            .join(Interactive, on(&["b"]), Some(turn), false, None)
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
    let mut moved = queue.join(Interactive, on(&["b"]), None, false, Some("a")).unwrap();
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
    let room = |class| queue.room(["a", "b"].into_iter(), class);
    assert_eq!(room(Agent), HashMap::from([("a", (0, 3)), ("b", (1, 5))]));
    assert_eq!(room(Interactive), HashMap::from([("a", (1, 5)), ("b", (2, 6))]));
}

#[tokio::test(start_paused = true)]
async fn a_request_that_stays_on_its_engine_takes_no_other_that_became_ready() {
    let queue = queue(1, 0, 8);
    let slot = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let mut stays = queue.join(Interactive, on(&["a"]), None, true, None).unwrap();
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
        let mut stays = queue.join(Interactive, on(&["a"]), None, true, None).unwrap();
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
    let queue = queue(SLOTS, 1, 1000);
    let most = |queue: &Queue| {
        let state = queue.0.lock();
        for (engine, running) in &state.running {
            assert!(running.all <= SLOTS, "{engine}: {running:?}");
            assert!(running.unattended < SLOTS, "{engine}: {running:?}");
        }
    };
    let requests = (0..600_usize).map(|i| {
        let queue = queue.clone();
        tokio::spawn(async move {
            let class = [Interactive, Completion, Agent, Background][i % 4];
            let mut ticket = match i % 5 {
                0 => queue.join(class, on(&["a"]), None, true, None).unwrap(),
                1 => join(&queue, class, &["b"]),
                _ => join(&queue, class, &["a", "b"]),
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

#[tokio::test(start_paused = true)]
async fn a_request_that_stays_is_served_though_its_engine_went_and_came_back_while_it_slept() {
    let queue = queue(1, 0, 8);
    let on_a = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let _on_b = join(&queue, Interactive, &["b"]).try_slot().unwrap();
    let mut slept = queue.join(Interactive, on(&["a"]), None, true, None).unwrap();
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
        let mut person = queue.join(Interactive, on(&["a"]), None, true, None).unwrap();
        let mut agent = queue.join(Agent, on(&["a"]), None, agent_stays, None).unwrap();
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
        let mut moved = queue.join(Interactive, on(&["b"]), None, stays, Some("a")).unwrap();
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
    let mut cached = queue.join(Interactive, on(&["a", "b"]), None, true, None).unwrap();
    queue.failed("a");
    drop(lost);
    assert!(cached.try_slot().is_none(), "it went back to the engine that failed");
    drop(busy);
    assert_eq!(cached.try_slot().map(|s| s.engine().to_owned()).as_deref(), Some("b"));

    let alone = join(&queue, Interactive, &["c"]).try_slot().unwrap();
    let mut only = queue.join(Interactive, on(&["c"]), None, true, None).unwrap();
    queue.failed("c");
    drop(alone);
    assert!(
        only.try_slot().is_some(),
        "an engine no other can stand for still serves"
    );
}

#[tokio::test(start_paused = true)]
async fn a_request_doesnt_stay_on_a_cache_engine_that_failed_before_it_joined() {
    let queue = queue(1, 0, 8);
    let lost = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let busy = join(&queue, Interactive, &["b"]).try_slot().unwrap();
    queue.failed("a");
    let mut cached = queue.join(Interactive, on(&["a", "b"]), None, true, None).unwrap();
    drop(lost);
    assert!(cached.try_slot().is_none(), "it stayed on the engine that failed");
    drop(busy);
    assert_eq!(cached.try_slot().map(|s| s.engine().to_owned()).as_deref(), Some("b"));
}

#[tokio::test(start_paused = true)]
async fn a_request_kept_on_its_cache_engine_goes_to_one_that_got_ready_since_once_its_own_fails() {
    let queue = queue(1, 0, 8);
    let lost = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let mut cached = queue.join(Interactive, on(&["a"]), None, true, None).unwrap();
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
async fn requests_kept_on_one_cache_engine_all_learn_of_one_that_got_ready_and_keep_their_order() {
    let queue = queue(1, 0, 8);
    let lost = join(&queue, Interactive, &["a"]).try_slot().unwrap();
    let mut older = queue.join(Interactive, on(&["a"]), None, true, None).unwrap();
    let mut later = queue.join(Interactive, on(&["a"]), None, true, None).unwrap();
    // Only the later one hears of b before a fails.
    later.serve(&["a", "b"]);
    queue.failed("a");
    drop(lost);
    // Its slot held, as a request holds it while it's served.
    let held = older.try_slot();
    assert_eq!(
        held.as_ref().map(Slot::engine),
        Some("b"),
        "the older request goes first, and to the engine that stands"
    );
    let later = later.try_slot().map(|s| s.engine().to_owned());
    assert!(later.is_none(), "the later one waits its turn, not {later:?}");
}
