use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use control::crd::Class;
use control::{ErrorCode, KeyHash, Name, TraceId};
use http::header::CONTENT_TYPE;
use http::{HeaderValue, Request};
use http_body_util::{BodyExt, Full};
use serde_json::{Value, json};

use crate::harness::*;

/// A Lemonade at `engine` that has registered engine-finance, lists the models it has loaded,
/// loads one when asked, and answers chat; returns the loads it was asked for.
fn lemonade(engine: &Engine) -> Arc<Mutex<Vec<String>>> {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let loaded = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = Arc::clone(&asked);
    let engine = tokio::net::TcpListener::from_std(engine.0.try_clone().unwrap()).unwrap();
    tokio::spawn(async move {
        loop {
            let (socket, _) = engine.accept().await.unwrap();
            let (asked, loaded) = (Arc::clone(&seen), Arc::clone(&loaded));
            let service =
                hyper::service::service_fn(move |request: Request<hyper::body::Incoming>| {
                    let (asked, loaded) = (Arc::clone(&asked), Arc::clone(&loaded));
                    async move {
                        let path = request.uri().path().to_owned();
                        let body = request.into_body().collect().await.unwrap().to_bytes();
                        let answer = match path.as_str() {
                            "/api/v1/health" => json!({"all_models_loaded": loaded
                            .lock()
                            .unwrap()
                            .iter()
                            .map(|name| json!({"model_name": name}))
                            .collect::<Vec<_>>()}),
                            "/v1/models" => json!({"data": [{"id": "engine-finance"}]}),
                            "/api/v1/load" => {
                                let name =
                                    serde_json::from_slice::<Value>(&body).unwrap()["model_name"]
                                        .as_str()
                                        .unwrap()
                                        .to_owned();
                                loaded
                                    .lock()
                                    .unwrap()
                                    .push(name.trim_start_matches("user.").to_owned());
                                asked.lock().unwrap().push(name);
                                json!({"status": "success"})
                            }
                            _ => json!({"model": "x", "choices": []}),
                        };
                        let mut response =
                            http::Response::new(Full::new(Bytes::from(answer.to_string())));
                        response
                            .headers_mut()
                            .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                        Ok::<_, Infallible>(response)
                    }
                });
            tokio::spawn(
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(socket), service),
            );
        }
    });
    asked
}

#[tokio::test]
async fn each_ready_engine_is_loaded_once_ahead_of_its_first_request() {
    let (world, engine) = World::alice();
    let gateway = world.gateway(config());
    let asked = lemonade(&engine);
    gateway.preload_once().await;
    for _ in 0..50 {
        if !asked.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    gateway.preload_once().await;
    gateway.preload_once().await;
    assert_eq!(*asked.lock().unwrap(), ["user.engine-finance"], "once");
}

#[tokio::test]
async fn an_engine_is_ready_once_its_lemonade_lists_it_as_registered() {
    let (world, engine) = World::alice();
    world.control.registrations([]);
    let gateway = world.gateway(config());
    lemonade(&engine);
    let model = Name::new("Qwen3-0.6B").unwrap();
    let opened = || {
        world.control.open_request(
            &KeyHash::of(KEY),
            TraceId::random(),
            Some(&model),
            None,
            Class::default(),
        )
    };
    assert_eq!(opened().unwrap_err().code, ErrorCode::NotReady);
    gateway.preload_once().await;
    assert_eq!(opened().unwrap().unready, Vec::<String>::new());
}
