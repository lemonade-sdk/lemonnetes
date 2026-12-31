use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use bytes::Bytes;
use control::crd::{ModelDeployment, Sampling, Thinking};
use control::{KeyHash, Name};
use http::header::RETRY_AFTER;
use http::{HeaderValue, Request, Response, StatusCode};
use http_body::Frame;
use http_body_util::{BodyExt, StreamBody};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use kube::runtime::watcher;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::budget::{USER_READS, USER_SHARE, WAITING_SHARE};
use crate::fields::{self, Route};
use crate::forward::{NAME_ROOM, THINKING_ROOM};
use crate::harness::*;
use crate::routes::CLASS;
use crate::{Body, BoxError, Config};

use super::*;

const PATH: &str = "/v1/chat/completions";
const STREAMED: &str = r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#;
const ANSWER: &str = r#"{"model": "x", "choices": [{"message": {"content": "42"}}]}"#;
const END: &[u8] = b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n";
const ENGINES: [&str; 2] = ["engine-finance", "engine-finance-1"];

type Call = JoinHandle<Result<Response<Body>, Infallible>>;
type Streaming = JoinHandle<Result<http_body_util::Collected<Bytes>, BoxError>>;

/// Which of two engines takes a chat request under `key`.
async fn taken(gateway: &Arc<Gateway>, engines: &[Engine], key: &str) -> (usize, Call, Sent) {
    let call = tokio::spawn(gateway.clone().handle(post(PATH, key, CHAT)));
    let (on, sent) = tokio::select! {
        sent = engines[0].take() => (0, sent),
        sent = engines[1].take() => (1, sent),
    };
    (on, call, sent)
}

async fn ok(call: Call, sent: Sent) {
    sent.json(ANSWER).await;
    let response = call.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.into_body().collect().await.unwrap();
}

/// A stream under `key` that `engine` has begun, holding its slot until `end`.
async fn stream(gateway: &Arc<Gateway>, engine: &Engine, key: &str) -> (Sent, Streaming) {
    let holder = tokio::spawn(gateway.clone().handle(post(PATH, key, STREAMED)));
    let mut sent = engine.take().await;
    sent.socket
        .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
        .await
        .unwrap();
    let holder = holder.await.unwrap().unwrap();
    (sent, tokio::spawn(holder.into_body().collect()))
}

async fn end(mut first: Sent, streaming: Streaming) {
    first.socket.write_all(END).await.unwrap();
    streaming.await.unwrap().unwrap();
}

/// alice's world, whose one engine's one slot a stream of her other session holds.
async fn held(wait: Duration, hold: Duration) -> (World, Engine, Arc<Gateway>, Sent, Streaming) {
    let (mut world, engine) = World::alice();
    let alice = objects(0).0;
    put(&mut world.sessions, session(&alice, OTHER_KEY, "finance"));
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        slot_wait: wait,
        hold,
        ..config()
    });
    let (first, streaming) = stream(&gateway, &engine, OTHER_KEY).await;
    (world, engine, gateway, first, streaming)
}

fn listed(world: &World, engine: &Engine, names: &[&str]) {
    let names = Some(names.iter().map(|name| (*name).to_owned()).collect());
    world.control.registrations([(engine.address(), names)]);
}

/// An upgrade: engine-finance-2 replaces engine-finance at the same Lemonade.
fn upgrade(world: &mut World, engine: &Engine) {
    let old = watcher::Event::Delete(objects(0).3);
    let new = ModelDeployment {
        metadata: meta("engine-finance-2"),
        ..objects(0).3
    };
    put(&mut world.deployments, new.clone());
    world.deployments.apply_watcher_event(&old);
    listed(world, engine, &["engine-finance-2"]);
    let new = Ok(watcher::Event::Apply(new));
    world.control.observe::<ModelDeployment>(&new);
}

async fn queued_at(gateway: &Gateway, engine: &str) {
    let waiting = || gateway.waits.lock().get(engine).map(|w| w.waiting.len());
    tokio::time::timeout(Duration::from_secs(5), async {
        while waiting().unwrap_or(0) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no request waited for a slot of {engine}"));
}

fn lines_with(log: &str, event: &str) -> usize {
    let event = format!(r#""{event}""#);
    log.lines().filter(|line| line.contains(&event)).count()
}

#[tokio::test]
async fn sessions_on_two_hosts_take_the_idler_engine_then_one_no_session_uses_and_keep_their_own() {
    let (world, engines) = World::hosts(2);
    let opened = world
        .control
        .open_request(&KeyHash::of(KEY), TraceId::random(), None, None, Class::default());
    let candidates = opened.unwrap().candidates;
    let gateway = world.gateway(config());
    let chosen = |session: &str| {
        let chosen = gateway.choose(session, Class::default(), &candidates);
        chosen.unwrap().deployment
    };
    assert_eq!(chosen("uid-new"), ENGINES[0], "both idle: the first");
    let (on, first, first_sent) = taken(&gateway, &engines, KEY).await;
    assert_eq!(on, 0, "with both idle, the first engine by name");
    assert_eq!(chosen("uid-new"), ENGINES[1], "the idler engine");
    let (on, second, second_sent) = taken(&gateway, &engines, OTHER_KEY).await;
    assert_eq!(on, 1, "the other engine, idle while the first works");
    ok(second, second_sent).await;
    ok(first, first_sent).await;
    gateway.remember("uid-stuck".to_owned(), ENGINES[1].to_owned());
    assert_eq!(chosen("uid-stuck"), ENGINES[1], "its own, over the first");
    // A gateway that has seen no session, which then start one at a time.
    let fresh = world.gateway(config());
    for (gateway, key, engine, why) in [
        (&gateway, OTHER_KEY, 1, "its own, though both idle"),
        (&gateway, KEY, 0, "its own"),
        (&fresh, KEY, 0, "both idle: the first by name"),
        (&fresh, OTHER_KEY, 1, "the engine no session uses yet"),
        (&fresh, KEY, 0, "each session keeps its own"),
    ] {
        let (on, call, sent) = taken(gateway, &engines, key).await;
        assert_eq!(on, engine, "{why}");
        ok(call, sent).await;
    }
}

#[tokio::test]
async fn a_session_stays_on_its_engine_while_it_has_room_and_admission_takes_only_places_left() {
    let (world, _engines) = World::hosts(2);
    let opened = world
        .control
        .open_request(&KeyHash::of(KEY), TraceId::random(), None, None, Class::default());
    let candidates = opened.unwrap().candidates;
    let gateway = world.gateway(config());
    // Each engine with that many requests, running or waiting, until they're dropped.
    let load = |requests: [usize; 2]| -> Vec<Ticket> {
        let joined = ENGINES.into_iter().zip(requests).flat_map(|(on, n)| {
            let queue = &gateway.queue;
            (0..n).map(move |_| queue.join(Class::default(), vec![on.to_owned()], None, false, None))
        });
        joined.map(Option::unwrap).collect()
    };
    let choose = |session: &str| gateway.choose(session, Class::default(), &candidates);
    let (stuck, new) = ("uid-session", "uid-new");
    let full = PARALLEL + ENGINE_WAITING;
    gateway.remember(stuck.to_owned(), ENGINES[1].to_owned());
    // Each engine's requests, the engine chosen, and why.
    for (session, requests, chosen, why) in [
        (stuck, [0, PARALLEL - 1], 1, "its cache over free slots"),
        (stuck, [0, PARALLEL], 0, "a free slot over its cache"),
        (stuck, [PARALLEL, PARALLEL], 1, "none free: its cache"),
        (stuck, [PARALLEL, full], 0, "it admits no more"),
        (stuck, [full, full], 0, "all full: one, to refuse"),
        (new, [PARALLEL, 0], 1, "free slots over fewer sessions"),
    ] {
        let _loaded = load(requests);
        assert_eq!(choose(session).unwrap().deployment, ENGINES[chosen], "{why}");
    }

    let _loaded = load([full - 1, full - 1]);
    let admit =
        |session: &str, candidates: &[Candidate]| gateway.admit(session, Class::default(), candidates, None, None);
    let mut tickets = Vec::new();
    let on: Vec<String> = (0..3)
        .map(|i| match admit(&format!("session-{i}"), &candidates) {
            Placed::Admitted(ticket) => {
                tickets.push(ticket);
                tickets[i].home().to_owned()
            }
            Placed::Busy => "busy".to_owned(),
            Placed::Nowhere => panic!("the request has candidates"),
        })
        .collect();
    assert_eq!(on, [ENGINES[0], ENGINES[1], "busy"], "one on each, no more");
    assert!(matches!(admit(new, &[]), Placed::Nowhere));
}

#[tokio::test]
async fn people_take_the_kept_slot_and_the_next_ones_before_agents_that_came_first() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(Config {
        engine_parallel: 2,
        ..config()
    });
    let send = |class: &'static str| {
        let mut request = post(PATH, KEY, CHAT);
        let asked = HeaderValue::from_static(class);
        request.headers_mut().insert(CLASS, asked);
        tokio::spawn(gateway.clone().handle(request))
    };
    let queued = async |requests| {
        tokio::time::timeout(Duration::from_secs(5), async {
            while waiting(&gateway, "engine-finance") < requests {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("fewer than {requests} waited: the kept slot was given away"));
    };
    let served_as = async |call: Call, sent: Sent| {
        sent.json(ANSWER).await;
        let answer = tokio::time::timeout(Duration::from_secs(5), call).await;
        let answer = answer.expect("the engine answered this one").unwrap();
        answer.unwrap().headers()[CLASS].to_str().unwrap().to_owned()
    };

    let agent = send("agent");
    let on_agent = engine.take().await;
    let second_agent = send("agent");
    queued(1).await;
    let person = send("interactive");
    let on_person = engine.take().await;
    let second_person = send("interactive");
    queued(2).await;
    // Both slots are taken, and an agent came before the second person.
    assert_eq!(served_as(person, on_person).await, "interactive");
    let on_person = engine.take().await;
    assert_eq!(served_as(second_person, on_person).await, "interactive");
    // The free slot left is the one kept for people, so the agent waits for the other.
    assert_eq!(waiting(&gateway, "engine-finance"), 1);
    assert_eq!(served_as(agent, on_agent).await, "agent");
    let on_agent = engine.take().await;
    assert_eq!(served_as(second_agent, on_agent).await, "agent");
}

#[tokio::test]
async fn a_request_under_an_agents_key_waits_behind_a_persons_that_came_later() {
    const AGENT_KEY: &str = "l8s-agent";
    let (mut world, engine) = World::alice();
    let mut agents = session(&objects(0).0, AGENT_KEY, "finance");
    agents.spec.class = Class::Agent;
    put(&mut world.sessions, agents);
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        ..config()
    });
    let ask = |key| tokio::spawn(gateway.clone().handle(post(PATH, key, CHAT)));
    let running = ask(KEY);
    let on_running = engine.take().await;
    let agent = ask(AGENT_KEY);
    waits_at(&gateway, "engine-finance").await;
    let person = ask(KEY);
    tokio::time::timeout(Duration::from_secs(5), async {
        while waiting(&gateway, "engine-finance") < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("both wait for the one slot");
    ok(running, on_running).await;
    for (call, class) in [(person, "interactive"), (agent, "agent")] {
        let sent = engine.take().await;
        sent.json(ANSWER).await;
        let answer = tokio::time::timeout(Duration::from_secs(5), call).await;
        let answer = answer.unwrap_or_else(|_| panic!("the slot wasn't the {class} request's"));
        assert_eq!(answer.unwrap().unwrap().headers()[CLASS], class);
    }
}

#[tokio::test]
async fn a_waiting_request_goes_to_whichever_of_its_engines_frees_a_slot_first() {
    for frees in [0, 1] {
        let (world, engines) = World::hosts(2);
        let gateway = world.gateway(Config {
            engine_parallel: 1,
            ..config()
        });
        let mut busy = [None, None];
        for _ in 0..2 {
            let (on, call, sent) = taken(&gateway, &engines, OTHER_KEY).await;
            busy[on] = Some((call, sent));
        }
        let waits = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
        while ENGINES.map(|e| waiting(&gateway, e)).iter().sum::<usize>() < 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (call, sent) = busy[frees].take().unwrap();
        ok(call, sent).await;
        ok(waits, engines[frees].take().await).await;
    }
}

#[tokio::test]
async fn a_waiting_session_keeps_its_cache_engine() {
    let (world, engines) = World::hosts(2);
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        ..config()
    });
    let (home, call, sent) = taken(&gateway, &engines, KEY).await;
    ok(call, sent).await;
    let mut busy = [None, None];
    for _ in 0..2 {
        let (on, call, sent) = taken(&gateway, &engines, OTHER_KEY).await;
        busy[on] = Some((call, sent));
    }
    let waits = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    waits_at(&gateway, ENGINES[home]).await;
    let (call, sent) = busy[1 - home].take().unwrap();
    ok(call, sent).await;
    let moved = tokio::time::timeout(Duration::from_secs(2), engines[1 - home].take()).await;
    if let Ok(sent) = moved {
        ok(waits, sent).await;
        panic!(
            "the waiting session left its cache engine {} for {}, which freed first",
            ENGINES[home],
            ENGINES[1 - home]
        );
    }
    let (call, sent) = busy[home].take().unwrap();
    ok(call, sent).await;
    ok(waits, engines[home].take().await).await;
}

#[test]
fn the_sticky_map_forgets_the_least_recently_used_session_and_keeps_its_queue_bounded() {
    let mut sticky = Sticky::default();
    for session in ["a", "b", "c"] {
        sticky.remember(session.to_owned(), format!("engine-{session}"), 3);
    }
    sticky.remember("a".to_owned(), "engine-a2".to_owned(), 3);
    sticky.remember("d".to_owned(), "engine-d".to_owned(), 3);
    assert_eq!(sticky.engine("b"), None, "b was the least recently used");
    assert_eq!(sticky.engine("a").map(String::as_str), Some("engine-a2"));
    assert_eq!(sticky.engine("c").map(String::as_str), Some("engine-c"));
    for _ in 0..100 {
        sticky.remember("a".to_owned(), "engine-a".to_owned(), 3);
    }
    assert_eq!(sticky.engines.len(), 3);
    assert!(sticky.uses.len() <= 6, "{}", sticky.uses.len());
    assert_eq!(
        sticky.sessions,
        HashMap::from(["engine-a", "engine-c", "engine-d"].map(|e| (e.to_owned(), 1))),
        "each engine counts the sessions it's still the last engine of"
    );
}

#[test]
fn an_engines_longest_wait_is_its_oldest_waiting_requests() {
    let start = Instant::now();
    let at = |seconds: u64| start + Duration::from_secs(seconds);
    let mut waits = Waits::default();
    assert_eq!(waits.longest(at(0)), Duration::ZERO);
    for began in [at(0), at(0), at(10)] {
        *waits.waiting.entry(began).or_default() += 1;
    }
    assert_eq!(waits.longest(at(20)), Duration::from_secs(20));
    waits.end(at(0));
    assert_eq!(waits.longest(at(40)), Duration::from_secs(40), "one waits");
    waits.end(at(0));
    assert_eq!(waits.longest(at(300)), Duration::from_secs(290));
    waits.end(at(10));
    assert_eq!(waits.longest(at(320)), Duration::ZERO, "none waits");
    assert!(waits.waiting.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_request_waits_for_a_slot_as_long_as_the_slot_wait_and_no_longer_and_is_timed_so() {
    let (world, engine) = World::alice();
    let wait = Duration::from_millis(1500);
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        slot_wait: wait,
        ..config()
    });
    // The slot's holder streams for half the wait, then past it.
    for held_past_the_wait in [false, true] {
        let (first, streaming) = stream(&gateway, &engine, KEY).await;
        let started = Instant::now();
        let second = tokio::spawn(gateway.clone().handle(post(PATH, KEY, STREAMED)));
        if held_past_the_wait {
            let refused = second.await.unwrap().unwrap();
            assert_eq!(started.elapsed(), wait);
            assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(refused.headers()[RETRY_AFTER], "1");
            end(first, streaming).await;
            let body = refused.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap()["error"]["message"],
                "the engine serving Qwen3-0.6B at this key's label stayed full: this request waited 1 s for a slot"
            );
        } else {
            tokio::time::sleep(wait / 2).await;
            end(first, streaming).await;
            let sent = engine.take().await;
            sent.answer(200, "text/event-stream", "data: [DONE]\n\n").await;
            let answered = second.await.unwrap().unwrap();
            assert_eq!(answered.status(), StatusCode::OK);
            answered.into_body().collect().await.unwrap();
        }
    }
    let request = Request::get("/metrics").body(()).unwrap();
    let body = gateway.metrics(&request, None).await.into_body();
    let text = String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec()).unwrap();
    // Four waits: each holder's, at once, the second's, half the wait, and the refused one's;
    // and the answered second's duration counts its wait.
    for sample in [
        r#"l8s_gateway_engine_wait_seconds_bucket{le="0.5",engine="engine-finance"} 2"#,
        r#"l8s_gateway_engine_wait_seconds_bucket{le="1.0",engine="engine-finance"} 3"#,
        r#"l8s_gateway_engine_wait_seconds_bucket{le="2.0",engine="engine-finance"} 4"#,
        r#"l8s_gateway_engine_wait_seconds_count{engine="engine-finance"} 4"#,
        r#"l8s_gateway_engine_longest_wait_seconds{engine="engine-finance"} 0.0"#,
        r#"l8s_gateway_request_duration_seconds_bucket{le="0.5",route="chat_completions"} 0"#,
        r#"l8s_gateway_request_duration_seconds_bucket{le="1.0",route="chat_completions"} 2"#,
    ] {
        // A bucket's exemplar follows its count.
        let found = text.lines().any(|line| line.split(" # ").next() == Some(sample));
        assert!(found, "{sample}\n{text}");
    }
}

#[tokio::test]
async fn a_request_whose_engine_isnt_ready_waits_for_it_through_the_hold_and_no_longer() {
    let (mut world, engine, ready) = World::unready();
    let hold = Duration::from_secs(1);
    let gateway = world.gateway(Config { hold, ..config() });
    let started = Instant::now();
    let (status, body) = called(&gateway, post(PATH, KEY, CHAT)).await;
    assert!(started.elapsed() >= hold);
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let refusal: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(refusal["error"]["code"], "not_ready");

    let call = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!call.is_finished(), "held while the engine isn't ready");
    put(&mut world.slices, ready);
    let change = Ok(watcher::Event::Apply(EndpointSlice::default()));
    world.control.observe::<EndpointSlice>(&change);
    ok(call, engine.take().await).await;
}

#[test]
fn a_padded_request_waiting_for_a_slot_goes_to_its_engines_replacement_charged_once_opened_once_and_named() {
    for (label, replacement_full, old_ends_first) in [
        ("the replacement full at first", true, false),
        ("the old engine still answering", false, false),
        ("the old engine's answer ended", false, true),
    ] {
        let log = logged(|_| async move {
            let (mut world, engine, gateway, mut first, streaming) = held(SLOT_WAIT, HOLD).await;
            let mut padded =
                br#"{"model":"Qwen3-0.6B","max_tokens":1,"reasoning_effort":"high","messages":[{"role":"user","content":"hi"}]}"#
                    .to_vec();
            padded.resize(1 << 20, b' ');
            let padded = Bytes::from(padded);
            let compact = fields::check(Route::ChatCompletions, &padded).unwrap();
            let charge = compact.body_for("").capacity() + NAME_ROOM + THINKING_ROOM;
            let queued = tokio::spawn(gateway.clone().handle(post(PATH, KEY, padded)));
            queued_at(&gateway, "engine-finance").await;
            let held = || ROOMY as usize - gateway.body_budget.available_permits();
            let share = (ROOMY / WAITING_SHARE) as usize;
            let room = || {
                let shares = gateway.waiting_shares.lock();
                shares.values().map(|s| s.available_permits()).sum::<usize>()
            };
            assert_eq!(held(), charge, "{label}: its compact body's allocation");
            assert_eq!(room(), share - charge, "{label}: room in its label's share");
            let replacement = replacement_full.then(|| {
                let engines = vec!["engine-finance-2".to_owned()];
                let ticket = gateway.queue.join(Class::default(), engines, None, false, None);
                ticket.unwrap().try_slot().unwrap()
            });
            // Meanwhile the model's thinking turns optional, with sampling for each mode.
            let mut model = objects(0).2;
            model.spec.thinking = Some(Thinking::Optional);
            model.spec.thinking_sampling = Some(Sampling {
                temperature: Some(0.6),
                top_p: None,
                top_k: Some(20),
                min_p: None,
                presence_penalty: None,
            });
            put(&mut world.models, model);
            upgrade(&mut world, &engine);
            if replacement_full {
                queued_at(&gateway, "engine-finance-2").await;
                assert_eq!(held(), charge, "charged once, at the replacement too");
                assert_eq!(room(), share - charge, "the same room, not taken again");
                drop(replacement);
            }
            if old_ends_first {
                first.socket.write_all(END).await.unwrap();
            }
            let sent = engine.take().await;
            assert!(held() <= charge, "{label}: charged once: {}", held());
            for part in [
                r#""model":"user.engine-finance-2""#,
                r#""chat_template_kwargs":{"enable_thinking":true}"#,
                r#""temperature":0.6"#,
                r#""top_k":20"#,
            ] {
                assert!(sent.text.contains(part), "{label}: {part} in {}", sent.text);
            }
            ok(queued, sent).await;
            if !old_ends_first {
                first.socket.write_all(END).await.unwrap();
            }
            streaming.await.unwrap().unwrap();
        });
        assert_eq!(lines_with(&log, "request_opened"), 2, "{label}: once each");
        assert_eq!(lines_with(&log, "request_failed"), 0, "{label}");
    }
}

#[tokio::test]
async fn a_request_whose_engine_is_replaced_after_it_opens_and_before_it_waits_goes_to_the_replacement() {
    let (mut world, engine, gateway, first, streaming) = held(SLOT_WAIT, HOLD).await;
    let key = KeyHash::of(KEY);
    let model = Name::new("Qwen3-0.6B").unwrap();
    let caller = Caller {
        user: "",
        tags: "finance",
        class: Class::default(),
        route: PATH,
    };
    let mut opened = gateway
        .open_held(&key, TraceId::random(), &model, &caller)
        .await
        .unwrap();
    let guard = Opened {
        control: world.control.clone(),
        key,
        request: opened.request,
        open: true,
    };
    upgrade(&mut world, &engine);
    let dispatched = gateway.dispatched(&model, &caller, 1, &mut opened, guard, None);
    let dispatched = tokio::time::timeout(Duration::from_secs(5), dispatched)
        .await
        .expect("the request waited on the replaced engine's slot")
        .unwrap();
    assert_eq!(dispatched.engine.deployment, "engine-finance-2");
    drop(dispatched);
    end(first, streaming).await;
}

#[tokio::test]
async fn a_request_given_another_engines_slot_as_its_own_goes_keeps_it() {
    let (mut world, _engines) = World::hosts(2);
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        ..config()
    });
    let join = |on: &[&str]| {
        let engines = on.iter().map(|e| (*e).to_owned()).collect();
        let queue = &gateway.queue;
        queue.join(Class::default(), engines, None, false, None).unwrap()
    };
    let _first = join(&ENGINES[..1]).try_slot().unwrap();
    let second = join(&ENGINES[1..]).try_slot().unwrap();
    let mut ticket = join(&ENGINES);
    assert_eq!(ticket.home(), ENGINES[0]);
    drop(second);
    let gone = watcher::Event::Delete(objects(0).3);
    world.deployments.apply_watcher_event(&gone);
    let model = Name::new("Qwen3-0.6B").unwrap();
    let until = Instant::now() + SLOT_WAIT;
    let changes = gateway.control.updates();
    let waited = gateway
        .slot(&KeyHash::of(KEY), &model, PATH, &mut ticket, until, changes, None)
        .await;
    let Waited::Slot(slot) = waited else {
        panic!("it lost its slot");
    };
    assert_eq!(slot.engine(), ENGINES[1]);
}

#[test]
fn a_request_whose_engine_or_session_goes_while_it_waits_is_refused_once_and_never_sent() {
    // Lemonade unlists the engine, as when it restarts, past the hold or the slot wait, or the
    // waiting request's session closes; then the stream ends and the engine is back.
    let ms = Duration::from_millis;
    for (label, wait, hold, reason) in [
        ("through the hold", SLOT_WAIT, ms(200), "not_ready"),
        ("past the slot wait", ms(1000), ms(10_000), "engine_busy"),
        ("session closed", SLOT_WAIT, ms(200), "session_closed"),
        ("clearance lowered", SLOT_WAIT, ms(200), "label_exceeds_clearance"),
    ] {
        let closed = reason == "session_closed";
        let lowered = reason == "label_exceeds_clearance";
        let log = logged(|_| async move {
            let (mut world, engine, gateway, first, streaming) = held(wait, hold).await;
            let queued = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
            queued_at(&gateway, "engine-finance").await;
            if closed {
                let gone = watcher::Event::Delete(objects(0).1);
                world.sessions.apply_watcher_event(&gone);
            } else if lowered {
                let mut alice = objects(0).0;
                alice.spec.clearance.clear();
                put(&mut world.users, alice);
            } else {
                listed(&world, &engine, &[]);
            }
            tokio::time::sleep(wait.min(hold) + ms(200)).await;
            end(first, streaming).await;
            if !closed && !lowered {
                listed(&world, &engine, &["engine-finance"]);
            }
            let refused = tokio::select! {
                answer = queued => answer.unwrap().unwrap(),
                _ = engine.take() => panic!("{label}: the request went to its engine"),
            };
            let code = if closed { "invalid_api_key" } else { reason };
            assert_eq!(refusal_code(refused).await, code, "{label}");
        });
        // A lowered clearance forbids the held stream's end too, as request 0.
        let refused: Vec<Value> = log
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["fields"]["l8s.decision"] == "forbid")
            .filter(|line| line["fields"]["l8s.request"] == 1)
            .collect();
        assert_eq!(refused.len(), 1, "{label}: {log}");
        assert_eq!(refused[0]["fields"]["l8s.reason"], reason, "{label}: {log}");
        assert_eq!(lines_with(&log, "request_failed"), 0, "{label}: {log}");
        if closed || lowered {
            let named = &refused[0]["fields"]["l8s.deployment"];
            assert_eq!(named, "engine-finance", "the engine it waited for: {log}");
        }
    }
}

#[test]
fn a_request_dropped_at_any_await_ends_once_and_gives_back_all_it_held() {
    let ms = Duration::from_millis;
    for polls in 1.. {
        let mut answered = false;
        let log = logged(|_| async {
            tokio::time::pause();
            let (_world, engine, gateway, first, streaming) = held(SLOT_WAIT, HOLD).await;
            let freed = tokio::spawn(async move {
                tokio::time::sleep(ms(100)).await;
                end(first, streaming).await;
            });
            let answering = tokio::spawn(async move {
                let sent = engine.take().await;
                tokio::time::sleep(ms(100)).await;
                sent.json(ANSWER).await;
            });
            // Arriving after the first poll, so the body read is a drop point too.
            let body = StreamBody::new(futures::stream::once(async move {
                tokio::time::sleep(ms(5)).await;
                Ok::<_, Infallible>(Frame::data(Bytes::from_static(CHAT.as_bytes())))
            }));
            let mut call = Box::pin(gateway.clone().handle(post(PATH, KEY, "").map(|_| body)));
            for _ in 0..polls {
                let mut context = Context::from_waker(Waker::noop());
                if let Poll::Ready(response) = call.as_mut().poll(&mut context) {
                    assert_eq!(response.unwrap().status(), StatusCode::OK);
                    answered = true;
                    break;
                }
                tokio::time::sleep(ms(10)).await;
            }
            drop(call);
            answering.abort();
            freed.await.unwrap();
            tokio::time::sleep(ms(10)).await;
            let roomy = ROOMY as usize;
            assert_eq!(gateway.body_budget.available_permits(), roomy, "{polls}");
            for (share, reads) in gateway.user_shares.lock().values() {
                let full = (roomy / USER_SHARE as usize, USER_READS);
                let left = (share.available_permits(), reads.available_permits());
                assert_eq!(left, full, "{polls}");
            }
            for share in gateway.waiting_shares.lock().values() {
                let full = roomy / WAITING_SHARE as usize;
                assert_eq!(share.available_permits(), full, "{polls}");
            }
            assert!(gateway.queue.loads().is_empty(), "{polls}");
            assert!(gateway.waits.lock()["engine-finance"].waiting.is_empty());
        });
        let lines: Vec<Value> = (log.lines())
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["fields"]["l8s.request"] == 1)
            .collect();
        let ends = |action: &str| {
            let actions = lines.iter().map(|line| &line["fields"]["l8s.action"]);
            actions.filter(|named| *named == action).count()
        };
        let ended = ["request_completed", "request_failed", "request_refused"].map(ends);
        assert_eq!(ended.iter().sum::<usize>(), ends("request_opened"), "{polls}: {log}");
        if answered {
            assert_eq!(ended, [1, 0, 0], "{log}");
            break;
        }
    }
}

/// On real threads: sessions cached on an engine with one place left all choose it, and those that
/// come to it after it's taken take the other engine's room rather than none.
#[tokio::test]
async fn sessions_racing_for_their_cache_engines_last_place_both_get_one() {
    let (world, _engines) = World::hosts(2);
    let opened = world
        .control
        .open_request(&KeyHash::of(KEY), TraceId::random(), None, None, Class::default());
    let candidates = opened.unwrap().candidates;
    let gateway = world.gateway(config());
    let sessions = ["uid-1", "uid-2", "uid-3", "uid-4", "uid-5", "uid-6", "uid-7", "uid-8"];
    for session in sessions {
        gateway.remember(session.to_owned(), ENGINES[0].to_owned());
    }
    for round in 0..2000 {
        // Every slot taken, and all but one of the cached engine's places, so it's chosen first.
        let join = |engine: &str| {
            let engines = vec![engine.to_owned()];
            gateway
                .queue
                .join(Class::default(), engines, None, false, None)
                .unwrap()
        };
        let _loaded: Vec<Ticket> = (0..PARALLEL + ENGINE_WAITING - 1)
            .map(|_| join(ENGINES[0]))
            .chain((0..PARALLEL).map(|_| join(ENGINES[1])))
            .collect();
        let start = std::sync::Barrier::new(sessions.len());
        let placed: Vec<bool> = std::thread::scope(|scope| {
            let admits: Vec<_> = sessions
                .map(|session| {
                    let (gateway, candidates, start) = (&gateway, &candidates, &start);
                    scope.spawn(move || {
                        start.wait();
                        let placed = gateway.admit(session, Class::default(), candidates, None, None);
                        matches!(placed, Placed::Admitted(_))
                    })
                })
                .into_iter()
                .collect();
            admits.into_iter().map(|admit| admit.join().unwrap()).collect()
        });
        let turned_away = placed.iter().filter(|placed| !**placed).count();
        assert_eq!(
            turned_away, 0,
            "round {round}: turned away though the other engine had room"
        );
    }
}

#[tokio::test]
async fn an_engines_replacement_goes_to_the_first_served_though_a_later_one_hears_its_old_one_went() {
    let (mut world, engine) = World::alice();
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        ..config()
    });
    let on_old = || vec![ENGINES[0].to_owned()];
    let _running = gateway
        .queue
        .join(Class::Interactive, on_old(), None, false, None)
        .unwrap()
        .try_slot()
        .unwrap();
    // A person's request, and an agent's that came after.
    let mut person = gateway
        .queue
        .join(Class::Interactive, on_old(), None, false, None)
        .unwrap();
    let mut agent = gateway.queue.join(Class::Agent, on_old(), None, false, None).unwrap();
    upgrade(&mut world, &engine);
    let model = Name::new("Qwen3-0.6B").unwrap();
    let until = Instant::now() + SLOT_WAIT;
    let heard = gateway
        .slot(
            &KeyHash::of(KEY),
            &model,
            PATH,
            &mut agent,
            until,
            world.control.updates(),
            None,
        )
        .await;
    assert!(
        matches!(heard, Waited::Gone),
        "the agent waited on the engine that went"
    );
    let slot = person
        .try_slot()
        .expect("the person's request, served first, gets the replacement");
    assert_eq!(slot.engine(), "engine-finance-2");
}

#[tokio::test]
async fn a_key_that_no_longer_holds_takes_its_engine_from_no_one_else_waiting() {
    let (mut world, _engine) = World::alice();
    put(&mut world.sessions, session(&objects(0).0, OTHER_KEY, "finance"));
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        ..config()
    });
    let on = || vec![ENGINES[0].to_owned()];
    let running = gateway
        .queue
        .join(Class::Interactive, on(), None, false, None)
        .unwrap()
        .try_slot()
        .unwrap();
    let mut closed = gateway.queue.join(Class::Interactive, on(), None, false, None).unwrap();
    let mut other = gateway.queue.join(Class::Interactive, on(), None, false, None).unwrap();
    world
        .sessions
        .apply_watcher_event(&watcher::Event::Delete(objects(0).1));
    let model = Name::new("Qwen3-0.6B").unwrap();
    let until = Instant::now() + SLOT_WAIT;
    let heard = gateway
        .slot(
            &KeyHash::of(KEY),
            &model,
            PATH,
            &mut closed,
            until,
            world.control.updates(),
            None,
        )
        .await;
    assert!(matches!(heard, Waited::Gone), "its key no longer holds");
    // Refused as it reads its engines again, it leaves the queue.
    drop(closed);
    drop(running);
    let slot = other.try_slot().expect("the engine is still ready for the other key");
    assert_eq!(slot.engine(), ENGINES[0]);
}

/// alice's model as a replica's: its engine a server of its own, with `slots` and serving `routes`.
fn as_replica(world: &mut World, engine: &Engine, slots: i32, routes: &[&str]) {
    let (_, _, mut model, mut deployment, _, _) = objects(engine.port());
    model.spec.engine = control::crd::EngineKind::Replica;
    model.spec.routes = Some(routes.iter().map(|r| (*r).to_owned()).collect());
    deployment.spec.slots = Some(slots);
    put(&mut world.models, model);
    put(&mut world.deployments, deployment);
}

#[tokio::test]
async fn a_replica_takes_as_many_requests_at_once_as_its_slots() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(config());
    let first = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    let sent = engine.take().await;
    let second = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    // Its one slot is taken, though the gateway's own count is more.
    waits_at(&gateway, "engine-finance").await;
    ok(first, sent).await;
    ok(second, engine.take().await).await;
}

#[tokio::test]
async fn a_replica_gets_its_model_s_own_name_and_no_lemonade_key() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(config());
    let call = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    let sent = engine.take().await;
    let text = sent.text.to_ascii_lowercase();
    assert!(!text.contains("lemonade-key"), "{}", sent.text);
    assert!(sent.text.contains(r#""model":"Qwen3-0.6B""#), "{}", sent.text);
    ok(call, sent).await;
}

#[tokio::test]
async fn a_replica_gets_its_body_with_its_length_not_in_chunks() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(config());
    let call = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    let sent = engine.take().await;
    // Plasm's front, on Python's standard library, reads a body by its length alone.
    let text = sent.text.to_ascii_lowercase();
    assert!(text.contains("content-length: "), "{}", sent.text);
    assert!(!text.contains("transfer-encoding"), "{}", sent.text);
    ok(call, sent).await;
}

#[tokio::test]
async fn a_route_a_replica_doesn_t_serve_is_refused_before_any_engine_sees_it() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(config());
    let call = tokio::spawn(gateway.clone().handle(post(
        "/v1/messages",
        KEY,
        r#"{"model": "Qwen3-0.6B", "max_tokens": 8, "messages": []}"#,
    )));
    let response = tokio::select! {
        response = call => response.unwrap().unwrap(),
        sent = engine.take() => panic!("the engine got {}", sent.text),
    };
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(refusal_code(response).await, "route_not_served");
}

#[tokio::test]
async fn a_replica_s_stream_frees_its_slot_when_its_client_leaves() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(config());
    let (mut sent, streaming) = stream(&gateway, &engine, KEY).await;
    streaming.abort();
    _ = streaming.await;
    // The replica reads its connection's end, which cancels a stream, and the next request takes the slot.
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), sent.socket.read_to_end(&mut rest))
        .await
        .expect("the gateway closes the replica's connection")
        .unwrap();
    let second = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    ok(second, engine.take().await).await;
}

#[tokio::test]
async fn a_replica_s_stream_whose_client_left_before_its_headers_still_ends() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(config());
    let holder = tokio::spawn(gateway.clone().handle(post(PATH, KEY, STREAMED)));
    let mut sent = engine.take().await;
    // Its client leaves during the prefill, before the replica's headers.
    holder.abort();
    _ = holder.await;
    sent.socket
        .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
        .await
        .unwrap();
    // The replica goes on generating; the gateway closes its connection, which cancels it.
    let event = b"a\r\ndata: {}\n\n\r\n";
    let cut = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if sent.socket.write_all(event).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(cut.is_ok(), "the gateway kept the replica's connection open");
}

#[tokio::test]
async fn a_replica_s_stream_whose_client_leaves_during_its_prefill_is_cancelled_at_once() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(config());
    let holder = tokio::spawn(gateway.clone().handle(post(PATH, KEY, STREAMED)));
    let mut sent = engine.take().await;
    // Its client leaves while the replica reads its prompt, before any header.
    holder.abort();
    _ = holder.await;
    // The gateway closes the replica's connection, which cancels the stream, well before the headers timeout.
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), sent.socket.read_to_end(&mut rest))
        .await
        .expect("the gateway closes the replica's connection")
        .unwrap();
}

#[tokio::test]
async fn a_replica_s_stream_in_any_media_type_case_frees_its_slot_when_its_client_leaves() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(config());
    let holder = tokio::spawn(gateway.clone().handle(post(PATH, KEY, STREAMED)));
    let mut sent = engine.take().await;
    sent.socket
        .write_all(
            b"HTTP/1.1 200 OK\r\ncontent-type: Text/Event-Stream; charset=utf-8\r\ntransfer-encoding: chunked\r\n\r\n",
        )
        .await
        .unwrap();
    let streaming = tokio::spawn(holder.await.unwrap().unwrap().into_body().collect());
    streaming.abort();
    _ = streaming.await;
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), sent.socket.read_to_end(&mut rest))
        .await
        .expect("the gateway closes the replica's connection")
        .unwrap();
}

#[tokio::test]
async fn a_replica_s_replacement_takes_no_more_requests_at_once_than_its_own_slots() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    // Waiters of another session, which no engine holds, so they're served by whichever engine is ready.
    let alice = objects(0).0;
    put(&mut world.sessions, session(&alice, OTHER_KEY, "finance"));
    let gateway = world.gateway(config());
    let (first, streaming) = stream(&gateway, &engine, KEY).await;
    let second = tokio::spawn(gateway.clone().handle(post(PATH, OTHER_KEY, CHAT)));
    let third = tokio::spawn(gateway.clone().handle(post(PATH, OTHER_KEY, CHAT)));
    tokio::time::timeout(Duration::from_secs(5), async {
        while waiting(&gateway, "engine-finance") < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both requests waited for the replica's one slot");
    // Its replacement, of one slot too, which no request has read yet.
    let old = objects(0).3;
    let new = ModelDeployment {
        metadata: meta("engine-finance-2"),
        spec: control::crd::ModelDeploymentSpec {
            slots: Some(1),
            ..old.spec.clone()
        },
        ..old.clone()
    };
    put(&mut world.deployments, new.clone());
    world.deployments.apply_watcher_event(&watcher::Event::Delete(old));
    world
        .control
        .observe::<ModelDeployment>(&Ok(watcher::Event::Apply(new)));
    let sent = engine.take().await;
    waits_at(&gateway, "engine-finance-2").await;
    // Whichever of the two came first, the other goes to the replacement once the first's answer ends.
    sent.json(ANSWER).await;
    engine.take().await.json(ANSWER).await;
    for call in [second, third] {
        assert_eq!(call.await.unwrap().unwrap().status(), StatusCode::OK);
    }
    end(first, streaming).await;
}

#[tokio::test]
async fn a_replica_past_the_headers_timeout_keeps_its_slot_until_it_answers() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(Config {
        headers_timeout: Duration::from_millis(200),
        ..config()
    });
    let first = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    let late = engine.take().await;
    assert_eq!(first.await.unwrap().unwrap().status(), StatusCode::GATEWAY_TIMEOUT);
    // A replica can't cancel an answer it isn't streaming, so it goes on, and the next request waits.
    let second = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    waits_at(&gateway, "engine-finance").await;
    // Its answer comes in more than one piece, read to its end with no one to take it.
    let mut late = late;
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
        ANSWER.len()
    );
    late.socket.write_all(head.as_bytes()).await.unwrap();
    for piece in ANSWER.as_bytes().chunks(8) {
        late.socket.write_all(piece).await.unwrap();
        late.socket.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    ok(second, engine.take().await).await;
}

#[tokio::test]
async fn a_replica_s_stream_past_the_headers_timeout_is_cancelled_and_its_slot_given_back() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(Config {
        headers_timeout: Duration::from_millis(200),
        ..config()
    });
    let first = tokio::spawn(gateway.clone().handle(post(PATH, KEY, STREAMED)));
    let mut late = engine.take().await;
    assert_eq!(first.await.unwrap().unwrap().status(), StatusCode::GATEWAY_TIMEOUT);
    // A replica cancels a stream whose connection closes, so the gateway closes it and the next request runs.
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), late.socket.read_to_end(&mut rest))
        .await
        .expect("the gateway closes the replica's connection")
        .unwrap();
    let second = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    ok(second, engine.take().await).await;
}

#[tokio::test]
async fn a_replica_that_goes_before_answering_gives_its_slot_back() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(Config {
        headers_timeout: Duration::from_millis(200),
        ..config()
    });
    let first = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    let gone = engine.take().await;
    assert_eq!(first.await.unwrap().unwrap().status(), StatusCode::GATEWAY_TIMEOUT);
    // As when its pod restarts: the connection closes, and the slot goes back.
    drop(gone);
    let second = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    let sent = tokio::time::timeout(Duration::from_secs(5), engine.take())
        .await
        .expect("the gone replica's slot went back");
    ok(second, sent).await;
}

#[tokio::test]
async fn a_replica_silent_mid_answer_not_streamed_gives_its_slot_back_at_the_idle_timeout() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(Config {
        idle_timeout: Duration::from_millis(200),
        ..config()
    });
    let first = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    let mut stalled = engine.take().await;
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
        ANSWER.len()
    );
    stalled.socket.write_all(head.as_bytes()).await.unwrap();
    _ = first.await;
    let second = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    let sent = tokio::time::timeout(Duration::from_secs(5), engine.take())
        .await
        .expect("the silent answer's slot went back");
    ok(second, sent).await;
    drop(stalled);
}

#[tokio::test]
async fn a_replica_answer_cut_by_the_idle_timeout_is_refused_as_cut_not_passed_on_as_whole() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(Config {
        idle_timeout: Duration::from_millis(200),
        ..config()
    });
    let call = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    let mut stalled = engine.take().await;
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
        ANSWER.len()
    );
    stalled.socket.write_all(head.as_bytes()).await.unwrap();
    stalled.socket.write_all(&ANSWER.as_bytes()[..10]).await.unwrap();
    let response = call.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(refusal_code(response).await, "engine_answer_truncated");
    drop(stalled);
}

#[tokio::test]
async fn a_replica_silent_mid_answer_gives_its_slot_back_at_the_idle_timeout() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(Config {
        idle_timeout: Duration::from_millis(200),
        ..config()
    });
    let (stalled, streaming) = stream(&gateway, &engine, KEY).await;
    // Its client stays, and its engine sends nothing more.
    let second = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    let sent = tokio::time::timeout(Duration::from_secs(5), engine.take())
        .await
        .expect("the silent answer's slot went back");
    ok(second, sent).await;
    drop(stalled);
    _ = streaming.await;
}

#[tokio::test]
async fn a_replica_s_slot_stays_taken_until_an_answer_not_streamed_ends_though_its_client_left() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(config());
    let first = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    let mut sent = engine.take().await;
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
        ANSWER.len()
    );
    sent.socket.write_all(head.as_bytes()).await.unwrap();
    // Its client leaves; a replica can't cancel an answer it isn't streaming, and goes on.
    first.abort();
    _ = first.await;
    let second = tokio::spawn(gateway.clone().handle(post(PATH, KEY, CHAT)));
    waits_at(&gateway, "engine-finance").await;
    sent.socket.write_all(ANSWER.as_bytes()).await.unwrap();
    drop(sent);
    ok(second, engine.take().await).await;
}

#[tokio::test]
async fn a_request_reading_its_engines_again_reads_only_those_that_serve_its_route() {
    let (mut world, engine) = World::alice();
    as_replica(&mut world, &engine, 1, &[PATH]);
    let gateway = world.gateway(config());
    let model = Name::new("Qwen3-0.6B").unwrap();
    let key = KeyHash::of(KEY);
    assert_eq!(gateway.ready_held(&key, &model, Some(PATH)).await.unwrap().len(), 1);
    let refused = gateway
        .ready_held(&key, &model, Some("/v1/messages"))
        .await
        .unwrap_err();
    assert_eq!(refused.denial.unwrap().reason(), "route_not_served");
}
