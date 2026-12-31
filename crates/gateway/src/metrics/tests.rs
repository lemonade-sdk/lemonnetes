use bytes::Bytes;
use control::KeyHash;
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use kube::runtime::watcher;

use super::*;
use crate::harness::*;

const EXPIRES: u64 = 4_949_673_406;

/// What `gateway` answers on GET /metrics with its certificate expiring at `expires`.
async fn scraped(gateway: &Gateway, expires: Option<u64>) -> String {
    let request = Request::get("/metrics").body(Empty::<Bytes>::new()).unwrap();
    let response = gateway.metrics(&request, expires).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(body.to_vec()).unwrap()
}

#[tokio::test]
async fn before_any_request_every_known_series_is_listed_at_zero_and_what_isnt_known_left_out() {
    for (world, listed, expires) in [
        (World::unlisted(), false, None),
        (World::alice().0, true, None),
        (World::alice().0, true, Some(EXPIRES)),
    ] {
        let text = scraped(&world.gateway(config()), expires).await;
        for sample in [
            r#"l8s_gateway_first_token_seconds_count{kind="agent"} 0"#,
            r#"l8s_gateway_first_token_seconds_count{kind="chat"} 0"#,
            r#"l8s_gateway_first_token_seconds_bucket{le="2.0",kind="chat"} 0"#,
            r#"l8s_gateway_request_duration_seconds_count{route="audio_speech"} 0"#,
            &format!("l8s_gateway_control_current {}", u8::from(listed)),
        ] {
            assert!(text.lines().any(|line| line == sample), "{sample}\n{text}");
        }
        // Known only once control can decide.
        for sample in [
            r#"l8s_gateway_requests_total{route="chat_completions",tags="finance",outcome="ok",code="200"} 0"#,
            r#"l8s_gateway_requests_total{route="responses",tags="finance",outcome="ok",code="200"} 0"#,
            r#"l8s_gateway_requests_total{route="messages",tags="finance",outcome="ok",code="200"} 0"#,
            r#"l8s_gateway_requests_total{route="models",tags="finance",outcome="ok",code="200"} 0"#,
            r#"l8s_gateway_requests_total{route="mcp",tags="finance",outcome="ok",code="200"} 0"#,
            r#"l8s_gateway_requests_total{route="embeddings",tags="finance",outcome="ok",code="200"} 0"#,
            r#"l8s_gateway_requests_total{route="audio_transcriptions",tags="finance",outcome="ok",code="200"} 0"#,
            r#"l8s_gateway_requests_total{route="images_generations",tags="finance",outcome="ok",code="200"} 0"#,
            r#"l8s_gateway_engine_requests{engine="engine-finance",state="running"} 0"#,
            r#"l8s_gateway_engine_requests{engine="engine-finance",state="waiting"} 0"#,
            r#"l8s_gateway_engine_leases{engine="engine-finance"} 0"#,
            &format!(r#"l8s_gateway_engine_slots{{engine="engine-finance"}} {PARALLEL}"#),
            "l8s_users 1",
            "l8s_sessions 1",
        ] {
            let found = text.lines().any(|line| line == sample);
            assert_eq!(found, listed, "{sample}\n{text}");
        }
        assert_eq!(text.contains("l8s_users "), listed, "{text}");
        assert!(!text.contains("l8s_gateway_engine_reprefills_total{"), "{text}");
        let expiry = "l8s_gateway_certificate_expiration_timestamp_seconds ";
        let shown = text.lines().find_map(|line| line.strip_prefix(expiry));
        assert_eq!(shown, expires.map(|_| "4949673406"), "{text}");
        if expires.is_none() {
            continue;
        }
        let dashboard = include_str!("../../../../deploy/chart/lemonnetes/files/dashboard.yaml");
        for queried in dashboard
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|word| word.starts_with("l8s_gateway_"))
            // Known only once Prometheus has scraped the relay.
            .filter(|word| *word != "l8s_gateway_lemonade_scrape_ok")
        {
            assert!(text.contains(queried), "the dashboard queries {queried}");
        }
    }
}

#[tokio::test]
async fn metrics_count_by_route_tags_outcome_and_engine_and_name_no_person_or_key() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let streamed = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"user.engine-finance\",\"content\":[],\"usage\":{\"input_tokens\":12,\"output_tokens\":1}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"42\"}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{},\"usage\":{\"output_tokens\":7}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let whole =
        r#"{"model": "user.engine-finance", "choices": [], "usage": {"prompt_tokens": 5, "completion_tokens": 3}}"#;
    let lemonade = tokio::spawn(async move {
        let sent = engine.take().await;
        sent.answer(200, "text/event-stream", streamed).await;
        engine.take().await.json(whole).await;
        for status in [500, 599] {
            engine.take().await.answer(status, "text/html", "").await;
        }
    });
    let agent = r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true, "tools": [{"name": "ls"}]}"#;
    let other = r#"{"model": "Other", "messages": []}"#;
    for (path, key, body, status) in [
        ("/v1/messages", KEY, agent, StatusCode::OK),
        ("/v1/chat/completions", KEY, CHAT, StatusCode::OK),
        ("/v1/chat/completions", "l8s-unknown", "{}", StatusCode::UNAUTHORIZED),
        ("/v1/chat/completions", KEY, other, StatusCode::FORBIDDEN),
        ("/v1/chat/completions", KEY, CHAT, StatusCode::INTERNAL_SERVER_ERROR),
        ("/v1/chat/completions", KEY, CHAT, StatusCode::from_u16(599).unwrap()),
    ] {
        let (got, _) = called(&gateway, post(path, key, body)).await;
        assert_eq!(got, status, "{path} {body}");
    }
    lemonade.await.unwrap();
    let text = scraped(&gateway, Some(EXPIRES)).await;
    // Checked first, and never printed, so a failure below can print the text.
    let hash = String::from(KeyHash::of(KEY));
    for (what, value) in [
        ("a User's name", "alice"),
        ("a key", KEY),
        ("a key's hash", hash.as_str()),
        ("a model's name", "Qwen3"),
    ] {
        assert!(!text.contains(value), "/metrics holds {what}");
    }
    for sample in [
        r#"l8s_gateway_requests_total{route="messages",tags="finance",outcome="ok",code="200"} 1"#,
        r#"l8s_gateway_requests_total{route="chat_completions",tags="finance",outcome="ok",code="200"} 1"#,
        r#"l8s_gateway_requests_total{route="chat_completions",tags="",outcome="invalid_api_key",code="401"} 1"#,
        r#"l8s_gateway_requests_total{route="chat_completions",tags="finance",outcome="no_deployment_for_label",code="403"} 1"#,
        r#"l8s_gateway_requests_total{route="chat_completions",tags="finance",outcome="engine_error",code="500"} 1"#,
        r#"l8s_gateway_requests_total{route="chat_completions",tags="finance",outcome="engine_error",code="5xx"} 1"#,
        r#"l8s_gateway_first_token_seconds_count{kind="agent"} 1"#,
        r#"l8s_gateway_first_token_seconds_count{kind="chat"} 0"#,
        r#"l8s_gateway_engine_requests{engine="engine-finance",state="running"} 0"#,
        r#"l8s_gateway_engine_requests{engine="engine-finance",state="waiting"} 0"#,
        r#"l8s_gateway_engine_leases{engine="engine-finance"} 0"#,
        "l8s_users 1",
        "l8s_sessions 1",
        "l8s_gateway_certificate_expiration_timestamp_seconds 4949673406",
    ] {
        assert!(text.lines().any(|line| line == sample), "{sample}\n{text}");
    }
}

#[tokio::test]
async fn an_agents_request_whose_engine_read_under_half_its_sessions_last_prompt_from_cache_counts_and_leases() {
    let (mut world, engine) = World::alice();
    let mut agent = objects(0).1;
    agent.spec.class = control::crd::Class::Agent;
    put(&mut world.sessions, agent);
    let gateway = world.gateway(config());
    let timed = |cached: u32, read: u32| format!(r#""timings":{{"cache_n":{cached},"prompt_n":{read}}}"#);
    let whole = |cached, read| {
        format!(
            r#"{{"model":"user.engine-finance","choices":[],{}}}"#,
            timed(cached, read)
        )
    };
    // Read whole, read again on a stream with 100 of its 2,000 tokens cached, then cached.
    let (first, last) = (whole(0, 2000), whole(1990, 10));
    let streamed = format!(
        "data: {{\"model\":\"user.engine-finance\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"42\"}}}}],{}}}\n\ndata: [DONE]\n\n",
        timed(100, 1900)
    );
    let streamed_chat = r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#;
    let lemonade = tokio::spawn(async move {
        engine.take().await.json(&first).await;
        let sent = engine.take().await;
        sent.answer(200, "text/event-stream", &streamed).await;
        engine.take().await.json(&last).await;
    });
    for body in [CHAT, streamed_chat, CHAT] {
        let (status, _) = called(&gateway, post("/v1/chat/completions", KEY, body)).await;
        assert_eq!(status, StatusCode::OK);
    }
    lemonade.await.unwrap();
    let text = scraped(&gateway, None).await;
    for sample in [
        r#"l8s_gateway_engine_reprefills_total{engine="engine-finance"} 1"#,
        r#"l8s_gateway_engine_leases{engine="engine-finance"} 1"#,
    ] {
        assert!(text.lines().any(|line| line == sample), "{sample}\n{text}");
    }
}

#[tokio::test]
async fn the_metrics_port_serves_get_metrics_alone() {
    let gateway = World::alice().0.gateway(config());
    for (request, status) in [
        (Request::get("/metrics"), StatusCode::OK),
        (Request::post("/metrics"), StatusCode::NOT_FOUND),
        (Request::post("/metrics/lemonade"), StatusCode::NOT_FOUND),
        (Request::get("/v1/models"), StatusCode::NOT_FOUND),
    ] {
        let request = request.body(Empty::<Bytes>::new()).unwrap();
        let response = gateway.metrics(&request, None).await;
        assert_eq!(response.status(), status, "{request:?}");
    }
}

#[tokio::test]
async fn a_streamed_answers_first_token_and_duration_link_to_its_request_id_as_exemplars() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let streamed = r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true}"#;
    let call = tokio::spawn(gateway.clone().handle(post("/v1/chat/completions", KEY, streamed)));
    let answer = "data: {\"choices\": [{\"delta\": {\"content\": \"42\"}}]}\n\ndata: [DONE]\n\n";
    engine.take().await.answer(200, "text/event-stream", answer).await;
    let response = call.await.unwrap().unwrap();
    let id = response.headers()["x-request-id"].to_str().unwrap().to_owned();
    response.into_body().collect().await.unwrap();
    let text = scraped(&gateway, None).await;
    let exemplar = format!(r#" # {{trace_id="{id}"}} "#);
    // The bucket it fell in, whichever that is.
    for (metric, series) in [
        ("l8s_gateway_first_token_seconds_bucket{", r#"kind="chat"} 1 "#),
        (
            "l8s_gateway_request_duration_seconds_bucket{",
            r#"route="chat_completions"} 1 "#,
        ),
    ] {
        let linked: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with(metric) && line.contains(&exemplar))
            .collect();
        assert_eq!(linked.len(), 1, "{metric}\n{text}");
        assert!(linked[0].contains(series), "{}", linked[0]);
    }
}

#[tokio::test]
async fn an_engine_control_no_longer_serves_stops_reporting_its_slots() {
    let (mut world, _engine, _ready) = World::unready();
    let gateway = world.gateway(config());
    let slots = format!(r#"l8s_gateway_engine_slots{{engine="engine-finance"}} {PARALLEL}"#);
    let before = scraped(&gateway, None).await;
    assert!(before.lines().any(|line| line == slots), "{before}");
    let (_, _, _, old, _, _) = objects(0);
    world
        .deployments
        .apply_watcher_event(&watcher::Event::Delete(old.clone()));
    world
        .control
        .observe::<control::crd::ModelDeployment>(&Ok(watcher::Event::Delete(old)));
    let after = scraped(&gateway, None).await;
    assert!(!after.contains("l8s_gateway_engine_slots{"), "{after}");
}

#[tokio::test]
async fn an_engine_control_no_longer_serves_stops_reporting_its_idle_leases() {
    let (mut world, _engine, _ready) = World::unready();
    let gateway = world.gateway(config());
    let agent = claim(control::crd::Class::Agent);
    let engines = vec!["engine-finance".to_owned()];
    drop(
        gateway
            .queue
            .join(&agent, engines, None, false, None)
            .unwrap()
            .try_slot()
            .unwrap(),
    );
    let leases = r#"l8s_gateway_engine_leases{engine="engine-finance"} 1"#;
    let before = scraped(&gateway, None).await;
    assert!(before.lines().any(|line| line == leases), "{before}");
    let (_, _, _, old, _, _) = objects(0);
    world
        .deployments
        .apply_watcher_event(&watcher::Event::Delete(old.clone()));
    world
        .control
        .observe::<control::crd::ModelDeployment>(&Ok(watcher::Event::Delete(old)));
    let after = scraped(&gateway, None).await;
    assert!(!after.contains("l8s_gateway_engine_leases{"), "{after}");
}

#[test]
fn an_engine_gone_with_its_leases_stops_reporting_them() {
    let metrics = Metrics::default();
    let scrape = |engines: &[EngineLoad]| {
        metrics.encode(&Scrape {
            engines,
            engines_known: true,
            users: Some(0),
            sessions: Some(0),
            control_current: true,
            certificate_expires: None,
            bodies_held: 0,
            body_budget: 0,
        })
    };
    let leased = EngineLoad {
        name: "engine-gone",
        tags: None,
        slots: Some(PARALLEL),
        running: 0,
        waiting: 0,
        leases: 1,
        longest_wait: Duration::ZERO,
    };
    let before = scrape(&[leased]);
    assert!(
        before.contains(r#"l8s_gateway_engine_leases{engine="engine-gone"} 1"#),
        "{before}"
    );
    let after = scrape(&[]);
    assert!(
        !after.contains(r#"l8s_gateway_engine_leases{engine="engine-gone"}"#),
        "{after}"
    );
}

#[test]
fn scrapes_at_once_each_report_every_engines_leases() {
    let metrics = Metrics::default();
    let leased = EngineLoad {
        name: "engine-finance",
        tags: None,
        slots: Some(PARALLEL),
        running: 0,
        waiting: 0,
        leases: 1,
        longest_wait: Duration::ZERO,
    };
    let sample = r#"l8s_gateway_engine_leases{engine="engine-finance"} 1"#;
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..500 {
                    let text = metrics.encode(&Scrape {
                        engines: std::slice::from_ref(&leased),
                        engines_known: true,
                        users: Some(0),
                        sessions: Some(0),
                        control_current: true,
                        certificate_expires: None,
                        bodies_held: 0,
                        body_budget: 0,
                    });
                    assert!(text.lines().any(|line| line == sample), "{text}");
                }
            });
        }
    });
}
