use std::collections::BTreeSet;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use control::policy::Label;
use control::{ErrorCode, ErrorReply, KeyHash};
use futures::stream;
use http::header::{ALLOW, AUTHORIZATION, CONNECTION, RETRY_AFTER};
use http::{Method, Request, StatusCode};
use http_body::Frame;
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use kube::runtime::watcher;
use serde_json::{Value, json};

use crate::admit::ENGINE_WAITING;
use crate::budget::MAX_BODY;
use crate::{HEADERS_TIMEOUT, SLOT_WAIT};

use super::*;
use crate::harness::*;

#[tokio::test]
async fn a_path_not_served_or_a_method_its_route_doesnt_take_is_refused() {
    let gateway = Arc::new(Gateway::new(
        control().0,
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        PARALLEL,
    ));
    for (method, path, status, code, allowed) in [
        (
            Method::GET,
            "/v1/embeddings",
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            Some("POST"),
        ),
        (
            Method::DELETE,
            "/v1/models",
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            Some("GET"),
        ),
        (
            Method::GET,
            "/v1/audio/speech",
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            Some("POST"),
        ),
        (
            Method::GET,
            "/mcp",
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            Some("POST, DELETE"),
        ),
        (
            Method::POST,
            "/v1/completions",
            StatusCode::NOT_FOUND,
            "route_not_served",
            None,
        ),
        (
            Method::POST,
            "/v1/images/edits",
            StatusCode::NOT_FOUND,
            "route_not_served",
            None,
        ),
    ] {
        let request = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Empty::<Bytes>::new())
            .unwrap();
        let response = gateway.clone().handle(request).await.unwrap();
        assert_eq!(response.status(), status, "{method} {path}");
        assert_eq!(
            response.headers().get(ALLOW).map(|v| v.to_str().unwrap()),
            allowed,
            "{method} {path}"
        );
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let refused: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(refused["error"]["code"], code, "{method} {path}");
        if status == StatusCode::NOT_FOUND {
            let message = refused["error"]["message"].as_str().unwrap();
            assert!(
                Route::ALL.iter().all(|r| message.contains(r.path())),
                "{message}"
            );
            assert!(
                message.ends_with(
                    ", /v1/models, /v1/models/{id}, and /mcp, and all but /v1/messages and /mcp also under /api"
                ),
                "{message}"
            );
        }
    }
}

#[tokio::test]
async fn each_route_lemonade_serves_under_api_v1_answers_there_as_under_v1() {
    let (control, _sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control, engine);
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
    let operator = r#"{"model": "Qwen3-0.6B", "messages": [], "input": "hi", "id_slot": 0}"#;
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
            let status = response.status();
            let allowed = response.headers().get(ALLOW).cloned();
            let code = refusal_code(response).await;
            answers.push((status, allowed, code));
        }
        assert_eq!(answers[0], answers[1], "{method} {route}");
    }
    // What Lemonade itself serves only under /v1, and what the gateway doesn't serve at all,
    // isn't served under any other prefix.
    for path in [
        "/api/v1/messages",
        "/api/v1/pull",
        "/api/v1/load",
        "/api/v1/mcp",
        "/api/mcp",
        "/api/v0/chat/completions",
        "/v0/chat/completions",
        "/api/api/v1/chat/completions",
        "/api/v1/models/Qwen3-0.6B/files",
        "/v1/models/",
    ] {
        let response = send(Method::POST, path, "{}").await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert_eq!(refusal_code(response).await, "route_not_served", "{path}");
    }
    // An alias reaches the engine at the route's /v1 path.
    let call = tokio::spawn(send(Method::POST, "/api/v1/chat/completions", CHAT));
    let (mut socket, _) = engine.accept().await.unwrap();
    let request = received(&mut socket).await;
    assert!(
        request.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"),
        "{request}"
    );
    answer(call, socket).await;
}

#[tokio::test]
async fn one_model_is_answered_only_to_a_key_whose_label_may_use_it() {
    let (control, _engines) = world(
        &["finance"],
        &[
            ("alice", "finance", &["l8s-a"]),
            ("bob", "legal", &["l8s-b"]),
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
    let get = |key: &str, path: &str| {
        gateway.clone().handle(
            Request::get(path)
                .header(AUTHORIZATION, format!("Bearer {key}"))
                .body(Empty::<Bytes>::new())
                .unwrap(),
        )
    };
    for path in ["/v1/models/Qwen3-0.6B", "/api/v1/models/Qwen3-0.6B"] {
        let response = get("l8s-a", path).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let model: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(model["id"], "Qwen3-0.6B");
        assert_eq!(model["object"], "model");
        assert_eq!(model["owned_by"], "l8s");
    }
    // Another label's model, and one that doesn't exist, are refused alike.
    for (key, path) in [
        ("l8s-b", "/v1/models/Qwen3-0.6B"),
        ("l8s-a", "/v1/models/Qwen3-4B"),
        ("l8s-a", "/api/v1/models/qwen3"),
    ] {
        let response = get(key, path).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{key} {path}");
        assert_eq!(
            refusal_code(response).await,
            "model_not_found",
            "{key} {path}"
        );
    }
}

#[tokio::test]
async fn every_answer_carries_the_label_once_the_session_is_known_and_none_before() {
    let gateway = Arc::new(Gateway::new(
        control().0,
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        PARALLEL,
    ));
    let call = |path: &str, key: &str, body: &'static str| {
        Request::post(path)
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .body(Full::new(Bytes::from_static(body.as_bytes())))
            .unwrap()
    };
    let refused = gateway
        .clone()
        .handle(call("/v1/chat/completions", KEY, "not json"))
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let value: Value =
        serde_json::from_str(refused.headers()[LABEL_HEADER].to_str().unwrap()).unwrap();
    assert_eq!(
        value,
        json!({"version": 1, "confidentiality": ["finance"], "integrity": "untrusted"})
    );
    for (path, key) in [
        ("/v1/chat/completions", "l8s-unknown"),
        ("/api/v1/pull", KEY),
    ] {
        let response = gateway.clone().handle(call(path, key, "{}")).await.unwrap();
        assert!(!response.status().is_success(), "{path}");
        assert!(response.headers().get(LABEL_HEADER).is_none(), "{path}");
    }
    let unknown = gateway
        .clone()
        .handle(call("/v1/chat/completions", "l8s-unknown", "{}"))
        .await
        .unwrap();
    assert_eq!(unknown.headers()[CONNECTION], "close");
}

#[tokio::test]
async fn every_answer_before_the_key_is_checked_closes_the_connection() {
    let gateway = Arc::new(Gateway::new(
        control().0,
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        PARALLEL,
    ));
    for (request, status) in [
        (Request::post("/v1/completions"), StatusCode::NOT_FOUND),
        (
            Request::get("/v1/embeddings"),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (Request::get("/readyz"), StatusCode::OK),
    ] {
        let request = request.body(Empty::<Bytes>::new()).unwrap();
        let shown = format!("{request:?}");
        let response = gateway.clone().handle(request).await.unwrap();
        assert_eq!(response.status(), status, "{shown}");
        assert_eq!(response.headers()[CONNECTION], "close", "{shown}");
    }
}

#[tokio::test]
async fn a_request_refused_while_the_gateway_or_its_engine_isnt_ready_says_when_to_retry() {
    let gateway = Arc::new(Gateway::new(
        unlisted(),
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        PARALLEL,
    ));
    let request = Request::post("/v1/chat/completions")
        .header(AUTHORIZATION, format!("Bearer {KEY}"))
        .body(Full::new(Bytes::from_static(
            br#"{"model": "Qwen3-0.6B", "messages": []}"#,
        )))
        .unwrap();
    let response = gateway.handle(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[RETRY_AFTER], "5");
    for anthropic in [false, true] {
        let not_ready = Refusal::from(ErrorReply::from(ErrorCode::NotReady));
        assert_eq!(refused(&not_ready, anthropic).headers()[RETRY_AFTER], "5");
        let denied = Refusal::new(StatusCode::FORBIDDEN, "denied", "no");
        assert!(
            refused(&denied, anthropic)
                .headers()
                .get(RETRY_AFTER)
                .is_none()
        );
    }
}

#[tokio::test]
async fn liveness_is_the_health_ports_alone_while_readiness_needs_control_current() {
    for (control, ready) in [
        (unlisted(), StatusCode::SERVICE_UNAVAILABLE),
        (control().0, StatusCode::OK),
    ] {
        let gateway = Arc::new(Gateway::new(
            control,
            "lemonade-key".to_owned(),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        for (path, status) in [("/readyz", ready), ("/livez", StatusCode::NOT_FOUND)] {
            let response = gateway
                .clone()
                .handle(Request::get(path).body(Empty::<Bytes>::new()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), status, "{path}");
            assert!(response.headers().get(LABEL_HEADER).is_none(), "{path}");
            assert!(response.headers().get(RETRY_AFTER).is_none(), "{path}");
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
    let gateway = Arc::new(Gateway::new(
        control().0,
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        PARALLEL,
    ));
    let call = |path: &str, key: &str, body: &'static str| {
        Request::post(path)
            .header("x-api-key", key)
            .body(Full::new(Bytes::from_static(body.as_bytes())))
            .unwrap()
    };
    for (key, body, status, kind, code) in [
        (
            KEY,
            r#"{"model": "Qwen3-0.6B", "messages": [], "ctx_size": 4096}"#,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "operator_field",
        ),
        (
            "l8s-unknown",
            "{}",
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "invalid_api_key",
        ),
        (
            KEY,
            r#"{"model": "Other", "messages": []}"#,
            StatusCode::FORBIDDEN,
            "permission_error",
            "no_deployment_for_label",
        ),
    ] {
        let response = gateway
            .clone()
            .handle(call("/v1/messages", key, body))
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let refusal: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(refusal["type"], "error", "{refusal}");
        assert_eq!(refusal["error"]["type"], kind, "{refusal}");
        let message = refusal["error"]["message"].as_str().unwrap();
        assert!(message.starts_with(&format!("{code}: ")), "{refusal}");
    }
    let chat = gateway
        .handle(call("/v1/chat/completions", "l8s-unknown", "{}"))
        .await
        .unwrap();
    let body = chat.into_body().collect().await.unwrap().to_bytes();
    let refusal: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(refusal["error"]["code"], "invalid_api_key", "{refusal}");
}

#[tokio::test]
async fn an_unknown_key_is_refused_before_its_body_is_read() {
    let gateway = Arc::new(Gateway::new(
        control().0,
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        PARALLEL,
    ));
    let never_ends = StreamBody::new(stream::pending::<Result<Frame<Bytes>, Infallible>>());
    let request = Request::post("/v1/chat/completions")
        .header(AUTHORIZATION, "Bearer l8s-unknown")
        .body(never_ends)
        .unwrap();
    let response = tokio::time::timeout(Duration::from_secs(5), gateway.handle(request))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"],
        "invalid_api_key"
    );
}

#[test]
fn a_request_refused_before_it_opens_is_audited_under_its_key() {
    let logged = Captured::default();
    let seen = logged.clone();
    let _logging = log_json(move || seen.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let gateway = Arc::new(Gateway::new(
            control().0,
            "lemonade-key".to_owned(),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        let response = gateway
            .handle(
                Request::post("/v1/chat/completions")
                    .header(AUTHORIZATION, format!("Bearer {KEY}"))
                    .body(Full::new(Bytes::from_static(
                        br#"{"model": "Qwen3-0.6B", "messages": [], "id_slot": 0}"#,
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    });
    let text = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
    let line = text
        .lines()
        .find(|line| line.contains("request_refused"))
        .unwrap_or_else(|| panic!("{text}"));
    assert!(line.contains(r#""l8s.reason":"operator_field""#), "{line}");
    assert!(line.contains(r#""l8s.decision":"forbid""#), "{line}");
    assert!(line.contains("gen_ai.conversation.id"), "{line}");
}

#[test]
fn every_refusal_after_the_key_check_writes_one_audit_line_naming_its_code() {
    let logged = Captured::default();
    let seen = logged.clone();
    let _logging = log_json(move || seen.clone());
    let mut walked = Vec::new();
    let mut at = 0;
    let mut check = |code: String, expected: &str| {
        assert_eq!(code, expected);
        forbade_once(&logged, &mut at, expected);
        walked.push(expected.to_owned());
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (control, _sessions, engine) = control();
        let engine = tokio::net::TcpListener::from_std(engine).unwrap();
        let gateway = Arc::new(Gateway::new(
            control.clone(),
            "lemonade-key".to_owned(),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        let send = |request| gateway.clone().handle(request);
        let path = "/v1/chat/completions";
        for (body, code) in [
            (
                r#"{"model": "Qwen3-0.6B", "messages": [], "id_slot": 0}"#,
                "operator_field",
            ),
            (r#"{"model": "#, "invalid_json"),
            (r#"{"messages": []}"#, "missing_model"),
            (r#"{"model": "Qwen 3", "messages": []}"#, "invalid_model"),
            (
                r#"{"model": "Other", "messages": []}"#,
                "no_deployment_for_label",
            ),
        ] {
            check(
                refusal_code(send(chat(KEY, path, body)).await.unwrap()).await,
                code,
            );
        }
        let past = Request::post(path)
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Stalled::new(MAX_BODY as u64 + 1))
            .unwrap();
        check(
            refusal_code(gateway.clone().handle(past).await.unwrap()).await,
            "body_too_large",
        );
        let tools = Request::post("/mcp")
            .header(AUTHORIZATION, format!("Bearer {KEY}"))
            .body(Full::new(Bytes::from_static(b"{}")))
            .unwrap();
        check(
            refusal_code(send(tools).await.unwrap()).await,
            "tools_not_enabled",
        );

        // After the request opens, behind an engine whose one slot a request holds that it
        // never answers: admission full, the slot wait, and the waiting share.
        let one_slot = |control, budget, wait| {
            Arc::new(
                Gateway::new(control, "lemonade-key".to_owned(), budget, IDLE, 1)
                    .with_waits(HEADERS_TIMEOUT, wait),
            )
        };
        let admitting = one_slot(control.clone(), ROOMY, SLOT_WAIT);
        let _running = fill(&admitting, &engine, KEY).await;
        let _waiting = queue(&admitting, (0..ENGINE_WAITING).map(|_| sized(KEY, CHAT))).await;
        let at_once = |gateway: &Arc<Gateway>, key: &str| {
            tokio::time::timeout(
                Duration::from_secs(5),
                gateway.clone().handle(sized(key, CHAT)),
            )
        };
        let refused = at_once(&admitting, KEY).await.expect("refused at once");
        check(refusal_code(refused.unwrap()).await, "engine_busy");
        let waited = one_slot(control, ROOMY, Duration::from_millis(100));
        let _running = fill(&waited, &engine, KEY).await;
        check(
            refusal_code(waited.clone().handle(sized(KEY, CHAT)).await.unwrap()).await,
            "engine_busy",
        );
        // A label's waiting requests may hold a quarter of the budget: 1 KiB, which one of
        // alice's longer prompts fills, so bob's waits for no slot.
        let (shared, engines) = world(
            &["finance"],
            &[("alice", "finance", &[KEY]), ("bob", "finance", &["l8s-b"])],
            false,
        );
        let shared = one_slot(shared, 4 << 10, SLOT_WAIT);
        let _running = fill(&shared, &engines[0], KEY).await;
        let prompt = format!(
            r#"{{"model":"Qwen3-0.6B","messages":[{{"role":"user","content":"{}"}}]}}"#,
            "a".repeat(1 << 10)
        );
        let _holder = queue(&shared, [sized(KEY, prompt)]).await;
        let refused = at_once(&shared, "l8s-b").await.expect("refused at once");
        check(refusal_code(refused.unwrap()).await, "engine_busy");
    });
    assert_eq!(walked.len(), 10, "{walked:?}");
}

#[test]
fn every_refusal_of_a_session_beyond_its_clearance_or_at_an_unready_engine_writes_one_audit_line() {
    let logged = Captured::default();
    let seen = logged.clone();
    let _logging = log_json(move || seen.clone());
    let mut at = 0;
    let mut check = |code: String, expected: &str| {
        assert_eq!(code, expected);
        forbade_once(&logged, &mut at, expected);
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (control, mut sessions, _engine) = control();
        let gateway = Arc::new(Gateway::new(
            control,
            "lemonade-key".to_owned(),
            ROOMY,
            IDLE,
            PARALLEL,
        ));
        let send = |request| gateway.clone().handle(request);
        let path = "/v1/chat/completions";
        // A session beyond its person's clearance.
        let (_, mut beyond, ..) = objects(0);
        beyond.metadata.name = Some(String::from(KeyHash::of(OTHER_KEY)));
        beyond.metadata.uid = Some("uid-beyond".to_owned());
        beyond.spec.label = vec!["finance".to_owned(), "legal".to_owned()];
        sessions.apply_watcher_event(&watcher::Event::Apply(beyond));
        check(
            refusal_code(send(chat(OTHER_KEY, path, CHAT)).await.unwrap()).await,
            "label_exceeds_clearance",
        );
        let models = Request::get("/v1/models")
            .header(AUTHORIZATION, format!("Bearer {OTHER_KEY}"))
            .body(Full::new(Bytes::new()))
            .unwrap();
        check(
            refusal_code(send(models).await.unwrap()).await,
            "label_exceeds_clearance",
        );

        // An engine on a cordoned node.
        let (cordoned, _engines) = world(&["finance"], &[("bob", "finance", &[KEY])], true);
        let gateway = Arc::new(
            Gateway::new(cordoned, "lemonade-key".to_owned(), ROOMY, IDLE, PARALLEL)
                .with_hold(Duration::from_millis(100)),
        );
        check(
            refusal_code(gateway.handle(chat(KEY, path, CHAT)).await.unwrap()).await,
            "not_ready",
        );
    });
}

#[tokio::test(start_paused = true)]
async fn a_busy_engine_says_to_retry_in_1_second_in_both_shapes() {
    let (control, _sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control, engine);
    let _running = fill(&gateway, &engine, KEY).await;
    let _waiting = queue(&gateway, (0..ENGINE_WAITING).map(|_| sized(KEY, CHAT))).await;
    for path in ["/v1/chat/completions", "/v1/messages"] {
        let (status, after) = retry_after(&gateway, chat(KEY, path, CHAT)).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{path}");
        assert_eq!(after.as_deref(), Some("1"), "{path}");
    }
    let response = gateway
        .clone()
        .handle(chat(KEY, "/v1/chat/completions", CHAT))
        .await
        .unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let refusal: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        refusal["error"]["message"],
        "every engine serving Qwen3-0.6B at this key's label is full: each runs 4 requests and has 32 more waiting; try again shortly"
    );
    assert_eq!(refusal["error"]["code"], "engine_busy");
}

#[tokio::test]
async fn an_unready_gateway_says_to_retry_in_5_seconds_and_other_refusals_say_nothing() {
    let unready = Arc::new(Gateway::new(
        unlisted(),
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        PARALLEL,
    ));
    for path in ["/v1/chat/completions", "/v1/messages"] {
        let (status, after) = retry_after(&unready, chat(KEY, path, CHAT)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(after.as_deref(), Some("5"), "{path}");
    }
    let gateway = Arc::new(Gateway::new(
        control().0,
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        PARALLEL,
    ));
    for (key, body, status) in [
        (KEY, r#"{"messages": []}"#, StatusCode::BAD_REQUEST),
        ("l8s-unknown", CHAT, StatusCode::UNAUTHORIZED),
    ] {
        let (got, after) = retry_after(&gateway, chat(key, "/v1/chat/completions", body)).await;
        assert_eq!(got, status);
        assert_eq!(after, None);
    }
}

#[test]
fn version_1_lists_the_tags_in_order() {
    let value: Value =
        serde_json::from_str(&label_value(&Label::new(["legal", "finance"]))).unwrap();
    assert_eq!(
        value,
        json!({"version": 1, "confidentiality": ["finance", "legal"], "integrity": "untrusted"})
    );
}

#[test]
fn public_data_has_no_tags() {
    let value: Value = serde_json::from_str(&label_value(&Label::public())).unwrap();
    assert_eq!(value["confidentiality"], json!([]));
}

#[test]
fn the_header_has_the_fields_and_constants_of_the_charts_schema() {
    let schema: Value = serde_json::from_str(include_str!(
        "../../../../deploy/chart/lemonnetes/label.schema.json"
    ))
    .unwrap();
    let value: Value = serde_json::from_str(&label_value(&Label::new(["finance"]))).unwrap();
    let fields: BTreeSet<&String> = value.as_object().unwrap().keys().collect();
    let properties = schema["properties"].as_object().unwrap();
    assert_eq!(fields, properties.keys().collect());
    for required in schema["required"].as_array().unwrap() {
        assert!(fields.contains(&required.as_str().unwrap().to_owned()));
    }
    for (field, rule) in properties {
        if let Some(constant) = rule.get("const") {
            assert_eq!(&value[field], constant, "{field}");
        }
    }
    assert!(
        value["confidentiality"]
            .as_array()
            .unwrap()
            .iter()
            .all(Value::is_string)
    );
}
