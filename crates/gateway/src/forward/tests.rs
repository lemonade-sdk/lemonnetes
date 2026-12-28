use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use control::crd::{Sampling, Thinking};
use control::policy::Denial;
use control::{KeyHash, Name};
use http::header::{AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER, SET_COOKIE};
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Empty, Full};
use kube::runtime::watcher;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::routes::LABEL_HEADER;
use crate::stream::{PING, PING_EVERY, TAIL};

use super::*;
use crate::Config;
use crate::harness::*;

#[tokio::test]
async fn a_request_whose_client_leaves_before_the_engine_answers_is_ended() {
    let (control, _sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control.clone(), engine);
    let request = Request::post("/v1/chat/completions")
        .header(AUTHORIZATION, format!("Bearer {KEY}"))
        .body(Full::new(Bytes::from_static(
            br#"{"model": "Qwen3-0.6B", "messages": []}"#,
        )))
        .unwrap();
    let call = tokio::spawn(gateway.handle(request));
    let (_silent, _) = engine.accept().await.unwrap();
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    assert_eq!(
        control
            .fail_request(&KeyHash::of(KEY), 0, None)
            .unwrap_err()
            .denial,
        Some(Denial::UnknownRequest)
    );
}

#[tokio::test]
async fn a_request_that_waited_for_a_slot_goes_on_with_its_models_sampling_as_it_is_then() {
    let (control, _sessions, mut models, mut engines) = hosts(1);
    let engine = tokio::net::TcpListener::from_std(engines.remove(0)).unwrap();
    let gateway = Arc::new(Gateway::new(
        control,
        Config {
            engine_parallel: 1,
            ..config()
        },
    ));
    let chat = |body: &'static str| {
        tokio::spawn(
            gateway.clone().handle(
                Request::post("/v1/chat/completions")
                    .header(AUTHORIZATION, format!("Bearer {KEY}"))
                    .body(Full::new(Bytes::from_static(body.as_bytes())))
                    .unwrap(),
            ),
        )
    };
    let first = chat(r#"{"model": "Qwen3-0.6B", "messages": []}"#);
    let (mut running, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept())
        .await
        .expect("the request reached the engine")
        .unwrap();
    received(&mut running).await;
    let waiting = chat(r#"{"model": "Qwen3-0.6B", "messages": [], "reasoning_effort": "high"}"#);
    tokio::time::sleep(Duration::from_millis(200)).await;
    // While it waits, the operator makes the model's thinking optional, with sampling for each mode.
    let (_, _, mut model, _, _, _) = objects(0);
    model.spec.thinking = Some(Thinking::Optional);
    model.spec.thinking_sampling = Some(Sampling {
        temperature: Some(0.6),
        top_p: None,
        top_k: Some(20),
        min_p: None,
        presence_penalty: None,
    });
    put(&mut models, model);
    let answer = r#"{"model": "x", "choices": []}"#;
    running
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{answer}",
                answer.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let response = first.await.unwrap().unwrap();
    response.into_body().collect().await.unwrap();
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept())
        .await
        .expect("the request reached the engine")
        .unwrap();
    let sent = received(&mut socket).await;
    assert!(
        sent.contains(r#""chat_template_kwargs":{"enable_thinking":true}"#)
            && sent.contains(r#""temperature":0.6"#)
            && sent.contains(r#""top_k":20"#),
        "{sent}"
    );
    drop(socket);
    waiting.abort();
}

#[tokio::test]
async fn audio_past_the_largest_json_answer_goes_on_whole_and_json_that_long_is_refused() {
    let (control, _sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control.clone(), engine);
    let (call, socket) = speak(&gateway, &engine).await;
    let sent = answer_with(socket, "audio/wav", MAX_ANSWER + (1 << 20));
    let response = call.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CONTENT_TYPE], "audio/wav");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert!(body == sent, "{} bytes of {}", body.len(), sent.len());
    assert_eq!(
        control
            .fail_request(&KeyHash::of(KEY), 0, None)
            .unwrap_err()
            .denial,
        Some(Denial::UnknownRequest),
        "completed at its end"
    );
    let (call, socket) = speak(&gateway, &engine).await;
    answer_with(socket, "application/json", MAX_ANSWER + 1);
    let response = call.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert!(
        String::from_utf8_lossy(&body).contains("engine_answer_truncated"),
        "{body:?}"
    );
}

#[tokio::test]
async fn audio_whose_request_no_longer_passes_at_its_end_is_cut_there() {
    let (control, mut sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control, engine);
    let (call, socket) = speak(&gateway, &engine).await;
    sessions.apply_watcher_event(&watcher::Event::Delete(objects(0).1));
    answer_with(socket, "audio/wav", 1024);
    let response = call.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let mut passed = 0;
    let cut = loop {
        match body.frame().await {
            Some(Ok(frame)) => passed += frame.into_data().map_or(0, |data| data.len()),
            Some(Err(_)) => break true,
            None => break false,
        }
    };
    assert!(cut, "the answer ended whole");
    assert!(passed < 1024, "its last bytes are held back: {passed}");
}

#[tokio::test]
async fn an_answer_whose_request_no_longer_passes_at_its_end_is_withheld() {
    let (control, mut sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control, engine);
    let request = Request::post("/v1/chat/completions")
        .header(AUTHORIZATION, format!("Bearer {KEY}"))
        .body(Full::new(Bytes::from_static(
            br#"{"model": "Qwen3-0.6B", "messages": []}"#,
        )))
        .unwrap();
    let call = tokio::spawn(gateway.handle(request));
    let (mut socket, _) = engine.accept().await.unwrap();
    received(&mut socket).await;
    sessions.apply_watcher_event(&watcher::Event::Delete(objects(0).1));
    let answer = r#"{"model": "user.engine-finance", "choices": [{"message": {"content": "42"}}]}"#;
    socket
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{answer}",
                answer.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let response = call.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert!(!String::from_utf8_lossy(&body).contains("42"), "{body:?}");
}

#[test]
fn the_audit_says_whether_an_answer_ending_after_its_keys_close_was_delivered_or_withheld() {
    let logged = Captured::default();
    let seen = logged.clone();
    let _logging = log_json(move || seen.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        for streamed in [true, false] {
            let (control, mut sessions, engine) = control();
            let (gateway, engine) = gateway_and_engine(control, engine);
            let body: &'static [u8] = if streamed {
                br#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#
            } else {
                br#"{"model": "Qwen3-0.6B", "messages": []}"#
            };
            let call = tokio::spawn(
                gateway.handle(
                    Request::post("/v1/chat/completions")
                        .header(AUTHORIZATION, format!("Bearer {KEY}"))
                        .body(Full::new(Bytes::from_static(body)))
                        .unwrap(),
                ),
            );
            let (mut socket, _) = engine.accept().await.unwrap();
            received(&mut socket).await;
            sessions.apply_watcher_event(&watcher::Event::Delete(objects(0).1));
            let (media, answer) = if streamed {
                (
                    "text/event-stream",
                    "data: {\"choices\": [{\"delta\": {\"content\": \"lighthouse\"}}]}\n\ndata: [DONE]\n\n",
                )
            } else {
                (
                    "application/json",
                    r#"{"model": "x", "choices": [{"message": {"content": "lighthouse"}}]}"#,
                )
            };
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: {media}\r\ncontent-length: {}\r\n\r\n{answer}",
                        answer.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let response = call.await.unwrap().unwrap();
            let read = response.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(
                String::from_utf8_lossy(&read).contains("lighthouse"),
                streamed,
                "{read:?}"
            );
        }
    });
    let text = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
    let completed: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["fields"]["l8s.action"] == "request_completed")
        .collect();
    assert_eq!(completed.len(), 2, "{text}");
    for (line, answer) in completed.iter().zip(["delivered", "withheld"]) {
        let fields = &line["fields"];
        assert_eq!(fields["l8s.decision"], "forbid", "{line}");
        assert_eq!(fields["l8s.reason"], "session_closed", "{line}");
        assert_eq!(fields["l8s.answer"], answer, "{line}");
    }
    assert!(!text.contains("lighthouse"), "{text}");
}

#[tokio::test]
async fn an_answer_the_gateway_cant_read_to_strip_ends_as_an_engine_failure_never_relayed() {
    let timings = r#""timings":{"cache_n":2092,"prompt_n":1,"prompt_ms":17.0}"#;
    for streamed in [false, true] {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        let call = tokio::spawn(gateway.handle(chat(KEY, "/v1/chat/completions", CHAT)));
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        let duplicated = format!(r#"{{"model":"x","model":"y","choices":[],{timings}}}"#);
        let (media, answer) = if streamed {
            (
                "text/event-stream",
                format!(
                    "data: {{\"model\":\"x\",\"choices\":[]}}\n\ndata: {duplicated}\n\ndata: [DONE]\n\n"
                ),
            )
        } else {
            ("application/json", duplicated)
        };
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {media}\r\ncontent-length: {}\r\n\r\n{answer}",
                    answer.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let response = call.await.unwrap().unwrap();
        let mut body = response.into_body();
        let (mut given, mut failed) = (Vec::new(), false);
        while let Some(frame) = body.frame().await {
            match frame {
                Ok(frame) => given.extend_from_slice(&frame.into_data().unwrap_or_default()),
                Err(_) => failed = true,
            }
        }
        let given = String::from_utf8(given).unwrap();
        assert!(!given.contains("cache_n"), "streamed {streamed}: {given}");
        if streamed {
            assert!(failed, "the stream ends as cut: {given}");
        } else {
            let refusal: Value = serde_json::from_str(&given).unwrap();
            assert_eq!(refusal["error"]["code"], "engine_answer_unreadable");
        }
    }
}

#[tokio::test]
async fn no_route_tells_its_client_how_much_of_the_prompt_was_cached_streamed_or_not() {
    let timings = r#""timings":{"cache_n":2092,"prompt_n":1,"prompt_ms":17.0,"predicted_n":3,"predicted_ms":30.1}"#;
    let progress = r#""prompt_progress":{"total":2093,"cache":2092,"processed":2093,"time_ms":17}"#;
    let chat_usage = r#""usage":{"completion_tokens":3,"prompt_tokens":2093,"total_tokens":2096,"prompt_tokens_details":{"cached_tokens":2092}}"#;
    let responses_usage = r#""usage":{"input_tokens":2093,"output_tokens":3,"total_tokens":2096,"input_tokens_details":{"cached_tokens":2092}}"#;
    let messages_usage =
        r#""usage":{"cache_read_input_tokens":2092,"input_tokens":1,"output_tokens":3}"#;
    let answers = [
        (
            "/v1/chat/completions",
            false,
            format!(
                r#"{{"model":"x","choices":[{{"message":{{"content":"hi"}}}}],{chat_usage},{timings}}}"#
            ),
        ),
        (
            "/v1/chat/completions",
            true,
            format!(
                "data: {{\"model\":\"x\",\"choices\":[],{progress}}}\n\ndata: {{\"model\":\"x\",\"choices\":[{{\"delta\":{{\"content\":\"hi\"}}}}],{timings}}}\n\ndata: {{\"model\":\"x\",\"choices\":[],{chat_usage},{timings}}}\n\ndata: [DONE]\n\n"
            ),
        ),
        (
            "/v1/responses",
            false,
            format!(
                r#"{{"id":"resp_1","object":"response","model":"x","output":[],{responses_usage}}}"#
            ),
        ),
        (
            "/v1/responses",
            true,
            format!(
                "event: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_1\",\"model\":\"x\",\"output\":[],{responses_usage}}},{timings}}}\n\n"
            ),
        ),
        (
            "/v1/messages",
            false,
            format!(
                r#"{{"id":"msg_1","type":"message","content":[],"model":"x",{messages_usage},{timings}}}"#
            ),
        ),
        (
            "/v1/messages",
            true,
            format!(
                "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_1\",\"model\":\"x\",{messages_usage}}}}}\n\nevent: message_delta\ndata: {{\"type\":\"message_delta\",\"usage\":{{\"output_tokens\":3}},{timings}}}\n\nevent: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
            ),
        ),
    ];
    for (path, streamed, answer) in answers {
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        let body: &'static str = if path == "/v1/responses" {
            r#"{"model": "Qwen3-0.6B", "input": "hi"}"#
        } else {
            CHAT
        };
        let call = tokio::spawn(gateway.handle(chat(KEY, path, body)));
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        let media = if streamed {
            "text/event-stream"
        } else {
            "application/json"
        };
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {media}\r\ncontent-length: {}\r\n\r\n{answer}",
                    answer.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let given = response.into_body().collect().await.unwrap().to_bytes();
        let given = String::from_utf8(given.to_vec()).unwrap();
        for told in [
            "cached_tokens",
            "cache_read_input_tokens",
            "timings",
            "cache_n",
            "prompt_progress",
            "2092",
        ] {
            assert!(
                !given.contains(told),
                "{path}, streamed {streamed}: {given}"
            );
        }
        assert!(given.contains("Qwen3-0.6B"), "{given}");
        if path == "/v1/messages" {
            assert!(given.contains(r#""input_tokens":2093"#), "{given}");
        }
    }
}

#[test]
fn an_engine_failure_with_no_json_body_gets_the_gateways_own_with_its_status_and_ends_as_failed() {
    let logged = Captured::default();
    let seen = logged.clone();
    let _logging = log_json(move || seen.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut at = 0;
    runtime.block_on(async {
        for (answer, status) in [
            (
                "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\n\r\n",
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                "HTTP/1.1 503 Service Unavailable\r\ncontent-type: text/plain\r\ncontent-length: 7\r\n\r\nloading",
                StatusCode::SERVICE_UNAVAILABLE,
            ),
        ] {
            let (control, _sessions, engine) = control();
            let (gateway, engine) = gateway_and_engine(control, engine);
            let call =
                tokio::spawn(gateway.handle(chat(KEY, "/v1/chat/completions", CHAT)));
            let (mut socket, _) = engine.accept().await.unwrap();
            received(&mut socket).await;
            socket.write_all(answer.as_bytes()).await.unwrap();
            let response = call.await.unwrap().unwrap();
            assert_eq!(response.status(), status);
            assert_eq!(
                response.headers()[CONTENT_TYPE],
                "application/json",
                "{status}"
            );
            assert_eq!(
                response.headers().contains_key(RETRY_AFTER),
                status == StatusCode::SERVICE_UNAVAILABLE,
                "{status}"
            );
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let refusal: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(refusal["error"]["code"], "engine_error", "{refusal}");
            assert!(
                refusal["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(&status.as_u16().to_string()),
                "{refusal}"
            );
            let text = logged.0.lock().unwrap().clone();
            let lines: Vec<Value> = String::from_utf8_lossy(&text[at..])
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|line| line["target"] == "audit")
                .collect();
            at = text.len();
            let actions: Vec<&Value> = lines.iter().map(|l| &l["fields"]["l8s.action"]).collect();
            assert_eq!(
                actions,
                ["request_opened", "granted", "request_failed"],
                "{status}: {lines:?}"
            );
            assert!(
                lines.iter().all(|l| l["fields"]["l8s.decision"] != "forbid"),
                "{lines:?}"
            );
        }
        // A success that isn't JSON, as audio is, still goes on as it came.
        let (control, _sessions, engine) = control();
        let (gateway, engine) = gateway_and_engine(control, engine);
        let call = tokio::spawn(gateway.handle(chat(KEY, "/v1/audio/speech", r#"{"model": "Qwen3-0.6B", "input": "hi"}"#)));
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: audio/wav\r\ncontent-length: 4\r\n\r\nRIFF")
            .await
            .unwrap();
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body, Bytes::from_static(b"RIFF"));
    });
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
        let json_answer = format!(
            r#"{{"model":"x","choices":[{{"message":{{"role":"assistant","content":"{canary}"}}}}]}}"#
        );
        let answers = [
            ("application/json", json_answer),
            (
                "text/event-stream",
                format!(
                    "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{canary}\"}}}}]}}\n\ndata: [DONE]\n\n"
                ),
            ),
            ("text/plain", canary.clone()),
            (
                "application/json",
                format!(r#"{{"model":"x","model":"y","choices":[],"note":"{canary}"}}"#),
            ),
        ];
        let statuses = ["200 OK", "200 OK", "500 Internal Server Error", "200 OK"];
        for ((media, answer), status) in answers.into_iter().zip(statuses) {
            let (control, _sessions, engine) = control();
            let (gateway, engine) = gateway_and_engine(control, engine);
            let body = format!(
                r#"{{"model": "Qwen3-0.6B", "messages": [{{"role": "user", "content": "{canary}"}}]}}"#
            );
            let call = tokio::spawn(gateway.handle(sized(KEY, body)));
            let (mut socket, _) =
                tokio::time::timeout(Duration::from_secs(5), engine.accept())
                    .await
                    .expect("the request reached the engine")
                    .unwrap();
            received(&mut socket).await;
            let reply = format!(
                "HTTP/1.1 {status}\r\ncontent-type: {media}\r\ncontent-length: {}\r\n\r\n{answer}",
                answer.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            let response = call.await.unwrap().unwrap();
            _ = response.into_body().collect().await;
        }
        // Refused before the engine: a field the operator sets, and a message or a Responses
        // tool llama-server would log whole.
        let (control, _sessions, engine) = control();
        let (gateway, _engine) = gateway_and_engine(control, engine);
        let chat = "/v1/chat/completions";
        for (path, body, code) in [
            (
                chat,
                format!(r#"{{"model": "Qwen3-0.6B", "messages": [], "id_slot": "{canary}"}}"#),
                "operator_field",
            ),
            (
                chat,
                format!(r#"{{"model": "Qwen3-0.6B", "messages": [{{"content": "{canary}"}}]}}"#),
                "invalid_body",
            ),
            (
                "/v1/responses",
                format!(
                    r#"{{"model": "Qwen3-0.6B", "input": "hi", "tools": [{{"type": "function", "name": 1, "description": "{canary}"}}]}}"#
                ),
                "invalid_body",
            ),
        ] {
            let request = Request::post(path)
                .header(AUTHORIZATION, format!("Bearer {KEY}"))
                .body(Full::new(Bytes::from(body)))
                .unwrap();
            let response =
                tokio::time::timeout(Duration::from_secs(5), gateway.clone().handle(request))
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
    let (control, _sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control, engine);
    // As Lemonade does, it answers each connection's first request, then closes it at the next.
    let lemonade = tokio::spawn(async move {
        loop {
            let (mut socket, _) = engine.accept().await.unwrap();
            received(&mut socket).await;
            let answer = "data: [DONE]\n\n";
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nconnection: keep-alive\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{answer}\r\n0\r\n\r\n",
                        answer.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let mut next = [0u8; 4096];
            let _ = socket.read(&mut next).await;
        }
    });
    for _ in 0..2 {
        let request = Request::post("/v1/chat/completions")
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Full::new(Bytes::from_static(
                br#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#,
            )))
            .unwrap();
        let response = gateway.clone().handle(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body, "data: [DONE]\n\n");
    }
    lemonade.abort();
}

#[tokio::test]
async fn a_messages_stream_with_its_length_set_goes_on_unsized_with_its_pings() {
    let (control, _sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control, engine);
    let answer = "event: message_start\ndata: {\"type\":\"message_start\"}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let lemonade = tokio::spawn(async move {
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n",
            answer.len()
        );
        socket.write_all(head.as_bytes()).await.unwrap();
        // A prefill longer than a ping's interval.
        tokio::time::sleep(PING_EVERY + Duration::from_millis(300)).await;
        socket.write_all(answer.as_bytes()).await.unwrap();
        socket
    });
    let request = Request::post("/v1/messages")
        .header(AUTHORIZATION, format!("Bearer {KEY}"))
        .body(Full::new(Bytes::from_static(
            br#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#,
        )))
        .unwrap();
    let response = gateway.handle(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(http_body::Body::size_hint(response.body()).exact(), None);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body, [PING, answer.as_bytes()].concat());
    drop(lemonade.await.unwrap());
}

#[tokio::test]
async fn every_streamed_answer_names_only_the_model_the_client_asked_for() {
    let (control, _sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control, engine);
    let gguf = "/var/lib/lemonade/.cache/huggingface/hub/models--unsloth--Qwen3-0.6B-GGUF/snapshots/1/Qwen3-0.6B-Q4_0.gguf";
    for (path, answer) in [
        (
            "/v1/chat/completions",
            format!(
                "data: {{\"object\":\"chat.completion.chunk\",\"model\":\"{gguf}\",\"system_fingerprint\":\"b1-abc\",\"choices\":[{{\"delta\":{{\"content\":\"42\"}}}}]}}\n\ndata: [DONE]\n\n"
            ),
        ),
        (
            "/v1/messages",
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"user.engine-finance\",\"content\":[]}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_owned(),
        ),
        (
            "/v1/responses",
            format!(
                "event: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_1\",\"object\":\"response\",\"status\":\"completed\",\"model\":\"{gguf}\",\"output\":[]}}}}\n\ndata: [DONE]\n\n"
            ),
        ),
    ] {
        let call = tokio::spawn(
            gateway.clone().handle(
                Request::post(path)
                    .header(AUTHORIZATION, format!("Bearer {KEY}"))
                    .body(Full::new(Bytes::from_static(
                        br#"{"model": "Qwen3-0.6B", "input": "hi", "messages": [], "stream": true}"#,
                    )))
                    .unwrap(),
            ),
        );
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
            .await
            .unwrap();
        // Split inside the model's name, as an engine's writes may be.
        let (first, second) = answer.split_at(answer.find("\"model\"").unwrap() + 12);
        for part in [first, second] {
            socket
                .write_all(format!("{:x}\r\n{part}\r\n", part.len()).as_bytes())
                .await
                .unwrap();
        }
        socket.write_all(b"0\r\n\r\n").await.unwrap();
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
async fn a_streamed_answer_its_engine_ends_cleanly_before_its_last_event_reaches_its_client_cut() {
    let (control, _sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control, engine);
    for (path, event) in [
        (
            "/v1/chat/completions",
            "data: {\"choices\":[{\"delta\":{\"content\":\"4\"}}]}\n\n",
        ),
        (
            "/v1/messages",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"4\"}}\n\n",
        ),
        (
            "/v1/responses",
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"4\"}\n\n",
        ),
    ] {
        let call = tokio::spawn(
            gateway.clone().handle(
                Request::post(path)
                    .header(AUTHORIZATION, format!("Bearer {KEY}"))
                    .body(Full::new(Bytes::from_static(
                        br#"{"model": "Qwen3-0.6B", "input": "hi", "messages": [], "stream": true}"#,
                    )))
                    .unwrap(),
            ),
        );
        let (mut socket, _) = engine.accept().await.unwrap();
        received(&mut socket).await;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{event}\r\n0\r\n\r\n",
                    event.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let mut body = response.into_body();
        let mut passed = Vec::new();
        let mut cut = false;
        while let Some(frame) = body.frame().await {
            let Ok(frame) = frame else {
                cut = true;
                break;
            };
            passed.extend_from_slice(&frame.into_data().unwrap());
        }
        let passed =
            String::from_utf8_lossy(&passed).replace(std::str::from_utf8(PING).unwrap(), "");
        assert_eq!(passed, event, "{path}");
        assert!(cut, "{path}: the answer ended as if whole");
    }
}

#[tokio::test]
async fn a_messages_request_keyed_by_x_api_key_reaches_its_engine_as_it_came() {
    let (control, _sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control, engine);
    let body = json!({
        "model": "Qwen3-0.6B",
        "max_tokens": 32,
        "metadata": {"user_id": "alice"},
        "system": [{"type": "text", "text": "Be brief.", "cache_control": {"type": "ephemeral"}}],
        "messages": [{"role": "user", "content": "What is 7 times 6?"}]
    });
    let request = |path: &str| {
        Request::post(path)
            .header("x-api-key", KEY)
            .header(
                LABEL_HEADER,
                r#"{"version":1,"confidentiality":[],"integrity":"untrusted"}"#,
            )
            .body(Full::new(Bytes::from(body.to_string())))
            .unwrap()
    };
    let models = gateway
        .clone()
        .handle(
            Request::get("/v1/models")
                .header("x-api-key", KEY)
                .body(Empty::<Bytes>::new())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(models.status(), StatusCode::OK);
    let call = tokio::spawn(gateway.handle(request("/v1/messages")));
    let (mut socket, _) = engine.accept().await.unwrap();
    let text = received(&mut socket).await;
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
        [
            "accept",
            "authorization",
            "content-type",
            "host",
            "transfer-encoding"
        ],
        "{head}"
    );
    assert_eq!(headers["authorization"], "Bearer lemonade-key");
    let (start, end) = (text.find('{').unwrap(), text.rfind('}').unwrap());
    let sent: Value = serde_json::from_str(&text[start..=end]).unwrap();
    let mut expected = body.clone();
    expected["model"] = json!("user.engine-finance");
    assert_eq!(sent, expected);
    let answer = r#"{"type": "message", "model": "user.engine-finance", "content": [{"type": "text", "text": "42"}]}"#;
    socket
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nl8s-label: {{\"forged\":1}}\r\nset-cookie: session=engine\r\ncontent-length: {}\r\n\r\n{answer}",
                answer.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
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
    let (control, _sessions, mut models, mut engines) = hosts(1);
    // A model whose thinking is optional, whose sampling only chat and Responses bodies take.
    let (_, _, mut model, _, _, _) = objects(0);
    model.spec.thinking = Some(Thinking::Optional);
    put(&mut models, model);
    let (gateway, engine) = gateway_and_engine(control, engines.remove(0));
    let form = "--b0\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nQwen3-0.6B\r\n--b0\r\nContent-Disposition: form-data; name=\"file\"; filename=\"speech.wav\"\r\n\r\nRIFF\r\n--b0--\r\n";
    let audio: &[u8] = b"\x00\x01\xff{\"model\"";
    for (path, content_type, body, sent, answer_type, answer, given) in [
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
            b"--b0\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nuser.engine-finance\r\n--b0\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: application/octet-stream\r\n\r\nRIFF\r\n--b0--\r\n",
            "application/json",
            br#"{"text":"hi"}"#,
            br#"{"text":"hi"}"#,
        ),
        (
            "/v1/audio/transcriptions",
            "multipart/form-data; boundary=b0",
            form.as_bytes(),
            b"--b0\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nuser.engine-finance\r\n--b0\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: application/octet-stream\r\n\r\nRIFF\r\n--b0--\r\n",
            "text/plain",
            br#"{"model": "user.engine-finance", "text": "a transcript that reads as JSON"}"#,
            br#"{"model": "user.engine-finance", "text": "a transcript that reads as JSON"}"#,
        ),
        (
            "/v1/audio/speech",
            "application/json",
            br#"{"model": "Qwen3-0.6B", "input": "hi", "response_format": "pcm"}"#,
            br#"{"model":"user.engine-finance","input":"hi","response_format":"pcm"}"#,
            "audio/l16;rate=24000",
            audio,
            audio,
        ),
    ] {
        let call = tokio::spawn(
            gateway.clone().handle(
                Request::post(path)
                    .header(AUTHORIZATION, format!("Bearer {KEY}"))
                    .header(CONTENT_TYPE, content_type)
                    .body(Full::new(Bytes::copy_from_slice(body)))
                    .unwrap(),
            ),
        );
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), engine.accept()).await.expect("the request reached the engine").unwrap();
        let text = received(&mut socket).await;
        assert!(text.starts_with(&format!("POST {path} HTTP/1.1")), "{text}");
        assert!(
            text.to_lowercase()
                .contains(&format!("content-type: {content_type}\r\n")),
            "{text}"
        );
        let (_, chunked) = text.split_once("\r\n\r\n").unwrap();
        let (size, rest) = chunked.split_once("\r\n").unwrap();
        let size = usize::from_str_radix(size, 16).unwrap();
        assert_eq!(&rest.as_bytes()[..size], sent, "{path}");
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {answer_type}\r\ncontent-length: {}\r\n\r\n",
                    answer.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        socket.write_all(answer).await.unwrap();
        let response = call.await.unwrap().unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()[CONTENT_TYPE], answer_type, "{path}");
        assert!(response.headers().contains_key(LABEL_HEADER), "{path}");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body, given, "{path}");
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
    let (control, _sessions, _engine) = runtime.block_on(async { control() });
    let opened = control
        .open_request(&KeyHash::of(KEY), Some(&Name::new("Qwen3-0.6B").unwrap()))
        .unwrap();
    let guard = Opened {
        control: control.clone(),
        key: KeyHash::of(KEY),
        request: opened.request,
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
async fn an_engines_slot_comes_back_only_once_at_most_the_tail_of_its_answer_waits_unread() {
    let (control, _sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control, engine);
    let request = Request::post("/v1/responses")
        .header(AUTHORIZATION, format!("Bearer {KEY}"))
        .body(Full::new(Bytes::from_static(
            br#"{"model": "Qwen3-0.6B", "input": "hi", "stream": true}"#,
        )))
        .unwrap();
    let call = tokio::spawn(gateway.clone().handle(request));
    let (mut socket, _) = engine.accept().await.unwrap();
    received(&mut socket).await;
    // A Responses stream's last event repeats the whole answer, on one line.
    let mut completed =
        br#"data: {"type":"response.completed","response":{"output_text":""#.to_vec();
    completed.resize(4 * TAIL, b'a');
    completed.extend_from_slice(b"\"}}\n\ndata: [DONE]\n\n");
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n",
        completed.len()
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    socket.write_all(&completed).await.unwrap();
    drop(socket);
    let mut unread = call.await.unwrap().unwrap().into_body();
    let running = gateway.engines.lock()["engine-finance"].1.clone();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        running.available_permits(),
        PARALLEL - 1,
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
    for _ in 0..500 {
        if running.available_permits() == PARALLEL {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(running.available_permits(), PARALLEL);
}

#[tokio::test]
async fn a_streamed_answer_gives_back_its_slot_when_its_engine_ends_though_its_client_reads_none() {
    let (control, _sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control, engine);
    let request = Request::post("/v1/chat/completions")
        .header(AUTHORIZATION, format!("Bearer {KEY}"))
        .body(Full::new(Bytes::from_static(
            br#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#,
        )))
        .unwrap();
    let call = tokio::spawn(gateway.clone().handle(request));
    let (mut socket, _) = engine.accept().await.unwrap();
    received(&mut socket).await;
    let answer = "data: {\"choices\": [{\"delta\": {\"content\": \"4\"}}]}\n\ndata: [DONE]\n\n";
    socket
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{answer}",
                answer.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let _unread = call.await.unwrap().unwrap();
    let running = gateway.engines.lock()["engine-finance"].1.clone();
    for _ in 0..500 {
        if running.available_permits() == PARALLEL {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(running.available_permits(), PARALLEL, "the slot is held");
}

#[test]
fn an_engine_that_fails_a_request_ends_it_as_failed_with_no_refusal_line() {
    let logged = Captured::default();
    let seen = logged.clone();
    let _logging = log_json(move || seen.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        for (answer, code) in [
            (
                Some("HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\n\r\n"),
                "engine_misconfigured",
            ),
            (None, "engine_unreachable"),
        ] {
            let (control, _sessions, engine) = control();
            let (gateway, engine) = gateway_and_engine(control, engine);
            let call = tokio::spawn(gateway.handle(chat(KEY, "/v1/chat/completions", CHAT)));
            let (mut socket, _) = engine.accept().await.unwrap();
            received(&mut socket).await;
            match answer {
                Some(answer) => socket.write_all(answer.as_bytes()).await.unwrap(),
                None => drop(socket),
            }
            let response = call.await.unwrap().unwrap();
            assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
            assert_eq!(refusal_code(response).await, code);
        }
    });
    let text = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect();
    let count = |action: &str| {
        lines
            .iter()
            .filter(|l| l["fields"]["l8s.action"] == action)
            .count()
    };
    assert_eq!(count("request_failed"), 2, "{text}");
    assert_eq!(count("request_refused"), 0, "{text}");
    assert!(
        lines
            .iter()
            .all(|l| l["fields"]["l8s.decision"] != "forbid"),
        "{text}"
    );
}

#[test]
fn an_answer_streaming_an_error_reaches_its_client_whole_and_ends_failed_with_its_kind() {
    let logged = Captured::default();
    let seen = logged.clone();
    let _logging = log_json(move || seen.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    // As Lemonade ends a stream when it stops, its watchdog resets, or llama-server refuses it.
    let answers = [
        (
            "/v1/chat/completions",
            "200 OK",
            "data: {\"choices\":[{\"delta\":{\"content\":\"4\"}}]}\n\ndata: {\"error\":{\"code\":503,\"message\":\"server is shutting down\",\"type\":\"unavailable_error\"}}\n\ndata: [DONE]\n\n",
            "unavailable_error",
        ),
        (
            "/v1/chat/completions",
            "200 OK",
            "data: {\"error\":{\"code\":400,\"message\":\"unsupported content[].type\",\"status_code\":400,\"type\":\"invalid_request_error\"}}\n\n",
            "invalid_request_error",
        ),
        (
            "/v1/chat/completions",
            "500 Internal Server Error",
            "data: {\"error\":{\"code\":500,\"message\":\"failed\",\"type\":\"server_error\"}}\n\ndata: [DONE]\n\n",
            "server_error",
        ),
        (
            "/v1/messages",
            "200 OK",
            "event: error\ndata: {\"error\":{\"message\":\"llama-server was unresponsive\",\"type\":\"api_error\"},\"type\":\"error\"}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            "api_error",
        ),
        (
            "/v1/responses",
            "200 OK",
            "event: error\ndata: {\"type\":\"error\",\"code\":\"server_error\",\"message\":\"server is shutting down\"}\n\ndata: [DONE]\n\n",
            "server_error",
        ),
        (
            "/v1/responses",
            "200 OK",
            "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"server_error\",\"message\":\"failed\"}}}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"error\":null}}\n\n",
            "server_error",
        ),
        (
            "/v1/responses",
            "200 OK",
            "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"server_error\",\"message\":\"failed\"}}}\n\n",
            "server_error",
        ),
    ];
    runtime.block_on(async {
        for (path, status, answer, _) in answers {
            let (control, _sessions, engine) = control();
            let (gateway, engine) = gateway_and_engine(control, engine);
            let body = r#"{"model": "Qwen3-0.6B", "input": "hi", "messages": [], "stream": true}"#;
            let call = tokio::spawn(gateway.handle(chat(KEY, path, body)));
            let (mut socket, _) = engine.accept().await.unwrap();
            received(&mut socket).await;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 {status}\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{answer}\r\n0\r\n\r\n",
                        answer.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let response = call.await.unwrap().unwrap();
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let body = String::from_utf8_lossy(&body)
                .replace(std::str::from_utf8(PING).unwrap(), "");
            assert_eq!(body, answer, "{path}");
        }
    });
    let text = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
    let ended: Vec<(Value, Value)> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .map(|l| {
            (
                l["fields"]["l8s.action"].clone(),
                l["fields"]["error.type"].clone(),
            )
        })
        .filter(|(action, _)| action == "request_completed" || action == "request_failed")
        .collect();
    let expected: Vec<(Value, Value)> = answers
        .iter()
        .map(|(_, _, _, kind)| (json!("request_failed"), json!(kind)))
        .collect();
    assert_eq!(ended, expected, "{text}");
}
