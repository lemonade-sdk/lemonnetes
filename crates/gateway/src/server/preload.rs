//! Which engines each Lemonade has registered, which control's readiness needs; each ready engine,
//! loaded once ahead of its first request; and which engines Lemonade has loaded, so routing
//! prefers them and an answer says whether it waited for a load.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_TYPE};
use http::{HeaderName, Request};
use http_body_util::{BodyExt, Empty, Full, Limited};
use serde::Deserialize;
use serde_json::json;

use super::{Gateway, MAX_ANSWER};

/// How often the gateway asks each Lemonade which engines it has registered and loaded.
const PRELOAD_EVERY: Duration = Duration::from_secs(5);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
/// On each engine's answer: `true` if the engine wasn't loaded when the request reached it.
pub const COLD_START: HeaderName = HeaderName::from_static("l8s-cold-start");

/// Which engines are loaded, and where each was last asked to load.
#[derive(Default)]
pub struct Loaded {
    pub engines: HashSet<String>,
    /// By engine, the endpoint it was asked to load at, so a failed load isn't asked again until
    /// its Lemonade is replaced: Lemonade unloads every engine to retry a failed load.
    asked: HashMap<String, String>,
}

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

impl Gateway {
    /// Every `PRELOAD_EVERY`, asks each ready engine's Lemonade which engines it has loaded, and
    /// asks it to load each ready engine it hasn't, once per endpoint.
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
                    .map(|n| {
                        n.strip_prefix("user.")
                            .map_or_else(|| n.clone(), str::to_owned)
                    })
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
            let mut loaded = self.loaded.lock();
            for engine in engines {
                if names.contains(engine) {
                    loaded.engines.insert(engine.to_owned());
                    continue;
                }
                loaded.engines.remove(engine);
                if loaded.asked.get(engine).map(String::as_str) != Some(endpoint) {
                    loaded.asked.insert(engine.to_owned(), endpoint.to_owned());
                    tokio::spawn(Arc::clone(self).load(engine.to_owned(), endpoint.to_owned()));
                }
            }
        }
        let mut loaded = self.loaded.lock();
        loaded
            .engines
            .retain(|engine| ready.iter().any(|(ready, _)| ready == engine));
        // An engine that leaves and comes back, as in a rollback, is loaded ahead again.
        loaded
            .asked
            .retain(|engine, _| ready.iter().any(|(ready, _)| ready == engine));
    }

    /// The engines the Lemonade at `endpoint` has registered, by their deployments' names, or
    /// `None` if it didn't say.
    async fn registered_at(&self, endpoint: &str) -> Option<BTreeSet<String>> {
        let listed: Listed =
            serde_json::from_slice(&self.ask(endpoint, "/v1/models").await?).ok()?;
        // Lemonade lists a registered model without its `user.` prefix, unless another model
        // has that name.
        Some(
            listed
                .data
                .into_iter()
                .map(|m| {
                    m.id.strip_prefix("user.")
                        .map_or_else(|| m.id.clone(), str::to_owned)
                })
                .collect(),
        )
    }

    /// The models the Lemonade at `endpoint` has loaded, or `None` if it didn't say.
    async fn loaded_at(&self, endpoint: &str) -> Option<HashSet<String>> {
        let health: Health =
            serde_json::from_slice(&self.ask(endpoint, "/api/v1/health").await?).ok()?;
        Some(
            health
                .all_models_loaded
                .into_iter()
                .map(|m| m.model_name)
                .collect(),
        )
    }

    /// The answer to a GET of `path` from the Lemonade at `endpoint`, or `None` if it didn't
    /// give one in time.
    async fn ask(&self, endpoint: &str, path: &str) -> Option<Bytes> {
        let key = self.lemonade_key.as_deref()?;
        let request = Request::get(format!("http://{endpoint}{path}"))
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .body(Empty::new().boxed())
            .ok()?;
        let response = tokio::time::timeout(HEALTH_TIMEOUT, async {
            let response = self.client.request(request).await.ok()?;
            if !response.status().is_success() {
                return None;
            }
            Limited::new(response.into_body(), MAX_ANSWER)
                .collect()
                .await
                .ok()
        })
        .await
        .ok()??;
        Some(response.to_bytes())
    }

    /// Asks the Lemonade at `endpoint` to load `engine`, and logs how that went.
    async fn load(self: Arc<Self>, engine: String, endpoint: String) {
        let Some(key) = self.lemonade_key.as_deref() else {
            return;
        };
        let body = json!({"model_name": format!("user.{engine}")}).to_string();
        let Ok(request) = Request::post(format!("http://{endpoint}/api/v1/load"))
            .header(AUTHORIZATION, format!("Bearer {key}"))
            .header(CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body)).boxed())
        else {
            return;
        };
        let started = tokio::time::Instant::now();
        match tokio::time::timeout(self.headers_timeout, self.client.request(request)).await {
            Ok(Ok(response)) if response.status().is_success() => {
                self.loaded.lock().engines.insert(engine.clone());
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
