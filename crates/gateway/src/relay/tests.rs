use std::collections::BTreeSet;

use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Empty};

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
        assert!(!relayed.contains(value), "the relay keeps {what}");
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
        r#"lemonade_wait_seconds_bucket{engine_service="lemonade-b",le="+Inf",model_name="a \"b\" {c}"} 3"#,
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
        "lemonade_model_loaded{device=\"gpu\",model_name=\"d\"} 1\n",
        "lemonade_model_loaded{model_name=\"d\",checkpoint=\"y\",device=\"gpu\"} 0\n",
    );
    let relayed = relay(&[("lemonade-a", text)]);
    let samples: Vec<&str> = relayed.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(
        samples,
        [
            r#"lemonade_model_loaded{engine_service="lemonade-a",model_name="a"} 1"#,
            r#"lemonade_model_loaded{engine_service="lemonade-a",model_name="c"} 1"#,
            r#"lemonade_model_loaded{engine_service="lemonade-a",device="gpu",model_name="d"} 1"#,
        ],
        "{relayed}"
    );
}

#[test]
fn a_sample_whose_value_or_timestamp_isnt_a_number_is_left_out() {
    let text = concat!(
        "# TYPE lemonade_server_up gauge\n",
        "lemonade_server_up{model_name=\"a\"} 1\n",
        "lemonade_server_up{model_name=\"b\"} 1 1767225600000\n",
        "lemonade_server_up{model_name=\"c\"} +Inf\n",
        "lemonade_server_up{model_name=\"d\"} up\n",
        "lemonade_server_up{model_name=\"e\"} 1 soon\n",
        "lemonade_server_up{model_name=\"f\"} 1 2 3\n",
        "lemonade_server_up{model_name=\"g\"}1\n",
        "lemonade_server_up{model_name=\"h\"}\n",
    );
    let relayed = relay(&[("lemonade-a", text)]);
    let kept: Vec<&str> = relayed.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(
        kept,
        [
            r#"lemonade_server_up{engine_service="lemonade-a",model_name="a"} 1"#,
            r#"lemonade_server_up{engine_service="lemonade-a",model_name="b"} 1 1767225600000"#,
            r#"lemonade_server_up{engine_service="lemonade-a",model_name="c"} +Inf"#,
        ],
        "{relayed}"
    );
}

#[tokio::test]
async fn a_relay_reads_lemonade_with_its_key_passes_none_on_and_says_whether_it_answered() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let lemonade = include_str!("../../tests/lemonade-metrics.txt");
    let get = |path: &str| Request::get(path).body(Empty::<Bytes>::new()).unwrap();
    let answered = || async {
        let response = gateway.metrics(&get("/metrics"), None).await;
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let ok = r#"l8s_gateway_lemonade_scrape_ok{engine_service="lemonade-lemonade"} "#;
        let text = String::from_utf8(body.to_vec()).unwrap();
        text.lines()
            .find_map(|l| l.strip_prefix(ok))
            .map(str::to_owned)
    };
    assert_eq!(answered().await, None, "before any relay");
    let served = tokio::spawn(async move {
        let sent = engine.take().await;
        let request = sent.text.to_ascii_lowercase();
        sent.answer(200, "text/plain; version=0.0.4", lemonade)
            .await;
        request
    });
    let response = gateway.metrics(&get("/metrics/lemonade"), None).await;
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
        assert!(!text.contains(value), "/metrics/lemonade holds {what}");
    }
    let up = r#"lemonade_server_up{engine_service="lemonade-lemonade"} 1"#;
    assert!(text.lines().any(|l| l == up), "{text}");
    let dashboard = include_str!("../../../../deploy/chart/lemonnetes/files/dashboard.yaml");
    for queried in dashboard
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|word| word.starts_with("lemonade_"))
    {
        assert!(text.contains(queried), "the dashboard queries {queried}");
    }
    assert_eq!(answered().await.as_deref(), Some("1"));
    let again = gateway.metrics(&get("/metrics/lemonade"), None).await;
    assert_eq!(
        again.status(),
        StatusCode::BAD_GATEWAY,
        "with no Lemonade answering"
    );
    assert_eq!(answered().await.as_deref(), Some("0"));
}

#[test]
fn a_scrape_while_an_engine_is_down_writes_no_log_line_and_its_metric_says_so() {
    let text = logged(|_| async {
        let (unready, _engine, _) = World::unready();
        let (stopped, engine) = World::alice();
        drop(engine);
        for world in [unready, stopped] {
            let gateway = world.gateway(config());
            for _ in 0..4 {
                let scrape = Request::get("/metrics/lemonade")
                    .body(Empty::<Bytes>::new())
                    .unwrap();
                let response = gateway.metrics(&scrape, None).await;
                assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
            }
            let scrape = Request::get("/metrics")
                .body(Empty::<Bytes>::new())
                .unwrap();
            let body = gateway.metrics(&scrape, None).await.into_body();
            let text = String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec());
            let down = r#"l8s_gateway_lemonade_scrape_ok{engine_service="lemonade-lemonade"} 0"#;
            assert!(text.unwrap().lines().any(|l| l == down));
        }
    });
    assert_eq!(text, "");
}
