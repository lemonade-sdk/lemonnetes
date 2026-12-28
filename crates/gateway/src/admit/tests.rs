use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use bytes::Bytes;
use control::crd::{ModelDeployment, Sampling, Thinking};
use control::{KeyHash, Name};
use http::header::RETRY_AFTER;
use http::{Request, Response, StatusCode};
use http_body::Frame;
use http_body_util::{BodyExt, StreamBody};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use kube::runtime::watcher;
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::budget::{USER_READS, USER_SHARE, WAITING_SHARE};
use crate::fields::{self, Route};
use crate::forward::{NAME_ROOM, THINKING_ROOM};
use crate::harness::*;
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
        .open_request(&KeyHash::of(KEY), TraceId::random(), None);
    let candidates = opened.unwrap().candidates;
    let gateway = world.gateway(config());
    let chosen = |session: &str| gateway.choose(session, &candidates).unwrap().deployment;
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
        .open_request(&KeyHash::of(KEY), TraceId::random(), None);
    let candidates = opened.unwrap().candidates;
    let gateway = world.gateway(config());
    let rooms = |rooms: [(usize, usize); 2]| {
        for (engine, (places, slots)) in ENGINES.into_iter().zip(rooms) {
            let room = (
                Arc::new(Semaphore::new(places)),
                Arc::new(Semaphore::new(slots)),
            );
            gateway.engines.lock().insert(engine.to_owned(), room);
        }
    };
    let (stuck, new) = ("uid-session", "uid-new");
    let idle = (PARALLEL + ENGINE_WAITING, PARALLEL);
    gateway.remember(stuck.to_owned(), ENGINES[1].to_owned());
    // Each engine's free places and slots, the engine chosen, and why.
    for (session, room, chosen, why) in [
        (stuck, [idle, (2, 1)], 1, "its cache over free slots"),
        (stuck, [idle, (1, 0)], 0, "a free slot over its cache"),
        (stuck, [(2, 0), (1, 0)], 1, "none free: its cache"),
        (stuck, [(2, 0), (0, 0)], 0, "it admits no more"),
        (stuck, [(0, 0), (0, 0)], 0, "all full: one, to refuse"),
        (new, [(2, 0), idle], 1, "free slots over fewer sessions"),
        (new, [(0, PARALLEL), (1, 0)], 0, "free slots, no place"),
    ] {
        rooms(room);
        let on = gateway.choose(session, &candidates).unwrap().deployment;
        assert_eq!(on, ENGINES[chosen], "{why}");
    }
    let Placed::Admitted {
        candidate,
        place: _held,
        ..
    } = gateway.admit(new, &candidates)
    else {
        panic!("no engine admitted the request");
    };
    assert_eq!(candidate.deployment, ENGINES[1], "admission moves on");
    assert!(matches!(gateway.admit(new, &candidates), Placed::Busy));
    assert!(matches!(gateway.admit(new, &[]), Placed::Nowhere));

    rooms([(1, 1), (1, 1)]);
    let mut places = Vec::new();
    let on: Vec<String> = (0..3)
        .map(
            |i| match gateway.admit(&format!("session-{i}"), &candidates) {
                Placed::Admitted {
                    candidate, place, ..
                } => {
                    places.push(place);
                    candidate.deployment
                }
                Placed::Busy => "busy".to_owned(),
                Placed::Nowhere => panic!("the request has candidates"),
            },
        )
        .collect();
    assert_eq!(on, [ENGINES[0], ENGINES[1], "busy"], "one on each, no more");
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
                "the engine serving Qwen3-0.6B at this key's label stayed full: this request waited 1 s for one of its 1 slots; try again shortly"
            );
        } else {
            tokio::time::sleep(wait / 2).await;
            end(first, streaming).await;
            let sent = engine.take().await;
            sent.answer(200, "text/event-stream", "data: [DONE]\n\n")
                .await;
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
        let found = text
            .lines()
            .any(|line| line.split(" # ").next() == Some(sample));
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
fn a_padded_request_waiting_for_a_slot_goes_to_its_engines_replacement_charged_once_opened_once_and_named()
 {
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
                shares
                    .values()
                    .map(|s| s.available_permits())
                    .sum::<usize>()
            };
            assert_eq!(held(), charge, "{label}: its compact body's allocation");
            assert_eq!(room(), share - charge, "{label}: room in its label's share");
            let replacement = Arc::new(Semaphore::new(0));
            if replacement_full {
                let places = Arc::new(Semaphore::new(1 + ENGINE_WAITING));
                let room = (places, Arc::clone(&replacement));
                gateway
                    .engines
                    .lock()
                    .insert("engine-finance-2".to_owned(), room);
            }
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
                replacement.add_permits(1);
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
async fn a_request_whose_engine_is_replaced_after_it_opens_and_before_it_waits_goes_to_the_replacement()
 {
    let (mut world, engine, gateway, first, streaming) = held(SLOT_WAIT, HOLD).await;
    let key = KeyHash::of(KEY);
    let model = Name::new("Qwen3-0.6B").unwrap();
    let mut opened = gateway
        .open_held(&key, TraceId::random(), &model)
        .await
        .unwrap();
    let guard = Opened {
        control: world.control.clone(),
        key,
        request: opened.request,
        open: true,
    };
    upgrade(&mut world, &engine);
    let dispatched = gateway.dispatched(&key, &model, "finance", 1, &mut opened, guard);
    let dispatched = tokio::time::timeout(Duration::from_secs(5), dispatched)
        .await
        .expect("the request waited on the replaced engine's slot")
        .unwrap();
    assert_eq!(dispatched.engine.deployment, "engine-finance-2");
    drop(dispatched);
    end(first, streaming).await;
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
        (
            "clearance lowered",
            SLOT_WAIT,
            ms(200),
            "label_exceeds_clearance",
        ),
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
            let (admitted, running) = gateway.engines.lock()["engine-finance"].clone();
            let left = (admitted.available_permits(), running.available_permits());
            assert_eq!(left, (1 + ENGINE_WAITING, 1), "{polls}");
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
        assert_eq!(
            ended.iter().sum::<usize>(),
            ends("request_opened"),
            "{polls}: {log}"
        );
        if answered {
            assert_eq!(ended, [1, 0, 0], "{log}");
            break;
        }
    }
}
