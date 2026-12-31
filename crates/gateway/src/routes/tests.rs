use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use control::policy::Label;
use http::header::{ALLOW, AUTHORIZATION, CACHE_CONTROL, CONNECTION, RETRY_AFTER, WWW_AUTHENTICATE};
use http::{HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Empty, Full};
use kube::runtime::reflector::ObjectRef;
use kube::runtime::watcher;
use serde_json::{Value, json};

use crate::admit::ENGINE_WAITING;
use crate::budget::MAX_BODY;

use super::*;
use crate::Config;
use crate::harness::*;

const CHAT_PATH: &str = "/v1/chat/completions";
const MESSAGES: &str = "/v1/messages";

const ANSWER: &str = r#"{"model": "user.engine-finance", "choices": []}"#;

/// Holds each of `gateway`'s slots at `engine` with a request it never answers, and returns once
/// `queued` all wait for one.
async fn busy(gateway: &Arc<Gateway>, engine: &Engine, queued: Vec<Request<Full<Bytes>>>) -> Vec<Sent> {
    let mut held = Vec::new();
    for _ in 0..gateway.config.engine_parallel {
        tokio::spawn(gateway.clone().handle(post(CHAT_PATH, KEY, CHAT)));
        held.push(engine.take().await);
    }
    let count = queued.len();
    for request in queued {
        tokio::spawn(gateway.clone().handle(request));
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        while waiting(gateway, "engine-finance") < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the requests didn't wait for a slot");
    held
}

#[tokio::test]
async fn a_path_not_served_or_a_method_its_route_doesnt_take_is_refused_closing_the_connection() {
    let gateway = World::alice().0.gateway(config());
    for (method, path, allowed) in [
        (Method::GET, "/v1/embeddings", Some("POST")),
        (Method::DELETE, "/v1/models", Some("GET")),
        (Method::GET, "/v1/audio/speech", Some("POST")),
        (Method::GET, "/mcp", Some("POST, DELETE")),
        (Method::POST, "/api/v1/health", Some("GET")),
        (Method::POST, "/v1/completions", None),
        (Method::POST, "/v1/images/edits", None),
        // Neither what Lemonade serves only under /v1 nor what the gateway doesn't serve is
        // served under another prefix.
        (Method::POST, "/api/v1/messages", None),
        (Method::POST, "/api/v1/pull", None),
        (Method::POST, "/api/v1/load", None),
        (Method::POST, "/api/v1/mcp", None),
        (Method::POST, "/api/mcp", None),
        (Method::POST, "/api/v0/chat/completions", None),
        (Method::POST, "/v0/chat/completions", None),
        (Method::POST, "/api/api/v1/chat/completions", None),
        (Method::POST, "/api/v1/models/Qwen3-0.6B/files", None),
        (Method::POST, "/v1/models/", None),
    ] {
        let shown = format!("{method} {path}");
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Empty::<Bytes>::new())
            .unwrap();
        let response = gateway.clone().handle(request).await.unwrap();
        let (status, code) = match allowed {
            Some(_) => (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"),
            None => (StatusCode::NOT_FOUND, "route_not_served"),
        };
        assert_eq!(response.status(), status, "{shown}");
        let headers = response.headers();
        assert_eq!(headers.get(ALLOW).map(|v| v.to_str().unwrap()), allowed, "{shown}");
        assert_eq!(headers[CONNECTION], "close", "{shown}");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let refused: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(refused["error"]["code"], code, "{shown}");
        if allowed.is_none() {
            let message = refused["error"]["message"].as_str().unwrap();
            assert!(Route::ALL.iter().all(|r| message.contains(r.path())), "{message}");
            assert!(
                message.ends_with(
                    ", /v1/models, /v1/models/{id}, /v1/health, and /mcp, and all but /v1/messages and /mcp also under /api"
                ),
                "{message}"
            );
        }
    }
}

#[tokio::test]
async fn each_route_lemonade_serves_under_api_v1_answers_there_as_under_v1() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let send = |method: Method, path: &str, body: &'static str| {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Full::new(Bytes::from_static(body.as_bytes())))
            .unwrap();
        gateway.clone().handle(request)
    };
    // Each refusal under /api/v1 is its /v1 twin's, in status, code, and allowed methods.
    let operator = r#"{"model": "Qwen3-0.6B", "messages": [], "input": "hi", "n_cache_reuse": 256}"#;
    for (method, route, body) in [
        (Method::POST, "/v1/chat/completions", operator),
        (Method::POST, "/v1/responses", operator),
        (Method::POST, "/v1/embeddings", operator),
        (Method::POST, "/v1/rerank", operator),
        (Method::POST, "/v1/audio/speech", operator),
        (Method::POST, "/v1/images/generations", operator),
        (Method::POST, "/v1/audio/transcriptions", ""),
        (Method::GET, "/v1/chat/completions", ""),
        (Method::DELETE, "/v1/models", ""),
        (Method::POST, "/v1/models/Qwen3-0.6B", ""),
        (Method::GET, "/v1/models/Other", ""),
    ] {
        let mut answers = Vec::new();
        for path in [route.to_owned(), format!("/api{route}")] {
            let response = send(method.clone(), &path, body).await.unwrap();
            let (status, allowed) = (response.status(), response.headers().get(ALLOW).cloned());
            answers.push((status, allowed, refusal_code(response).await));
        }
        assert_eq!(answers[0], answers[1], "{method} {route}");
    }
    let call = tokio::spawn(send(Method::POST, "/api/v1/chat/completions", CHAT));
    let taken = engine.take().await;
    let head = taken.text.lines().next().unwrap().to_owned();
    assert_eq!(head, "POST /v1/chat/completions HTTP/1.1");
    taken.json(r#"{"model": "x", "choices": []}"#).await;
    assert_eq!(call.await.unwrap().unwrap().status(), StatusCode::OK);
}

#[tokio::test]
async fn one_model_is_answered_only_to_a_key_whose_label_may_use_it() {
    let people: &[(&str, &str, &[&str])] = &[("alice", "finance", &["l8s-a"]), ("bob", "legal", &["l8s-b"])];
    let (world, _engines) = World::labels(&["finance"], people, false);
    let gateway = world.gateway(config());
    // Another label's model, and one that doesn't exist, are refused alike.
    for (key, path, found) in [
        ("l8s-a", "/v1/models/Qwen3-0.6B", true),
        ("l8s-a", "/api/v1/models/Qwen3-0.6B", true),
        ("l8s-b", "/v1/models/Qwen3-0.6B", false),
        ("l8s-a", "/v1/models/Qwen3-4B", false),
        ("l8s-a", "/api/v1/models/qwen3", false),
    ] {
        let request = Request::get(path)
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .body(Empty::<Bytes>::new())
            .unwrap();
        let (status, body) = called(&gateway, request).await;
        let body: Value = serde_json::from_str(&body).unwrap();
        if found {
            assert_eq!(status, StatusCode::OK, "{key} {path}");
            assert_eq!(body["id"], "Qwen3-0.6B");
            assert_eq!(body["object"], "model");
            assert_eq!(body["owned_by"], "l8s");
        } else {
            assert_eq!(status, StatusCode::NOT_FOUND, "{key} {path}");
            assert_eq!(body["error"]["code"], "model_not_found", "{key} {path}");
        }
    }
}

#[tokio::test]
async fn every_answer_carries_the_label_once_the_session_is_known_and_none_before() {
    let gateway = World::alice().0.gateway(config());
    let send = |path, body| gateway.clone().handle(post(path, KEY, body));
    let refused = send(CHAT_PATH, "not json").await.unwrap();
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let value: Value = serde_json::from_str(refused.headers()[LABEL_HEADER].to_str().unwrap()).unwrap();
    assert_eq!(
        value,
        json!({"version": 1, "confidentiality": ["finance"], "integrity": "untrusted"})
    );
    let unserved = send("/api/v1/pull", "{}").await.unwrap();
    assert_eq!(unserved.status(), StatusCode::NOT_FOUND);
    assert!(unserved.headers().get(LABEL_HEADER).is_none());
}

#[tokio::test]
async fn the_gateways_own_answers_are_never_stored_and_an_engines_pass_as_it_sent_them() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let models = Request::get("/v1/models")
        .header("x-api-key", KEY)
        .body(Full::new(Bytes::new()))
        .unwrap();
    let ready = Request::get("/readyz").body(Full::new(Bytes::new())).unwrap();
    for request in [
        models,
        ready,
        post(CHAT_PATH, "l8s-unknown", CHAT),
        post(CHAT_PATH, KEY, "not json"),
        post("/v1/nowhere", KEY, CHAT),
    ] {
        let shown = format!("{request:?}");
        let response = gateway.clone().handle(request).await.unwrap();
        assert_eq!(response.headers()[CACHE_CONTROL], "no-store", "{shown}");
    }
    let answered = tokio::spawn(gateway.clone().handle(post(CHAT_PATH, KEY, CHAT)));
    let answer = r#"{"model": "x", "choices": [{"message": {"content": "42"}}]}"#;
    engine.take().await.json(answer).await;
    let response = answered.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().get(CACHE_CONTROL).is_none());
}

#[tokio::test]
async fn an_unknown_key_is_refused_before_its_body_is_read_unlabeled_and_closing_the_connection() {
    let gateway = World::alice().0.gateway(config());
    let body = Stalled::new(2);
    let polled = Arc::clone(&body.polled);
    let request = Request::post(CHAT_PATH)
        .header(AUTHORIZATION, "Bearer l8s-unknown")
        .body(body)
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(5), gateway.handle(request))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(!polled.load(Ordering::SeqCst));
    assert!(response.headers().get(LABEL_HEADER).is_none());
    assert_eq!(response.headers()[CONNECTION], "close");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let refusal: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(refusal["error"]["code"], "invalid_api_key");
}

#[tokio::test]
async fn a_bearer_key_is_read_whatever_the_schemes_case_and_every_401_asks_for_one() {
    let gateway = World::alice().0.gateway(config());
    let models = |authorization: &str| {
        Request::get("/v1/models")
            .header(AUTHORIZATION, authorization)
            .body(Full::new(Bytes::new()))
            .unwrap()
    };
    for scheme in ["Bearer", "bearer", "BEARER", "bEaReR"] {
        let (status, _) = called(&gateway, models(&format!("{scheme} {KEY}"))).await;
        assert_eq!(status, StatusCode::OK, "{scheme}");
    }
    let keyless = Request::post(CHAT_PATH)
        .body(Full::new(Bytes::from_static(CHAT.as_bytes())))
        .unwrap();
    for request in [
        keyless,
        models("Basic l8s-unknown"),
        post(CHAT_PATH, "l8s-unknown", CHAT),
        post(MESSAGES, "l8s-unknown", CHAT),
        post("/mcp", "l8s-unknown", "{}"),
    ] {
        let shown = format!("{request:?}");
        let response = gateway.clone().handle(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{shown}");
        assert_eq!(response.headers()[WWW_AUTHENTICATE], r#"Bearer realm="l8s""#, "{shown}");
    }
}

#[test]
fn callers_without_a_valid_key_write_no_log_line_however_often_they_try() {
    let text = logged(|_| async {
        let gateway = World::alice().0.gateway(config());
        for key in ["l8s-unknown"; 100] {
            let (status, _) = called(&gateway, post(CHAT_PATH, key, CHAT)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
    });
    assert_eq!(text, "");
}

#[tokio::test(start_paused = true)]
async fn a_refusal_says_to_retry_in_1_second_when_busy_in_5_when_not_ready_and_else_nothing() {
    let unready = World::unlisted().gateway(config());
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let queued = (0..ENGINE_WAITING).map(|_| post(CHAT_PATH, KEY, CHAT)).collect();
    let _held = busy(&gateway, &engine, queued).await;
    let full =
        "every engine serving Qwen3-0.6B at this key's label is full: each runs 4 requests and has 32 more waiting";
    let missing = r#"{"messages": []}"#;
    for (gateway, path, key, body, status, after) in [
        (&unready, CHAT_PATH, KEY, CHAT, 503, Some("5")),
        (&unready, MESSAGES, KEY, CHAT, 503, Some("5")),
        (&gateway, CHAT_PATH, KEY, missing, 400, None),
        (&gateway, CHAT_PATH, "l8s-unknown", CHAT, 401, None),
        (&gateway, CHAT_PATH, KEY, CHAT, 503, Some("1")),
        (&gateway, MESSAGES, KEY, CHAT, 503, Some("1")),
    ] {
        let shown = format!("{path} {key} {body}");
        let response = gateway.clone().handle(post(path, key, body)).await.unwrap();
        assert_eq!(response.status().as_u16(), status, "{shown}");
        let retry = response.headers().get(RETRY_AFTER).cloned();
        assert_eq!(retry, after.map(HeaderValue::from_static), "{shown}");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let refusal: Value = serde_json::from_slice(&body).unwrap();
        if after == Some("1") && path == CHAT_PATH {
            assert_eq!(refusal["error"]["message"], full);
            assert_eq!(refusal["error"]["code"], "engine_busy");
        } else if after == Some("1") {
            assert_eq!(refusal["error"]["type"], "overloaded_error");
            assert_eq!(refusal["error"]["message"], format!("engine_busy: {full}"));
        }
    }
}

#[tokio::test]
async fn liveness_is_the_health_ports_alone_while_readiness_needs_control_current() {
    for (world, ready) in [
        (World::unlisted(), StatusCode::SERVICE_UNAVAILABLE),
        (World::alice().0, StatusCode::OK),
    ] {
        let gateway = world.gateway(config());
        for (path, status) in [("/readyz", ready), ("/livez", StatusCode::NOT_FOUND)] {
            let request = Request::get(path).body(Empty::<Bytes>::new()).unwrap();
            let response = gateway.clone().handle(request).await.unwrap();
            assert_eq!(response.status(), status, "{path}");
            let headers = response.headers();
            assert_eq!(headers[CONNECTION], "close", "{path}");
            assert!(headers.get(LABEL_HEADER).is_none(), "{path}");
            assert!(headers.get(RETRY_AFTER).is_none(), "{path}");
        }
    }
    for (request, status) in [
        (Request::get("/livez"), StatusCode::OK),
        (Request::post("/livez"), StatusCode::NOT_FOUND),
        (Request::get("/readyz"), StatusCode::NOT_FOUND),
        (Request::get("/v1/models"), StatusCode::NOT_FOUND),
    ] {
        let request = request.body(Empty::<Bytes>::new()).unwrap();
        assert_eq!(live(&request).status(), status, "{request:?}");
    }
}

#[tokio::test]
async fn the_messages_api_refuses_in_anthropics_shape_with_the_code_in_its_message() {
    let gateway = World::alice().0.gateway(config());
    let call = async |path: &str, key: &str, body: &'static str| {
        let request = Request::post(path)
            .header("x-api-key", key)
            .body(Full::new(Bytes::from_static(body.as_bytes())))
            .unwrap();
        let response = gateway.clone().handle(request).await.unwrap();
        let id = response.headers()[REQUEST_ID].clone();
        let anthropics = response.headers().get("request-id").cloned();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&body).unwrap();
        (status, body, id, anthropics)
    };
    let operator = r#"{"model": "Qwen3-0.6B", "messages": [], "ctx_size": 4096}"#;
    let other = r#"{"model": "Other", "messages": []}"#;
    for (key, body, status, kind, code) in [
        (KEY, operator, 400, "invalid_request_error", "operator_field"),
        ("l8s-unknown", "{}", 401, "authentication_error", "invalid_api_key"),
        (KEY, other, 403, "permission_error", "no_deployment_for_label"),
    ] {
        let (got, refusal, id, anthropics) = call(MESSAGES, key, body).await;
        assert_eq!(got.as_u16(), status, "{code}");
        assert_eq!(refusal["type"], "error", "{refusal}");
        assert_eq!(refusal["error"]["type"], kind, "{refusal}");
        let message = refusal["error"]["message"].as_str().unwrap();
        assert!(message.starts_with(&format!("{code}: ")), "{refusal}");
        assert_eq!(refusal["request_id"], id.to_str().unwrap(), "{refusal}");
        assert_eq!(anthropics, Some(id), "{code}");
    }
    let (_, refusal, _, anthropics) = call(CHAT_PATH, "l8s-unknown", "{}").await;
    assert_eq!(refusal["error"]["code"], "invalid_api_key", "{refusal}");
    assert!(refusal.get("request_id").is_none(), "{refusal}");
    assert_eq!(anthropics, None);
    // The reason is the message, short; what to do is the hint beside it, in either shape.
    assert_eq!(
        refusal["error"]["message"], "the request has no open, unexpired key",
        "{refusal}"
    );
    assert_eq!(
        refusal["error"]["hint"], "send one as Authorization: Bearer <key> or x-api-key: <key>",
        "{refusal}"
    );
    let (_, refusal, _, _) = call(MESSAGES, KEY, other).await;
    assert_eq!(
        refusal["error"]["message"], "no_deployment_for_label: no engine serves Other at this key's tags",
        "{refusal}"
    );
    assert!(
        refusal["error"]["hint"]
            .as_str()
            .is_some_and(|h| h.contains("/v1/models")),
        "{refusal}"
    );
}

/// The request ID each answer carries in `x-request-id`, which must be a W3C trace-id.
fn request_id(response: &Response<Body>) -> String {
    let id = response.headers()[REQUEST_ID].to_str().unwrap().to_owned();
    let hex = id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    assert!(id.len() == 32 && hex && id != "0".repeat(32), "{id}");
    id
}

#[tokio::test]
async fn every_answer_carries_a_request_id_of_its_own_refusals_included() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let call = tokio::spawn(gateway.clone().handle(post(CHAT_PATH, KEY, CHAT)));
    engine.take().await.json(ANSWER).await;
    let answered = call.await.unwrap().unwrap();
    assert_eq!(answered.status(), StatusCode::OK);
    let call = tokio::spawn(gateway.clone().handle(post(CHAT_PATH, KEY, CHAT)));
    drop(engine.take().await);
    let failed = call.await.unwrap().unwrap();
    assert_eq!(failed.status(), StatusCode::BAD_GATEWAY);
    let mut answers = vec![answered, failed];
    for (key, path, body) in [
        (KEY, CHAT_PATH, "not json"),
        ("l8s-unknown", CHAT_PATH, CHAT),
        (KEY, "/v1/pull", "{}"),
    ] {
        answers.push(gateway.clone().handle(post(path, key, body)).await.unwrap());
    }
    let ids: BTreeSet<String> = answers.iter().map(request_id).collect();
    assert_eq!(ids.len(), answers.len(), "{ids:?}");
    for answer in &answers {
        assert!(answer.headers().get("request-id").is_none());
    }
}

#[test]
fn the_audit_lines_of_one_request_share_its_request_id_as_their_trace_id() {
    let mut sent = Vec::new();
    let log = logged(|_| async {
        let (world, engine) = World::alice();
        let gateway = world.gateway(config());
        let operator = r#"{"model": "Qwen3-0.6B", "messages": [], "n_cache_reuse": 256}"#;
        let other = r#"{"model": "Other", "messages": []}"#;
        for (body, answer) in [(CHAT, Some(200)), (CHAT, Some(500)), (operator, None), (other, None)] {
            let call = tokio::spawn(gateway.clone().handle(post(CHAT_PATH, KEY, body)));
            if let Some(status) = answer {
                engine.take().await.answer(status, "application/json", ANSWER).await;
            }
            sent.push(request_id(&call.await.unwrap().unwrap()));
        }
    });
    let mut traced: Vec<(String, Vec<String>)> = Vec::new();
    for line in log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["target"] == "audit")
    {
        let trace = line["fields"]["trace_id"].as_str().unwrap_or_default().to_owned();
        let action = line["fields"]["l8s.action"].as_str().unwrap().to_owned();
        match traced.last_mut() {
            Some((last, actions)) if *last == trace => actions.push(action),
            _ => traced.push((trace, vec![action])),
        }
    }
    let each = |actions: &[&str]| actions.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
    let expected: Vec<(String, Vec<String>)> = sent
        .into_iter()
        .zip([
            each(&["request_opened", "granted", "request_completed"]),
            each(&["request_opened", "granted", "request_failed"]),
            each(&["request_refused"]),
            each(&["request_opened"]),
        ])
        .collect();
    assert_eq!(traced, expected, "{log}");
}

#[tokio::test]
async fn each_shape_names_each_status_by_its_vendors_error_type() {
    for (status, anthropic, openai) in [
        (400, "invalid_request_error", "invalid_request_error"),
        (401, "authentication_error", "invalid_request_error"),
        (403, "permission_error", "invalid_request_error"),
        (404, "not_found_error", "not_found_error"),
        (408, "invalid_request_error", "invalid_request_error"),
        (413, "request_too_large", "invalid_request_error"),
        (429, "rate_limit_error", "rate_limit_error"),
        (500, "api_error", "server_error"),
        (502, "api_error", "server_error"),
        (503, "overloaded_error", "service_unavailable_error"),
        (504, "timeout_error", "server_error"),
    ] {
        let refusal = Refusal::new(StatusCode::from_u16(status).unwrap(), "x", "m");
        for (shape, kind) in [(true, anthropic), (false, openai)] {
            let response = refused(&refusal, shape, TraceId::random());
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let error: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(error["error"]["type"], kind, "{status} {shape}");
        }
    }
}

#[tokio::test]
async fn an_openai_shape_refusal_names_the_field_it_refuses_as_its_param() {
    let gateway = World::alice().0.gateway(config());
    let responses = "/v1/responses";
    for (path, body, param) in [
        (
            CHAT_PATH,
            r#"{"model": "Qwen3-0.6B", "messages": [], "n_cache_reuse": 256}"#,
            json!("n_cache_reuse"),
        ),
        (CHAT_PATH, r#"{"messages": []}"#, json!("model")),
        (CHAT_PATH, r#"{"model": "Qwen 3", "messages": []}"#, json!("model")),
        (
            CHAT_PATH,
            r#"{"model": "Qwen3-0.6B", "model": "Qwen3-0.6B"}"#,
            json!("model"),
        ),
        (
            CHAT_PATH,
            r#"{"model": "Qwen3-0.6B", "messages": [], "chat_template_kwargs": {"x": 1}}"#,
            json!("chat_template_kwargs"),
        ),
        (
            "/v1/embeddings",
            r#"{"model": "Qwen3-0.6B", "input": "hi", "user": "alice"}"#,
            json!("user"),
        ),
        (
            responses,
            r#"{"model": "Qwen3-0.6B", "input": "hi", "previous_response_id": "r"}"#,
            json!("previous_response_id"),
        ),
        (CHAT_PATH, r#"{"model": "#, Value::Null),
    ] {
        let (status, answer) = called(&gateway, post(path, KEY, body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let refusal: Value = serde_json::from_str(&answer).unwrap();
        let error = refusal["error"].as_object().unwrap();
        assert_eq!(error.get("param"), Some(&param), "{refusal}");
    }
}

#[test]
fn every_refusal_after_the_key_check_writes_one_audit_line_naming_its_code() {
    let text = logged(|log| async move {
        let mut at = 0;
        let mut walked = 0;
        let mut check = |code: String, expected: &str| {
            assert_eq!(code, expected);
            forbade_once(&log, &mut at, expected);
            walked += 1;
        };
        let (mut world, engine) = World::alice();
        let gateway = world.gateway(config());
        let (alice, ..) = objects(0);
        let mut beyond = session(&alice, OTHER_KEY, "finance");
        beyond.spec.label.push("legal".to_owned());
        put(&mut world.sessions, beyond);
        let (cordoned, _cordoned) = World::labels(&["finance"], &[("bob", "finance", &[KEY])], true);
        let cordoned = cordoned.gateway(Config {
            hold: Duration::from_millis(100),
            ..config()
        });
        let models = Request::get("/v1/models")
            .header(AUTHORIZATION, format!("Bearer {OTHER_KEY}"))
            .body(Full::new(Bytes::new()))
            .unwrap();
        let operator = r#"{"model": "Qwen3-0.6B", "messages": [], "n_cache_reuse": 256}"#;
        let other = r#"{"model": "Other", "messages": []}"#;
        for (request, code) in [
            (post(CHAT_PATH, KEY, operator), "operator_field"),
            (post(CHAT_PATH, KEY, r#"{"model": "#), "invalid_json"),
            (post(CHAT_PATH, KEY, r#"{"messages": []}"#), "missing_model"),
            (
                post(CHAT_PATH, KEY, r#"{"model": "Qwen 3", "messages": []}"#),
                "invalid_model",
            ),
            (post(CHAT_PATH, KEY, other), "no_deployment_for_label"),
            (post("/mcp", KEY, "{}"), "tools_not_enabled"),
            (post(CHAT_PATH, OTHER_KEY, CHAT), "label_exceeds_clearance"),
            (models, "label_exceeds_clearance"),
        ] {
            let response = gateway.clone().handle(request).await.unwrap();
            check(refusal_code(response).await, code);
        }
        let past = Request::post(CHAT_PATH)
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Stalled::new(MAX_BODY as u64 + 1))
            .unwrap();
        let response = gateway.clone().handle(past).await.unwrap();
        check(refusal_code(response).await, "body_too_large");

        // An engine on a cordoned node, and behind one slot held by a request never answered:
        // admission full, the slot wait, and the waiting share, a quarter of a 4 KiB budget,
        // which one of alice's longer prompts fills so bob's waits for no slot.
        let one_slot = |world: &World, body_budget: u32, slot_wait: Duration| {
            world.gateway(Config {
                body_budget,
                engine_parallel: 1,
                slot_wait,
                ..config()
            })
        };
        let (shared, engines) = World::labels(
            &["finance"],
            &[("alice", "finance", &[KEY]), ("bob", "finance", &["l8s-b"])],
            false,
        );
        let admitting = one_slot(&world, ROOMY, SLOT_WAIT);
        let waited = one_slot(&world, ROOMY, Duration::from_millis(100));
        let sharing = one_slot(&shared, 4 << 10, SLOT_WAIT);
        let queued: Vec<_> = (0..ENGINE_WAITING).map(|_| post(CHAT_PATH, KEY, CHAT)).collect();
        let mut held = busy(&admitting, &engine, queued).await;
        held.extend(busy(&waited, &engine, Vec::new()).await);
        let prompt = format!(
            r#"{{"model":"Qwen3-0.6B","messages":[{{"role":"user","content":"{}"}}]}}"#,
            "a".repeat(1 << 10)
        );
        held.extend(busy(&sharing, &engines[0], vec![post(CHAT_PATH, KEY, prompt)]).await);
        for (gateway, key, code) in [
            (&cordoned, KEY, "not_ready"),
            (&admitting, KEY, "engine_busy"),
            (&waited, KEY, "engine_busy"),
            (&sharing, "l8s-b", "engine_busy"),
        ] {
            let response = tokio::time::timeout(
                Duration::from_secs(5),
                gateway.clone().handle(post(CHAT_PATH, key, CHAT)),
            )
            .await
            .expect("refused within 5 s");
            check(refusal_code(response.unwrap()).await, code);
        }
        assert_eq!(walked, 13);
    });
    let line = text
        .lines()
        .find(|line| line.contains(r#""l8s.reason":"operator_field""#))
        .unwrap_or_else(|| panic!("{text}"));
    assert!(line.contains("request_refused"), "{line}");
    assert!(line.contains("gen_ai.conversation.id"), "{line}");
}

#[test]
fn the_label_header_lists_the_tags_in_order_in_the_fields_and_constants_of_the_charts_schema() {
    let schema: Value =
        serde_json::from_str(include_str!("../../../../deploy/chart/lemonnetes/label.schema.json")).unwrap();
    let properties = schema["properties"].as_object().unwrap();
    for (label, tags) in [
        (Label::new(["legal", "finance"]), json!(["finance", "legal"])),
        (Label::public(), json!([])),
    ] {
        let value: Value = serde_json::from_str(&label_value(&label)).unwrap();
        assert_eq!(
            value,
            json!({"version": 1, "confidentiality": tags, "integrity": "untrusted"})
        );
        let fields: BTreeSet<&String> = value.as_object().unwrap().keys().collect();
        assert_eq!(fields, properties.keys().collect());
        for required in schema["required"].as_array().unwrap() {
            assert!(fields.contains(&required.as_str().unwrap().to_owned()));
        }
        for (field, rule) in properties {
            if let Some(constant) = rule.get("const") {
                assert_eq!(&value[field], constant, "{field}");
            }
        }
        let confidentiality = value["confidentiality"].as_array().unwrap();
        assert!(confidentiality.iter().all(Value::is_string));
    }
}

#[test]
fn a_request_may_ask_for_a_later_class_than_its_keys_and_never_a_better_one() {
    let asks = |asked: Option<&'static str>, best| {
        let headers = asked
            .map(|asked| (CLASS, HeaderValue::from_static(asked)))
            .into_iter()
            .collect();
        class(&headers, best).map_err(|refusal| (refusal.status, refusal.code))
    };
    let refused = Err((StatusCode::BAD_REQUEST, "invalid_class"));
    for (asked, served) in [
        (None, Ok(Class::Agent)),
        (Some("background"), Ok(Class::Background)),
        (Some("interactive"), Ok(Class::Agent)),
        (Some("urgent"), refused),
    ] {
        assert_eq!(asks(asked, Class::Agent), served, "{asked:?}");
    }
}

#[tokio::test]
async fn lemonades_health_route_answers_its_version_and_only_the_models_the_key_may_use() {
    let people: &[(&str, &str, &[&str])] = &[("alice", "finance", &["l8s-a"]), ("bob", "legal", &["l8s-b"])];
    let (mut world, engines) = World::labels(&["finance", "legal"], people, false);
    // The other label's engine serves a model of its own.
    let mut other = objects(0).2;
    other.metadata = meta("qwen3-4b");
    other.spec.name = "Qwen3-4B".to_owned();
    other.spec.approved_for = vec!["legal".to_owned()];
    put(&mut world.models, other);
    let mut legal = world
        .deployments
        .as_reader()
        .get(&ObjectRef::new("engine-legal").within(NAMESPACE))
        .unwrap();
    Arc::make_mut(&mut legal).spec.model_name = "qwen3-4b".to_owned();
    put(&mut world.deployments, (*legal).clone());
    let gateway = world.gateway(config());
    // Lemonade's own answer names every label's engine, a declared one without `user.`; the
    // gateway's names none of them.
    let lemonade = r#"{"status":"ok","version":"2026.52.0","model_loaded":"user.engine-legal","all_models_loaded":[{"model_name":"engine-legal","checkpoint":"secret","recipe_options":{"ctx_size":8192}},{"model_name":"engine-finance","checkpoint":"secret","type":"llm","recipe":"llamacpp","pid":7,"recipe_options":{"ctx_size":65536,"llamacpp_args":"secret"},"parallel":{"requests":4,"kv":"per_request","context_tokens":16384,"slots":"secret"}}],"max_models":{"llm":2}}"#;
    for path in ["/api/v1/health", "/v1/health"] {
        let request = Request::get(path)
            .header(AUTHORIZATION, "Bearer l8s-a")
            .body(Empty::<Bytes>::new())
            .unwrap();
        let call = tokio::spawn({
            let gateway = gateway.clone();
            async move { called(&gateway, request).await }
        });
        let asked = engines[0].take().await;
        assert!(asked.text.starts_with("GET /api/v1/health "), "{}", asked.text);
        asked.json(lemonade).await;
        let (status, body) = call.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        assert!(!body.contains("Qwen3-4B") && !body.contains("legal"), "{path}: {body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            body,
            json!({"status": "ok", "version": "2026.52.0", "all_models_loaded": [{
                "model_name": "Qwen3-0.6B",
                "id": "Qwen3-0.6B",
                "type": "llm",
                "recipe": "llamacpp",
                "recipe_options": {"ctx_size": 16384},
                "parallel": {"requests": 4, "kv": "per_request", "context_tokens": 16384},
            }]}),
            "{path}"
        );
    }
    let unkeyed = Request::get("/api/v1/health").body(Empty::<Bytes>::new()).unwrap();
    assert_eq!(called(&gateway, unkeyed).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_key_closed_while_lemonade_answers_its_health_gets_the_refusal() {
    let (mut world, engine) = World::alice();
    let gateway = world.gateway(config());
    let request = Request::get("/api/v1/health")
        .header(AUTHORIZATION, format!("Bearer {KEY}"))
        .body(Empty::<Bytes>::new())
        .unwrap();
    let call = tokio::spawn({
        let gateway = gateway.clone();
        async move { called(&gateway, request).await }
    });
    let asked = engine.take().await;
    world
        .sessions
        .apply_watcher_event(&watcher::Event::Delete(objects(0).1));
    asked
        .json(r#"{"status":"ok","version":"2026.52.0","all_models_loaded":[]}"#)
        .await;
    let (status, body) = call.await.unwrap();
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert!(!body.contains("Qwen3-0.6B"), "{body}");
}

#[tokio::test]
async fn a_lemonade_that_fails_its_health_is_asked_once_for_all_its_models() {
    let (mut world, engine) = World::alice();
    let mut second = objects(0).2;
    second.metadata = meta("qwen3-4b");
    second.spec.name = "Qwen3-4B".to_owned();
    put(&mut world.models, second);
    let mut on_it = objects(engine.port()).3;
    on_it.metadata = meta("engine-finance-4b");
    on_it.spec.model_name = "qwen3-4b".to_owned();
    put(&mut world.deployments, on_it);
    let both = ["engine-finance", "engine-finance-4b"].map(str::to_owned);
    world
        .control
        .registrations([(engine.address(), Some(BTreeSet::from(both)))]);
    let gateway = world.gateway(config());
    let request = Request::get("/v1/health")
        .header(AUTHORIZATION, format!("Bearer {KEY}"))
        .body(Empty::<Bytes>::new())
        .unwrap();
    let call = tokio::spawn({
        let gateway = gateway.clone();
        async move { called(&gateway, request).await }
    });
    engine.take().await.answer(500, "application/json", "{}").await;
    let again = tokio::time::timeout(Duration::from_secs(1), async {
        let listener = tokio::net::TcpListener::from_std(engine.0.try_clone().unwrap()).unwrap();
        listener.accept().await.is_ok()
    });
    assert!(
        again.await.is_err(),
        "the failed Lemonade was asked again for its other model"
    );
    assert_eq!(call.await.unwrap().0, StatusCode::SERVICE_UNAVAILABLE);
}

/// A Lemonade's health answer, at `version`, with `name` loaded at `window` tokens a request and
/// `requests` at once.
fn loaded(version: &str, name: &str, window: u64, requests: u64) -> Value {
    let entry = json!({"model_name": name, "type": "llm", "recipe": "llamacpp", "recipe_options": {"ctx_size": window * requests}, "parallel": {"requests": requests, "context_tokens": window}});
    json!({"status": "ok", "version": version, "all_models_loaded": [entry]})
}

/// Answers each of `engines`' health probes with the answer beside it, or a failure for none.
/// Runs `meanwhile` once the last probe has come, before it's answered.
async fn lemonades(engines: &[(&Engine, Option<Value>)], meanwhile: impl FnOnce()) {
    let (taken, meanwhile) = (
        std::sync::atomic::AtomicUsize::new(0),
        std::sync::Mutex::new(Some(meanwhile)),
    );
    let answers = engines.iter().map(|(engine, health)| {
        let (taken, meanwhile) = (&taken, &meanwhile);
        async move {
            let asked = engine.take().await;
            if taken.fetch_add(1, Ordering::SeqCst) + 1 == engines.len() {
                meanwhile.lock().unwrap().take().unwrap()();
            }
            match health {
                Some(health) => asked.json(&health.to_string()).await,
                None => asked.answer(500, "application/json", "{}").await,
            }
        }
    });
    futures::future::join_all(answers).await;
}

/// `/api/v1/health` under `KEY`, its status and body, once `answer` has answered its probes.
async fn health_with(gateway: &Arc<Gateway>, answer: impl Future<Output = ()>) -> (StatusCode, Value) {
    let request = Request::get("/api/v1/health")
        .header(AUTHORIZATION, format!("Bearer {KEY}"))
        .body(Empty::<Bytes>::new())
        .unwrap();
    let call = tokio::spawn({
        let gateway = gateway.clone();
        async move { called(&gateway, request).await }
    });
    answer.await;
    let (status, body) = call.await.unwrap();
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn health_gives_each_model_the_smallest_window_of_the_engines_that_still_serve_it() {
    let (mut world, engines) = World::hosts(2);
    let gateway = world.gateway(config());
    let both = [
        (&engines[0], Some(loaded("2026.52.0", "engine-finance", 16384, 4))),
        (&engines[1], Some(loaded("2026.52.0", "engine-finance-1", 4096, 4))),
    ];
    let (status, body) = health_with(&gateway, lemonades(&both, || {})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["all_models_loaded"][0]["parallel"]["context_tokens"], 4096,
        "{body}"
    );
    // engine-finance-1 goes while its Lemonade answers: its window no longer counts.
    let reader = world.deployments.as_reader();
    let second = reader
        .get(&ObjectRef::new("engine-finance-1").within(NAMESPACE))
        .unwrap();
    let gone = watcher::Event::Delete(second.as_ref().clone());
    let removed = || world.deployments.apply_watcher_event(&gone);
    let (status, body) = health_with(&gateway, lemonades(&both, removed)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["all_models_loaded"][0]["parallel"]["context_tokens"], 16384,
        "{body}"
    );
}

#[tokio::test]
async fn health_lists_no_model_whose_engines_lemonade_didnt_confirm_loaded() {
    let (mut world, engines) = World::hosts(2);
    let mut other = objects(0).2;
    other.metadata = meta("qwen3-4b");
    other.spec.name = "Qwen3-4B".to_owned();
    put(&mut world.models, other);
    let mut second = world
        .deployments
        .as_reader()
        .get(&ObjectRef::new("engine-finance-1").within(NAMESPACE))
        .unwrap()
        .as_ref()
        .clone();
    second.spec.model_name = "qwen3-4b".to_owned();
    put(&mut world.deployments, second);
    let gateway = world.gateway(config());
    let probes = [
        (&engines[0], Some(loaded("2026.52.0", "engine-finance", 16384, 4))),
        (&engines[1], None),
    ];
    let (status, body) = health_with(&gateway, lemonades(&probes, || {})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed: Vec<&Value> = body["all_models_loaded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| &e["model_name"])
        .collect();
    assert_eq!(listed, [&json!("Qwen3-0.6B")], "{body}");
}

#[tokio::test]
async fn a_key_closed_while_every_lemonade_fails_its_health_gets_the_refusal_not_not_ready() {
    let (mut world, engine) = World::alice();
    let gateway = world.gateway(config());
    let (status, body) = health_with(&gateway, async {
        let asked = engine.take().await;
        world
            .sessions
            .apply_watcher_event(&watcher::Event::Delete(objects(0).1));
        asked.answer(500, "application/json", "{}").await;
    })
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}

#[tokio::test]
async fn health_lists_no_model_one_of_whose_engines_lemonade_didnt_confirm_loaded() {
    let (world, engines) = World::hosts(2);
    let gateway = world.gateway(config());
    let probes = [
        (&engines[0], Some(loaded("2026.52.0", "engine-finance", 16384, 4))),
        (&engines[1], None),
    ];
    let (status, body) = health_with(&gateway, lemonades(&probes, || {})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["all_models_loaded"], json!([]), "{body}");
}

#[tokio::test]
async fn health_gives_each_model_the_fewest_parallel_requests_of_its_engines_with_the_smallest_window() {
    let (world, engines) = World::hosts(2);
    let gateway = world.gateway(config());
    let probes = [
        (&engines[0], Some(loaded("2026.52.0", "engine-finance", 4096, 8))),
        (&engines[1], Some(loaded("2026.52.0", "engine-finance-1", 8192, 1))),
    ];
    let (status, body) = health_with(&gateway, lemonades(&probes, || {})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let entry = &body["all_models_loaded"][0];
    let parallel = &entry["parallel"];
    assert_eq!(
        (&parallel["context_tokens"], &parallel["requests"]),
        (&json!(4096), &json!(1)),
        "{body}"
    );
    // A client that reads only the engine's window gets the one a request has, too.
    assert_eq!(entry["recipe_options"]["ctx_size"], 4096, "{body}");
}

#[tokio::test]
async fn health_answers_the_oldest_version_of_the_lemonades_still_serving_the_key() {
    let (mut world, engines) = World::hosts(2);
    let gateway = world.gateway(config());
    let probes = [
        (&engines[0], Some(loaded("2026.52.0", "engine-finance", 16384, 4))),
        (&engines[1], Some(loaded("2026.44.1", "engine-finance-1", 16384, 4))),
    ];
    for _ in 0..4 {
        let (status, body) = health_with(&gateway, lemonades(&probes, || {})).await;
        assert_eq!(
            (status, &body["version"]),
            (StatusCode::OK, &json!("2026.44.1")),
            "{body}"
        );
    }
    // engine-finance-1 goes while its Lemonade answers: its version no longer counts.
    let reader = world.deployments.as_reader();
    let second = reader
        .get(&ObjectRef::new("engine-finance-1").within(NAMESPACE))
        .unwrap();
    let gone = watcher::Event::Delete(second.as_ref().clone());
    let removed = || world.deployments.apply_watcher_event(&gone);
    let (status, body) = health_with(&gateway, lemonades(&probes, removed)).await;
    assert_eq!(
        (status, &body["version"]),
        (StatusCode::OK, &json!("2026.52.0")),
        "{body}"
    );
}

#[tokio::test]
async fn health_asks_every_lemonade_at_once() {
    let (world, engines) = World::hosts(2);
    let gateway = world.gateway(config());
    let request = Request::get("/api/v1/health")
        .header(AUTHORIZATION, format!("Bearer {KEY}"))
        .body(Empty::<Bytes>::new())
        .unwrap();
    let call = tokio::spawn({
        let gateway = gateway.clone();
        async move { called(&gateway, request).await }
    });
    let both = tokio::time::timeout(
        Duration::from_secs(2),
        futures::future::join(engines[0].take(), engines[1].take()),
    );
    let (first, second) = both
        .await
        .expect("the second Lemonade was asked only after the first answered");
    for (asked, name) in [(first, "engine-finance"), (second, "engine-finance-1")] {
        asked.json(&loaded("2026.52.0", name, 16384, 4).to_string()).await;
    }
    assert_eq!(call.await.unwrap().0, StatusCode::OK);
}

#[tokio::test]
async fn health_asked_at_once_by_two_callers_asks_lemonade_once() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let calls: Vec<_> = (0..2)
        .map(|_| {
            let request = Request::get("/api/v1/health")
                .header(AUTHORIZATION, format!("Bearer {KEY}"))
                .body(Empty::<Bytes>::new())
                .unwrap();
            let gateway = gateway.clone();
            tokio::spawn(async move { called(&gateway, request).await })
        })
        .collect();
    let asked = engine.take().await;
    let again = tokio::time::timeout(Duration::from_secs(1), async {
        let listener = tokio::net::TcpListener::from_std(engine.0.try_clone().unwrap()).unwrap();
        listener.accept().await.is_ok()
    });
    assert!(
        again.await.is_err(),
        "Lemonade was asked again while its first answer was coming"
    );
    asked
        .json(&loaded("2026.52.0", "engine-finance", 16384, 4).to_string())
        .await;
    for call in calls {
        assert_eq!(call.await.unwrap().0, StatusCode::OK);
    }
}

#[tokio::test]
async fn a_health_check_whose_caller_left_leaves_no_answer_behind_for_the_next() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let ask = || {
        let request = Request::get("/api/v1/health")
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Empty::<Bytes>::new())
            .unwrap();
        let gateway = gateway.clone();
        tokio::spawn(async move { called(&gateway, request).await })
    };
    let first = ask();
    let asked = engine.take().await;
    first.abort();
    asked
        .json(&loaded("2026.44.1", "engine-finance", 16384, 4).to_string())
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let second = ask();
    let again = tokio::time::timeout(Duration::from_secs(2), engine.take())
        .await
        .expect("the next health check took the answer its caller left");
    again
        .json(&loaded("2026.52.0", "engine-finance", 16384, 4).to_string())
        .await;
    let (status, body) = second.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("2026.52.0"), "{body}");
}
