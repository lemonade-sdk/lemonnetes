use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use futures::stream;
use http::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use http::{Request, Response, StatusCode};
use http_body::Frame;
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use serde_json::Value;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::fields;
use crate::fields::Route;
use crate::forward::{NAME_ROOM, THINKING_ROOM};

use super::*;
use crate::harness::*;
use crate::{Body, BoxError, Config};

const COMPLETIONS: &str = "/v1/chat/completions";

/// A chat request of `body` under `key`, on a task of its own.
fn send<B>(
    gateway: &Arc<Gateway>,
    key: &str,
    body: B,
) -> JoinHandle<Result<Response<Body>, Infallible>>
where
    B: http_body::Body<Data = Bytes> + Send + 'static,
    B::Error: Into<BoxError>,
{
    tokio::spawn(
        gateway
            .clone()
            .handle(post(COMPLETIONS, key, "").map(|_| body)),
    )
}

/// Fills `engine`'s slots with chat requests under `key` that it takes and never answers.
async fn fill(gateway: &Arc<Gateway>, engine: &Engine, key: &str) -> Vec<Sent> {
    let mut held = Vec::new();
    for _ in 0..gateway.config.engine_parallel {
        send(gateway, key, Full::from(CHAT));
        held.push(engine.take().await);
    }
    held
}

/// The status of a chat request under `key` that `engine` takes and answers.
async fn served(
    gateway: &Arc<Gateway>,
    engine: &Engine,
    key: &str,
    body: impl Into<Bytes>,
) -> StatusCode {
    let answer = r#"{"model": "x", "choices": [{"message": {"content": "42"}}]}"#;
    let ((status, _), ()) = tokio::join!(called(gateway, post(COMPLETIONS, key, body)), async {
        engine.take().await.json(answer).await;
    });
    status
}

fn prompt(length: usize) -> String {
    format!(
        r#"{{"model":"Qwen3-0.6B","messages":[{{"role":"user","content":"{}"}}]}}"#,
        "a".repeat(length)
    )
}

#[tokio::test(start_paused = true)]
async fn a_body_waits_for_room_in_the_byte_budget_before_it_is_read_and_is_counted_while_held() {
    let gateway = World::alice().0.gateway(Config {
        body_budget: 128,
        ..config()
    });
    let held = || async {
        let metrics = Request::get("/metrics")
            .body(Empty::<Bytes>::new())
            .unwrap();
        let body = gateway.metrics(&metrics, None).await.into_body();
        let text = String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec()).unwrap();
        assert!(
            text.lines()
                .any(|l| l == "l8s_gateway_body_budget_bytes 128")
        );
        text.lines()
            .find_map(|l| l.strip_prefix("l8s_gateway_bodies_held_bytes "))
            .map(str::to_owned)
    };
    // A body takes twice its length while it's read: 64 bytes fill 128.
    let (first, second) = (Stalled::new(64), Stalled::new(10));
    let (first_read, second_read) = (Arc::clone(&first.polled), Arc::clone(&second.polled));
    assert_eq!(held().await.as_deref(), Some("0"));
    let filling = send(&gateway, KEY, first);
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(first_read.load(Ordering::SeqCst));
    assert_eq!(held().await.as_deref(), Some("128"));
    let waiting = send(&gateway, KEY, second);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!second_read.load(Ordering::SeqCst));
    filling.abort();
    assert!(filling.await.unwrap_err().is_cancelled());
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(second_read.load(Ordering::SeqCst));
    assert_eq!(held().await.as_deref(), Some("20"));
    waiting.abort();
    assert!(waiting.await.unwrap_err().is_cancelled());
    assert_eq!(held().await.as_deref(), Some("0"));
}

#[tokio::test]
async fn a_persons_stalled_bodies_hold_at_most_a_quarter_across_their_keys() {
    let alice: &[&str] = &["l8s-a1", "l8s-a2", "l8s-a3", "l8s-a4"];
    let people: &[(&str, &str, &[&str])] =
        &[("alice", "finance", alice), ("bob", "legal", &["l8s-b"])];
    let (world, engines) = World::labels(&["finance", "legal"], people, false);
    let gateway = world.gateway(Config {
        body_budget: 128 << 20,
        ..config()
    });
    // Two bodies per key that say 16 MiB and never arrive: 256 MiB, twice the budget.
    let stalled: Vec<_> = (alice.iter().chain(alice))
        .map(|key| send(&gateway, key, Stalled::new(16 << 20)))
        .collect();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        gateway.body_budget.available_permits(),
        (128 << 20) - (32 << 20),
        "alice holds a quarter, whichever keys she sends with"
    );
    let bob = served(&gateway, &engines[1], "l8s-b", CHAT).await;
    assert_eq!(bob, StatusCode::OK);
    stalled.iter().for_each(tokio::task::JoinHandle::abort);
}

#[tokio::test(start_paused = true)]
async fn padded_bodies_waiting_behind_a_full_engine_hold_only_what_goes_on_and_leave_other_labels_alone()
 {
    let keys: &[&str] = &["l8s-c1", "l8s-c2", "l8s-c3", "l8s-c4"];
    // A short chat request padded with spaces to 16 MiB: it reads as 32 MiB, but sends only its own bytes.
    let mut padded =
        br#"{"model":"Qwen3-0.6B","max_tokens":1,"messages":[{"role":"user","content":"hi"}]}"#
            .to_vec();
    padded.resize(16 << 20, b' ');
    let padded = Bytes::from(padded);
    let sent = fields::check(Route::ChatCompletions, &padded)
        .unwrap()
        .body_for("");
    assert!(sent.capacity() > sent.len());
    // From one person's four keys, whose share lets one read at a time; and from four people.
    let one: Vec<(&str, &str, &[&str])> = vec![("carol", "finance", keys)];
    let four: Vec<(&str, &str, &[&str])> = ["carol", "erin", "frank", "grace"]
        .into_iter()
        .zip(keys)
        .map(|(name, key)| (name, "finance", std::slice::from_ref(key)))
        .collect();
    for (mut people, waiters) in [(one, 1), (four, keys.len())] {
        people.extend([
            ("dave", "finance", &["l8s-d"][..]),
            ("bob", "legal", &["l8s-b"]),
        ]);
        let (world, engines) = World::labels(&["finance", "legal"], &people, false);
        let gateway = world.gateway(Config {
            body_budget: 128 << 20,
            ..config()
        });
        let _fillers = fill(&gateway, &engines[0], "l8s-d").await;
        let holders: Vec<_> = keys
            .iter()
            .map(|key| send(&gateway, key, Full::new(padded.clone())))
            .collect();
        tokio::time::timeout(Duration::from_secs(20), async {
            while waiting(&gateway, "engine-finance") < waiters {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the padded requests didn't wait for a slot");
        let held = (128 << 20) - gateway.body_budget.available_permits();
        assert_eq!(
            held,
            waiters * (sent.capacity() + NAME_ROOM + THINKING_ROOM),
            "{waiters} waiting hold their bodies' allocations"
        );
        assert!(held < 4 << 10, "{waiters} waiting hold {held} bytes");
        let started = Instant::now();
        let bob = served(&gateway, &engines[1], "l8s-b", CHAT).await;
        assert_eq!(bob, StatusCode::OK);
        assert!(started.elapsed() < Duration::from_secs(1));
        holders.iter().for_each(tokio::task::JoinHandle::abort);
    }
}

#[tokio::test]
async fn requests_waiting_at_one_label_hold_at_most_a_quarter_and_the_next_is_told_to_retry() {
    let people: Vec<(String, [String; 1])> = (0..6)
        .map(|n| (format!("person-{n}"), [format!("l8s-p{n}")]))
        .collect();
    let keys: Vec<[&str; 1]> = people.iter().map(|(_, [key])| [key.as_str()]).collect();
    let mut cleared: Vec<(&str, &str, &[&str])> = (people.iter().zip(&keys))
        .map(|((name, _), key)| (name.as_str(), "finance", &key[..]))
        .collect();
    cleared.extend([
        ("dave", "finance", &["l8s-d"][..]),
        ("bob", "legal", &["l8s-b"]),
    ]);
    let (world, engines) = World::labels(&["finance", "legal"], &cleared, false);
    // Each person's real 200 KiB prompt: six would hold more than the whole budget.
    let budget: u32 = 1 << 20;
    let gateway = world.gateway(Config {
        body_budget: budget,
        ..config()
    });
    let _fillers = fill(&gateway, &engines[0], "l8s-d").await;
    let first = send(&gateway, keys[0][0], Full::from(prompt(200 << 10)));
    waits_at(&gateway, "engine-finance").await;
    for [key] in &keys[1..] {
        let refused = tokio::time::timeout(
            Duration::from_secs(5),
            send(&gateway, key, Full::from(prompt(200 << 10))),
        )
        .await
        .expect("told at once")
        .unwrap()
        .unwrap();
        assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE, "{key}");
        assert_eq!(refused.headers()[RETRY_AFTER], "1", "{key}");
        assert_eq!(refusal_code(refused).await, "engine_busy", "{key}");
    }
    assert_eq!(waiting(&gateway, "engine-finance"), 1);
    let held = budget as usize - gateway.body_budget.available_permits();
    assert!(held <= budget as usize / 4, "{held}");
    let bob = served(&gateway, &engines[1], "l8s-b", prompt(200 << 10)).await;
    assert_eq!(bob, StatusCode::OK);
    first.abort();
}

#[tokio::test]
async fn an_upload_past_the_largest_body_is_refused_before_its_parts_are_read() {
    let gateway = World::alice().0.gateway(config());
    let mut past =
        b"--b0\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\r\n"
            .to_vec();
    past.resize(MAX_BODY + 1, b'a');
    let past = Bytes::from(past);
    // Said up front, refused unread; sent without a length, refused once it passes the bound.
    for declared in [true, false] {
        let body = if declared {
            Full::new(past.clone()).boxed()
        } else {
            let frames = stream::iter([Ok::<_, Infallible>(Frame::data(past.clone()))]);
            StreamBody::new(frames).boxed()
        };
        let request = Request::post("/v1/audio/transcriptions")
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .header(CONTENT_TYPE, "multipart/form-data; boundary=b0")
            .body(body)
            .unwrap();
        let (status, body) = called(&gateway, request).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{declared}");
        let refusal: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(refusal["error"]["code"], "body_too_large", "{declared}");
    }
}

#[test]
fn every_refusal_after_a_wait_for_a_body_or_the_budget_writes_one_audit_line_and_a_full_budget_says_to_retry_in_1_second()
 {
    logged(|log| async move {
        tokio::time::pause();
        let people: &[(&str, &str, &[&str])] =
            &[("alice", "finance", &[KEY]), ("bob", "finance", &["l8s-b"])];
        let (world, engines) = World::labels(&["finance"], people, false);
        let gateway = world.gateway(Config {
            body_budget: 128,
            engine_parallel: 1,
            ..config()
        });
        let stalled = |key| post(COMPLETIONS, key, "").map(|_| Stalled::new(10));
        let mut at = 0;
        let timed_out = gateway.clone().handle(stalled(KEY)).await.unwrap();
        assert_eq!(refusal_code(timed_out).await, "body_timeout");
        forbade_once(&log, &mut at, "body_timeout");
        // Waiting for the engine's one slot, a request of 64 bytes or more holds alice's
        // share, a quarter, and the whole budget, which it took to read.
        let _running = fill(&gateway, &engines[0], "l8s-b").await;
        let _holder = send(&gateway, KEY, Full::from(LONG_CHAT));
        waits_at(&gateway, "engine-finance").await;
        let busy = gateway.clone().handle(stalled(KEY)).await.unwrap();
        assert_eq!(refusal_code(busy).await, "user_bodies_busy");
        forbade_once(&log, &mut at, "user_bodies_busy");
        let full = gateway.clone().handle(stalled("l8s-b")).await.unwrap();
        assert_eq!(full.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(full.headers()[RETRY_AFTER], "1");
        assert_eq!(refusal_code(full).await, "gateway_busy");
        forbade_once(&log, &mut at, "gateway_busy");
    });
}

#[tokio::test(start_paused = true)]
async fn a_person_reads_at_most_16_bodies_at_once_across_their_keys_and_holds_a_share_only_while_one_is_read()
 {
    let people: &[(&str, &str, &[&str])] = &[
        ("alice", "finance", &[KEY, OTHER_KEY]),
        ("bob", "finance", &["l8s-b"]),
    ];
    let (world, _engines) = World::labels(&["finance"], people, false);
    let gateway = world.gateway(config());
    let stalled = |key| post(COMPLETIONS, key, "").map(|_| Stalled::new(10));
    let reads = [KEY, OTHER_KEY].repeat(8).into_iter().chain(["l8s-b"]);
    let reading: Vec<_> = reads
        .map(|key| tokio::spawn(gateway.clone().handle(stalled(key))))
        .collect();
    tokio::task::yield_now().await;
    assert_eq!(
        gateway.user_shares.lock().len(),
        2,
        "alice's reads hold hers"
    );
    let past = gateway.clone().handle(stalled(KEY)).await.unwrap();
    assert_eq!(refusal_code(past).await, "user_bodies_busy");
    for read in reading {
        assert_eq!(
            refusal_code(read.await.unwrap().unwrap()).await,
            "body_timeout"
        );
    }
    let again = tokio::spawn(gateway.clone().handle(stalled("l8s-b")));
    tokio::task::yield_now().await;
    assert_eq!(
        gateway.user_shares.lock().len(),
        1,
        "alice's share went once nothing held it"
    );
    again.abort();
}

#[tokio::test(start_paused = true)]
async fn a_labels_waiting_requests_hold_their_own_share_whatever_another_label_holds() {
    let people: &[(&str, &str, &[&str])] = &[
        ("alice", "finance", &["l8s-a"]),
        ("dave", "finance", &["l8s-d"]),
        ("bob", "legal", &["l8s-b"]),
    ];
    let (world, engines) = World::labels(&["finance", "legal"], people, false);
    let gateway = world.gateway(Config {
        body_budget: 1 << 20,
        engine_parallel: 1,
        slot_wait: Duration::from_millis(200),
        ..config()
    });
    let _finance = fill(&gateway, &engines[0], "l8s-d").await;
    let _legal = fill(&gateway, &engines[1], "l8s-b").await;
    // Alice's 300 KiB prompt, waiting, holds all of finance's quarter of the budget.
    let alice = send(&gateway, "l8s-a", Full::from(prompt(300 << 10)));
    waits_at(&gateway, "engine-finance").await;
    let refusal = |(_, body): (StatusCode, String)| serde_json::from_str::<Value>(&body).unwrap();
    let full = refusal(called(&gateway, post(COMPLETIONS, "l8s-d", CHAT)).await);
    assert_eq!(
        full["error"]["message"],
        "too many requests are queued for this label's engines; try again shortly"
    );
    let waited = refusal(called(&gateway, post(COMPLETIONS, "l8s-b", CHAT)).await);
    assert_eq!(waited["error"]["code"], "engine_busy");
    assert!(
        waited["error"]["message"]
            .as_str()
            .unwrap()
            .contains("stayed full"),
        "it waited for a slot, in its own label's share: {waited}"
    );
    // Once nothing waits at finance, its share goes as the next request waits.
    assert_eq!(
        refusal_code(alice.await.unwrap().unwrap()).await,
        "engine_busy"
    );
    called(&gateway, post(COMPLETIONS, "l8s-b", CHAT)).await;
    assert_eq!(gateway.waiting_shares.lock().len(), 1);
}
