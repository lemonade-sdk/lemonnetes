use bytes::Bytes;
use control::KeyHash;
use http::header::AUTHORIZATION;
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Empty, Full};
use tokio::io::AsyncWriteExt;

use super::*;
use crate::harness::*;

#[tokio::test]
async fn every_series_known_without_a_request_is_listed_at_zero_before_any() {
    for (control, engines) in [(unlisted(), false), (control().0, true)] {
        let gateway = Gateway::new(control, "lemonade-key".to_owned(), ROOMY, IDLE, PARALLEL);
        // As main.rs does: the gateway doesn't start without its certificate.
        let response = gateway
            .metrics(
                &Request::get("/metrics")
                    .body(Empty::<Bytes>::new())
                    .unwrap(),
                Some(4_949_673_406),
            )
            .await;
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(body.to_vec()).unwrap();
        for sample in [
            r#"l8s_gateway_first_token_seconds_count{kind="agent"} 0"#,
            r#"l8s_gateway_first_token_seconds_count{kind="chat"} 0"#,
            r#"l8s_gateway_first_token_seconds_bucket{le="2.0",kind="chat"} 0"#,
            r#"l8s_gateway_request_duration_seconds_count{route="audio_speech"} 0"#,
        ] {
            assert!(text.lines().any(|line| line == sample), "{sample}\n{text}");
        }
        for sample in [
            r#"l8s_gateway_requests_total{route="chat_completions",tags="finance",outcome="ok"} 0"#,
            r#"l8s_gateway_requests_total{route="responses",tags="finance",outcome="ok"} 0"#,
            r#"l8s_gateway_requests_total{route="messages",tags="finance",outcome="ok"} 0"#,
            r#"l8s_gateway_requests_total{route="models",tags="finance",outcome="ok"} 0"#,
            r#"l8s_gateway_requests_total{route="mcp",tags="finance",outcome="ok"} 0"#,
            r#"l8s_gateway_requests_total{route="embeddings",tags="finance",outcome="ok"} 0"#,
            r#"l8s_gateway_requests_total{route="audio_transcriptions",tags="finance",outcome="ok"} 0"#,
            r#"l8s_gateway_requests_total{route="images_generations",tags="finance",outcome="ok"} 0"#,
            r#"l8s_gateway_engine_requests{engine="engine-finance",state="running"} 0"#,
            r#"l8s_gateway_engine_requests{engine="engine-finance",state="waiting"} 0"#,
        ] {
            assert_eq!(
                text.lines().any(|line| line == sample),
                engines,
                "{sample}\n{text}"
            );
        }
        let dashboard = include_str!("../../../../deploy/chart/lemonnetes/files/dashboard.yaml");
        for queried in dashboard
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|word| engines && word.starts_with("l8s_gateway_"))
            // Known only once Prometheus has scraped the relay.
            .filter(|word| *word != "l8s_gateway_lemonade_scrape_ok")
        {
            assert!(text.contains(queried), "the dashboard queries {queried}");
        }
    }
}

#[tokio::test]
async fn metrics_count_by_route_tags_outcome_and_engine_and_name_no_person_or_key() {
    let (control, _sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control, engine);
    let call = |path: &str, key: &str, body: &'static str| {
        Request::post(path)
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .body(Full::new(Bytes::from_static(body.as_bytes())))
            .unwrap()
    };
    let streamed = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"user.engine-finance\",\"content\":[],\"usage\":{\"input_tokens\":12,\"output_tokens\":1}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"42\"}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{},\"usage\":{\"output_tokens\":7}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let whole = r#"{"model": "user.engine-finance", "choices": [], "usage": {"prompt_tokens": 5, "completion_tokens": 3}}"#;
    let lemonade = tokio::spawn(async move {
        for answer in [
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{streamed}",
                streamed.len()
            ),
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{whole}",
                whole.len()
            ),
        ] {
            let (mut socket, _) = engine.accept().await.unwrap();
            received(&mut socket).await;
            socket.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    let agent = gateway
        .clone()
        .handle(call(
            "/v1/messages",
            KEY,
            r#"{"model": "Qwen3-0.6B", "messages": [], "stream": true, "tools": [{"name": "ls"}]}"#,
        ))
        .await
        .unwrap();
    agent.into_body().collect().await.unwrap();
    let chat = gateway
        .clone()
        .handle(call(
            "/v1/chat/completions",
            KEY,
            r#"{"model": "Qwen3-0.6B", "messages": []}"#,
        ))
        .await
        .unwrap();
    assert_eq!(chat.status(), StatusCode::OK);
    lemonade.await.unwrap();
    for (path, key, body) in [
        ("/v1/chat/completions", "l8s-unknown", "{}"),
        (
            "/v1/chat/completions",
            KEY,
            r#"{"model": "Other", "messages": []}"#,
        ),
    ] {
        let response = gateway.clone().handle(call(path, key, body)).await.unwrap();
        assert!(!response.status().is_success(), "{body}");
    }
    let response = gateway
        .metrics(
            &Request::get("/metrics")
                .body(Empty::<Bytes>::new())
                .unwrap(),
            Some(4_949_673_406),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(body.to_vec()).unwrap();
    // Checked first, and never printed, so a failure below can print the text.
    let hash = String::from(KeyHash::of(KEY));
    for (what, value) in [
        ("a User's name", "alice"),
        ("a key", KEY),
        ("a key's hash", hash.as_str()),
        ("a model's name", "Qwen3"),
    ] {
        let found = text.lines().position(|line| line.contains(value));
        assert!(
            found.is_none(),
            "/metrics holds {what} on line {}",
            found.map_or(0, |n| n + 1)
        );
    }
    for sample in [
        r#"l8s_gateway_requests_total{route="messages",tags="finance",outcome="ok"} 1"#,
        r#"l8s_gateway_requests_total{route="chat_completions",tags="finance",outcome="ok"} 1"#,
        r#"l8s_gateway_requests_total{route="chat_completions",tags="",outcome="invalid_api_key"} 1"#,
        r#"l8s_gateway_requests_total{route="chat_completions",tags="finance",outcome="no_deployment_for_label"} 1"#,
        r#"l8s_gateway_first_token_seconds_count{kind="agent"} 1"#,
        r#"l8s_gateway_first_token_seconds_count{kind="chat"} 0"#,
        r#"l8s_gateway_engine_requests{engine="engine-finance",state="running"} 0"#,
        r#"l8s_gateway_engine_requests{engine="engine-finance",state="waiting"} 0"#,
        "l8s_users 1",
        "l8s_sessions 1",
        "l8s_gateway_certificate_expiration_timestamp_seconds 4949673406",
    ] {
        assert!(text.lines().any(|line| line == sample), "{sample}\n{text}");
    }
}

#[tokio::test]
async fn the_metrics_port_serves_get_metrics_alone() {
    let gateway = Gateway::new(
        control().0,
        "lemonade-key".to_owned(),
        ROOMY,
        IDLE,
        PARALLEL,
    );
    for (request, status) in [
        (Request::get("/metrics"), StatusCode::OK),
        (Request::post("/metrics"), StatusCode::NOT_FOUND),
        (Request::post("/metrics/lemonade"), StatusCode::NOT_FOUND),
        (Request::get("/v1/models"), StatusCode::NOT_FOUND),
    ] {
        let request = request.body(Empty::<Bytes>::new()).unwrap();
        assert_eq!(
            gateway.metrics(&request, None).await.status(),
            status,
            "{request:?}"
        );
    }
}

#[tokio::test]
async fn the_counts_of_users_and_sessions_are_left_out_while_control_cant_decide_and_an_unknown_expiry_always()
 {
    for (control, users) in [(unlisted(), false), (control().0, true)] {
        let gateway = Gateway::new(control, "lemonade-key".to_owned(), ROOMY, IDLE, PARALLEL);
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
        for sample in ["l8s_users 1", "l8s_sessions 1"] {
            assert_eq!(text.lines().any(|line| line == sample), users, "{text}");
        }
        assert_eq!(text.contains("l8s_users "), users, "{text}");
        let current = if users { "1" } else { "0" };
        assert!(
            text.lines()
                .any(|l| l == format!("l8s_gateway_control_current {current}")),
            "{text}"
        );
        assert!(
            !text.contains("l8s_gateway_certificate_expiration_timestamp_seconds "),
            "/metrics lists an expiry it doesn't know"
        );
    }
}
