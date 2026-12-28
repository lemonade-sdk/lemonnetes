use std::collections::BTreeSet;

use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::harness::*;

#[test]
fn lemonades_metrics_are_relayed_by_family_with_their_service_and_only_kept_labels() {
    let lemonade = include_str!("../../tests/lemonade-metrics.txt");
    let other = concat!(
        "# HELP lemonade_server_up Whether the Lemonade server is running.\n",
        "# TYPE lemonade_server_up gauge\n",
        "lemonade_server_up 1\n",
        "# HELP lemonade_wait_seconds A histogram a later Lemonade might add.\n",
        "# TYPE lemonade_wait_seconds histogram\n",
        "lemonade_wait_seconds_bucket{model_name=\"a \\\"b\\\" {c}\",le=\"0.5\",user=\"alice\"} 2\n",
        "lemonade_wait_seconds_bucket{model_name=\"a \\\"b\\\" {c}\",le=\"+Inf\",user=\"alice\"} 3\n",
        "lemonade_wait_seconds_sum{model_name=\"a \\\"b\\\" {c}\",user=\"alice\"} 1.5\n",
        "lemonade_wait_seconds_count{model_name=\"a \\\"b\\\" {c}\",user=\"alice\"} 3\n",
        "lemonade_broken{model_name=\"unclosed} 1\n",
    );
    let relayed = relay(&[("lemonade-a", lemonade), ("lemonade-b", other)]);
    // Checked first, and never printed, so a failure below can print the text.
    for (what, value) in [
        ("a model's source", "checkpoint"),
        ("a model's repository", "unsloth"),
        ("an unknown label", "user="),
        ("a person's name", "alice"),
        ("a line that doesn't parse", "lemonade_broken"),
    ] {
        let found = relayed.lines().position(|line| line.contains(value));
        assert!(
            found.is_none(),
            "the relay keeps {what} on line {}",
            found.map_or(0, |n| n + 1)
        );
    }
    let samples = |text: &str| text.lines().filter(|l| !l.starts_with('#')).count();
    assert_eq!(
        samples(&relayed),
        samples(lemonade) + samples(other) - 1,
        "{relayed}"
    );
    for expected in [
        r#"lemonade_server_up{engine_service="lemonade-a"} 1"#,
        r#"lemonade_server_up{engine_service="lemonade-b"} 1"#,
        r#"lemonade_loaded_models{engine_service="lemonade-a"} 1"#,
        r#"lemonade_model_requests_total{engine_service="lemonade-a",device="gpu",model_name="lemonade-qwen-public-35d0ff72",recipe="llamacpp",type="llm"} 38"#,
        r#"lemonade_max_loaded_models{engine_service="lemonade-a",type="llm"} 1"#,
        r#"lemonade_wait_seconds_bucket{engine_service="lemonade-b",model_name="a \"b\" {c}",le="+Inf"} 3"#,
        r#"lemonade_wait_seconds_count{engine_service="lemonade-b",model_name="a \"b\" {c}"} 3"#,
    ] {
        assert!(
            relayed.lines().any(|l| l == expected),
            "{expected}\n{relayed}"
        );
    }
    let mut family = "";
    let mut seen = BTreeSet::new();
    for line in relayed.lines() {
        if let Some(typed) = line.strip_prefix("# TYPE ") {
            family = typed.split(' ').next().unwrap();
            assert!(seen.insert(family), "{family} is typed twice\n{relayed}");
        } else if !line.starts_with('#') {
            assert!(
                seen.insert(line) && line.starts_with(family),
                "{line} is outside its family\n{relayed}"
            );
        }
    }
    assert_eq!(relayed.matches("# HELP lemonade_server_up ").count(), 1);
}

#[test]
fn a_repeated_label_or_a_series_the_dropped_labels_told_apart_is_relayed_once() {
    let text = concat!(
        "# TYPE lemonade_model_loaded gauge\n",
        "lemonade_model_loaded{model_name=\"a\",model_name=\"b\",checkpoint=\"x/one\"} 1\n",
        "lemonade_model_loaded{model_name=\"a\",checkpoint=\"x/two\"} 0\n",
        "lemonade_model_loaded{model_name=\"c\"} 1\n",
    );
    let relayed = relay(&[("lemonade-a", text)]);
    let samples: Vec<&str> = relayed.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(
        samples,
        [
            r#"lemonade_model_loaded{engine_service="lemonade-a",model_name="a"} 1"#,
            r#"lemonade_model_loaded{engine_service="lemonade-a",model_name="c"} 1"#,
        ],
        "{relayed}"
    );
}

#[tokio::test]
async fn the_gateway_says_whether_each_lemonade_answered_its_last_relay() {
    let (control, _sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control, engine);
    let served = tokio::spawn(async move {
        let (mut socket, _) = engine.accept().await.unwrap();
        let mut request = [0u8; 4096];
        let _ = socket.read(&mut request).await.unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 19\r\n\r\nlemonade_server_up 1")
            .await
            .unwrap();
    });
    let get = |path: &str| Request::get(path).body(Empty::<Bytes>::new()).unwrap();
    let reached = || async {
        let response = gateway.metrics(&get("/metrics"), None).await;
        let body = response.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8(body.to_vec())
            .unwrap()
            .lines()
            .find_map(|l| {
                l.strip_prefix(
                    r#"l8s_gateway_lemonade_scrape_ok{engine_service="lemonade-lemonade"} "#,
                )
            })
            .map(str::to_owned)
    };
    assert_eq!(reached().await, None, "before any relay");
    assert_eq!(
        gateway
            .metrics(&get("/metrics/lemonade"), None)
            .await
            .status(),
        StatusCode::OK
    );
    served.await.unwrap();
    assert_eq!(reached().await.as_deref(), Some("1"));
    assert_eq!(
        gateway
            .metrics(&get("/metrics/lemonade"), None)
            .await
            .status(),
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(reached().await.as_deref(), Some("0"));
}

#[tokio::test]
async fn lemonades_metrics_are_read_with_its_key_and_relayed_with_none() {
    let (control, _sessions, engine) = control();
    let (gateway, engine) = gateway_and_engine(control, engine);
    let lemonade = include_str!("../../tests/lemonade-metrics.txt");
    let served = tokio::spawn(async move {
        let (mut socket, _) = engine.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let mut chunk = [0u8; 4096];
            let n = socket.read(&mut chunk).await.unwrap();
            assert!(n > 0);
            request.extend_from_slice(&chunk[..n]);
        }
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/plain; version=0.0.4\r\ncontent-length: {}\r\n\r\n{lemonade}",
                    lemonade.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        String::from_utf8(request).unwrap().to_ascii_lowercase()
    });
    let scrape = || {
        Request::get("/metrics/lemonade")
            .body(Empty::<Bytes>::new())
            .unwrap()
    };
    let response = gateway.metrics(&scrape(), None).await;
    let request = served.await.unwrap();
    assert!(
        request.starts_with("get /metrics http/1.1\r\n"),
        "the gateway asked Lemonade for another path"
    );
    assert!(
        request.contains("\r\nauthorization: bearer lemonade-key\r\n"),
        "the gateway didn't send Lemonade's key"
    );
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[CONTENT_TYPE],
        "text/plain; version=0.0.4; charset=utf-8"
    );
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(body.to_vec()).unwrap();
    // Checked first, and never printed, so a failure below can print the text.
    for (what, value) in [
        ("Lemonade's key", "lemonade-key"),
        ("a model's source", "checkpoint"),
    ] {
        let found = text.lines().position(|line| line.contains(value));
        assert!(
            found.is_none(),
            "/metrics/lemonade holds {what} on line {}",
            found.map_or(0, |n| n + 1)
        );
    }
    assert!(
        text.lines()
            .any(|l| l == r#"lemonade_server_up{engine_service="lemonade-lemonade"} 1"#),
        "{text}"
    );
    let dashboard = include_str!("../../../../deploy/chart/lemonnetes/files/dashboard.yaml");
    for queried in dashboard
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|word| word.starts_with("lemonade_"))
    {
        assert!(text.contains(queried), "the dashboard queries {queried}");
    }
    assert_eq!(
        gateway.metrics(&scrape(), None).await.status(),
        StatusCode::BAD_GATEWAY,
        "with no Lemonade answering"
    );
}
