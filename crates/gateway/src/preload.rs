//! Which engines each Lemonade has registered and loaded, which control's readiness needs; and each
//! ready engine, loaded once ahead of its first request.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::FutureExt;
use http::Request;
use http::header::{AUTHORIZATION, CONTENT_TYPE};
use http_body_util::{BodyExt, Empty, Full, Limited};
use serde::Deserialize;
use serde_json::json;

use crate::{Gateway, MAX_ANSWER};

const PRELOAD_EVERY: Duration = Duration::from_secs(5);
/// How long a Lemonade gets to answer a GET, within Prometheus's 10 s scrape timeout for its metrics.
const ASK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
struct Health {
    all_models_loaded: Vec<LoadedModel>,
}

#[derive(Deserialize)]
struct LoadedModel {
    model_name: String,
}

#[derive(Deserialize)]
struct Listed {
    data: Vec<ListedModel>,
}

#[derive(Deserialize)]
struct ListedModel {
    id: String,
}

/// The models a Lemonade's `/v1/models` answer lists.
pub fn registered(answer: &[u8]) -> Option<BTreeSet<String>> {
    let listed: Listed = serde_json::from_slice(answer).ok()?;
    // Lemonade lists a registered model without its `user.` prefix, unless another model has
    // that name.
    Some(
        listed
            .data
            .into_iter()
            .map(|m| m.id.strip_prefix("user.").map_or_else(|| m.id.clone(), str::to_owned))
            .collect(),
    )
}

/// The models a Lemonade's `/api/v1/health` answer says it has loaded.
pub fn loaded(answer: &[u8]) -> Option<HashSet<String>> {
    let health: Health = serde_json::from_slice(answer).ok()?;
    Some(health.all_models_loaded.into_iter().map(|m| m.model_name).collect())
}

impl Gateway {
    pub async fn preload(self: Arc<Self>) {
        let mut every = tokio::time::interval(PRELOAD_EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            self.preload_once().await;
        }
    }

    pub(super) async fn preload_once(self: &Arc<Self>) {
        let Some(endpoints) = self.control.lemonade_endpoints() else {
            return;
        };
        let mut answers = Vec::new();
        let mut loads = Vec::new();
        let mut held = BTreeMap::new();
        for endpoint in endpoints {
            let registered = self.registered_at(&endpoint).await;
            // Lemonade lists a registered model without its `user.` prefix.
            let names: Option<BTreeSet<String>> = self.loaded_at(&endpoint).await.map(|names| {
                names
                    .into_iter()
                    .map(|n| n.strip_prefix("user.").map_or_else(|| n.clone(), str::to_owned))
                    .collect()
            });
            if let Some(names) = &names {
                held.insert(endpoint.clone(), names.clone());
            }
            loads.push((endpoint.clone(), names));
            answers.push((endpoint, registered));
        }
        self.control.registrations(answers);
        // Control keeps an engine its Lemonade hasn't loaded from work while the pod is short of
        // memory, and the pod's request from shrinking while one it no longer lists is loaded.
        self.control.loads(loads);
        let Some(ready) = self.control.ready_engines() else {
            return;
        };
        let mut by_endpoint: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (engine, endpoint) in &ready {
            by_endpoint.entry(endpoint).or_default().push(engine);
        }
        for (endpoint, engines) in by_endpoint {
            let Some(names) = held.get(endpoint) else {
                continue;
            };
            let mut asked = self.load_asked.lock();
            for engine in engines {
                if !names.contains(engine) && asked.get(engine).map(String::as_str) != Some(endpoint) {
                    asked.insert(engine.to_owned(), endpoint.to_owned());
                    tokio::spawn(Arc::clone(self).load(engine.to_owned(), endpoint.to_owned()));
                }
            }
        }
        // An engine that leaves and comes back, as in a rollback, is loaded ahead again.
        self.load_asked
            .lock()
            .retain(|engine, _| ready.iter().any(|(ready, _)| ready == engine));
    }

    async fn registered_at(&self, endpoint: &str) -> Option<BTreeSet<String>> {
        registered(&self.ask(endpoint, "/v1/models").await?)
    }

    async fn loaded_at(&self, endpoint: &str) -> Option<HashSet<String>> {
        loaded(&self.ask(endpoint, "/api/v1/health").await?)
    }

    /// Lemonade's answer to a GET of `path`, one request for every caller asking it at once.
    pub(super) async fn ask(&self, endpoint: &str, path: &str) -> Option<Bytes> {
        let url = format!("http://{endpoint}{path}");
        let asked = (self.asking.lock().entry(url.clone()))
            .or_insert_with(|| {
                let (client, key) = (self.client.clone(), self.config.lemonade_key.clone());
                let (asking, url) = (Arc::clone(&self.asking), url.clone());
                // Its own task, so it ends, and is forgotten, though every caller leaves.
                let task = tokio::spawn(async move {
                    let answer = async {
                        let request = Request::get(&url)
                            .header(AUTHORIZATION, format!("Bearer {key}"))
                            .body(Empty::new().boxed())
                            .ok()?;
                        let response = tokio::time::timeout(ASK_TIMEOUT, async {
                            let response = client.request(request).await.ok()?;
                            if !response.status().is_success() {
                                return None;
                            }
                            Limited::new(response.into_body(), MAX_ANSWER).collect().await.ok()
                        })
                        .await
                        .ok()??;
                        Some(response.to_bytes())
                    }
                    .await;
                    asking.lock().remove(&url);
                    answer
                });
                task.map(|joined| joined.ok().flatten()).boxed().shared()
            })
            .clone();
        asked.await
    }

    async fn load(self: Arc<Self>, engine: String, endpoint: String) {
        let body = json!({"model_name": format!("user.{engine}")}).to_string();
        let Ok(request) = Request::post(format!("http://{endpoint}/api/v1/load"))
            .header(AUTHORIZATION, format!("Bearer {}", self.config.lemonade_key))
            .header(CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body)).boxed())
        else {
            return;
        };
        let started = tokio::time::Instant::now();
        match tokio::time::timeout(self.config.headers_timeout, self.client.request(request)).await {
            Ok(Ok(response)) if response.status().is_success() => {
                tracing::info!(
                    deployment = engine,
                    seconds = started.elapsed().as_secs_f64(),
                    "loaded an engine ahead of its first request"
                );
            }
            Ok(Ok(response)) => tracing::warn!(
                deployment = engine,
                status = %response.status(),
                "Lemonade didn't load an engine; its first request loads it, or fails as this did"
            ),
            Ok(Err(error)) => tracing::warn!(
                deployment = engine,
                %error,
                "Lemonade didn't answer a load; the engine's first request loads it"
            ),
            Err(_) => tracing::warn!(
                deployment = engine,
                "Lemonade didn't finish a load in time; the engine's first request loads it"
            ),
        }
    }
}

#[cfg(test)]
mod tests;
