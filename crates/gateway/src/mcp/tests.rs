use std::sync::Mutex as StdMutex;

use control::crd::{Model, ModelDeployment, Session, Tool, User};
use control::{Control, DEFAULT_MAX_SESSION_LIFETIME, Stores};
use http::header::{AUTHORIZATION, ORIGIN};
use http_body_util::Empty;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use k8s_openapi::api::core::v1::Node;
use k8s_openapi::api::discovery::v1::EndpointSlice;
use kube::runtime::{reflector, watcher};
use tokio::io::AsyncWriteExt;

use super::*;
use crate::Config;
use crate::harness::{
    Engine, KEY, NAMESPACE, OTHER_KEY, Stalled, called, config, forbade_once, logged, meta, put,
    refusal_code, session,
};

/// A key at `{finance, legal}`, above alice's clearance since it narrowed to finance.
const NARROWED_KEY: &str = "l8s-test-narrowed";
const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
const RUN: &str = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"runner_run","arguments":{}}}"#;
const SEARCH: &str =
    r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"search_run"}}"#;
const ABSENT: &str =
    r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"absent_tool"}}"#;
const BATCH: &str = r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#;
const READ: &str = r#"{"jsonrpc":"2.0","id":1,"method":"resources/read"}"#;
const UNVERSIONED: &str = r#"{"id":1,"method":"ping"}"#;
const PING: &str = r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#;

/// Control with every cache listed: alice, cleared for finance, holds `KEY` and `OTHER_KEY` at
/// finance and `NARROWED_KEY` at `{finance, legal}`; tool `runner` is approved for finance, and
/// `search` reaches the internet.
fn control() -> Control {
    // `World` has no writer for tools, so this fills caches of its own.
    let (users, mut users_writer) = reflector::store();
    let (sessions, mut sessions_writer) = reflector::store();
    let (tools, mut tools_writer) = reflector::store();
    let alice: User = serde_json::from_value(json!({
        "metadata": meta("alice"),
        "spec": {"clearance": ["finance"]},
    }))
    .unwrap();
    for key in [KEY, OTHER_KEY, NARROWED_KEY] {
        let mut held = session(&alice, key, "finance");
        if key == NARROWED_KEY {
            held.spec.label.push("legal".to_owned());
        }
        put(&mut sessions_writer, held);
    }
    put(&mut users_writer, alice);
    for (name, internet) in [("runner", false), ("search", true)] {
        let tool: Tool = serde_json::from_value(json!({
            "metadata": meta(name),
            "spec": {
                "server": {"service": {"name": name}, "port": 8080},
                "capabilities": {"internet": internet},
                "approvedFor": ["finance"],
                "isolation": "perCall",
                "tools": [{"name": "run", "description": "Runs code.", "inputSchema": {"type": "object", "properties": {"code": {"type": "string"}}, "required": ["code"]}}],
            },
        }))
        .unwrap();
        put(&mut tools_writer, tool);
    }
    let stores = Stores {
        users,
        sessions,
        models: reflector::store().0,
        deployments: reflector::store().0,
        nodes: reflector::store().0,
        endpoint_slices: reflector::store().0,
        tools,
    };
    let client =
        kube::Client::try_from(kube::Config::new("http://127.0.0.1:1".parse().unwrap())).unwrap();
    let api = kube::Api::namespaced(client, NAMESPACE);
    let control = Control::new(stores, api, NAMESPACE, DEFAULT_MAX_SESSION_LIFETIME);
    control.observe::<User>(&Ok(watcher::Event::InitDone));
    control.observe::<Session>(&Ok(watcher::Event::InitDone));
    control.observe::<Model>(&Ok(watcher::Event::InitDone));
    control.observe::<ModelDeployment>(&Ok(watcher::Event::InitDone));
    control.observe::<Node>(&Ok(watcher::Event::InitDone));
    control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
    control.observe::<Tool>(&Ok(watcher::Event::InitDone));
    control
}

/// Each request agentgateway received: its method, headers, and body.
type Received = Arc<StdMutex<Vec<(Method, http::HeaderMap, Bytes)>>>;

/// A gateway serving tools through an agentgateway that records each request and answers
/// `status` in session-1.
async fn gateway(status: StatusCode) -> (Arc<Gateway>, Received) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tools = Some(format!("http://{}/mcp", listener.local_addr().unwrap()));
    let received = Received::default();
    let seen = received.clone();
    tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let seen = seen.clone();
            let service = service_fn(move |request: Request<hyper::body::Incoming>| {
                let seen = seen.clone();
                async move {
                    let (parts, body) = request.into_parts();
                    let body = body.collect().await.unwrap().to_bytes();
                    seen.lock()
                        .unwrap()
                        .push((parts.method, parts.headers, body));
                    Response::builder()
                        .status(status)
                        .header(CONTENT_TYPE, "application/json")
                        .header(SESSION, "session-1")
                        .body(Full::new(Bytes::from_static(
                            br#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
                        )))
                }
            });
            tokio::spawn(http1::Builder::new().serve_connection(TokioIo::new(socket), service));
        }
    });
    let gateway = Gateway::new(control(), Config { tools, ..config() });
    (Arc::new(gateway), received)
}

/// A message from `key`, in MCP `session` if given, with label headers no client may set.
fn mcp(key: &str, session: Option<&str>, body: &'static str) -> Request<Full<Bytes>> {
    let request = Request::post("/mcp")
        .header(AUTHORIZATION, format!("Bearer {key}"))
        .header(ACCEPT, "application/json, text/event-stream")
        .header(TAGS_HEADER, "")
        .header(
            crate::routes::LABEL_HEADER,
            r#"{"version":1,"confidentiality":[],"integrity":"untrusted"}"#,
        );
    let request = match session {
        Some(session) => request.header(SESSION, session),
        None => request,
    };
    request.body(Full::new(Bytes::from(body))).unwrap()
}

async fn answer(response: Response<crate::Body>) -> (StatusCode, Value) {
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn tags_that_are_no_header_value_are_refused_not_sent_as_public() {
    let (gateway, received) = gateway(StatusCode::OK).await;
    let label = Label::new(["fin\nance"]);
    let request = mcp(KEY, None, INITIALIZE);
    let response = gateway
        .call_tools(
            KeyHash::of(KEY),
            TraceId::random(),
            "uid-alice",
            &label,
            request,
        )
        .await;
    let (status, refused) = answer(response).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(message.starts_with("internal_error: "), "{message}");
    assert!(received.lock().unwrap().is_empty());
}

#[test]
fn one_message_of_the_methods_tools_need_passes_and_a_call_names_its_tool() {
    let deep = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"runner_run","arguments":{{"code":{}{}}}}}}}"#,
        "[".repeat(65),
        "]".repeat(65)
    );
    let zeros = format!("[{}0]", "0,".repeat(100_000));
    let long = format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"arguments":{{"code":{zeros}}},"name":"runner_run"}}}}"#
    );
    for (checked, bodies) in [
        (
            Ok(None),
            vec![
                INITIALIZE,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                r#"{"jsonrpc":"2.0","id":"a","result":{}}"#,
            ],
        ),
        (Ok(Some("runner_run")), vec![RUN, &long]),
        (
            Ok(Some("bare")),
            vec![r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"bare"}}"#],
        ),
        (Err("batch_not_served"), vec![BATCH]),
        (
            Err("method_not_served"),
            vec![
                READ,
                r#"{"jsonrpc":"2.0","id":1,"method":"sampling/createMessage"}"#,
            ],
        ),
        (
            Err("invalid_message"),
            vec![
                UNVERSIONED,
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{}}"#,
                r#"{"jsonrpc":"2.0","result":{}}"#,
                "not json",
                r#"{"jsonrpc":"2.0","id":[1],"method":"ping"}"#,
                r#"{"jsonrpc":"2.0","id":1,"method":"ping","extra":true}"#,
                r#"{"jsonrpc":"2.0","id":1,"method":"ping","method":"tools/call"}"#,
                r#"{"jsonrpc":"2.0","id":1,"method":"ping","result":{}}"#,
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":7}}"#,
            ],
        ),
        (Err("nesting_too_deep"), vec![&deep]),
    ] {
        for body in bodies {
            let got = check(body.as_bytes()).map(|m| m.tool).map_err(|e| e.0.code);
            assert_eq!(got, checked.map(|t| t.map(str::to_owned)), "{body:.80}");
        }
    }
    let unserved = br#"{"jsonrpc":"2.0","id":"r1","method":"prompts/get"}"#;
    assert_eq!(check(unserved).unwrap_err().1, json!("r1"));
}

#[tokio::test]
async fn a_call_goes_on_with_the_sessions_tags_and_none_of_the_clients_label_headers() {
    let (gateway, received) = gateway(StatusCode::OK).await;
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"runner_run","arguments":{"code":"print(1)"}}}"#;
    let begun = gateway.clone().handle(mcp(KEY, None, INITIALIZE)).await;
    assert_eq!(begun.unwrap().headers()[SESSION], "session-1");
    let request = mcp(KEY, Some("session-1"), body);
    let response = gateway.clone().handle(request).await.unwrap();
    let label = response.headers()[crate::routes::LABEL_HEADER].to_str();
    let label: Value = serde_json::from_str(label.unwrap()).unwrap();
    assert_eq!(label["confidentiality"], json!(["finance"]));
    assert_eq!(answer(response).await.0, StatusCode::OK);
    let received = received.lock().unwrap();
    let [_, (method, headers, sent)] = received.as_slice() else {
        panic!("{received:?}");
    };
    assert_eq!(*method, Method::POST);
    assert_eq!(sent, body.as_bytes());
    let tags: Vec<_> = headers.get_all(TAGS_HEADER).iter().collect();
    assert_eq!(tags, ["finance"]);
    assert_eq!(headers[SESSION], "session-1");
    for absent in [AUTHORIZATION.as_str(), crate::routes::LABEL_HEADER] {
        assert!(headers.get(absent).is_none(), "{absent}");
    }
}

#[tokio::test]
async fn a_call_of_a_tool_the_session_may_not_use_is_answered_with_an_error_and_never_sent() {
    let (gateway, received) = gateway(StatusCode::OK).await;
    let export =
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"runner_export"}}"#;
    for (body, code) in [
        (SEARCH, "internet_tool_public_only"),
        (export, "unknown_tool"),
        (ABSENT, "unknown_tool"),
    ] {
        let response = gateway.clone().handle(mcp(KEY, None, body)).await.unwrap();
        assert!(response.headers().get(RETRY_AFTER).is_none(), "{code}");
        let (status, error) = answer(response).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(error["id"], 7);
        assert_eq!(error["error"]["code"], -32602);
        let message = error["error"]["message"].as_str().unwrap();
        assert!(message.starts_with(code), "{message}");
    }
    assert!(received.lock().unwrap().is_empty());
}

#[test]
fn every_refusal_on_mcp_after_the_key_check_writes_one_audit_line_naming_its_code() {
    logged(|log| async move {
        let (gateway, _received) = gateway(StatusCode::OK).await;
        called(&gateway, mcp(KEY, None, INITIALIZE)).await;
        let tools = gateway.tools.as_ref().unwrap();
        let other = KeyHash::of(OTHER_KEY);
        let _running = [tools.admit(&other).unwrap(), tools.admit(&other).unwrap()];
        let (mut at, begun) = (0, Some("session-1"));
        for (key, session, body, status, code) in [
            (KEY, None, SEARCH, 200, "internet_tool_public_only"),
            (KEY, None, ABSENT, 200, "unknown_tool"),
            (KEY, None, BATCH, 400, "batch_not_served"),
            (KEY, None, READ, 400, "method_not_served"),
            (KEY, None, UNVERSIONED, 400, "invalid_message"),
            (KEY, Some("session-9"), INITIALIZE, 404, "session_not_found"),
            (OTHER_KEY, begun, INITIALIZE, 403, "session_of_another_key"),
            (
                NARROWED_KEY,
                None,
                INITIALIZE,
                403,
                "label_exceeds_clearance",
            ),
        ] {
            let response = gateway.clone().handle(mcp(key, session, body)).await;
            let (answered, error) = answer(response.unwrap()).await;
            let message = error["error"]["message"].as_str().unwrap();
            assert!(message.starts_with(code), "{message}");
            assert_eq!(answered, status, "{code}");
            forbade_once(&log, &mut at, code);
        }
        let busy = mcp(OTHER_KEY, None, RUN);
        let busy = gateway.clone().handle(busy).await.unwrap();
        let refusal = busy.extensions().get::<Refusal>().map(|r| r.code);
        assert_eq!(refusal, Some("too_many_tool_calls"));
        forbade_once(&log, &mut at, "too_many_tool_calls");
    });
}

#[test]
fn a_tool_calls_audit_line_carries_its_request_id_allowed_or_refused() {
    let mut sent = Vec::new();
    let log = logged(|_| async {
        let (gateway, _received) = gateway(StatusCode::OK).await;
        for body in [RUN, SEARCH] {
            let response = gateway.clone().handle(mcp(KEY, None, body)).await.unwrap();
            sent.push(
                response.headers()["x-request-id"]
                    .to_str()
                    .unwrap()
                    .to_owned(),
            );
        }
    });
    let traced: Vec<(String, String)> = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["fields"]["l8s.action"] == "tool_call")
        .map(|line| {
            let fields = &line["fields"];
            let trace = fields["trace_id"].as_str().unwrap_or_default();
            (trace.to_owned(), fields["l8s.decision"].to_string())
        })
        .collect();
    let expected: Vec<(String, String)> = sent
        .into_iter()
        .zip([r#""allow""#, r#""forbid""#].map(str::to_owned))
        .collect();
    assert_eq!(traced, expected, "{log}");
}

#[tokio::test]
async fn a_message_holds_its_share_of_the_body_budget_until_it_goes_on() {
    let (gateway, _received) = gateway(StatusCode::OK).await;
    let full = gateway.body_budget.available_permits();
    let tools = gateway.tools.as_ref().unwrap();
    let key = KeyHash::of(KEY);
    for body in [INITIALIZE, RUN] {
        let request = mcp(KEY, None, body);
        let taken = gateway.message(&key, TraceId::random(), "uid-alice", tools, None, request);
        let Ok(taken) = taken.await else {
            panic!("{body} was refused");
        };
        assert!(gateway.body_budget.available_permits() < full, "{body}");
        drop(taken);
        assert_eq!(gateway.body_budget.available_permits(), full, "{body}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_persons_messages_share_their_16_reads_across_their_keys() {
    let (gateway, _received) = gateway(StatusCode::OK).await;
    let stalled = |key: &str| {
        Request::post("/mcp")
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .header(ACCEPT, "application/json, text/event-stream")
            .body(Stalled::new(10))
            .unwrap()
    };
    let reading: Vec<_> = (0..16)
        .map(|_| tokio::spawn(gateway.clone().handle(stalled(KEY))))
        .collect();
    tokio::task::yield_now().await;
    let response = gateway.clone().handle(stalled(OTHER_KEY)).await.unwrap();
    assert_eq!(
        response.extensions().get::<Refusal>().map(|r| r.code),
        Some("user_bodies_busy"),
        "alice's other key reads past her 16"
    );
    for read in reading {
        read.abort();
    }
}

#[tokio::test]
async fn a_session_is_its_keys_alone_until_it_ends_and_get_is_refused() {
    let (gateway, received) = gateway(StatusCode::OK).await;
    let ping = |key| mcp(key, Some("session-1"), PING);
    let empty = |method: Method, key: &str| {
        Request::builder()
            .method(method)
            .uri("/mcp")
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .header(SESSION, "session-1")
            .body(Full::default())
            .unwrap()
    };
    let end = |key| empty(Method::DELETE, key);
    assert_eq!(called(&gateway, ping(KEY)).await.0, StatusCode::NOT_FOUND);
    called(&gateway, mcp(KEY, None, INITIALIZE)).await;
    let stolen = gateway.clone().handle(ping(OTHER_KEY)).await.unwrap();
    assert_eq!(stolen.status(), StatusCode::FORBIDDEN);
    assert_eq!(refusal_code(stolen).await, "session_of_another_key");
    let get = empty(Method::GET, KEY);
    for (label, request, status) in [
        ("other's end", end(OTHER_KEY), StatusCode::FORBIDDEN),
        ("own ping", ping(KEY), StatusCode::OK),
        ("GET", get, StatusCode::METHOD_NOT_ALLOWED),
        ("own end", end(KEY), StatusCode::OK),
        ("ping once ended", ping(KEY), StatusCode::NOT_FOUND),
    ] {
        assert_eq!(called(&gateway, request).await.0, status, "{label}");
    }
    let received = received.lock().unwrap();
    let methods: Vec<_> = received.iter().map(|r| r.0.clone()).collect();
    assert_eq!(methods, [Method::POST, Method::POST, Method::DELETE]);
}

#[tokio::test]
async fn a_session_above_its_persons_clearance_now_lists_no_tools() {
    let (gateway, received) = gateway(StatusCode::OK).await;
    for body in [
        INITIALIZE,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
    ] {
        let (status, error) = called(&gateway, mcp(NARROWED_KEY, None, body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
        let error: Value = serde_json::from_str(&error).unwrap();
        let message = error["error"]["message"].as_str().unwrap();
        let refused = "label_exceeds_clearance: this key may not use the tools";
        assert!(message.starts_with(refused), "{error}");
    }
    let reached = received.lock().unwrap().len();
    assert_eq!(reached, 0, "nothing reached the tools");
}

#[tokio::test]
async fn mcp_is_counted_as_its_own_route_and_never_as_a_models_first_output() {
    let (gateway, _) = gateway(StatusCode::OK).await;
    called(&gateway, mcp(KEY, None, INITIALIZE)).await;
    called(&gateway, mcp(KEY, Some("session-1"), ABSENT)).await;
    let request = Request::get("/metrics").body(Empty::<Bytes>::new());
    let request = request.unwrap();
    let metrics = gateway.metrics(&request, None).await;
    let text = metrics.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(text.to_vec()).unwrap();
    for sample in [
        r#"l8s_gateway_requests_total{route="mcp",tags="finance",outcome="ok",code="200"} 1"#,
        r#"l8s_gateway_requests_total{route="mcp",tags="finance",outcome="unknown_tool",code="200"} 1"#,
        r#"l8s_gateway_first_token_seconds_count{kind="agent"} 0"#,
        r#"l8s_gateway_first_token_seconds_count{kind="chat"} 0"#,
    ] {
        assert!(text.lines().any(|line| line == sample), "{sample}\n{text}");
    }
}

#[tokio::test]
async fn a_tools_quiet_stream_outlasts_the_chat_idle_timeout() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let agentgateway = Engine(listener);
    let tools = Some(format!("http://{}/mcp", agentgateway.address()));
    let idle_timeout = Duration::from_millis(50);
    let config = Config {
        idle_timeout,
        tools,
        ..config()
    };
    let gateway = Arc::new(Gateway::new(control(), config));
    tokio::spawn(async move {
        let mut sent = agentgateway.take().await;
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nmcp-session-id: session-1\r\ntransfer-encoding: chunked\r\n\r\n";
        sent.socket.write_all(head.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let event = "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n";
        let chunks = format!("{:x}\r\n{event}\r\n0\r\n\r\n", event.len());
        sent.socket.write_all(chunks.as_bytes()).await.unwrap();
    });
    let response = gateway.handle(mcp(KEY, None, INITIALIZE)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert!(body.starts_with(b"data: "), "{body:?}");
}

#[tokio::test]
async fn a_call_past_the_keys_limit_is_a_tools_error_the_model_reads() {
    let (gateway, received) = gateway(StatusCode::OK).await;
    called(&gateway, mcp(KEY, None, INITIALIZE)).await;
    let tools = gateway.tools.as_ref().unwrap();
    let key = KeyHash::of(KEY);
    let _running = [tools.admit(&key).unwrap(), tools.admit(&key).unwrap()];
    let request = mcp(KEY, Some("session-1"), RUN);
    let response = gateway.clone().handle(request).await.unwrap();
    let refusal = response.extensions().get::<Refusal>().map(|r| r.code);
    assert_eq!(refusal, Some("too_many_tool_calls"));
    let (status, answer) = answer(response).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["id"], 7);
    assert_eq!(answer["result"]["isError"], true);
    assert_eq!(
        answer["result"]["structuredContent"]["error"],
        "this key already runs 2 tool calls; try again shortly"
    );
    let reached = received.lock().unwrap().len();
    assert_eq!(reached, 1, "only initialize reached the tools");
}

#[test]
fn a_call_and_its_refusal_for_the_keys_load_name_it_alike_by_its_id_and_never_its_session() {
    let text = logged(|_| async {
        let (gateway, _received) = gateway(StatusCode::OK).await;
        called(&gateway, mcp(KEY, None, INITIALIZE)).await;
        let tools = gateway.tools.as_ref().unwrap();
        let key = KeyHash::of(KEY);
        let _running = [tools.admit(&key).unwrap(), tools.admit(&key).unwrap()];
        let long = "1".repeat(65);
        for id in ["7", r#""7""#, r#""request-7""#, &format!(r#""{long}""#)] {
            let body = format!(
                r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"runner_run","arguments":{{}}}}}}"#
            );
            let request = Request::post("/mcp")
                .header(AUTHORIZATION, format!("Bearer {KEY}"))
                .header(ACCEPT, "application/json, text/event-stream")
                .header(SESSION, "session-1")
                .body(Full::new(Bytes::from(body)))
                .unwrap();
            called(&gateway, request).await;
        }
    });
    let audited: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["target"] == "audit")
        .map(|line| {
            let fields = &line["fields"];
            json!([
                fields["l8s.action"],
                fields["jsonrpc.request.id"],
                fields["mcp.session.id"],
            ])
        })
        .collect();
    let session = String::from(KeyHash::of("session-1"));
    let mut expected = Vec::new();
    for id in [json!("7"), json!(r#""7""#), json!("request-7"), Value::Null] {
        expected.push(json!(["tool_call", id, session]));
        expected.push(json!(["request_refused", id, session]));
    }
    assert_eq!(
        audited.last_chunk::<8>().map(|chunk| chunk.to_vec()),
        Some(expected),
        "{text}"
    );
    assert!(!text.contains("session-1"), "{text}");
}

#[tokio::test]
async fn prompts_and_resources_are_listed_empty_by_the_gateway() {
    let (gateway, received) = gateway(StatusCode::OK).await;
    called(&gateway, mcp(KEY, None, INITIALIZE)).await;
    for (body, list) in [
        (
            r#"{"jsonrpc":"2.0","id":3,"method":"prompts/list"}"#,
            "prompts",
        ),
        (
            r#"{"jsonrpc":"2.0","id":3,"method":"resources/list","params":{}}"#,
            "resources",
        ),
        (
            r#"{"jsonrpc":"2.0","id":3,"method":"resources/templates/list"}"#,
            "resourceTemplates",
        ),
    ] {
        let (status, answer) = called(&gateway, mcp(KEY, Some("session-1"), body)).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["id"], 3);
        assert_eq!(answer["result"], json!({list: []}));
    }
    let reached = received.lock().unwrap().len();
    assert_eq!(reached, 1, "only initialize reached the tools");
}

#[tokio::test]
async fn no_route_yet_is_no_tool() {
    let (gateway, _) = gateway(StatusCode::NOT_FOUND).await;
    let response = gateway.handle(mcp(KEY, None, INITIALIZE)).await.unwrap();
    let retry = "a no_tools refusal is one a client should retry";
    assert_eq!(response.headers()[RETRY_AFTER], "5", "{retry}");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(refusal_code(response).await, "no_tools");
}

#[tokio::test]
async fn without_tools_the_route_says_so() {
    let gateway = Arc::new(Gateway::new(control(), config()));
    let response = gateway.handle(mcp(KEY, None, PING)).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(refusal_code(response).await, "tools_not_enabled");
}

#[test]
fn a_message_with_an_origin_is_forbidden_with_an_error_without_an_id_and_never_sent() {
    logged(|log| async move {
        let (gateway, received) = gateway(StatusCode::OK).await;
        let mut at = 0;
        for (method, origin) in [
            (Method::POST, "https://attacker.example"),
            (Method::DELETE, "null"),
        ] {
            let mut request = mcp(KEY, Some("session-1"), PING);
            *request.method_mut() = method.clone();
            request
                .headers_mut()
                .insert(ORIGIN, HeaderValue::from_static(origin));
            let (status, error) = answer(gateway.clone().handle(request).await.unwrap()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method}");
            assert_eq!(error["jsonrpc"], "2.0", "{error}");
            assert!(error.get("id").is_none(), "{error}");
            assert_eq!(error["error"]["code"], -32600, "{error}");
            let message = error["error"]["message"].as_str().unwrap();
            assert!(message.starts_with("origin_not_allowed: "), "{message}");
            forbade_once(&log, &mut at, "origin_not_allowed");
        }
        assert!(received.lock().unwrap().is_empty());
    });
}

#[test]
fn a_session_unused_for_its_idle_time_is_forgotten_when_next_used() {
    let tools = Tools::new(String::new());
    let key = KeyHash::of(KEY);
    tools.began("idle", &key);
    tools.began("fresh", &key);
    let idle = Instant::now().checked_sub(SESSION_IDLE).unwrap();
    let mut sessions = tools.sessions.lock();
    sessions.get_mut(&KeyHash::of("idle")).unwrap().1 = idle;
    drop(sessions);
    let refused = tools.owned("idle", &key).unwrap_err();
    assert_eq!(
        (refused.status, refused.code),
        (StatusCode::NOT_FOUND, "session_not_found")
    );
    assert!(!tools.sessions.lock().contains_key(&KeyHash::of("idle")));
    assert!(tools.owned("fresh", &key).is_ok());
}

#[test]
fn a_key_past_its_sessions_loses_its_own_oldest_and_no_one_elses() {
    let tools = Tools::new(String::new());
    let (key, other) = (KeyHash::of(KEY), KeyHash::of(OTHER_KEY));
    let now = Instant::now();
    let used = |id: &str, owner: &KeyHash, ago: u64| {
        tools.began(id, owner);
        let at = now.checked_sub(Duration::from_secs(ago)).unwrap();
        tools.sessions.lock().get_mut(&KeyHash::of(id)).unwrap().1 = at;
    };
    used("other", &other, 1_000);
    for n in 0..SESSIONS_PER_KEY {
        used(&format!("own-{n}"), &key, 100 - n as u64);
    }
    tools.began("own-new", &key);
    assert!(tools.owned("own-0", &key).is_err(), "its own oldest goes");
    for n in 1..SESSIONS_PER_KEY {
        assert!(tools.owned(&format!("own-{n}"), &key).is_ok());
    }
    assert!(tools.owned("own-new", &key).is_ok());
    let stays = "an older session of another key stays";
    assert!(tools.owned("other", &other).is_ok(), "{stays}");
}

#[test]
fn a_key_runs_at_most_two_tool_calls_at_once() {
    let tools = Tools::new(String::new());
    let (key, other) = (KeyHash::of(KEY), KeyHash::of(OTHER_KEY));
    let first = tools.admit(&key).unwrap();
    let _second = tools.admit(&key).unwrap();
    assert!(tools.admit(&key).is_none());
    assert!(tools.admit(&other).is_some(), "another key has its own");
    drop(first);
    assert!(tools.admit(&key).is_some());
}
