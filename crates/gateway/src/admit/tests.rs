use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use control::crd::{ModelDeployment, Sampling, Thinking};
use control::{Candidate, KeyHash, Name};
use http::header::{AUTHORIZATION, RETRY_AFTER};
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Empty, Full};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use kube::runtime::watcher;
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use tokio::time::Instant;

use crate::budget::WAITING_SHARE;
use crate::fields::Route;
use crate::forward::{NAME_ROOM, THINKING_ROOM};
use crate::{HEADERS_TIMEOUT, SLOT_WAIT, fields};

use super::*;
use crate::harness::*;

#[tokio::test]
async fn requests_for_the_last_places_take_one_on_each_engine_and_no_more() {
    let gateway = Gateway::new(unlisted(), "lemonade-key".to_owned(), ROOMY, IDLE, 1);
    let candidates: Vec<Candidate> = ["engine-a", "engine-b"]
        .iter()
        .enumerate()
        .map(|(i, engine)| Candidate {
            deployment: (*engine).to_owned(),
            model: "model".to_owned(),
            model_created: None,
            node: format!("node-{i}"),
            endpoint: format!("192.0.2.{}:8000", i + 1),
            thinking: None,
        })
        .collect();
    for candidate in &candidates {
        gateway.engines.lock().insert(
            candidate.deployment.clone(),
            (Arc::new(Semaphore::new(1)), Arc::new(Semaphore::new(1))),
        );
    }
    let placed: Vec<_> = (0..3)
        .map(
            |i| match gateway.admit(&format!("session-{i}"), &candidates) {
                Placed::Admitted {
                    candidate, place, ..
                } => Some((candidate.deployment, place)),
                Placed::Busy => None,
                Placed::Nowhere => panic!("the request has candidates"),
            },
        )
        .collect();
    let on: Vec<&str> = placed
        .iter()
        .map(|p| p.as_ref().map_or("busy", |(deployment, _)| deployment))
        .collect();
    assert_eq!(on, ["engine-a", "engine-b", "busy"]);
}

#[tokio::test]
async fn a_label_on_two_hosts_takes_the_idler_engine_and_keeps_each_session_on_its_own() {
    let (control, _sessions, _models, engines) = hosts(2);
    let gateway = Arc::new(Gateway::new(
        control,
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        PARALLEL,
    ));
    let engines: Vec<tokio::net::TcpListener> = engines
        .into_iter()
        .map(|e| tokio::net::TcpListener::from_std(e).unwrap())
        .collect();

    let (first, on, first_socket) = chat_on(&gateway, &engines, KEY).await;
    assert_eq!(on, 0, "with both idle, the first engine by name");
    let (second, on, second_socket) = chat_on(&gateway, &engines, OTHER_KEY).await;
    assert_eq!(on, 1, "the other engine, idle while the first works");
    answer(second, second_socket).await;
    answer(first, first_socket).await;

    let (call, on, socket) = chat_on(&gateway, &engines, OTHER_KEY).await;
    assert_eq!(on, 1, "the session's engine, though both are idle");
    answer(call, socket).await;
    let (call, on, socket) = chat_on(&gateway, &engines, KEY).await;
    assert_eq!(on, 0);
    answer(call, socket).await;
}

#[tokio::test]
async fn admission_moves_on_when_the_chosen_engine_has_no_place_left() {
    let (control, _sessions, _models, _engines) = hosts(2);
    let gateway = Gateway::new(control, "lemonade-key".to_owned(), ROOMY, IDLE, PARALLEL);
    let candidates = gateway
        .control
        .open_request(&KeyHash::of(KEY), None)
        .unwrap()
        .candidates;
    // Free slots but no waiting place left, as when another request took the last one after
    // the choice: the choice prefers it, and admission takes the other.
    gateway.engines.lock().insert(
        "engine-finance".to_owned(),
        (
            Arc::new(Semaphore::new(0)),
            Arc::new(Semaphore::new(PARALLEL)),
        ),
    );
    gateway.engines.lock().insert(
        "engine-finance-1".to_owned(),
        (Arc::new(Semaphore::new(1)), Arc::new(Semaphore::new(0))),
    );
    assert_eq!(
        gateway
            .choose("uid-session", &candidates)
            .unwrap()
            .deployment,
        "engine-finance"
    );
    let Placed::Admitted {
        candidate,
        place: _held,
        ..
    } = gateway.admit("uid-session", &candidates)
    else {
        panic!("no engine admitted the request");
    };
    assert_eq!(candidate.deployment, "engine-finance-1");
    assert!(matches!(
        gateway.admit("uid-session", &candidates),
        Placed::Busy
    ));
    assert!(matches!(gateway.admit("uid-session", &[]), Placed::Nowhere));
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

#[tokio::test]
async fn sessions_that_start_one_at_a_time_while_both_engines_are_idle_take_one_each() {
    let (control, _sessions, _models, engines) = hosts(2);
    let gateway = Arc::new(Gateway::new(
        control,
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        PARALLEL,
    ));
    let engines: Vec<tokio::net::TcpListener> = engines
        .into_iter()
        .map(|e| tokio::net::TcpListener::from_std(e).unwrap())
        .collect();
    let (call, first, socket) = chat_on(&gateway, &engines, KEY).await;
    answer(call, socket).await;
    let (call, second, socket) = chat_on(&gateway, &engines, OTHER_KEY).await;
    answer(call, socket).await;
    assert_ne!(first, second, "the engine no session uses yet");
    let (call, on, socket) = chat_on(&gateway, &engines, KEY).await;
    answer(call, socket).await;
    assert_eq!(on, first, "each session keeps its own");
}

#[tokio::test]
async fn a_new_session_takes_the_idler_engine_then_the_first_by_name() {
    let (control, _sessions, _models, engines) = hosts(2);
    let gateway = Arc::new(Gateway::new(
        control,
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        PARALLEL,
    ));
    let engines: Vec<tokio::net::TcpListener> = engines
        .into_iter()
        .map(|e| tokio::net::TcpListener::from_std(e).unwrap())
        .collect();
    let candidates = gateway
        .control
        .open_request(&KeyHash::of(KEY), None)
        .unwrap()
        .candidates;
    let chosen =
        |gateway: &Gateway, session: &str| gateway.choose(session, &candidates).unwrap().deployment;
    assert_eq!(
        chosen(&gateway, "uid-new"),
        "engine-finance",
        "both idle: the first by name"
    );
    let (call, on, socket) = chat_on(&gateway, &engines, OTHER_KEY).await;
    assert_eq!(on, 0);
    assert_eq!(
        chosen(&gateway, "uid-new"),
        "engine-finance-1",
        "the idler engine"
    );
    gateway.remember("uid-stuck".to_owned(), "engine-finance-1".to_owned());
    answer(call, socket).await;
    assert_eq!(
        chosen(&gateway, "uid-stuck"),
        "engine-finance-1",
        "a session's own engine with a free slot, over the first by name"
    );
}

#[tokio::test]
async fn a_session_leaves_its_engine_for_a_free_slot_elsewhere_or_when_it_admits_no_more() {
    let (control, _sessions, _models, _engines) = hosts(2);
    let gateway = Gateway::new(control, "lemonade-key".to_owned(), ROOMY, IDLE, PARALLEL);
    let candidates = gateway
        .control
        .open_request(&KeyHash::of(KEY), None)
        .unwrap()
        .candidates;
    let session = "uid-session";
    let room = |running, waiting| {
        (
            Arc::new(Semaphore::new(running + waiting)),
            Arc::new(Semaphore::new(running)),
        )
    };
    let chosen = |gateway: &Gateway| gateway.choose(session, &candidates).unwrap().deployment;

    gateway.remember(session.to_owned(), "engine-finance-1".to_owned());
    gateway
        .engines
        .lock()
        .insert("engine-finance-1".to_owned(), room(1, 1));
    assert_eq!(
        chosen(&gateway),
        "engine-finance-1",
        "its cache outweighs more free slots elsewhere"
    );
    gateway
        .engines
        .lock()
        .insert("engine-finance-1".to_owned(), room(0, 1));
    assert_eq!(
        chosen(&gateway),
        "engine-finance",
        "a free slot elsewhere outweighs waiting for its cache"
    );
    gateway
        .engines
        .lock()
        .insert("engine-finance".to_owned(), room(0, 2));
    assert_eq!(
        chosen(&gateway),
        "engine-finance-1",
        "with no free slot anywhere, it waits with its cache"
    );
    gateway
        .engines
        .lock()
        .insert("engine-finance-1".to_owned(), room(0, 0));
    assert_eq!(chosen(&gateway), "engine-finance", "it admits no more");
    gateway
        .engines
        .lock()
        .insert("engine-finance".to_owned(), room(0, 0));
    assert_eq!(
        chosen(&gateway),
        "engine-finance",
        "with every engine full, one still takes it, and refuses it as busy"
    );
}

#[tokio::test(start_paused = true)]
async fn a_request_waits_for_a_slot_as_long_as_the_slot_wait_and_no_longer() {
    let (control, _sessions, engine) = control();
    let engine = tokio::net::TcpListener::from_std(engine).unwrap();
    let wait = Duration::from_millis(1500);
    let gateway = Arc::new(
        Gateway::new(control, "lemonade-key".to_owned(), ROOMY, IDLE, 1)
            .with_waits(HEADERS_TIMEOUT, wait),
    );
    let request = || {
        Request::post("/v1/chat/completions")
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Full::new(Bytes::from_static(
                br#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#,
            )))
            .unwrap()
    };
    let end = b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n";
    // The slot's holder streams for half the wait, then past it.
    for held_past_the_wait in [false, true] {
        let holder = tokio::spawn(gateway.clone().handle(request()));
        let (mut first, _) = engine.accept().await.unwrap();
        received(&mut first).await;
        first
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
            .await
            .unwrap();
        let holder = holder.await.unwrap().unwrap();
        let streamed = tokio::spawn(holder.into_body().collect());
        let started = Instant::now();
        let second = tokio::spawn(gateway.clone().handle(request()));
        let answered = if held_past_the_wait {
            let refused = second.await.unwrap().unwrap();
            let waited = started.elapsed();
            assert_eq!(waited, wait);
            assert_eq!(refused.headers()[RETRY_AFTER], "1");
            first.write_all(end).await.unwrap();
            let (parts, body) = refused.into_parts();
            let body = body.collect().await.unwrap().to_bytes();
            let refusal: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(
                refusal["error"]["message"],
                "the engine serving Qwen3-0.6B at this key's label stayed full: this request waited 1 s for one of its 1 slots; try again shortly"
            );
            Response::from_parts(
                parts,
                Full::new(body).map_err(|never| match never {}).boxed(),
            )
        } else {
            tokio::time::sleep(wait / 2).await;
            first.write_all(end).await.unwrap();
            let (mut socket, _) = engine.accept().await.unwrap();
            received(&mut socket).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: 14\r\n\r\ndata: [DONE]\n\n")
                .await
                .unwrap();
            second.await.unwrap().unwrap()
        };
        let expected = if held_past_the_wait {
            StatusCode::TOO_MANY_REQUESTS
        } else {
            StatusCode::OK
        };
        assert_eq!(answered.status(), expected);
        answered.into_body().collect().await.unwrap();
        streamed.await.unwrap().unwrap();
    }
    let response = gateway
        .metrics(
            &Request::get("/metrics")
                .body(Empty::<Bytes>::new())
                .unwrap(),
            None,
        )
        .await;
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(body.to_vec()).unwrap();
    // Four waits: each holder's, at once, the second's, about half the wait, and the refused one's.
    for sample in [
        r#"l8s_gateway_engine_wait_seconds_bucket{le="0.5",engine="engine-finance"} 2"#,
        r#"l8s_gateway_engine_wait_seconds_bucket{le="1.0",engine="engine-finance"} 3"#,
        r#"l8s_gateway_engine_wait_seconds_bucket{le="2.0",engine="engine-finance"} 4"#,
        r#"l8s_gateway_engine_wait_seconds_count{engine="engine-finance"} 4"#,
    ] {
        assert!(text.lines().any(|line| line == sample), "{sample}\n{text}");
    }
    let longest: f64 = text
        .lines()
        .find_map(|line| {
            line.strip_prefix(
                r#"l8s_gateway_engine_longest_wait_seconds{engine="engine-finance"} "#,
            )
        })
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        longest.abs() < f64::EPSILON,
        "none waits: {longest}\n{text}"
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
    assert_eq!(
        waits.longest(at(40)),
        Duration::from_secs(40),
        "one still waits from 0"
    );
    waits.end(at(0));
    assert_eq!(waits.longest(at(300)), Duration::from_secs(290));
    waits.end(at(10));
    assert_eq!(waits.longest(at(320)), Duration::ZERO, "none waits");
    assert!(waits.waiting.is_empty());
}

#[tokio::test]
async fn a_request_waiting_for_an_engines_slot_is_timed_until_it_gets_one() {
    let (control, _sessions, engine) = control();
    let engine = tokio::net::TcpListener::from_std(engine).unwrap();
    let gateway = Arc::new(Gateway::new(
        control,
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        1,
    ));
    let lemonade = tokio::spawn(async move {
        let (mut first, _) = engine.accept().await.unwrap();
        received(&mut first).await;
        first
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        first
            .write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
            .await
            .unwrap();
        let (mut second, _) = engine.accept().await.unwrap();
        received(&mut second).await;
        second
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: 14\r\n\r\ndata: [DONE]\n\n")
            .await
            .unwrap();
    });
    let request = || {
        Request::post("/v1/chat/completions")
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Full::new(Bytes::from_static(
                br#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#,
            )))
            .unwrap()
    };
    let first = gateway.clone().handle(request()).await.unwrap();
    let second = tokio::spawn(gateway.clone().handle(request()));
    first.into_body().collect().await.unwrap();
    let second = second.await.unwrap().unwrap();
    second.into_body().collect().await.unwrap();
    lemonade.await.unwrap();
    let response = gateway
        .metrics(
            &Request::get("/metrics")
                .body(Empty::<Bytes>::new())
                .unwrap(),
            None,
        )
        .await;
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(body.to_vec()).unwrap();
    for sample in [
        r#"l8s_gateway_engine_wait_seconds_bucket{le="0.1",engine="engine-finance"} 1"#,
        r#"l8s_gateway_engine_wait_seconds_bucket{le="0.25",engine="engine-finance"} 1"#,
        r#"l8s_gateway_engine_wait_seconds_count{engine="engine-finance"} 2"#,
        r#"l8s_gateway_request_duration_seconds_bucket{le="0.25",route="chat_completions"} 0"#,
        r#"l8s_gateway_request_duration_seconds_count{route="chat_completions"} 2"#,
    ] {
        assert!(text.lines().any(|line| line == sample), "{sample}\n{text}");
    }
}

#[tokio::test]
async fn a_request_whose_engine_isnt_ready_waits_until_it_is() {
    let (control, mut slices, ready, _deployments, engine, _models) = unready();
    let (gateway, engine) = gateway_and_engine(control.clone(), engine);
    let call = tokio::spawn(gateway.handle(chat(KEY, "/v1/chat/completions", CHAT)));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!call.is_finished(), "held while the engine isn't ready");

    slices.apply_watcher_event(&watcher::Event::Apply(ready));
    control.observe::<EndpointSlice>(&Ok(watcher::Event::Apply(EndpointSlice::default())));
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept())
        .await
        .unwrap()
        .unwrap();
    received(&mut socket).await;
    answer(call, socket).await;
}

#[tokio::test]
async fn a_request_whose_engine_stays_unready_through_the_hold_is_refused_as_not_ready() {
    let (control, _slices, _ready, _deployments, engine, _models) = unready();
    let (gateway, _engine) = gateway_and_engine(control, engine);
    let gateway = Arc::new(
        Arc::into_inner(gateway)
            .unwrap()
            .with_hold(Duration::from_millis(300)),
    );
    let started = Instant::now();
    let response = gateway
        .handle(chat(KEY, "/v1/chat/completions", CHAT))
        .await
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(300));
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let refusal: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(refusal["error"]["code"], "not_ready");
}

#[tokio::test]
async fn a_request_waiting_for_a_slot_on_an_engine_an_upgrade_replaces_goes_to_its_replacement() {
    let (control, mut slices, ready, mut deployments, engine, _models) = unready();
    let address = engine.local_addr().unwrap().to_string();
    slices.apply_watcher_event(&watcher::Event::Apply(ready));
    control.observe::<EndpointSlice>(&Ok(watcher::Event::Apply(EndpointSlice::default())));
    let engine = tokio::net::TcpListener::from_std(engine).unwrap();
    let gateway = Arc::new(Gateway::new(
        control.clone(),
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        1,
    ));
    let streamed = r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#;
    let holder = tokio::spawn(
        gateway
            .clone()
            .handle(chat(KEY, "/v1/chat/completions", streamed)),
    );
    let (mut first, _) = engine.accept().await.unwrap();
    received(&mut first).await;
    first
        .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
        .await
        .unwrap();
    let holder = holder.await.unwrap().unwrap();
    let streaming = tokio::spawn(holder.into_body().collect());
    let queued = tokio::spawn(
        gateway
            .clone()
            .handle(chat(KEY, "/v1/chat/completions", CHAT)),
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!queued.is_finished(), "waits for the engine's one slot");

    // The upgrade's new engine, under a new name, and the old one deleted.
    let (_, _, _, old, _, _) = objects(0);
    let mut new = old.clone();
    new.metadata = meta("engine-finance-2");
    deployments.apply_watcher_event(&watcher::Event::Apply(new.clone()));
    deployments.apply_watcher_event(&watcher::Event::Delete(old));
    control.observe::<ModelDeployment>(&Ok(watcher::Event::Apply(new)));
    control.registrations([(
        address,
        Some(BTreeSet::from(["engine-finance-2".to_owned()])),
    )]);
    first
        .write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
        .await
        .unwrap();
    streaming.await.unwrap().unwrap();

    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept())
        .await
        .expect("the queued request reaches the replacement")
        .unwrap();
    let sent = received(&mut socket).await;
    assert!(sent.contains("user.engine-finance-2"), "{sent}");
    answer(queued, socket).await;
}

#[test]
fn a_padded_request_switched_to_its_engines_replacement_while_it_waits_is_charged_once_opens_once_and_names_it()
 {
    let logged = Captured::default();
    let seen = logged.clone();
    let _logging = log_json(move || seen.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (gateway, mut first, streaming, control, engine, address, (mut deployments, mut models)) =
            held_by_a_stream(SLOT_WAIT, Duration::from_millis(200)).await;
        let opened_before = audited(&logged, "request_opened");
        let mut padded =
            br#"{"model":"Qwen3-0.6B","max_tokens":1,"reasoning_effort":"high","messages":[{"role":"user","content":"hi"}]}"#
                .to_vec();
        padded.resize(1 << 20, b' ');
        let padded = Bytes::from(padded);
        let charge = fields::check(Route::ChatCompletions, &padded)
            .unwrap()
            .body_for("")
            .capacity()
            + NAME_ROOM
            + THINKING_ROOM;
        let queued = tokio::spawn(gateway.clone().handle(sized(KEY, padded)));
        waits_at(&gateway, "engine-finance").await;
        let held = || ROOMY as usize - gateway.body_budget.available_permits();
        assert_eq!(held(), charge, "it holds its compact body's allocation while it waits");
        let share = (ROOMY / WAITING_SHARE) as usize;
        let room = || {
            gateway
                .waiting_shares
                .lock()
                .values()
                .map(|share| share.available_permits())
                .sum::<usize>()
        };
        assert_eq!(room(), share - charge, "it holds room in its label's share");
        // The replacement is full too, so the request waits there as well.
        let replacement = Arc::new(Semaphore::new(0));
        gateway.engines.lock().insert(
            "engine-finance-2".to_owned(),
            (
                Arc::new(Semaphore::new(1 + ENGINE_WAITING)),
                Arc::clone(&replacement),
            ),
        );
        // Meanwhile the operator makes the model's thinking optional, with sampling for each mode.
        let (_, _, mut model, _, _, _) = objects(0);
        model.spec.thinking = Some(Thinking::Optional);
        model.spec.thinking_sampling = Some(Sampling {
            temperature: Some(0.6),
            top_p: None,
            top_k: Some(20),
            min_p: None,
            presence_penalty: None,
        });
        models.apply_watcher_event(&watcher::Event::Apply(model));

        let (_, _, _, old, _, _) = objects(0);
        let mut new = old.clone();
        new.metadata = meta("engine-finance-2");
        deployments.apply_watcher_event(&watcher::Event::Apply(new.clone()));
        deployments.apply_watcher_event(&watcher::Event::Delete(old));
        control.registrations([(
            address,
            Some(BTreeSet::from(["engine-finance-2".to_owned()])),
        )]);
        control.observe::<ModelDeployment>(&Ok(watcher::Event::Apply(new)));
        waits_at(&gateway, "engine-finance-2").await;
        assert_eq!(held(), charge, "charged once, at the replacement too");
        assert_eq!(room(), share - charge, "the same room, not taken again");
        replacement.add_permits(1);

        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept())
            .await
            .expect("the request reaches the replacement")
            .unwrap();
        assert!(held() <= charge, "charged once: {} of {charge}", held());
        let sent = received(&mut socket).await;
        for part in [
            r#""model":"user.engine-finance-2""#,
            r#""chat_template_kwargs":{"enable_thinking":true}"#,
            r#""temperature":0.6"#,
            r#""top_k":20"#,
        ] {
            assert!(sent.contains(part), "{part} in {sent}");
        }
        answer(queued, socket).await;
        assert_eq!(
            audited(&logged, "request_opened") - opened_before,
            1,
            "the request opened once"
        );
        assert_eq!(audited(&logged, "request_failed"), 0, "and didn't fail");
        first
            .write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
            .await
            .unwrap();
        streaming.await.unwrap().unwrap();
    });
}

#[test]
fn a_request_whose_engine_turns_unready_while_it_waits_and_stays_so_is_refused_with_one_audit_line()
{
    let logged = Captured::default();
    let seen = logged.clone();
    let _logging = log_json(move || seen.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (gateway, mut first, streaming, control, _engine, address, _writers) =
            held_by_a_stream(SLOT_WAIT, Duration::from_millis(200)).await;
        let mut at = logged.0.lock().unwrap().len();
        let queued = tokio::spawn(
            gateway
                .clone()
                .handle(chat(KEY, "/v1/chat/completions", CHAT)),
        );
        waits_at(&gateway, "engine-finance").await;
        // Lemonade no longer lists the engine, as after it restarted, and doesn't within the hold.
        control.registrations([(address, Some(BTreeSet::new()))]);
        let refused = tokio::time::timeout(Duration::from_secs(5), queued)
            .await
            .expect("refused once its hold ran out")
            .unwrap()
            .unwrap();
        assert_eq!(refusal_code(refused).await, "not_ready");
        forbade_once(&logged, &mut at, "not_ready");
        assert_eq!(audited(&logged, "request_failed"), 0);
        first
            .write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
            .await
            .unwrap();
        streaming.await.unwrap().unwrap();
    });
}

#[tokio::test]
async fn a_request_whose_engine_is_replaced_after_it_opens_and_before_it_waits_goes_to_the_replacement()
 {
    let (control, mut slices, ready, mut deployments, engine, _models) = unready();
    let address = engine.local_addr().unwrap().to_string();
    slices.apply_watcher_event(&watcher::Event::Apply(ready));
    control.observe::<EndpointSlice>(&Ok(watcher::Event::Apply(EndpointSlice::default())));
    let engine = tokio::net::TcpListener::from_std(engine).unwrap();
    let gateway = Arc::new(Gateway::new(
        control.clone(),
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        1,
    ));
    let streamed = r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#;
    let holder = tokio::spawn(
        gateway
            .clone()
            .handle(chat(KEY, "/v1/chat/completions", streamed)),
    );
    let (mut first, _) = engine.accept().await.unwrap();
    received(&mut first).await;
    first
        .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
        .await
        .unwrap();
    let holder = holder.await.unwrap().unwrap();
    let streaming = tokio::spawn(holder.into_body().collect());

    // The request opens on the old engine, whose one slot the stream holds.
    let key = KeyHash::of(KEY);
    let model = Name::new("Qwen3-0.6B").unwrap();
    let mut opened = gateway.open_held(&key, &model).await.unwrap();
    let guard = Opened {
        control: control.clone(),
        key,
        request: opened.request,
        open: true,
    };
    // Then, before it waits for that slot, the upgrade replaces the engine.
    let (_, _, _, old, _, _) = objects(0);
    let mut new = old.clone();
    new.metadata = meta("engine-finance-2");
    deployments.apply_watcher_event(&watcher::Event::Apply(new.clone()));
    deployments.apply_watcher_event(&watcher::Event::Delete(old));
    control.registrations([(
        address,
        Some(BTreeSet::from(["engine-finance-2".to_owned()])),
    )]);
    control.observe::<ModelDeployment>(&Ok(watcher::Event::Apply(new)));

    let dispatched = tokio::time::timeout(
        Duration::from_secs(5),
        gateway.dispatched(&key, &model, "finance", 1, &mut opened, guard),
    )
    .await
    .expect("the request waited on the replaced engine's slot")
    .unwrap();
    assert_eq!(dispatched.engine.deployment, "engine-finance-2");
    drop(dispatched);
    first
        .write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
        .await
        .unwrap();
    streaming.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_request_whose_engine_goes_near_the_end_of_its_slot_wait_is_refused_when_that_ends() {
    // A 1 s slot wait, and a hold long enough to outlast it.
    let (gateway, mut first, streaming, control, engine, address, _writers) =
        held_by_a_stream(Duration::from_secs(1), Duration::from_secs(10)).await;
    let queued = tokio::spawn(
        gateway
            .clone()
            .handle(chat(KEY, "/v1/chat/completions", CHAT)),
    );
    waits_at(&gateway, "engine-finance").await;
    // Lemonade lists the engine no more, as it restarts, so the request waits for it again.
    control.registrations([(address.clone(), Some(BTreeSet::new()))]);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    // After the slot wait, the stream ends and the engine is back, with its slot free.
    first
        .write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
        .await
        .unwrap();
    streaming.await.unwrap().unwrap();
    control.registrations([(address, Some(BTreeSet::from(["engine-finance".to_owned()])))]);
    let refused = tokio::select! {
        answer = queued => answer.unwrap().unwrap(),
        _ = engine.accept() => panic!("the request went to its engine after its slot wait"),
    };
    assert_eq!(refusal_code(refused).await, "engine_busy");
}

#[tokio::test]
async fn a_request_waiting_for_a_slot_goes_to_its_engines_replacement_while_the_old_one_still_answers()
 {
    let (control, mut slices, ready, mut deployments, engine, _models) = unready();
    let address = engine.local_addr().unwrap().to_string();
    slices.apply_watcher_event(&watcher::Event::Apply(ready));
    control.observe::<EndpointSlice>(&Ok(watcher::Event::Apply(EndpointSlice::default())));
    let engine = tokio::net::TcpListener::from_std(engine).unwrap();
    let gateway = Arc::new(Gateway::new(
        control.clone(),
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        1,
    ));
    let streamed = r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#;
    let holder = tokio::spawn(
        gateway
            .clone()
            .handle(chat(KEY, "/v1/chat/completions", streamed)),
    );
    let (mut first, _) = engine.accept().await.unwrap();
    received(&mut first).await;
    first
        .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
        .await
        .unwrap();
    let holder = holder.await.unwrap().unwrap();
    let streaming = tokio::spawn(holder.into_body().collect());
    let queued = tokio::spawn(
        gateway
            .clone()
            .handle(chat(KEY, "/v1/chat/completions", CHAT)),
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!queued.is_finished(), "waits for the engine's one slot");

    // The upgrade's new engine, under a new name, and the old one deleted, whose answer goes on.
    let (_, _, _, old, _, _) = objects(0);
    let mut new = old.clone();
    new.metadata = meta("engine-finance-2");
    deployments.apply_watcher_event(&watcher::Event::Apply(new.clone()));
    deployments.apply_watcher_event(&watcher::Event::Delete(old));
    control.registrations([(
        address,
        Some(BTreeSet::from(["engine-finance-2".to_owned()])),
    )]);
    control.observe::<ModelDeployment>(&Ok(watcher::Event::Apply(new)));

    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept())
        .await
        .expect("the queued request reaches the replacement while the old answer goes on")
        .unwrap();
    let sent = received(&mut socket).await;
    assert!(sent.contains("user.engine-finance-2"), "{sent}");
    answer(queued, socket).await;
    first
        .write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
        .await
        .unwrap();
    streaming.await.unwrap().unwrap();
}

#[test]
fn a_request_whose_session_closes_while_it_waits_for_a_slot_is_refused_in_the_audit() {
    let logged = Captured::default();
    let seen = logged.clone();
    let _logging = log_json(move || seen.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut at = 0;
    runtime.block_on(async {
        let (control, mut sessions, engine) = control();
        let engine = tokio::net::TcpListener::from_std(engine).unwrap();
        let gateway = Arc::new(Gateway::new(
            control,
            "lemonade-key".to_owned(),
            ROOMY,
            IDLE,
            1,
        ));
        // Another of alice's sessions holds the engine's one slot.
        let (_, mut other, ..) = objects(0);
        other.metadata.name = Some(String::from(KeyHash::of(OTHER_KEY)));
        other.metadata.uid = Some("uid-other-session".to_owned());
        sessions.apply_watcher_event(&watcher::Event::Apply(other));
        let (holder, socket) = fill(&gateway, &engine, OTHER_KEY).await.remove(0);
        let call = queue(&gateway, [sized(KEY, CHAT)]).await.remove(0);
        sessions.apply_watcher_event(&watcher::Event::Delete(objects(0).1));
        answer(holder, socket).await;
        let response = call.await.unwrap().unwrap();
        assert_eq!(refusal_code(response).await, "invalid_api_key");
    });
    let text = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
    let refused: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["fields"]["l8s.reason"] == "session_closed")
        .collect();
    assert_eq!(refused.len(), 1, "{text}");
    assert_eq!(
        refused[0]["fields"]["l8s.deployment"], "engine-finance",
        "it names the engine it waited for: {text}"
    );
    forbade_once(&logged, &mut at, "session_closed");
}
