use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures::stream;
use http::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use http::{Request, StatusCode};
use http_body::Frame;
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use serde_json::Value;
use tokio::time::Instant;

use crate::fields::Route;
use crate::forward::{NAME_ROOM, THINKING_ROOM};
use crate::{HEADERS_TIMEOUT, fields};

use super::*;
use crate::harness::*;

#[tokio::test(start_paused = true)]
async fn a_body_waits_for_room_in_the_byte_budget_before_it_is_read_and_is_counted_while_held() {
    // A body takes twice its length while it's read: 64 bytes fill 128.
    let gateway = Arc::new(Gateway::new(
        control().0,
        "lemonade-key".to_owned(),
        128,
        IDLE,
        PARALLEL,
    ));
    let request = |length: u64, polled: Arc<AtomicBool>| {
        Request::post("/v1/chat/completions")
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Stalled { length, polled })
            .unwrap()
    };
    let (first, second) = (Arc::default(), Arc::<AtomicBool>::default());
    let held = || async {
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
        assert!(
            text.lines()
                .any(|l| l == "l8s_gateway_body_budget_bytes 128")
        );
        text.lines()
            .find_map(|l| l.strip_prefix("l8s_gateway_bodies_held_bytes "))
            .map(str::to_owned)
    };
    assert_eq!(held().await.as_deref(), Some("0"));
    let filling = tokio::spawn(gateway.clone().handle(request(64, Arc::clone(&first))));
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(first.load(Ordering::SeqCst));
    assert_eq!(held().await.as_deref(), Some("128"));
    let waiting = tokio::spawn(gateway.clone().handle(request(10, Arc::clone(&second))));
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!second.load(Ordering::SeqCst));
    filling.abort();
    assert!(filling.await.unwrap_err().is_cancelled());
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(second.load(Ordering::SeqCst));
    assert_eq!(held().await.as_deref(), Some("20"));
    waiting.abort();
    assert!(waiting.await.unwrap_err().is_cancelled());
    assert_eq!(held().await.as_deref(), Some("0"));
}

#[tokio::test]
async fn a_persons_stalled_bodies_hold_at_most_a_quarter_across_their_keys() {
    let alice: &[&str] = &["l8s-a1", "l8s-a2", "l8s-a3", "l8s-a4"];
    let (control, engines) = world(
        &["finance", "legal"],
        &[("alice", "finance", alice), ("bob", "legal", &["l8s-b"])],
        false,
    );
    let gateway = Arc::new(Gateway::new(
        control,
        "lemonade-key".to_owned(),
        128 << 20,
        IDLE,
        PARALLEL,
    ));
    // Two bodies per key that say 16 MiB and never arrive: 256 MiB, twice the budget.
    let stalled: Vec<_> = alice
        .iter()
        .chain(alice)
        .map(|key| {
            tokio::spawn(
                gateway.clone().handle(
                    Request::post("/v1/chat/completions")
                        .header(AUTHORIZATION, format!("Bearer {key}"))
                        .body(Stalled::new(16 << 20))
                        .unwrap(),
                ),
            )
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        gateway.body_budget.available_permits(),
        (128 << 20) - (32 << 20),
        "alice holds a quarter, whichever keys she sends with"
    );
    let victim = tokio::spawn(
        gateway
            .clone()
            .handle(chat("l8s-b", "/v1/chat/completions", CHAT)),
    );
    assert_eq!(answered(victim, &engines[1]).await, StatusCode::OK);
    for request in stalled {
        request.abort();
    }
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
    // From one person's four keys, whose share lets one read at a time; and from four people.
    let one: Vec<(&str, &str, &[&str])> = vec![("carol", "finance", keys)];
    let four: Vec<(&str, &str, &[&str])> = ["carol", "erin", "frank", "grace"]
        .into_iter()
        .zip(keys)
        .map(|(name, key)| (name, "finance", std::slice::from_ref(key)))
        .collect();
    for (holders, waiters) in [(one, 1), (four, keys.len())] {
        let mut people = holders;
        people.push(("dave", "finance", &["l8s-d"]));
        people.push(("bob", "legal", &["l8s-b"]));
        let (control, engines) = world(&["finance", "legal"], &people, false);
        let gateway = Arc::new(Gateway::new(
            control,
            "lemonade-key".to_owned(),
            128 << 20,
            IDLE,
            PARALLEL,
        ));
        let _fillers = fill(&gateway, &engines[0], "l8s-d").await;
        let holders: Vec<_> = keys
            .iter()
            .map(|key| tokio::spawn(gateway.clone().handle(sized(key, padded.clone()))))
            .collect();
        tokio::time::timeout(Duration::from_secs(20), async {
            while waiting(&gateway, "engine-finance") < waiters {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the padded requests didn't wait for a slot");
        let held = (128 << 20) - gateway.body_budget.available_permits();
        assert!(held < 4 << 10, "{waiters} waiting hold {held} bytes");
        let sent = fields::check(Route::ChatCompletions, &padded)
            .unwrap()
            .body_for("");
        assert!(sent.capacity() > sent.len());
        assert_eq!(
            held,
            waiters * (sent.capacity() + NAME_ROOM + THINKING_ROOM),
            "{waiters} waiting hold their bodies' allocations"
        );
        let victim = tokio::spawn(gateway.clone().handle(chat(
            "l8s-b",
            "/v1/chat/completions",
            CHAT,
        )));
        let started = Instant::now();
        assert_eq!(answered(victim, &engines[1]).await, StatusCode::OK);
        assert!(started.elapsed() < Duration::from_secs(1));
        for holder in holders {
            holder.abort();
        }
    }
}

#[tokio::test]
async fn requests_waiting_at_one_label_hold_at_most_a_quarter_and_the_next_is_told_to_retry() {
    let people: Vec<(String, String)> = (0..6)
        .map(|n| (format!("person-{n}"), format!("l8s-p{n}")))
        .collect();
    let keys: Vec<[&str; 1]> = people.iter().map(|(_, key)| [key.as_str()]).collect();
    let mut world_people: Vec<(&str, &str, &[&str])> = people
        .iter()
        .zip(&keys)
        .map(|((name, _), key)| (name.as_str(), "finance", key.as_slice()))
        .collect();
    world_people.push(("dave", "finance", &["l8s-d"]));
    world_people.push(("bob", "legal", &["l8s-b"]));
    let (control, engines) = world(&["finance", "legal"], &world_people, false);
    // Each person's real 200 KiB prompt: six would hold more than the whole budget.
    let budget: u32 = 1 << 20;
    let gateway = Arc::new(Gateway::new(
        control,
        "lemonade-key".to_owned(),
        budget,
        IDLE,
        PARALLEL,
    ));
    let _fillers = fill(&gateway, &engines[0], "l8s-d").await;
    let prompt = format!(
        r#"{{"model":"Qwen3-0.6B","messages":[{{"role":"user","content":"{}"}}]}}"#,
        "a".repeat(200 << 10)
    );
    let first = tokio::spawn(gateway.clone().handle(sized(&people[0].1, prompt.clone())));
    tokio::time::timeout(Duration::from_secs(5), async {
        while waiting(&gateway, "engine-finance") < 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    for (_, key) in &people[1..] {
        let refused = tokio::time::timeout(
            Duration::from_secs(5),
            gateway.clone().handle(sized(key, prompt.clone())),
        )
        .await
        .expect("told at once")
        .unwrap();
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(refused.headers()[RETRY_AFTER], "1");
        let body = refused.into_body().collect().await.unwrap().to_bytes();
        let refusal: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(refusal["error"]["code"], "engine_busy");
    }
    assert_eq!(waiting(&gateway, "engine-finance"), 1);
    let held = budget as usize - gateway.body_budget.available_permits();
    assert!(held <= budget as usize / 4, "{held}");
    let victim = tokio::spawn(gateway.clone().handle(sized("l8s-b", prompt.clone())));
    assert_eq!(answered(victim, &engines[1]).await, StatusCode::OK);
    first.abort();
}

#[tokio::test]
async fn an_upload_past_the_largest_body_is_refused_before_its_parts_are_read() {
    let (control, _sessions, engine) = control();
    let (gateway, _engine) = gateway_and_engine(control, engine);
    let upload = |declared: bool, body: Bytes| {
        let request = Request::post("/v1/audio/transcriptions")
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .header(CONTENT_TYPE, "multipart/form-data; boundary=b0");
        let body = if declared {
            Full::new(body).boxed()
        } else {
            BodyExt::boxed(StreamBody::new(stream::iter([Ok::<_, Infallible>(
                Frame::data(body),
            )])))
        };
        request.body(body).unwrap()
    };
    let mut past =
        b"--b0\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\r\n"
            .to_vec();
    past.resize(MAX_BODY + 1, b'a');
    let past = Bytes::from(past);
    // Said up front, refused unread; sent without a length, refused once it passes the bound.
    for declared in [true, false] {
        let response = gateway
            .clone()
            .handle(upload(declared, past.clone()))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::PAYLOAD_TOO_LARGE,
            "{declared}"
        );
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let refusal: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(refusal["error"]["code"], "body_too_large");
    }
}

#[test]
fn every_refusal_after_a_wait_for_a_body_or_the_budget_writes_one_audit_line_naming_its_code() {
    let logged = Captured::default();
    let seen = logged.clone();
    let _logging = log_json(move || seen.clone());
    let mut at = 0;
    let mut check = |code: String, expected: &str| {
        assert_eq!(code, expected);
        forbade_once(&logged, &mut at, expected);
    };
    let paused = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    paused.block_on(async {
        let (control, engines) = world(
            &["finance"],
            &[("alice", "finance", &[KEY]), ("bob", "finance", &["l8s-b"])],
            false,
        );
        let gateway = Arc::new(Gateway::new(
            control,
            "lemonade-key".to_owned(),
            128,
            IDLE,
            1,
        ));
        let stalled = |key: &str| {
            Request::post("/v1/chat/completions")
                .header(AUTHORIZATION, format!("Bearer {key}"))
                .body(Stalled::new(10))
                .unwrap()
        };
        check(
            refusal_code(gateway.clone().handle(stalled(KEY)).await.unwrap()).await,
            "body_timeout",
        );
        // Waiting for the engine's one slot, a request of 64 bytes or more holds alice's
        // share, a quarter, and the whole budget, which it took to read.
        let _running = fill(&gateway, &engines[0], "l8s-b").await;
        let _holder = queue(&gateway, [sized(KEY, LONG_CHAT)]).await;
        check(
            refusal_code(gateway.clone().handle(stalled(KEY)).await.unwrap()).await,
            "user_bodies_busy",
        );
        check(
            refusal_code(gateway.clone().handle(stalled("l8s-b")).await.unwrap()).await,
            "gateway_busy",
        );
    });
}

#[tokio::test(start_paused = true)]
async fn a_gateway_holding_its_byte_budget_says_to_retry_in_1_second() {
    let (control, engines) = world(
        &["finance"],
        &[("alice", "finance", &[KEY]), ("bob", "finance", &["l8s-b"])],
        false,
    );
    let gateway = Arc::new(Gateway::new(
        control,
        "lemonade-key".to_owned(),
        128,
        IDLE,
        1,
    ));
    // Waiting for the engine's one slot, alice's request holds the whole budget it took to read.
    let _running = fill(&gateway, &engines[0], KEY).await;
    let _holder = queue(&gateway, [sized(KEY, LONG_CHAT)]).await;
    let waiting = Request::post("/v1/chat/completions")
        .header(AUTHORIZATION, "Bearer l8s-b")
        .body(Full::new(Bytes::from_static(b"0123456789")))
        .unwrap();
    let (status, after) = retry_after(&gateway, waiting).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(after.as_deref(), Some("1"));
}

#[tokio::test(start_paused = true)]
async fn a_person_reads_at_most_16_bodies_at_once_across_their_keys() {
    let (control, _sessions, _models, _engines) = hosts(2);
    let gateway = Arc::new(Gateway::new(
        control,
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        PARALLEL,
    ));
    let stalled = |key: &str| {
        Request::post("/v1/chat/completions")
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .body(Stalled::new(10))
            .unwrap()
    };
    let reading: Vec<_> = (0..16)
        .map(|n| {
            let key = if n % 2 == 0 { KEY } else { OTHER_KEY };
            tokio::spawn(gateway.clone().handle(stalled(key)))
        })
        .collect();
    tokio::task::yield_now().await;
    let past = gateway.clone().handle(stalled(KEY)).await.unwrap();
    assert_eq!(refusal_code(past).await, "user_bodies_busy");
    for read in reading {
        let timed_out = read.await.unwrap().unwrap();
        assert_eq!(refusal_code(timed_out).await, "body_timeout");
    }
}

#[tokio::test(start_paused = true)]
async fn a_persons_share_stays_while_their_bodies_are_read_and_goes_once_none_is() {
    let (control, _engines) = world(
        &["finance"],
        &[
            ("alice", "finance", &["l8s-a"]),
            ("bob", "finance", &["l8s-b"]),
        ],
        false,
    );
    let gateway = Arc::new(Gateway::new(
        control,
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        PARALLEL,
    ));
    let stalled = |key: &str| {
        Request::post("/v1/chat/completions")
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .body(Stalled::new(10))
            .unwrap()
    };
    let alice = tokio::spawn(gateway.clone().handle(stalled("l8s-a")));
    tokio::task::yield_now().await;
    let bob = tokio::spawn(gateway.clone().handle(stalled("l8s-b")));
    tokio::task::yield_now().await;
    assert_eq!(
        gateway.user_shares.lock().len(),
        2,
        "alice's read holds hers"
    );
    for read in [alice, bob] {
        let timed_out = read.await.unwrap().unwrap();
        assert_eq!(refusal_code(timed_out).await, "body_timeout");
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
    let (control, engines) = world(
        &["finance", "legal"],
        &[
            ("alice", "finance", &["l8s-a"]),
            ("dave", "finance", &["l8s-d"]),
            ("bob", "legal", &["l8s-b"]),
        ],
        false,
    );
    let gateway = Arc::new(
        Gateway::new(control, "lemonade-key".to_owned(), 1 << 20, IDLE, 1)
            .with_waits(HEADERS_TIMEOUT, Duration::from_millis(200)),
    );
    let _finance = fill(&gateway, &engines[0], "l8s-d").await;
    let _legal = fill(&gateway, &engines[1], "l8s-b").await;
    // Alice's 300 KiB prompt, waiting, holds all of finance's quarter of the budget.
    let prompt = format!(
        r#"{{"model":"Qwen3-0.6B","messages":[{{"role":"user","content":"{}"}}]}}"#,
        "a".repeat(300 << 10)
    );
    let alice = queue(&gateway, [sized("l8s-a", prompt)]).await;
    let full = gateway.clone().handle(sized("l8s-d", CHAT)).await.unwrap();
    let body = full.into_body().collect().await.unwrap().to_bytes();
    let refusal: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        refusal["error"]["message"],
        "too many requests are queued for this label's engines; try again shortly"
    );
    let response = gateway.clone().handle(sized("l8s-b", CHAT)).await.unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let refusal: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(refusal["error"]["code"], "engine_busy");
    assert!(
        refusal["error"]["message"]
            .as_str()
            .unwrap()
            .contains("stayed full"),
        "it waited for a slot, in its own label's share: {refusal}"
    );
    // Once nothing waits at finance, its share goes as the next request waits.
    for call in alice {
        let waited = call.await.unwrap().unwrap();
        assert_eq!(refusal_code(waited).await, "engine_busy");
    }
    gateway.clone().handle(sized("l8s-b", CHAT)).await.unwrap();
    assert_eq!(gateway.waiting_shares.lock().len(), 1);
}
