use std::convert::Infallible;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use control::crd::{Model, ModelDeployment, Session, SessionSpec, Tool, User, UserSpec};
use control::{Control, DEFAULT_MAX_SESSION_LIFETIME, Stores};
use http::header::AUTHORIZATION;
use http_body::Frame;
use http_body_util::Empty;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use k8s_openapi::api::core::v1::Node;
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
use k8s_openapi::jiff::{SignedDuration, Timestamp};
use kube::Resource;
use kube::runtime::{reflector, watcher};
use tokio::time::Sleep;

use super::*;
use crate::Config;
use crate::harness::config;

const KEY: &str = "l8s-finance";
const OTHER_KEY: &str = "l8s-finance-other";
/// A key at `{finance, legal}`, above alice's clearance since it narrowed to finance.
const NARROWED_KEY: &str = "l8s-finance-legal";

/// Control with every cache listed; alice, cleared for finance, holding `KEY` and `OTHER_KEY` at
/// `{finance}`, and `NARROWED_KEY` at `{finance, legal}`;
/// tool `runner`, approved for finance, and `search`, which reaches the internet.
fn control() -> Control {
    let meta = |name: &str| ObjectMeta {
        name: Some(name.to_owned()),
        namespace: Some("lemonade".to_owned()),
        uid: Some(format!("uid-{name}")),
        ..ObjectMeta::default()
    };
    let (users, mut users_writer) = reflector::store();
    let (sessions, mut sessions_writer) = reflector::store();
    let (tools, mut tools_writer) = reflector::store();
    let client =
        kube::Client::try_from(kube::Config::new("http://127.0.0.1:1".parse().unwrap())).unwrap();
    let control = Control::new(
        Stores {
            users,
            sessions,
            models: reflector::store().0,
            deployments: reflector::store().0,
            nodes: reflector::store().0,
            endpoint_slices: reflector::store().0,
            tools,
        },
        kube::Api::namespaced(client, "lemonade"),
        "lemonade",
        DEFAULT_MAX_SESSION_LIFETIME,
    );
    let alice = User {
        metadata: meta("alice"),
        spec: UserSpec {
            clearance: vec!["finance".to_owned()],
        },
    };
    for (key, label) in [
        (KEY, &["finance"][..]),
        (OTHER_KEY, &["finance"][..]),
        (NARROWED_KEY, &["finance", "legal"][..]),
    ] {
        sessions_writer.apply_watcher_event(&watcher::Event::Apply(Session {
            metadata: ObjectMeta {
                creation_timestamp: Some(Time(Timestamp::now())),
                owner_references: alice.owner_ref(&()).map(|owner| vec![owner]),
                ..meta(&String::from(KeyHash::of(key)))
            },
            spec: SessionSpec {
                label: label.iter().map(|&t| t.to_owned()).collect(),
                expires_at: Time(Timestamp::now() + SignedDuration::from_hours(1)),
            },
        }));
    }
    users_writer.apply_watcher_event(&watcher::Event::Apply(alice));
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
        tools_writer.apply_watcher_event(&watcher::Event::Apply(tool));
    }
    control.observe::<User>(&Ok(watcher::Event::InitDone));
    control.observe::<Session>(&Ok(watcher::Event::InitDone));
    control.observe::<Model>(&Ok(watcher::Event::InitDone));
    control.observe::<ModelDeployment>(&Ok(watcher::Event::InitDone));
    control.observe::<Node>(&Ok(watcher::Event::InitDone));
    control.observe::<EndpointSlice>(&Ok(watcher::Event::InitDone));
    control.observe::<Tool>(&Ok(watcher::Event::InitDone));
    control
}

/// What agentgateway received: each request's method, headers, and body.
type Received = Arc<Mutex<Vec<(Method, http::HeaderMap, Bytes)>>>;

/// A gateway serving tools through a server that records each request and answers `status`
/// with a session.
async fn gateway(status: StatusCode) -> (Arc<Gateway>, Received) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let received = Received::default();
    tokio::spawn({
        let received = received.clone();
        async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let received = received.clone();
                let service = service_fn(move |request: Request<hyper::body::Incoming>| {
                    let received = received.clone();
                    async move {
                        let (parts, body) = request.into_parts();
                        let body = body.collect().await.unwrap().to_bytes();
                        received
                            .lock()
                            .unwrap()
                            .push((parts.method, parts.headers, body));
                        let mut answer = Response::new(Full::new(Bytes::from_static(
                            br#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
                        )));
                        *answer.status_mut() = status;
                        answer
                            .headers_mut()
                            .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                        answer
                            .headers_mut()
                            .insert(SESSION, HeaderValue::from_static("session-1"));
                        Ok::<_, Infallible>(answer)
                    }
                });
                tokio::spawn(http1::Builder::new().serve_connection(TokioIo::new(socket), service));
            }
        }
    });
    let gateway = Gateway::new(
        control(),
        Config {
            body_budget: 1 << 30,
            idle_timeout: Duration::from_secs(60),
            engine_parallel: 4,
            tools: Some(url),
            ..config()
        },
    );
    (Arc::new(gateway), received)
}

/// A message from `key`, in MCP `session` if given, with label headers no client may set.
fn post(key: &str, session: Option<&str>, body: &'static str) -> Request<Full<Bytes>> {
    let mut request = Request::post("/mcp")
        .header(AUTHORIZATION, format!("Bearer {key}"))
        .header(ACCEPT, "application/json, text/event-stream")
        .header(TAGS_HEADER, "")
        .header(
            crate::routes::LABEL_HEADER,
            r#"{"version":1,"confidentiality":[],"integrity":"untrusted"}"#,
        );
    if let Some(session) = session {
        request = request.header(SESSION, session);
    }
    request
        .body(Full::new(Bytes::from_static(body.as_bytes())))
        .unwrap()
}

const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;

async fn answer(response: Response<crate::Body>) -> (StatusCode, Value) {
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn tags_that_are_no_header_value_are_refused_not_sent_as_public() {
    let (gateway, received) = gateway(StatusCode::OK).await;
    let response = gateway
        .call_tools(
            KeyHash::of(KEY),
            "uid-alice",
            &Label::new(["fin\nance"]),
            post(KEY, None, INITIALIZE),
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
    let passes = [
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            None,
        ),
        (
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            None,
        ),
        (r#"{"jsonrpc":"2.0","id":"a","result":{}}"#, None),
        (
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"runner_run","arguments":{}}}"#,
            Some("runner_run"),
        ),
        (
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"bare"}}"#,
            Some("bare"),
        ),
    ];
    for (body, tool) in passes {
        assert_eq!(
            check(body.as_bytes()).map(|m| m.tool),
            Ok(tool.map(str::to_owned)),
            "{body}"
        );
    }
    let refused = [
        (
            r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#,
            "batch_not_served",
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"resources/read"}"#,
            "method_not_served",
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"sampling/createMessage"}"#,
            "method_not_served",
        ),
        (r#"{"id":1,"method":"ping"}"#, "invalid_message"),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{}}"#,
            "invalid_message",
        ),
        (r#"{"jsonrpc":"2.0","result":{}}"#, "invalid_message"),
        ("not json", "invalid_message"),
        (
            r#"{"jsonrpc":"2.0","id":[1],"method":"ping"}"#,
            "invalid_message",
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","extra":true}"#,
            "invalid_message",
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","method":"tools/call"}"#,
            "invalid_message",
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"ping","result":{}}"#,
            "invalid_message",
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":7}}"#,
            "invalid_message",
        ),
    ];
    for (body, code) in refused {
        assert_eq!(check(body.as_bytes()).unwrap_err().0.code, code, "{body}");
    }
    let deep = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"runner_run","arguments":{{"code":{}{}}}}}}}"#,
        "[".repeat(65),
        "]".repeat(65)
    );
    assert_eq!(
        check(deep.as_bytes()).unwrap_err().0.code,
        "nesting_too_deep"
    );
    let unserved = br#"{"jsonrpc":"2.0","id":"r1","method":"prompts/get"}"#;
    assert_eq!(check(unserved).unwrap_err().1, json!("r1"));
    let zeros = format!("[{}0]", "0,".repeat(100_000));
    let call = format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"arguments":{{"code":{zeros}}},"name":"runner_run"}}}}"#
    );
    assert_eq!(
        check(call.as_bytes()).map(|m| m.tool),
        Ok(Some("runner_run".to_owned()))
    );
}

#[tokio::test]
async fn a_call_goes_on_with_the_sessions_tags_and_none_of_the_clients_label_headers() {
    let (gateway, received) = gateway(StatusCode::OK).await;
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"runner_run","arguments":{"code":"print(1)"}}}"#;

    let begun = gateway
        .clone()
        .handle(post(KEY, None, INITIALIZE))
        .await
        .unwrap();
    assert_eq!(begun.headers()[SESSION], "session-1");
    let response = gateway
        .clone()
        .handle(post(KEY, Some("session-1"), body))
        .await
        .unwrap();
    let label: Value = serde_json::from_str(
        response.headers()[crate::routes::LABEL_HEADER]
            .to_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(label["confidentiality"], json!(["finance"]));
    assert_eq!(answer(response).await.0, StatusCode::OK);
    let received = received.lock().unwrap();
    let [_, (method, headers, sent)] = received.as_slice() else {
        panic!("{received:?}");
    };
    assert_eq!(*method, Method::POST);
    assert_eq!(sent, body.as_bytes());
    assert_eq!(
        headers.get_all(TAGS_HEADER).iter().collect::<Vec<_>>(),
        ["finance"]
    );
    assert_eq!(headers[SESSION], "session-1");
    for absent in [AUTHORIZATION.as_str(), crate::routes::LABEL_HEADER] {
        assert!(headers.get(absent).is_none(), "{absent}");
    }
}

#[tokio::test]
async fn a_call_of_a_tool_the_session_may_not_use_is_answered_with_an_error_and_never_sent() {
    let (gateway, received) = gateway(StatusCode::OK).await;
    for (body, code) in [
        (
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"search_run"}}"#,
            "internet_tool_public_only",
        ),
        (
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"runner_export"}}"#,
            "unknown_tool",
        ),
        (
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"absent_tool"}}"#,
            "unknown_tool",
        ),
    ] {
        let response = gateway.clone().handle(post(KEY, None, body)).await.unwrap();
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
    let logged = crate::harness::Captured::default();
    let seen = logged.clone();
    let _logging = crate::harness::log_json(move || seen.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut at = 0;
    runtime.block_on(async {
        let (gateway, _received) = gateway(StatusCode::OK).await;
        gateway
            .clone()
            .handle(post(KEY, None, INITIALIZE))
            .await
            .unwrap();
        let tools = gateway.tools.as_ref().unwrap();
        let _running = [
            tools.admit(&KeyHash::of(OTHER_KEY)).unwrap(),
            tools.admit(&KeyHash::of(OTHER_KEY)).unwrap(),
        ];
        let call = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"runner_run","arguments":{}}}"#;
        for (key, session, body, code) in [
            (
                KEY,
                None,
                r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"search_run"}}"#,
                "internet_tool_public_only",
            ),
            (
                KEY,
                None,
                r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"absent_tool"}}"#,
                "unknown_tool",
            ),
            (
                KEY,
                None,
                r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#,
                "batch_not_served",
            ),
            (
                KEY,
                None,
                r#"{"jsonrpc":"2.0","id":1,"method":"resources/read"}"#,
                "method_not_served",
            ),
            (KEY, None, r#"{"id":1,"method":"ping"}"#, "invalid_message"),
            (KEY, Some("session-9"), INITIALIZE, "session_not_found"),
            (OTHER_KEY, Some("session-1"), INITIALIZE, "session_of_another_key"),
            (NARROWED_KEY, None, INITIALIZE, "label_exceeds_clearance"),
        ] {
            let response = gateway
                .clone()
                .handle(post(key, session, body))
                .await
                .unwrap();
            let message = answer(response).await.1["error"]["message"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(message.starts_with(code), "{message}");
            crate::harness::forbade_once(&logged, &mut at, code);
        }
        let busy = gateway
            .clone()
            .handle(post(OTHER_KEY, None, call))
            .await
            .unwrap();
        assert_eq!(
            busy.extensions().get::<Refusal>().map(|r| r.code),
            Some("too_many_tool_calls")
        );
        crate::harness::forbade_once(&logged, &mut at, "too_many_tool_calls");
    });
}

#[tokio::test(start_paused = true)]
async fn a_persons_messages_share_their_16_reads_across_their_keys() {
    let (gateway, _received) = gateway(StatusCode::OK).await;
    let stalled = |key: &str| {
        Request::post("/mcp")
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .header(ACCEPT, "application/json, text/event-stream")
            .body(crate::harness::Stalled::new(10))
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
    let ping = r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#;
    let empty = |method: Method, key: &str| {
        Request::builder()
            .method(method)
            .uri("/mcp")
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .header(SESSION, "session-1")
            .body(Empty::<Bytes>::new())
            .unwrap()
    };

    let unknown = gateway
        .clone()
        .handle(post(KEY, Some("session-1"), ping))
        .await
        .unwrap();
    assert_eq!(answer(unknown).await.0, StatusCode::NOT_FOUND);
    gateway
        .clone()
        .handle(post(KEY, None, INITIALIZE))
        .await
        .unwrap();
    let (status, error) = answer(
        gateway
            .clone()
            .handle(post(OTHER_KEY, Some("session-1"), ping))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("session_of_another_key")
    );
    let stolen_end = gateway
        .clone()
        .handle(empty(Method::DELETE, OTHER_KEY))
        .await
        .unwrap();
    assert_eq!(stolen_end.status(), StatusCode::FORBIDDEN);
    let own = gateway
        .clone()
        .handle(post(KEY, Some("session-1"), ping))
        .await
        .unwrap();
    assert_eq!(own.status(), StatusCode::OK);
    let get = gateway
        .clone()
        .handle(empty(Method::GET, KEY))
        .await
        .unwrap();
    assert_eq!(get.status(), StatusCode::METHOD_NOT_ALLOWED);
    let ended = gateway
        .clone()
        .handle(empty(Method::DELETE, KEY))
        .await
        .unwrap();
    assert_eq!(ended.status(), StatusCode::OK);
    let after = gateway
        .clone()
        .handle(post(KEY, Some("session-1"), ping))
        .await
        .unwrap();
    assert_eq!(after.status(), StatusCode::NOT_FOUND);
    let methods: Vec<Method> = received
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.0.clone())
        .collect();
    assert_eq!(methods, [Method::POST, Method::POST, Method::DELETE]);
}

#[tokio::test]
async fn a_session_above_its_persons_clearance_now_lists_no_tools() {
    let (gateway, received) = gateway(StatusCode::OK).await;
    for body in [
        INITIALIZE,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
    ] {
        let (status, error) = answer(
            gateway
                .clone()
                .handle(post(NARROWED_KEY, None, body))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with("label_exceeds_clearance: this key may not use the tools"),
            "{error}"
        );
    }
    assert!(
        received.lock().unwrap().is_empty(),
        "nothing reached the tools"
    );
}

#[tokio::test]
async fn mcp_is_counted_as_its_own_route_and_never_as_a_models_first_output() {
    let (gateway, _) = gateway(StatusCode::OK).await;
    gateway
        .clone()
        .handle(post(KEY, None, INITIALIZE))
        .await
        .unwrap();
    let refused =
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"absent_tool"}}"#;
    gateway
        .clone()
        .handle(post(KEY, Some("session-1"), refused))
        .await
        .unwrap();
    let metrics = gateway
        .metrics(
            &Request::get("/metrics")
                .body(Empty::<Bytes>::new())
                .unwrap(),
            None,
        )
        .await;
    let text = metrics.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(text.to_vec()).unwrap();
    for sample in [
        r#"l8s_gateway_requests_total{route="mcp",tags="finance",outcome="ok"} 1"#,
        r#"l8s_gateway_requests_total{route="mcp",tags="finance",outcome="unknown_tool"} 1"#,
        r#"l8s_gateway_first_token_seconds_count{kind="agent"} 0"#,
        r#"l8s_gateway_first_token_seconds_count{kind="chat"} 0"#,
    ] {
        assert!(text.lines().any(|line| line == sample), "{sample}\n{text}");
    }
}

/// An answer's body that comes only after `delay`, as from a tool working quietly.
struct Late {
    delay: Pin<Box<Sleep>>,
    sent: bool,
}

impl http_body::Body for Late {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if self.sent {
            return Poll::Ready(None);
        }
        match self.delay.as_mut().poll(cx) {
            Poll::Ready(()) => {
                self.sent = true;
                Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(
                    b"data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n",
                )))))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

#[tokio::test]
async fn a_tools_quiet_stream_outlasts_the_chat_idle_timeout() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let service = service_fn(|_: Request<hyper::body::Incoming>| async {
            let mut answer = Response::new(Late {
                delay: Box::pin(tokio::time::sleep(Duration::from_millis(300))),
                sent: false,
            });
            answer
                .headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
            answer
                .headers_mut()
                .insert(SESSION, HeaderValue::from_static("session-1"));
            Ok::<_, Infallible>(answer)
        });
        http1::Builder::new()
            .serve_connection(TokioIo::new(socket), service)
            .await
            .unwrap();
    });
    let gateway = Arc::new(Gateway::new(
        control(),
        Config {
            body_budget: 1 << 30,
            idle_timeout: Duration::from_millis(50),
            engine_parallel: 4,
            tools: Some(url),
            ..config()
        },
    ));

    let response = gateway.handle(post(KEY, None, INITIALIZE)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert!(body.starts_with(b"data: "), "{body:?}");
}

#[tokio::test]
async fn a_call_past_the_keys_limit_is_a_tools_error_the_model_reads() {
    let (gateway, received) = gateway(StatusCode::OK).await;
    gateway
        .clone()
        .handle(post(KEY, None, INITIALIZE))
        .await
        .unwrap();
    let tools = gateway.tools.as_ref().unwrap();
    let key = KeyHash::of(KEY);
    let _running = [tools.admit(&key).unwrap(), tools.admit(&key).unwrap()];
    let call = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"runner_run","arguments":{}}}"#;

    let response = gateway
        .clone()
        .handle(post(KEY, Some("session-1"), call))
        .await
        .unwrap();
    assert_eq!(
        response.extensions().get::<Refusal>().map(|r| r.code),
        Some("too_many_tool_calls")
    );
    let (status, answer) = answer(response).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["id"], 7);
    assert_eq!(answer["result"]["isError"], true);
    assert_eq!(
        answer["result"]["structuredContent"]["error"],
        "this key already runs 2 tool calls; try again shortly"
    );
    assert_eq!(
        received.lock().unwrap().len(),
        1,
        "only initialize reached the tools"
    );
}

#[tokio::test]
async fn prompts_and_resources_are_listed_empty_by_the_gateway() {
    let (gateway, received) = gateway(StatusCode::OK).await;
    gateway
        .clone()
        .handle(post(KEY, None, INITIALIZE))
        .await
        .unwrap();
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
        let (status, answer) = answer(
            gateway
                .clone()
                .handle(post(KEY, Some("session-1"), body))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["id"], 3);
        assert_eq!(answer["result"], json!({list: []}));
    }
    assert_eq!(
        received.lock().unwrap().len(),
        1,
        "only initialize reached the tools"
    );
}

#[tokio::test]
async fn no_route_yet_is_no_tool() {
    let (gateway, _) = gateway(StatusCode::NOT_FOUND).await;
    let response = gateway
        .clone()
        .handle(post(KEY, None, INITIALIZE))
        .await
        .unwrap();
    assert_eq!(
        response.headers().get(RETRY_AFTER).unwrap(),
        "5",
        "a no_tools refusal is one a client should retry"
    );
    let (status, error) = answer(response).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("no_tools")
    );
}

#[test]
fn a_session_unused_for_its_idle_time_is_forgotten_when_next_used() {
    let tools = Tools::new(String::new());
    let key = KeyHash::of(KEY);
    tools.began("idle", &key);
    tools.began("fresh", &key);
    let idle = Instant::now().checked_sub(SESSION_IDLE).unwrap();
    tools
        .sessions
        .lock()
        .get_mut(&KeyHash::of("idle"))
        .unwrap()
        .1 = idle;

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
    tools.began("other", &other);
    let now = Instant::now();
    for n in 0..SESSIONS_PER_KEY {
        let id = format!("own-{n}");
        tools.began(&id, &key);
        let used = now
            .checked_sub(Duration::from_secs(100 - n as u64))
            .unwrap();
        tools.sessions.lock().get_mut(&KeyHash::of(&id)).unwrap().1 = used;
    }
    let used = now.checked_sub(Duration::from_secs(1_000)).unwrap();
    tools
        .sessions
        .lock()
        .get_mut(&KeyHash::of("other"))
        .unwrap()
        .1 = used;

    tools.began("own-new", &key);
    assert!(tools.owned("own-0", &key).is_err(), "its own oldest goes");
    for n in 1..SESSIONS_PER_KEY {
        assert!(tools.owned(&format!("own-{n}"), &key).is_ok());
    }
    assert!(tools.owned("own-new", &key).is_ok());
    assert!(
        tools.owned("other", &other).is_ok(),
        "an older session of another key stays"
    );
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

#[tokio::test]
async fn without_tools_the_route_says_so() {
    let gateway = Arc::new(Gateway::new(
        control(),
        Config {
            body_budget: 1 << 30,
            idle_timeout: Duration::from_secs(60),
            engine_parallel: 4,
            ..config()
        },
    ));
    let (status, error) = answer(
        gateway
            .handle(post(
                KEY,
                None,
                r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("tools_not_enabled")
    );
}
