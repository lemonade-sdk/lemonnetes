use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use control::crd::{Class, ModelDeployment, Thinking};
use control::policy::Denial;
use control::{KeyHash, Name};
use http::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER, SET_COOKIE};
use http::{HeaderValue, Request, Response, StatusCode};
use http_body_util::{BodyExt, Empty, Full};
use kube::runtime::watcher;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::task::JoinHandle;

use crate::routes::{LABEL_HEADER, SHOULD_RETRY};
use crate::stream::{PING, PING_EVERY, TAIL};

use super::*;
use crate::harness::*;
use crate::{Body, Config};

const CHATS: &str = "/v1/chat/completions";
const SPEECH: &str = r#"{"model": "Qwen3-0.6B", "input": "hi", "response_format": "wav"}"#;
/// A body each of chat, Messages, and Responses takes.
const ANY: &str = r#"{"model": "Qwen3-0.6B", "input": "hi", "messages": []}"#;
const STREAMED: &str = r#"{"model": "Qwen3-0.6B", "input": "hi", "messages": [], "stream": true}"#;

type Call = JoinHandle<Result<Response<Body>, Infallible>>;

/// Sends `request` through `gateway`, and returns the call and the request as `engine` took it.
async fn through(gateway: &Arc<Gateway>, engine: &Engine, request: Request<Full<Bytes>>) -> (Call, Sent) {
    let call = tokio::spawn(gateway.clone().handle(request));
    (call, engine.take().await)
}

/// Answers `sent` with `body` of `content_type`, written as the gateway reads it.
fn answer_bytes(mut sent: Sent, content_type: &str, body: Bytes) {
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    tokio::spawn(async move {
        sent.socket.write_all(head.as_bytes()).await?;
        sent.socket.write_all(&body).await
    });
}

/// What `body` gives until it ends, and whether it ends cut.
async fn read(mut body: Body) -> (Vec<u8>, bool) {
    let (mut given, mut cut) = (Vec::new(), false);
    while let Some(frame) = body.frame().await {
        match frame {
            Ok(frame) => given.extend_from_slice(&frame.into_data().unwrap_or_default()),
            Err(_) => cut = true,
        }
    }
    (given, cut)
}

#[tokio::test]
async fn a_request_that_waited_for_a_slot_goes_on_with_its_models_sampling_as_it_is_then() {
    let (mut world, engine) = World::alice();
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        ..config()
    });
    let (first, running) = through(&gateway, &engine, post(CHATS, KEY, CHAT)).await;
    let thinking = r#"{"model": "Qwen3-0.6B", "messages": [], "reasoning_effort": "high"}"#;
    let waiting = tokio::spawn(gateway.clone().handle(post(CHATS, KEY, thinking)));
    waits_at(&gateway, "engine-finance").await;
    let mut model = objects(0).2;
    model.spec.thinking = Some(Thinking::Optional);
    let sampling = json!({"temperature": 0.6, "top_k": 20});
    model.spec.thinking_sampling = Some(serde_json::from_value(sampling).unwrap());
    put(&mut world.models, model);
    running.json(r#"{"model": "x", "choices": []}"#).await;
    let first = first.await.unwrap().unwrap();
    first.into_body().collect().await.unwrap();
    let sent = engine.take().await.text;
    assert!(
        sent.contains(r#""chat_template_kwargs":{"enable_thinking":true}"#)
            && sent.contains(r#""temperature":0.6"#)
            && sent.contains(r#""top_k":20"#),
        "{sent}"
    );
    waiting.abort();
}

#[tokio::test]
async fn audio_whose_request_no_longer_passes_at_its_end_is_cut_there() {
    let (mut world, engine) = World::alice();
    let gateway = world.gateway(config());
    let (call, sent) = through(&gateway, &engine, post("/v1/audio/speech", KEY, SPEECH)).await;
    let closed = watcher::Event::Delete(objects(0).1);
    world.sessions.apply_watcher_event(&closed);
    answer_bytes(sent, "audio/wav", Bytes::from(vec![7; 1024]));
    let response = call.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (given, cut) = read(response.into_body()).await;
    assert!(cut, "the answer ended whole");
    assert!(given.len() < 1024, "held back: {}", given.len());
}

#[test]
fn an_answer_ending_after_its_keys_close_is_withheld_unless_sent_and_audited_as_which() {
    let answers = [
        (
            "text/event-stream",
            "data: {\"choices\": [{\"delta\": {\"content\": \"lighthouse\"}}]}\n\ndata: [DONE]\n\n",
            StatusCode::OK,
            "delivered",
        ),
        (
            "application/json",
            r#"{"model": "user.engine-finance", "choices": [{"message": {"content": "lighthouse"}}]}"#,
            StatusCode::UNAUTHORIZED,
            "withheld",
        ),
    ];
    let log = logged(|_| async {
        for (media, answer, status, audited) in answers {
            let (mut world, engine) = World::alice();
            let gateway = world.gateway(config());
            let (call, sent) = through(&gateway, &engine, post(CHATS, KEY, CHAT)).await;
            let closed = watcher::Event::Delete(objects(0).1);
            world.sessions.apply_watcher_event(&closed);
            sent.answer(200, media, answer).await;
            let response = call.await.unwrap().unwrap();
            assert_eq!(response.status(), status, "{audited}");
            let given = response.into_body().collect().await.unwrap().to_bytes();
            let shown = String::from_utf8_lossy(&given).contains("lighthouse");
            assert_eq!(shown, audited == "delivered", "{given:?}");
        }
    });
    let completed: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["fields"]["l8s.action"] == "request_completed")
        .collect();
    assert_eq!(completed.len(), 2, "{log}");
    for (line, (.., audited)) in completed.iter().zip(answers) {
        let fields = &line["fields"];
        assert_eq!(fields["l8s.decision"], "forbid", "{line}");
        assert_eq!(fields["l8s.reason"], "session_closed", "{line}");
        assert_eq!(fields["l8s.answer"], audited, "{line}");
    }
    assert!(!log.contains("lighthouse"), "{log}");
}

#[tokio::test]
async fn an_answer_the_gateway_cant_read_to_strip_ends_as_an_engine_failure_never_relayed() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let duplicated =
        r#"{"model":"x","model":"y","choices":[],"timings":{"cache_n":2092,"prompt_n":1,"prompt_ms":17.0}}"#;
    let events = format!("data: {{\"model\":\"x\",\"choices\":[]}}\n\ndata: {duplicated}\n\ndata: [DONE]\n\n");
    // Longer than the largest JSON answer, as audio may be.
    let long = "x".repeat(MAX_ANSWER + 1);
    for (path, body, media, answer, refused) in [
        (
            CHATS,
            CHAT,
            "application/json",
            duplicated,
            Some("engine_answer_unreadable"),
        ),
        (CHATS, CHAT, "text/event-stream", &events, None),
        (
            "/v1/audio/speech",
            SPEECH,
            "application/json",
            &long,
            Some("engine_answer_truncated"),
        ),
    ] {
        let (call, sent) = through(&gateway, &engine, post(path, KEY, body)).await;
        answer_bytes(sent, media, Bytes::from(answer.to_owned()));
        let response = call.await.unwrap().unwrap();
        let status = response.status();
        let fails_again = response.headers().get(SHOULD_RETRY).cloned();
        let (given, cut) = read(response.into_body()).await;
        let given = String::from_utf8(given).unwrap();
        assert!(!given.contains("cache_n"), "{media}: {given}");
        assert_eq!(cut, refused.is_none(), "{media}: {given}");
        if let Some(code) = refused {
            assert_eq!(status, StatusCode::BAD_GATEWAY, "{code}");
            assert_eq!(fails_again.unwrap(), "false", "{code}");
            let refusal: Value = serde_json::from_str(&given).unwrap();
            assert_eq!(refusal["error"]["code"], code);
        }
    }
}

#[tokio::test]
async fn an_engine_that_doesnt_answer_in_time_is_a_gateway_timeout_in_either_shape() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(Config {
        headers_timeout: Duration::from_millis(100),
        ..config()
    });
    for path in [CHATS, "/v1/messages"] {
        let (call, _silent) = through(&gateway, &engine, post(path, KEY, ANY)).await;
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT, "{path}");
        assert!(response.headers().get(RETRY_AFTER).is_none(), "{path}");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let refusal: Value = serde_json::from_slice(&body).unwrap();
        if path == CHATS {
            assert_eq!(refusal["error"]["code"], "engine_timeout", "{refusal}");
        } else {
            assert_eq!(refusal["error"]["type"], "timeout_error", "{refusal}");
            let message = refusal["error"]["message"].as_str().unwrap();
            assert!(message.starts_with("engine_timeout: "), "{refusal}");
        }
    }
}

#[test]
fn an_engine_that_fails_a_request_gets_the_gateways_own_refusal_and_ends_it_as_failed() {
    let failures = [
        (Some((500, "text/html", "")), 500, "engine_error"),
        (Some((503, "text/plain", "loading")), 503, "engine_error"),
        (Some((401, "text/plain", "")), 502, "engine_misconfigured"),
        (None, 502, "engine_unreachable"),
    ];
    let log = logged(|_| async {
        let (world, engine) = World::alice();
        let gateway = world.gateway(config());
        for (answer, status, code) in failures {
            let (call, sent) = through(&gateway, &engine, post(CHATS, KEY, CHAT)).await;
            match answer {
                Some((status, media, body)) => sent.answer(status, media, body).await,
                None => drop(sent),
            }
            let response = call.await.unwrap().unwrap();
            assert_eq!(response.status(), status, "{code}");
            let typed = &response.headers()[CONTENT_TYPE];
            assert_eq!(typed, "application/json", "{code}");
            let retries = response.headers().contains_key(RETRY_AFTER);
            assert_eq!(retries, status == 503, "{status}");
            let fails_again = response.headers().get(SHOULD_RETRY).map(|v| v.to_str().unwrap());
            let misconfigured = code == "engine_misconfigured";
            assert_eq!(fails_again, misconfigured.then_some("false"), "{code}");
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let refusal: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(refusal["error"]["code"], code, "{refusal}");
            let message = refusal["error"]["message"].as_str().unwrap();
            if code == "engine_error" {
                assert!(message.contains(&status.to_string()), "{refusal}");
            }
        }
    });
    let audits: Vec<Value> = log
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["target"] == "audit")
        .collect();
    let actions: Vec<&Value> = audits.iter().map(|l| &l["fields"]["l8s.action"]).collect();
    let each = ["request_opened", "granted", "request_failed"];
    assert_eq!(actions, each.repeat(failures.len()), "{log}");
    let forbids = audits.iter().any(|l| l["fields"]["l8s.decision"] == "forbid");
    assert!(!forbids, "{log}");
}

#[test]
fn no_prompt_or_answer_reaches_the_gateways_log_at_any_level() {
    let logged = Captured::default();
    let seen = logged.clone();
    let second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || seen.clone())
            .finish(),
    );
    tracing::callsite::rebuild_interest_cache();
    let canary = format!("canary-{}", std::process::id());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (world, engine) = World::alice();
        let gateway = world.gateway(config());
        let json = r#"{"model":"x","choices":[{"message":{"role":"assistant","content":"CANARY"}}]}"#;
        let events = "data: {\"choices\":[{\"delta\":{\"content\":\"CANARY\"}}]}\n\ndata: [DONE]\n\n";
        let unreadable = r#"{"model":"x","model":"y","choices":[],"note":"CANARY"}"#;
        let prompt = r#"{"model": "Qwen3-0.6B", "messages": [{"role": "user", "content": "CANARY"}]}"#;
        for (status, media, answer) in [
            (200, "application/json", json),
            (200, "text/event-stream", events),
            (500, "text/plain", "CANARY"),
            (200, "application/json", unreadable),
        ] {
            let prompt = post(CHATS, KEY, prompt.replace("CANARY", &canary));
            let (call, sent) = through(&gateway, &engine, prompt).await;
            sent.answer(status, media, &answer.replace("CANARY", &canary)).await;
            _ = call.await.unwrap().unwrap().into_body().collect().await;
        }
        // Refused before the engine: a field the operator sets, and a message or a Responses
        // tool llama-server would log whole.
        let operator = r#"{"model": "Qwen3-0.6B", "messages": [], "id_slot": "CANARY"}"#;
        let message = r#"{"model": "Qwen3-0.6B", "messages": [{"content": "CANARY"}]}"#;
        let tool = r#"{"model": "Qwen3-0.6B", "input": "hi", "tools": [{"type": "function", "name": 1, "description": "CANARY"}]}"#;
        for (path, body, code) in [
            (CHATS, operator, "operator_field"),
            (CHATS, message, "invalid_body"),
            ("/v1/responses", tool, "invalid_body"),
        ] {
            let body = body.replace("CANARY", &canary);
            let refused = gateway.clone().handle(post(path, KEY, body));
            let response = tokio::time::timeout(Duration::from_secs(5), refused)
                .await
                .unwrap_or_else(|_| panic!("{code}: the gateway didn't refuse at once"))
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{code}");
            assert_eq!(refusal_code(response).await, code);
        }
    });
    drop(guard);
    drop(second);
    let text = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("request_completed"), "{text}");
    assert!(text.contains("request_refused"), "{text}");
    let leaked: Vec<&str> = text.lines().filter(|l| l.contains(&canary)).collect();
    assert!(leaked.is_empty(), "{leaked:?}");
}

#[tokio::test]
async fn a_request_after_a_streamed_answer_reaches_the_engine_on_a_new_connection() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    // As Lemonade does, each connection stays open after its answer, and takes no second request.
    let mut open = Vec::new();
    for _ in 0..2 {
        let (call, mut sent) = through(&gateway, &engine, post(CHATS, KEY, STREAMED)).await;
        sent.socket
            .write_all(b"HTTP/1.1 200 OK\r\nconnection: keep-alive\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\ne\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
            .await
            .unwrap();
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body, "data: [DONE]\n\n");
        open.push(sent);
    }
}

#[tokio::test]
async fn a_messages_stream_with_its_length_set_goes_on_unsized_with_its_pings() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let answer = "event: message_start\ndata: {\"type\":\"message_start\"}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let (call, mut sent) = through(&gateway, &engine, post("/v1/messages", KEY, STREAMED)).await;
    let lemonade = tokio::spawn(async move {
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n",
            answer.len()
        );
        sent.socket.write_all(head.as_bytes()).await.unwrap();
        // A prefill longer than a ping's interval.
        tokio::time::sleep(PING_EVERY + Duration::from_millis(300)).await;
        sent.socket.write_all(answer.as_bytes()).await.unwrap();
        sent
    });
    let response = call.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(http_body::Body::size_hint(response.body()).exact(), None);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body, [PING, answer.as_bytes()].concat());
    drop(lemonade.await.unwrap());
}

#[tokio::test]
async fn every_streamed_answer_names_only_the_model_the_client_asked_for() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let gguf =
        "/var/lib/lemonade/.cache/huggingface/hub/models--unsloth--Qwen3-0.6B-GGUF/snapshots/1/Qwen3-0.6B-Q4_0.gguf";
    let chat = "data: {\"object\":\"chat.completion.chunk\",\"model\":\"GGUF\",\"system_fingerprint\":\"b1-abc\",\"choices\":[{\"delta\":{\"content\":\"42\"}}]}\n\ndata: [DONE]\n\n";
    let message = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"user.engine-finance\",\"content\":[]}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let response = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"object\":\"response\",\"status\":\"completed\",\"model\":\"GGUF\",\"output\":[]}}\n\ndata: [DONE]\n\n";
    for (path, answer) in [(CHATS, chat), ("/v1/messages", message), ("/v1/responses", response)] {
        let answer = answer.replace("GGUF", gguf);
        let (call, mut sent) = through(&gateway, &engine, post(path, KEY, STREAMED)).await;
        // Split inside the model's name, as an engine's writes may be.
        let (first, second) = answer.split_at(answer.find("\"model\"").unwrap() + 12);
        let chunked = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{first}\r\n{:x}\r\n{second}\r\n0\r\n\r\n",
            first.len(),
            second.len()
        );
        sent.socket.write_all(chunked.as_bytes()).await.unwrap();
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let expected = answer
            .replace(gguf, "Qwen3-0.6B")
            .replace("user.engine-finance", "Qwen3-0.6B");
        assert_eq!(String::from_utf8_lossy(&body), expected, "{path}");
    }
}

#[tokio::test]
async fn a_messages_request_keyed_by_x_api_key_reaches_its_engine_as_it_came() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let body = json!({
        "model": "Qwen3-0.6B",
        "max_tokens": 32,
        "metadata": {"user_id": "alice"},
        "system": [{"type": "text", "text": "Be brief.", "cache_control": {"type": "ephemeral"}}],
        "messages": [{"role": "user", "content": "What is 7 times 6?"}]
    });
    let models = Request::get("/v1/models").header("x-api-key", KEY);
    let (status, _) = called(&gateway, models.body(Empty::<Bytes>::new()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    let mut request = post("/v1/messages", KEY, body.to_string());
    let headers = request.headers_mut();
    headers.remove(AUTHORIZATION);
    headers.insert("x-api-key", HeaderValue::from_static(KEY));
    headers.insert(
        LABEL_HEADER,
        HeaderValue::from_static(r#"{"version":1,"confidentiality":[],"integrity":"untrusted"}"#),
    );
    let (call, mut sent) = through(&gateway, &engine, request).await;
    let text = &sent.text;
    assert!(text.starts_with("POST /v1/messages HTTP/1.1"), "{text}");
    let head = &text[..text.find("\r\n\r\n").unwrap()];
    let headers: BTreeMap<String, &str> = head
        .lines()
        .skip(1)
        .map(|line| {
            let (name, value) = line.split_once(':').unwrap();
            (name.to_ascii_lowercase(), value.trim())
        })
        .collect();
    assert_eq!(
        headers.keys().map(String::as_str).collect::<Vec<_>>(),
        ["accept", "authorization", "content-length", "content-type", "host"],
        "{head}"
    );
    assert_eq!(headers["authorization"], "Bearer lemonade-key");
    let (start, end) = (text.find('{').unwrap(), text.rfind('}').unwrap());
    let forwarded: Value = serde_json::from_str(&text[start..=end]).unwrap();
    let mut expected = body.clone();
    expected["model"] = json!("user.engine-finance");
    assert_eq!(forwarded, expected);
    let answer = r#"{"type": "message", "model": "user.engine-finance", "content": [{"type": "text", "text": "42"}]}"#;
    let reply = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nl8s-label: {{\"forged\":1}}\r\nset-cookie: session=engine\r\ncontent-length: {}\r\n\r\n{answer}",
        answer.len()
    );
    sent.socket.write_all(reply.as_bytes()).await.unwrap();
    let response = call.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let labels: Vec<Value> = response
        .headers()
        .get_all(LABEL_HEADER)
        .iter()
        .map(|value| serde_json::from_slice(value.as_bytes()).unwrap())
        .collect();
    assert_eq!(
        labels,
        [json!({"version": 1, "confidentiality": ["finance"], "integrity": "untrusted"})]
    );
    assert!(!response.headers().contains_key(SET_COOKIE));
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let answer: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(answer["model"], "Qwen3-0.6B");
    assert_eq!(answer["content"][0]["text"], "42");
}

#[tokio::test]
async fn the_other_engines_routes_reach_the_engine_and_answer_as_it_does() {
    let (mut world, engine) = World::alice();
    // A model whose thinking is optional, whose sampling only chat and Responses bodies take.
    let mut model = objects(0).2;
    model.spec.thinking = Some(Thinking::Optional);
    put(&mut world.models, model);
    let gateway = world.gateway(config());
    let form = "--b0\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nQwen3-0.6B\r\n--b0\r\nContent-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\n\r\nRIFF\r\n--b0--\r\n";
    let formed: &[u8] = b"--b0\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nuser.engine-finance\r\n--b0\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: application/octet-stream\r\n\r\nRIFF\r\n--b0--\r\n";
    let transcript: &[u8] = br#"{"model": "user.engine-finance", "text": "a transcript that reads as JSON"}"#;
    // Bytes that read as JSON, past the largest JSON answer.
    let mut audio = b"\x00\x01\xff{\"model\"".to_vec();
    audio.resize(MAX_ANSWER + (1 << 20), 7);
    let (key, denied) = (KeyHash::of(KEY), Some(Denial::UnknownRequest));
    for (id, (path, content_type, body, sent, answer_type, answer, given)) in [
        (
            "/v1/embeddings",
            "application/json",
            r#"{"model": "Qwen3-0.6B", "input": ["a"]}"#.as_bytes(),
            r#"{"model":"user.engine-finance","input":["a"]}"#.as_bytes(),
            "application/json",
            r#"{"object":"list","model":"user.engine-finance","data":[]}"#.as_bytes(),
            r#"{"object":"list","model":"Qwen3-0.6B","data":[]}"#.as_bytes(),
        ),
        (
            "/v1/audio/transcriptions",
            "multipart/form-data; boundary=b0",
            form.as_bytes(),
            formed,
            "application/json",
            br#"{"text":"hi"}"#,
            br#"{"text":"hi"}"#,
        ),
        (
            "/v1/audio/transcriptions",
            "multipart/form-data; boundary=b0",
            form.as_bytes(),
            formed,
            "text/plain",
            transcript,
            transcript,
        ),
        (
            "/v1/audio/speech",
            "application/json",
            br#"{"model": "Qwen3-0.6B", "input": "hi", "response_format": "pcm"}"#,
            br#"{"model":"user.engine-finance","input":"hi","response_format":"pcm"}"#,
            "audio/l16;rate=24000",
            &audio,
            &audio,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut request = post(path, KEY, Bytes::copy_from_slice(body));
        let typed = HeaderValue::from_static(content_type);
        request.headers_mut().insert(CONTENT_TYPE, typed);
        let (call, taken) = through(&gateway, &engine, request).await;
        let text = &taken.text;
        assert!(text.starts_with(&format!("POST {path} HTTP/1.1")), "{text}");
        let typed = format!("content-type: {content_type}\r\n");
        assert!(text.to_lowercase().contains(&typed), "{text}");
        let length = format!("content-length: {}\r\n", sent.len());
        assert!(text.to_lowercase().contains(&length), "{text}");
        let (_, rest) = text.split_once("\r\n\r\n").unwrap();
        assert_eq!(&rest.as_bytes()[..sent.len()], sent, "{path}");
        answer_bytes(taken, answer_type, Bytes::copy_from_slice(answer));
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()[CONTENT_TYPE], answer_type, "{path}");
        assert!(response.headers().contains_key(LABEL_HEADER), "{path}");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert!(body == given, "{path}: {} bytes", body.len());
        let ended = world.control.fail_request(&key, id as u64, None);
        assert_eq!(ended.unwrap_err().denial, denied, "{path}: completed at its end");
    }
}

#[test]
fn a_request_still_open_when_the_runtime_stops_is_audited_before_the_log_closes() {
    let captured = Captured::default();
    let (writer, flush) = tracing_appender::non_blocking::NonBlockingBuilder::default()
        .lossy(false)
        .finish(captured.clone());
    let _logging = log_json(writer);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (world, _engine) = runtime.block_on(async { World::alice() });
    let model = Name::new("Qwen3-0.6B").unwrap();
    let opened = world.control.open_request(
        &KeyHash::of(KEY),
        TraceId::random(),
        Some(&model),
        None,
        Class::default(),
    );
    let guard = Opened {
        control: world.control.clone(),
        key: KeyHash::of(KEY),
        request: opened.unwrap().request,
        open: true,
    };
    crate::run_to_end(runtime, flush, async move {
        tokio::spawn(async move {
            let _held = guard;
            std::future::pending::<()>().await;
        });
    });
    let logged = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(logged.contains("request_failed"), "{logged}");
}

#[tokio::test]
async fn an_engines_slot_comes_back_once_its_engine_ends_and_at_most_its_tail_waits_unread() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let (call, sent) = through(&gateway, &engine, post(CHATS, KEY, STREAMED)).await;
    let answer = "data: {\"choices\": [{\"delta\": {\"content\": \"4\"}}]}\n\ndata: [DONE]\n\n";
    sent.answer(200, "text/event-stream", answer).await;
    let _unread = call.await.unwrap().unwrap();
    slots_back(&gateway).await;
    let (call, sent) = through(&gateway, &engine, post("/v1/responses", KEY, STREAMED)).await;
    // A Responses stream's last event repeats the whole answer, on one line.
    let completed = format!(
        "data: {{\"type\":\"response.completed\",\"response\":{{\"output_text\":\"{}\"}}}}\n\ndata: [DONE]\n\n",
        "a".repeat(4 * TAIL)
    );
    sent.answer(200, "text/event-stream", &completed).await;
    let mut unread = call.await.unwrap().unwrap().into_body();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        running(&gateway),
        1,
        "the slot came back with {} bytes unread",
        completed.len()
    );
    let mut read = 0;
    while let Some(frame) = unread.frame().await {
        let data = frame.unwrap().into_data().unwrap();
        assert!(data.len() <= TAIL, "a piece of {} bytes", data.len());
        read += data.len();
    }
    assert!(read >= completed.len() - 64, "{read}");
    slots_back(&gateway).await;
}

/// The requests engine-finance runs.
fn running(gateway: &Gateway) -> usize {
    let loads = gateway.queue.loads();
    loads.get("engine-finance").map_or(0, |(running, _)| *running)
}

/// Waits up to 5 s for all of engine-finance's slots to come back.
async fn slots_back(gateway: &Gateway) {
    for _ in 0..500 {
        if running(gateway) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(running(gateway), 0, "the slot is held");
}

#[test]
fn a_streamed_answer_that_errs_or_ends_short_reaches_its_client_as_sent_and_ends_failed() {
    // As Lemonade ends a stream when it stops, its watchdog resets, or llama-server refuses it.
    let stopped = "data: {\"choices\":[{\"delta\":{\"content\":\"4\"}}]}\n\ndata: {\"error\":{\"code\":503,\"message\":\"server is shutting down\",\"type\":\"unavailable_error\"}}\n\ndata: [DONE]\n\n";
    let unsupported = "data: {\"error\":{\"code\":400,\"message\":\"unsupported content[].type\",\"status_code\":400,\"type\":\"invalid_request_error\"}}\n\n";
    let failed =
        "data: {\"error\":{\"code\":500,\"message\":\"failed\",\"type\":\"server_error\"}}\n\ndata: [DONE]\n\n";
    let unresponsive = "event: error\ndata: {\"error\":{\"message\":\"llama-server was unresponsive\",\"type\":\"api_error\"},\"type\":\"error\"}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let shutting_down = "event: error\ndata: {\"type\":\"error\",\"code\":\"server_error\",\"message\":\"server is shutting down\"}\n\ndata: [DONE]\n\n";
    let response_failed = "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"server_error\",\"message\":\"failed\"}}}\n\n";
    let then_completed = format!(
        "{response_failed}event: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"error\":null}}}}\n\n"
    );
    // And as an engine ends one cleanly before its last event.
    let chat_delta = "data: {\"choices\":[{\"delta\":{\"content\":\"4\"}}]}\n\n";
    let messages_delta = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"4\"}}\n\n";
    let responses_delta =
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"4\"}\n\n";
    let answers = [
        (CHATS, 200, stopped, Some("unavailable_error")),
        (CHATS, 200, unsupported, Some("invalid_request_error")),
        (CHATS, 500, failed, Some("server_error")),
        ("/v1/messages", 200, unresponsive, Some("api_error")),
        ("/v1/responses", 200, shutting_down, Some("server_error")),
        ("/v1/responses", 200, &then_completed, Some("server_error")),
        ("/v1/responses", 200, response_failed, Some("server_error")),
        (CHATS, 200, chat_delta, None),
        ("/v1/messages", 200, messages_delta, None),
        ("/v1/responses", 200, responses_delta, None),
    ];
    let log = logged(|_| async {
        let (world, engine) = World::alice();
        let gateway = world.gateway(config());
        for (path, status, answer, kind) in answers {
            let (call, sent) = through(&gateway, &engine, post(path, KEY, STREAMED)).await;
            sent.answer(status, "text/event-stream", answer).await;
            let response = call.await.unwrap().unwrap();
            assert_eq!(response.status(), status, "{path}");
            let (given, cut) = read(response.into_body()).await;
            let given = String::from_utf8_lossy(&given).replace(std::str::from_utf8(PING).unwrap(), "");
            assert_eq!(given, answer, "{path}");
            assert_eq!(cut, kind.is_none(), "{path}: cut, though {answer}");
        }
    });
    let ended: Vec<(Value, Value)> = log
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .map(|l| (l["fields"]["l8s.action"].clone(), l["fields"]["error.type"].clone()))
        .filter(|(action, _)| action == "request_completed" || action == "request_failed")
        .collect();
    let expected: Vec<(Value, Value)> = answers
        .iter()
        .map(|(.., kind)| (json!("request_failed"), json!(kind)))
        .collect();
    assert_eq!(ended, expected, "{log}");
}

/// A chat through `gateway`, as the engine that took it first got it, with that engine's index.
async fn on_one_of_two(gateway: &Arc<Gateway>, engines: &[Engine], key: &str) -> (Call, Sent, usize) {
    let call = tokio::spawn(gateway.clone().handle(post(CHATS, key, CHAT)));
    let (sent, on) = tokio::select! {
        sent = engines[0].take() => (sent, 0),
        sent = engines[1].take() => (sent, 1),
    };
    (call, sent, on)
}

async fn answered(call: Call, sent: Sent) {
    sent.json(r#"{"model": "x", "choices": []}"#).await;
    assert_eq!(call.await.unwrap().unwrap().status(), StatusCode::OK);
}

#[tokio::test]
async fn a_request_whose_engine_dies_before_it_answers_goes_to_another_once() {
    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n";
    for (begins, second_dies) in [
        (String::new(), false),
        (head.to_owned(), false),
        (format!("{head}: ping\n\n: ping\n\n"), false),
        (String::new(), true),
    ] {
        let (world, engines) = World::hosts(2);
        let gateway = world.gateway(Config {
            engine_parallel: 1,
            ..config()
        });
        let (call, mut first, on) = on_one_of_two(&gateway, &engines, KEY).await;
        first.socket.write_all(begins.as_bytes()).await.unwrap();
        drop(first);
        let other = &engines[1 - on];
        let second = other.take().await;
        let named = second.text.contains(r#""model":"user.engine-finance"#);
        assert!(named, "{}", second.text);
        if second_dies {
            drop(second);
            let response = call.await.unwrap().unwrap();
            assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
            assert_eq!(refusal_code(response).await, "engine_unreachable");
        } else {
            answered(call, second).await;
            // The next goes past the failed engine, though it's as idle as the other.
            let (next, sent, took) = on_one_of_two(&gateway, &engines, OTHER_KEY).await;
            assert_eq!(took, 1 - on, "it went to the failed engine");
            answered(next, sent).await;
        }
    }
}

#[tokio::test]
async fn a_moved_request_waits_for_another_engine_past_the_time_its_own_is_passed_over() {
    let (world, engines) = World::hosts(2);
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        ..config()
    });
    let (call, first, on) = on_one_of_two(&gateway, &engines, KEY).await;
    let other = vec![["engine-finance-1", "engine-finance"][on].to_owned()];
    let ticket = gateway.queue.join(Class::Interactive, other, None, false, None);
    let busy = ticket.unwrap().try_slot().unwrap();
    drop(first);
    // Its engine is offered again after 2 s, and it stays where it is.
    let back = tokio::time::timeout(Duration::from_secs(3), engines[on].take()).await;
    assert!(back.is_err(), "it went back to the engine that failed it");
    drop(busy);
    answered(call, engines[1 - on].take().await).await;
}

#[tokio::test]
async fn a_request_whose_engine_dies_or_is_lost_within_its_json_answer_goes_to_another() {
    let short = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 99\r\n\r\n{\"model\":";
    let error = r#"{"error": {"message": "m", "type": "backend_error"}}"#;
    let lost = format!(
        "HTTP/1.1 500 Internal Server Error\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{error}",
        error.len()
    );
    for begins in [short, &lost] {
        let (world, engines) = World::hosts(2);
        let gateway = world.gateway(config());
        let (call, mut first, on) = on_one_of_two(&gateway, &engines, KEY).await;
        first.socket.write_all(begins.as_bytes()).await.unwrap();
        drop(first);
        answered(call, engines[1 - on].take().await).await;
    }
}

#[tokio::test]
async fn a_request_moves_to_an_engine_that_wasnt_ready_when_it_opened() {
    let (mut world, engines) = World::hosts(2);
    let first = objects(0).3;
    world
        .deployments
        .apply_watcher_event(&watcher::Event::Delete(first.clone()));
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        ..config()
    });
    let taken = || {
        let engine = vec!["engine-finance-1".to_owned()];
        let ticket = gateway.queue.join(Class::Interactive, engine, None, false, None);
        ticket.unwrap().try_slot().unwrap()
    };
    let busy = taken();
    let call = tokio::spawn(gateway.clone().handle(post(CHATS, KEY, CHAT)));
    waits_at(&gateway, "engine-finance-1").await;
    put(&mut world.deployments, first.clone());
    world
        .control
        .observe::<ModelDeployment>(&Ok(watcher::Event::Apply(first)));
    let sent = engines[0].take().await;
    drop(busy);
    drop(sent);
    answered(call, engines[1].take().await).await;
}

#[tokio::test]
async fn a_request_its_own_engine_fails_moves_to_one_that_got_ready_while_it_waited() {
    let (mut world, engines) = World::hosts(2);
    let first = objects(0).3;
    world
        .deployments
        .apply_watcher_event(&watcher::Event::Delete(first.clone()));
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        ..config()
    });
    let taken = |engine: &str| {
        let ticket = gateway
            .queue
            .join(Class::Interactive, vec![engine.to_owned()], None, false, None);
        ticket.unwrap().try_slot().unwrap()
    };
    let (busy, busy_first) = (taken("engine-finance-1"), taken("engine-finance"));
    let call = tokio::spawn(gateway.clone().handle(post(CHATS, KEY, CHAT)));
    waits_at(&gateway, "engine-finance-1").await;
    put(&mut world.deployments, first.clone());
    world
        .control
        .observe::<ModelDeployment>(&Ok(watcher::Event::Apply(first)));
    drop(busy);
    let sent = engines[1].take().await;
    drop(busy_first);
    drop(sent);
    answered(call, engines[0].take().await).await;
}

#[tokio::test]
async fn an_engine_lost_in_its_json_answer_is_passed_over_before_its_slot_goes_to_the_next() {
    let error = r#"{"error": {"message": "m", "type": "backend_error"}}"#;
    let (world, engines) = World::hosts(3);
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        ..config()
    });
    let third = gateway.queue.join(
        Class::Interactive,
        vec!["engine-finance-2".to_owned()],
        None,
        false,
        None,
    );
    let busy = third.unwrap().try_slot().unwrap();
    let (call, first, on) = on_one_of_two(&gateway, &engines, KEY).await;
    drop(first);
    let moved_to = &engines[1 - on];
    let second = moved_to.take().await;
    let next = tokio::spawn(gateway.clone().handle(post(CHATS, OTHER_KEY, CHAT)));
    tokio::time::timeout(Duration::from_secs(5), async {
        while gateway
            .queue
            .loads()
            .values()
            .map(|(_, waiting)| waiting)
            .sum::<usize>()
            < 1
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the next request waited");
    second.answer(500, "application/json", error).await;
    call.await.unwrap().unwrap();
    let back = tokio::time::timeout(Duration::from_millis(500), moved_to.take()).await;
    assert!(back.is_err(), "the next request went to the engine that was just lost");
    drop(busy);
    answered(next, engines[2].take().await).await;
}

#[tokio::test]
async fn a_moved_request_keeps_its_turn_over_one_its_engine_failing_frees_from_that_engines_cache() {
    let (world, engines) = World::hosts(2);
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        ..config()
    });
    let named = |i: usize| ["engine-finance", "engine-finance-1"][i].to_owned();
    let (call, sent, on) = on_one_of_two(&gateway, &engines, OTHER_KEY).await;
    answered(call, sent).await;
    let other = gateway
        .queue
        .join(Class::Interactive, vec![named(1 - on)], None, false, None);
    let busy = other.unwrap().try_slot().unwrap();
    let moved = tokio::spawn(gateway.clone().handle(post(CHATS, KEY, LONG_CHAT)));
    let first = engines[on].take().await;
    let cached = tokio::spawn(gateway.clone().handle(post(CHATS, OTHER_KEY, CHAT)));
    waits_at(&gateway, &named(on)).await;
    drop(busy);
    drop(first);
    let next = engines[1 - on].take().await;
    assert!(
        next.text.contains("hello"),
        "the request its cache engine freed went first: {}",
        next.text
    );
    answered(moved, next).await;
    answered(cached, engines[1 - on].take().await).await;
}

#[tokio::test]
async fn a_request_whose_answer_began_isnt_sent_again_when_its_engine_dies() {
    let began = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"4\"}}]}\n\n";
    let (world, engines) = World::hosts(2);
    let gateway = world.gateway(config());
    let (call, mut first, on) = on_one_of_two(&gateway, &engines, KEY).await;
    first.socket.write_all(began.as_bytes()).await.unwrap();
    let response = call.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    drop(first);
    let (given, cut) = read(response.into_body()).await;
    let given = String::from_utf8_lossy(&given);
    assert!(given.contains(r#""content":"4""#) && cut, "{given}");
    let again = tokio::time::timeout(Duration::from_secs(1), engines[1 - on].take()).await;
    assert!(again.is_err(), "it was sent again after its answer began");
}

#[tokio::test]
async fn an_engine_lost_after_its_answer_began_is_passed_over() {
    let lost = "data: {\"choices\":[{\"delta\":{\"content\":\"4\"}}]}\n\ndata: {\"error\":{\"type\":\"backend_error\"}}\n\ndata: [DONE]\n\n";
    let (world, engines) = World::hosts(2);
    let gateway = world.gateway(config());
    let (call, sent, on) = on_one_of_two(&gateway, &engines, KEY).await;
    sent.answer(200, "text/event-stream", lost).await;
    read(call.await.unwrap().unwrap().into_body()).await;
    let (next, sent, took) = on_one_of_two(&gateway, &engines, KEY).await;
    assert_eq!(took, 1 - on, "its session went back to the lost engine");
    answered(next, sent).await;
}

/// Two replicas of alice's model, engine-finance and engine-finance-1, with a slot each.
fn replicas() -> (World, Vec<Engine>) {
    let (mut world, engines) = World::hosts(2);
    for (i, engine) in engines.iter().enumerate() {
        let (_, _, mut model, mut deployment, _, _) = objects(engine.port());
        model.spec.engine = control::crd::EngineKind::Replica;
        model.spec.routes = Some(vec![CHATS.to_owned()]);
        deployment.spec.slots = Some(1);
        if i > 0 {
            deployment.metadata = meta(&format!("engine-finance-{i}"));
            deployment.spec.node_name = format!("node-{i}");
            deployment.spec.engine_service_name = format!("lemonade-lemonade-{i}");
        }
        put(&mut world.models, model);
        put(&mut world.deployments, deployment);
    }
    (world, engines)
}

#[tokio::test]
async fn a_replica_that_fails_before_it_answers_passes_its_request_on_and_is_passed_over() {
    let (world, engines) = replicas();
    let gateway = world.gateway(config());
    let (call, first, on) = on_one_of_two(&gateway, &engines, KEY).await;
    drop(first);
    let second = tokio::time::timeout(Duration::from_secs(5), engines[1 - on].take())
        .await
        .expect("the request went to the other replica");
    // Plasm's front, on Python's standard library, reads a body by its length alone.
    let text = second.text.to_ascii_lowercase();
    assert!(text.contains("content-length: "), "{}", second.text);
    assert!(!text.contains("transfer-encoding"), "{}", second.text);
    let failed = ["engine-finance", "engine-finance-1"][on];
    assert!(gateway.queue.suspects(failed), "{failed} isn't passed over");
    answered(call, second).await;
}

#[tokio::test]
async fn a_replica_that_fails_before_it_answers_is_passed_over_before_its_slot_goes_to_a_waiting_request() {
    let (world, engines) = replicas();
    let gateway = world.gateway(config());
    // Each replica's one slot taken, then a request waiting for either.
    let (first, failing, on) = on_one_of_two(&gateway, &engines, KEY).await;
    let other = tokio::spawn(gateway.clone().handle(post(CHATS, KEY, CHAT)));
    let busy = engines[1 - on].take().await;
    let waiting = tokio::spawn(gateway.clone().handle(post(CHATS, OTHER_KEY, CHAT)));
    waits_at(&gateway, ["engine-finance", "engine-finance-1"][on]).await;
    drop(failing);
    // The failed replica gets neither the moved request nor the waiting one.
    let again = tokio::time::timeout(Duration::from_secs(1), engines[on].take()).await;
    assert!(again.is_err(), "a request went to the replica that just failed");
    answered(other, busy).await;
    let next = engines[1 - on].take().await;
    let then = engines[1 - on].take();
    answered_either(first, waiting, next, then).await;
}

/// `a` and `b` each answered, by the two requests the engine takes next.
async fn answered_either(a: Call, b: Call, first: Sent, then: impl std::future::Future<Output = Sent>) {
    first.json(r#"{"model": "x", "choices": []}"#).await;
    then.await.json(r#"{"model": "x", "choices": []}"#).await;
    assert_eq!(a.await.unwrap().unwrap().status(), StatusCode::OK);
    assert_eq!(b.await.unwrap().unwrap().status(), StatusCode::OK);
}

#[tokio::test]
async fn a_replica_that_fails_after_its_answer_began_isnt_sent_the_request_again() {
    let began = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"4\"}}]}\n\n";
    let (world, engines) = replicas();
    let gateway = world.gateway(config());
    let (call, mut first, on) = on_one_of_two(&gateway, &engines, KEY).await;
    first.socket.write_all(began.as_bytes()).await.unwrap();
    let response = call.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    drop(first);
    let (given, cut) = read(response.into_body()).await;
    let given = String::from_utf8_lossy(&given);
    assert!(given.contains(r#""content":"4""#) && cut, "{given}");
    let again = tokio::time::timeout(Duration::from_secs(1), engines[1 - on].take()).await;
    assert!(again.is_err(), "it was sent again after its answer began");
}

#[tokio::test]
async fn a_codex_namespace_tool_reaches_the_engine_flat_and_its_call_comes_back_namespaced() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let tools = r#"[{"type":"namespace","name":"mcp__l8s","tools":[{"type":"function","name":"run_code","parameters":{"type":"object"}}]}]"#;
    let call = |name: &str| {
        format!(r#"{{"type":"function_call","id":"fc_1","call_id":"c1","name":"{name}","arguments":"{{}}"}}"#)
    };
    let (flat, back) = (
        call("mcp__l8s__run_code"),
        r#""name":"run_code","arguments":"{}","namespace":"mcp__l8s""#,
    );
    let json = format!(r#"{{"id":"resp_1","object":"response","model":"x","output":[{flat}]}}"#);
    let events = format!(
        "event: response.output_item.done\ndata: {{\"type\":\"response.output_item.done\",\"item\":{flat}}}\n\nevent: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_1\",\"model\":\"x\",\"output\":[{flat}]}}}}\n\n"
    );
    for (stream, media, answer) in [(false, "application/json", json), (true, "text/event-stream", events)] {
        let body = format!(r#"{{"model":"Qwen3-0.6B","input":"run it","stream":{stream},"tools":{tools}}}"#);
        let (call, sent) = through(&gateway, &engine, post("/v1/responses", KEY, body)).await;
        assert!(sent.text.contains(r#""name":"mcp__l8s__run_code""#), "{}", sent.text);
        assert!(!sent.text.contains("namespace"), "{}", sent.text);
        sent.answer(200, media, &answer).await;
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{media}");
        let given = response.into_body().collect().await.unwrap().to_bytes();
        let given = String::from_utf8(given.to_vec()).unwrap();
        assert_eq!(given.matches(back).count(), if stream { 2 } else { 1 }, "{given}");
        assert!(!given.contains("mcp__l8s__run_code"), "{given}");
    }
}

#[tokio::test]
async fn a_streams_namespace_names_hold_their_share_of_the_body_budget_until_it_ends() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let full = gateway.body_budget.available_permits();
    let functions: Vec<String> = (0..1000)
        .map(|i| format!(r#"{{"type":"function","name":"run_code_{i:0>40}"}}"#))
        .collect();
    let tools = format!(
        r#"[{{"type":"namespace","name":"mcp__l8s","tools":[{}]}}]"#,
        functions.join(",")
    );
    let body = format!(r#"{{"model":"Qwen3-0.6B","input":"run it","stream":true,"tools":{tools}}}"#);
    let (call, mut sent) = through(&gateway, &engine, post("/v1/responses", KEY, body)).await;
    sent.socket
        .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
        .await
        .unwrap();
    let response = call.await.unwrap().unwrap();
    let held = full - gateway.body_budget.available_permits();
    // Each name kept three ways, so an answer's calls go back as the client named them.
    assert!(held > 1000 * 3 * 40, "{held} bytes held while the stream runs");
    sent.socket
        .write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n")
        .await
        .unwrap();
    response.into_body().collect().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        gateway.body_budget.available_permits(),
        full,
        "given back once it ended"
    );
}

#[tokio::test]
async fn a_queued_requests_namespace_names_count_toward_its_labels_waiting_share() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        ..config()
    });
    let functions: Vec<String> = (0..1000)
        .map(|i| format!(r#"{{"type":"function","name":"run_code_{i:0>40}"}}"#))
        .collect();
    let tools = format!(
        r#"[{{"type":"namespace","name":"mcp__l8s","tools":[{}]}}]"#,
        functions.join(",")
    );
    let body = format!(r#"{{"model":"Qwen3-0.6B","input":"run it","tools":{tools}}}"#);
    let (first, running) = through(&gateway, &engine, post(CHATS, KEY, CHAT)).await;
    let waiting = tokio::spawn(gateway.clone().handle(post("/v1/responses", KEY, body.clone())));
    waits_at(&gateway, "engine-finance").await;
    let share = (ROOMY / crate::budget::WAITING_SHARE) as usize;
    let held: usize = gateway
        .waiting_shares
        .lock()
        .values()
        .map(|s| share - s.available_permits())
        .sum();
    // The names alone, each kept three ways, past what its body takes.
    assert!(
        held > body.len() + 1000 * 3 * 40,
        "{held} bytes of the label's share for a {}-byte body",
        body.len()
    );
    running.json(r#"{"model": "x", "choices": []}"#).await;
    first.await.unwrap().unwrap().into_body().collect().await.unwrap();
    waiting.abort();
}

#[tokio::test]
async fn a_body_its_namespaces_lengthen_holds_the_budget_for_what_it_sends() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(Config {
        engine_parallel: 1,
        ..config()
    });
    let full = gateway.body_budget.available_permits();
    // A long namespace name and short tool names: each tool grows by the namespace's 66 bytes.
    let functions: Vec<String> = (0..2000)
        .map(|i| format!(r#"{{"type":"function","name":"f{i}"}}"#))
        .collect();
    let namespace = "n".repeat(64);
    let tools = format!(
        r#"[{{"type":"namespace","name":"{namespace}","tools":[{}]}}]"#,
        functions.join(",")
    );
    let body = format!(r#"{{"model":"Qwen3-0.6B","input":"run it","tools":{tools}}}"#);
    let names = crate::fields::check(Route::Responses, body.as_bytes())
        .unwrap()
        .namespaced
        .bytes();
    let sent = 2000 * (64 + 2) + body.len();
    let (first, running) = through(&gateway, &engine, post(CHATS, KEY, CHAT)).await;
    let waiting = tokio::spawn(gateway.clone().handle(post("/v1/responses", KEY, body.clone())));
    waits_at(&gateway, "engine-finance").await;
    let held = full - gateway.body_budget.available_permits();
    let read = body.len();
    assert!(
        held >= sent + names,
        "{held} bytes held for {sent} to send and {names} of names, read {read}"
    );
    running.json(r#"{"model": "x", "choices": []}"#).await;
    first.await.unwrap().unwrap().into_body().collect().await.unwrap();
    waiting.abort();
}
