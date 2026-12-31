//! What `l8s status` reads live: each host's GPU memory and its engines in Lemonade, from
//! Lemonade's pod or node-exporter, and each engine's requests, from the gateway's metrics; and the
//! GPU memory `l8s install` gives the chart, from its own host's KFD.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::Path;
use std::time::Duration;

use k8s_openapi::api::core::v1::Pod;
use kube::api::{AttachParams, ListParams};
use kube::{Api, Client};
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::config::Settings;

/// How long each exec or forwarded request gets, so one stalled host doesn't hold up the rest.
const TIMEOUT: Duration = Duration::from_secs(20);

/// The most of an answer read, well above node-exporter's metrics or Lemonade's model list.
const MAX_ANSWER: u64 = 16 << 20;

/// The gateway's metrics port.
const GATEWAY_METRICS: u16 = 13310;

/// Run in Lemonade's container: the memory counters of each GPU device file the pod holds, then
/// Lemonade's downloaded and loaded models, from its own API with the pod's own key, each on one
/// line.
const LEMONADE_SCRIPT: &str = r#"for card in /dev/dri/card*; do
  [ -e "$card" ] || continue
  name=${card##*/}
  printf 'card %s\n' "$name"
  for counter in vram_used vram_total gtt_used gtt_total; do
    file=/sys/class/drm/$name/device/mem_info_$counter
    [ -r "$file" ] && printf 'memory %s %s %s\n' "$name" "$counter" "$(cat "$file")"
  done
done
for path in models health; do
  printf '%s %s\n' "$path" "$(printf 'Authorization: Bearer %s\n' "$LEMONADE_API_KEY" | curl -q -sf -m 5 -H @- "http://127.0.0.1:13305/api/v1/$path" | tr -d '\n')"
done
"#;

/// The GPU memory engines on this host take, in MiB: for each GPU, the device memory amdgpu's
/// compute driver, KFD, reports under `sysfs`, which is GTT on an APU whose VRAM is the smaller,
/// and VRAM otherwise; with several GPUs, the smallest, since Lemonade's pod may get any; `None`
/// without one.
pub fn gpu_memory_mib(sysfs: &Path) -> Option<u64> {
    fs::read_dir(sysfs.join("class/kfd/kfd/topology/nodes"))
        .ok()?
        .filter_map(|node| {
            let node = node.ok()?.path();
            let properties = fs::read_to_string(node.join("properties")).ok()?;
            // A node with SIMDs is a GPU; the others are CPUs, whose banks are system memory.
            properties
                .lines()
                .find_map(|line| line.strip_prefix("simd_count "))
                .filter(|count| count.trim() != "0")?;
            let bytes: u64 = fs::read_dir(node.join("mem_banks"))
                .ok()?
                .filter_map(|bank| {
                    fs::read_to_string(bank.ok()?.path().join("properties"))
                        .ok()?
                        .lines()
                        .find_map(|line| line.strip_prefix("size_in_bytes ")?.trim().parse::<u64>().ok())
                })
                .sum();
            (bytes > 0).then_some(bytes >> 20)
        })
        .min()
}

/// Bytes of one kind of GPU memory in use, of the total.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pool {
    pub used: u64,
    pub total: u64,
}

/// One GPU, by its DRM card, with its own memory (VRAM) and the system memory it maps (GTT).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub name: String,
    pub vram: Option<Pool>,
    pub gtt: Option<Pool>,
}

/// An engine as its host's Lemonade registered it: each request's context and the slots, from
/// its `ctx_size` and llama-server's `--parallel`, and whether it's loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Registered {
    pub context: Option<u64>,
    pub slots: Option<u64>,
    pub loaded: bool,
}

/// What a host's Lemonade pod reads: its GPUs' memory, and its engines by name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Lemonade {
    pub cards: Vec<Card>,
    pub engines: BTreeMap<String, Registered>,
}

/// An engine's slots at the gateway, its requests running and waiting there, and its longest wait
/// for a slot; an older gateway gives neither its slots nor its longest wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Queue {
    pub slots: Option<u64>,
    pub running: u64,
    pub waiting: u64,
    pub longest_wait: Option<Duration>,
}

/// Cards as a table cell: each card's VRAM and GTT, used of total, in GiB.
pub struct Memory<'a>(pub &'a [Card]);

impl fmt::Display for Memory<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let gib = |bytes: u64| {
            let tenths = bytes.saturating_mul(10).saturating_add(1 << 29) >> 30;
            format!("{}.{}", tenths / 10, tenths % 10)
        };
        for (i, card) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str("; ")?;
            }
            if self.0.len() > 1 {
                write!(f, "{} ", card.name)?;
            }
            let pools = [("VRAM", card.vram), ("GTT", card.gtt)];
            let known: Vec<String> = pools
                .iter()
                .filter_map(|(kind, pool)| {
                    let pool = (*pool)?;
                    Some(format!("{kind} {}/{} GiB", gib(pool.used), gib(pool.total)))
                })
                .collect();
            if known.is_empty() {
                f.write_str("no memory counters")?;
            } else {
                f.write_str(&known.join(", "))?;
            }
        }
        Ok(())
    }
}

/// A wait as a table cell, such as `0.2s`, `41s`, or `4m52s`.
pub fn wait(waited: Duration) -> String {
    if waited < Duration::from_millis(50) {
        return "0s".to_owned();
    }
    if waited < Duration::from_secs(10) {
        return format!("{:.1}s", waited.as_secs_f64());
    }
    let whole = (waited + Duration::from_millis(500)).as_secs();
    match whole {
        0..60 => format!("{whole}s"),
        60..3600 => format!("{}m{:02}s", whole / 60, whole % 60),
        _ => format!("{}h{:02}m", whole / 3600, whole % 3600 / 60),
    }
}

/// A request's time, finer than a wait: `<1ms`, `612ms`, `2.34s`, then as `wait` reads 10 s or more.
pub fn timing(took: Duration) -> String {
    if took < Duration::from_millis(1) {
        return "<1ms".to_owned();
    }
    if took < Duration::from_secs(1) {
        return format!("{}ms", took.as_millis());
    }
    let hundredths = (took.as_millis() + 5) / 10;
    if hundredths < 1000 {
        return format!("{}.{:02}s", hundredths / 100, hundredths % 100);
    }
    // Past 9.995 s, hundredths round to 10 s, which wait reads in whole seconds.
    wait(took.max(Duration::from_secs(10)))
}

/// What `LEMONADE_SCRIPT` printed: its cards' memory, and Lemonade's engines, or why Lemonade's
/// API didn't answer.
pub fn parse_lemonade(text: &str) -> Result<Lemonade, String> {
    #[derive(Deserialize)]
    struct Models {
        data: Vec<Value>,
    }
    #[derive(Deserialize)]
    struct Health {
        all_models_loaded: Vec<Value>,
    }
    let mut cards: Vec<Card> = Vec::new();
    let mut models = None;
    let mut health = None;
    for line in text.lines() {
        let (kind, rest) = line.split_once(' ').unwrap_or((line, ""));
        match kind {
            "card" => cards.push(Card {
                name: rest.to_owned(),
                vram: None,
                gtt: None,
            }),
            "memory" => {
                let mut words = rest.split(' ');
                let (Some(name), Some(counter), Some(Ok(bytes))) =
                    (words.next(), words.next(), words.next().map(str::parse::<u64>))
                else {
                    continue;
                };
                let Some(card) = cards.iter_mut().find(|c| c.name == name) else {
                    continue;
                };
                let (pool, used) = match counter {
                    "vram_used" => (&mut card.vram, true),
                    "vram_total" => (&mut card.vram, false),
                    "gtt_used" => (&mut card.gtt, true),
                    "gtt_total" => (&mut card.gtt, false),
                    _ => continue,
                };
                let pool = pool.get_or_insert_default();
                if used {
                    pool.used = bytes;
                } else {
                    pool.total = bytes;
                }
            }
            "models" => models = Some(rest),
            "health" => health = Some(rest),
            _ => {}
        }
    }
    let unanswered = "Lemonade's API didn't answer in its pod";
    let models: Models = serde_json::from_str(models.ok_or(unanswered)?).map_err(|_| unanswered.to_owned())?;
    let health: Health = serde_json::from_str(health.ok_or(unanswered)?).map_err(|_| unanswered.to_owned())?;
    let name = |model: &Value, field: &str| {
        model
            .get(field)
            .and_then(Value::as_str)
            .map(|n| n.strip_prefix("user.").unwrap_or(n).to_owned())
    };
    let loaded: BTreeSet<String> = health
        .all_models_loaded
        .iter()
        .filter_map(|m| name(m, "model_name"))
        .collect();
    let mut engines = BTreeMap::new();
    for model in &models.data {
        let Some(id) = name(model, "id") else {
            continue;
        };
        let options = model.get("recipe_options");
        let total = options.and_then(|o| o.get("ctx_size")).and_then(Value::as_u64);
        let args = options
            .and_then(|o| o.get("llamacpp_args"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let slots = crate::cmd::models::llama_server_slots(args);
        let context = total.map(|total| total / slots.filter(|s| *s > 0).unwrap_or(1));
        let loaded = loaded.contains(&id);
        engines.insert(id, Registered { context, slots, loaded });
    }
    Ok(Lemonade { cards, engines })
}

/// Each card in node-exporter's metrics `text`, from its DRM collector.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "node-exporter writes byte counts as floats, such as 6.7467218944e+10, exact below 2^53"
)]
pub fn parse_node_exporter(text: &str) -> Vec<Card> {
    let mut cards: Vec<Card> = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("node_drm_memory_") else {
            continue;
        };
        let Some((counter, rest)) = rest.split_once("_bytes{card=\"") else {
            continue;
        };
        let Some((name, value)) = rest.split_once("\"} ") else {
            continue;
        };
        let Ok(value) = value.trim().parse::<f64>() else {
            continue;
        };
        if !(value.is_finite() && value >= 0.0) {
            continue;
        }
        if !cards.iter().any(|c| c.name == name) {
            cards.push(Card {
                name: name.to_owned(),
                vram: None,
                gtt: None,
            });
        }
        let Some(card) = cards.iter_mut().find(|c| c.name == name) else {
            continue;
        };
        let (pool, used) = match counter {
            "vram_used" => (&mut card.vram, true),
            "vram_size" => (&mut card.vram, false),
            "gtt_used" => (&mut card.gtt, true),
            "gtt_size" => (&mut card.gtt, false),
            _ => continue,
        };
        let pool = pool.get_or_insert_default();
        if used {
            pool.used = value as u64;
        } else {
            pool.total = value as u64;
        }
    }
    cards
}

/// Each sample of `family` in Prometheus's text `text`, as its labels and its value.
fn samples<'a>(text: &'a str, family: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> {
    text.lines().filter_map(move |line| {
        let (labels, value) = line.strip_prefix(family)?.strip_prefix('{')?.split_once("} ")?;
        Some((labels, value.trim()))
    })
}

/// The value of the label `name` among a sample's `labels`.
fn label<'a>(labels: &'a str, name: &str) -> Option<&'a str> {
    labels
        .split(',')
        .find_map(|pair| pair.strip_prefix(name)?.strip_prefix("=\"")?.strip_suffix('"'))
}

/// Each engine's slots, requests, and longest wait, from the gateway's metrics `text`, one pod's or
/// several's: their requests add up, and their slots and longest waits are the most any gives.
pub fn parse_queues(text: &str) -> BTreeMap<String, Queue> {
    let mut queues: BTreeMap<String, Queue> = BTreeMap::new();
    for (labels, value) in samples(text, "l8s_gateway_engine_requests") {
        let Some(engine) = label(labels, "engine") else {
            continue;
        };
        let queue = queues.entry(engine.to_owned()).or_default();
        match label(labels, "state") {
            Some("running") => queue.running += value.parse::<u64>().unwrap_or_default(),
            Some("waiting") => queue.waiting += value.parse::<u64>().unwrap_or_default(),
            _ => {}
        }
    }
    for (labels, value) in samples(text, "l8s_gateway_engine_slots") {
        if let Some(engine) = label(labels, "engine") {
            let queue = queues.entry(engine.to_owned()).or_default();
            queue.slots = queue.slots.max(value.parse().ok());
        }
    }
    for (labels, value) in samples(text, "l8s_gateway_engine_longest_wait_seconds") {
        if let Some(engine) = label(labels, "engine") {
            let queue = queues.entry(engine.to_owned()).or_default();
            let waited = value
                .parse()
                .ok()
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
            queue.longest_wait = queue.longest_wait.max(waited);
        }
    }
    queues
}

/// An engine's latest answer as its Lemonade reports it: tokens a second, and the seconds to its
/// first token.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Speed {
    pub tokens_per_second: Option<f64>,
    pub first_token: Option<f64>,
}

/// What Lemonade's metrics `text`, as the gateway relays them, give: each engine's `Speed`, and
/// each Lemonade's GPU use in percent, by its engine Service.
pub fn parse_lemonade_metrics(text: &str) -> (BTreeMap<String, Speed>, BTreeMap<String, f64>) {
    let mut speeds: BTreeMap<String, Speed> = BTreeMap::new();
    let families = [
        ("lemonade_model_tokens_per_second", false),
        ("lemonade_model_time_to_first_token_seconds", true),
    ];
    for (family, first_token) in families {
        for (labels, value) in samples(text, family) {
            let (Some(engine), Ok(value)) = (label(labels, "model_name"), value.parse::<f64>()) else {
                continue;
            };
            let speed = speeds.entry(engine.to_owned()).or_default();
            if first_token {
                speed.first_token = Some(value);
            } else {
                speed.tokens_per_second = Some(value);
            }
        }
    }
    let busy = samples(text, "lemonade_gpu_usage_percent")
        .filter_map(|(labels, value)| Some((label(labels, "engine_service")?.to_owned(), value.parse().ok()?)))
        .collect();
    (speeds, busy)
}

/// Each host's Lemonade, by its node: what `LEMONADE_SCRIPT` read in the newest running pod there.
pub async fn lemonades(
    client: Client,
    settings: &Settings,
) -> Result<BTreeMap<String, Result<Lemonade, String>>, String> {
    let pods: Api<Pod> = Api::namespaced(client, &settings.namespace);
    let listed = pods
        .list(
            &ListParams::default()
                .labels(&settings.selector("lemonade"))
                .fields("status.phase=Running"),
        )
        .await
        .map_err(|e| format!("listing Lemonade's pods: {e}"))?;
    let mut newest: BTreeMap<String, &Pod> = BTreeMap::new();
    for pod in &listed.items {
        let Some(node) = pod.spec.as_ref().and_then(|s| s.node_name.clone()) else {
            continue;
        };
        let older = newest
            .get(&node)
            .is_some_and(|kept| kept.metadata.creation_timestamp >= pod.metadata.creation_timestamp);
        if !older {
            newest.insert(node, pod);
        }
    }
    let read = newest.into_iter().map(|(node, pod)| {
        let pods = pods.clone();
        let name = pod.metadata.name.clone().unwrap_or_default();
        async move {
            let text = exec(&pods, &name, LEMONADE_SCRIPT).await;
            (node, text.and_then(|text| parse_lemonade(&text)))
        }
    });
    Ok(futures::future::join_all(read).await.into_iter().collect())
}

/// The GPU memory node-exporter reports on `node`, if a node-exporter pod runs there.
pub async fn node_exporter(client: Client, node: &str) -> Result<Vec<Card>, String> {
    let listed = Api::<Pod>::all(client.clone())
        .list(
            &ListParams::default()
                .labels("app.kubernetes.io/name=prometheus-node-exporter")
                .fields(&format!("spec.nodeName={node},status.phase=Running")),
        )
        .await
        .map_err(|e| format!("listing node-exporter's pods: {e}"))?;
    let pod = listed.items.first().ok_or("no node-exporter runs there")?;
    let namespace = pod.metadata.namespace.clone().unwrap_or_default();
    let port = pod
        .spec
        .iter()
        .flat_map(|s| &s.containers)
        .flat_map(|c| c.ports.iter().flatten())
        .find_map(|p| u16::try_from(p.container_port).ok())
        .unwrap_or(9100);
    let name = pod.metadata.name.clone().unwrap_or_default();
    let text = get(&Api::namespaced(client, &namespace), &name, port, "/metrics").await?;
    Ok(parse_node_exporter(&text))
}

/// Each engine's slots, requests, and longest wait, from every running gateway pod's metrics: a
/// rollout runs the new pod beside the old one while it drains.
pub async fn queues(client: Client, settings: &Settings) -> Result<BTreeMap<String, Queue>, String> {
    let pods: Api<Pod> = Api::namespaced(client, &settings.namespace);
    let running = gateway_pods(&pods, settings).await?;
    let texts =
        futures::future::try_join_all(running.iter().map(|pod| get(&pods, pod, GATEWAY_METRICS, "/metrics"))).await?;
    Ok(parse_queues(&texts.join("\n")))
}

/// The answer at `path` on a running gateway pod's metrics port.
pub async fn gateway_metrics(client: Client, settings: &Settings, path: &str) -> Result<String, String> {
    let pods: Api<Pod> = Api::namespaced(client, &settings.namespace);
    let running = gateway_pods(&pods, settings).await?;
    let pod = running.first().ok_or("the gateway isn't running")?;
    get(&pods, pod, GATEWAY_METRICS, path).await
}

/// The gateway's running pods' names, or why there are none.
async fn gateway_pods(pods: &Api<Pod>, settings: &Settings) -> Result<Vec<String>, String> {
    let listed = pods
        .list(
            &ListParams::default()
                .labels(&settings.selector("gateway"))
                .fields("status.phase=Running"),
        )
        .await
        .map_err(|e| format!("listing the gateway's pods: {e}"))?;
    let running: Vec<String> = listed.items.into_iter().filter_map(|pod| pod.metadata.name).collect();
    if running.is_empty() {
        return Err("the gateway isn't running".to_owned());
    }
    Ok(running)
}

/// Runs `script` in `pod`'s Lemonade container, and returns what it printed.
async fn exec(pods: &Api<Pod>, pod: &str, script: &str) -> Result<String, String> {
    let ran = async {
        let mut attached = pods
            .exec(
                pod,
                ["sh", "-c", script],
                &AttachParams::default().container("lemonade").stdin(false).stderr(false),
            )
            .await
            .map_err(|e| match e {
                kube::Error::Api(status) => format!("can't exec in {pod}: {}", status.message),
                e => format!("can't exec in {pod}: {e}"),
            })?;
        let mut out = attached.stdout().ok_or("no standard output")?;
        let status = attached.take_status().ok_or("no exit status")?;
        let mut text = String::new();
        (&mut out)
            .take(MAX_ANSWER)
            .read_to_string(&mut text)
            .await
            .map_err(|e| e.to_string())?;
        match status.await {
            Some(status) if status.status.as_deref() == Some("Success") => Ok(text),
            Some(status) => Err(status.message.unwrap_or_else(|| "it failed".to_owned())),
            None => Err("it ended without a status".to_owned()),
        }
    };
    tokio::time::timeout(TIMEOUT, ran)
        .await
        .map_err(|_| format!("no answer from {pod} in {} s", TIMEOUT.as_secs()))?
}

/// The body of `path` on `pod`'s `port`, through the API server's port-forward, so no
/// `NetworkPolicy` stands between: HTTP/1.0, so the answer ends when the connection does.
async fn get(pods: &Api<Pod>, pod: &str, port: u16, path: &str) -> Result<String, String> {
    let got = async {
        let mut forwarder = pods.portforward(pod, &[port]).await.map_err(|e| match e {
            kube::Error::Api(status) => format!("can't port-forward to {pod}: {}", status.message),
            e => format!("can't port-forward to {pod}: {e}"),
        })?;
        let mut stream = forwarder.take_stream(port).ok_or("no stream")?;
        stream
            .write_all(format!("GET {path} HTTP/1.0\r\nHost: localhost\r\n\r\n").as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut answer = Vec::new();
        (&mut stream)
            .take(MAX_ANSWER)
            .read_to_end(&mut answer)
            .await
            .map_err(|e| e.to_string())?;
        // The server closed the connection to end its answer, which `join` would report.
        drop(stream);
        forwarder.abort();
        let answer = String::from_utf8(answer).map_err(|e| e.to_string())?;
        let (head, body) = answer
            .split_once("\r\n\r\n")
            .ok_or_else(|| format!("{pod} gave no HTTP answer on port {port}"))?;
        let status = head.split(' ').nth(1).unwrap_or_default();
        if status != "200" {
            return Err(format!("{pod} answered {path} with {status}"));
        }
        Ok(body.to_owned())
    };
    tokio::time::timeout(TIMEOUT, got)
        .await
        .map_err(|_| format!("no answer from {pod} in {} s", TIMEOUT.as_secs()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strix_halos_lemonade_gives_its_gtt_and_each_engines_context_slots_and_load() {
        let lemonade = parse_lemonade(include_str!("../../tests/fixtures/lemonade-strix-halo.txt")).unwrap();
        assert_eq!(
            lemonade.cards,
            [Card {
                name: "card1".to_owned(),
                vram: Some(Pool {
                    used: 483_512_320,
                    total: 536_870_912
                }),
                gtt: Some(Pool {
                    used: 39_733_391_360,
                    total: 67_153_870_848
                }),
            }]
        );
        assert_eq!(
            Memory(&lemonade.cards).to_string(),
            "VRAM 0.5/0.5 GiB, GTT 37.0/62.5 GiB"
        );
        assert_eq!(
            lemonade.engines.get("lemonade-qwen-1-4140e357"),
            Some(&Registered {
                context: Some(131_072),
                slots: Some(2),
                loaded: true
            })
        );
        assert_eq!(
            lemonade.engines.get("Qwen3.6-35B-A3B"),
            Some(&Registered {
                context: None,
                slots: None,
                loaded: false
            })
        );
    }

    #[test]
    fn a_pod_on_the_cpu_has_no_cards_and_a_silent_api_says_so() {
        let lemonade = parse_lemonade(
            "models {\"data\": [{\"id\": \"user.lemonade-finance-1\", \"recipe_options\": {\"ctx_size\": 16384, \"llamacpp_args\": \"--cache-ram 0 --parallel=4\"}}]}\nhealth {\"all_models_loaded\": []}\n",
        )
        .unwrap();
        assert_eq!(lemonade.cards, []);
        assert_eq!(
            lemonade.engines.get("lemonade-finance-1"),
            Some(&Registered {
                context: Some(4096),
                slots: Some(4),
                loaded: false
            })
        );
        let both = parse_lemonade(
            "models {\"data\": [{\"id\": \"user.lemonade-finance-1\", \"recipe_options\": {\"ctx_size\": 16384, \"llamacpp_args\": \"--cache-ram 0 --parallel 2 -np 4\"}}]}\nhealth {\"all_models_loaded\": []}\n",
        )
        .unwrap();
        assert_eq!(both.engines.get("lemonade-finance-1").and_then(|e| e.slots), Some(4));
        let quoted = parse_lemonade(
            r#"models {"data": [{"id": "user.lemonade-finance-1", "recipe_options": {"ctx_size": 16384, "llamacpp_args": "--cache-ram 0 \"--parallel\"  2"}}]}
health {"all_models_loaded": []}
"#,
        )
        .unwrap();
        assert_eq!(
            quoted.engines.get("lemonade-finance-1"),
            Some(&Registered {
                context: Some(8192),
                slots: Some(2),
                loaded: false
            })
        );
        assert_eq!(
            parse_lemonade("card card0\nmodels \nhealth \n").unwrap_err(),
            "Lemonade's API didn't answer in its pod"
        );
    }

    #[test]
    fn node_exporter_gives_an_r9700s_vram_and_gtt() {
        let cards = parse_node_exporter(include_str!("../../tests/fixtures/node-exporter-r9700.txt"));
        assert_eq!(Memory(&cards).to_string(), "VRAM 0.8/31.9 GiB, GTT 0.0/62.8 GiB");
        let two = [
            Card {
                name: "card0".to_owned(),
                vram: Some(Pool {
                    used: 1 << 30,
                    total: 8 << 30,
                }),
                gtt: None,
            },
            Card {
                name: "card1".to_owned(),
                vram: None,
                gtt: None,
            },
        ];
        assert_eq!(
            Memory(&two).to_string(),
            "card0 VRAM 1.0/8.0 GiB; card1 no memory counters"
        );
    }

    #[test]
    fn the_gateway_s_metrics_give_each_engine_s_slots_requests_and_longest_wait() {
        let queues = parse_queues(concat!(
            "# TYPE l8s_gateway_engine_requests gauge\n",
            "l8s_gateway_engine_requests{engine=\"lemonade-finance-1\",state=\"running\"} 4\n",
            "l8s_gateway_engine_requests{engine=\"lemonade-finance-1\",state=\"waiting\"} 3\n",
            "l8s_gateway_engine_slots{engine=\"lemonade-finance-1\"} 4\n",
            "l8s_gateway_engine_longest_wait_seconds{engine=\"lemonade-finance-1\"} 292.25\n",
            "l8s_gateway_engine_wait_seconds_count{engine=\"lemonade-finance-1\"} 9\n",
        ));
        assert_eq!(
            queues.get("lemonade-finance-1"),
            Some(&Queue {
                slots: Some(4),
                running: 4,
                waiting: 3,
                longest_wait: Some(Duration::from_millis(292_250))
            })
        );
        assert_eq!(queues.len(), 1);
    }

    #[test]
    fn lemonade_s_relayed_metrics_give_each_engine_s_speed_and_each_lemonade_s_gpu_use() {
        let (speeds, busy) = parse_lemonade_metrics(include_str!("../../tests/fixtures/gateway-lemonade-metrics.txt"));
        assert_eq!(
            speeds,
            BTreeMap::from([(
                "lemonade-finance-5304c89c".to_owned(),
                Speed {
                    tokens_per_second: Some(15.563_827_229_441_472),
                    first_token: Some(0.262_412),
                }
            )])
        );
        assert_eq!(busy, BTreeMap::from([("lemonade-lemonade".to_owned(), 0.0)]));
    }

    #[test]
    fn gpu_memory_is_what_kfd_reports_for_the_smallest_gpu() {
        let sysfs =
            |host: &str| gpu_memory_mib(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(host));
        // sysfs-strix-halo is a Strix Halo's own KFD files, on Linux 7.0; sysfs-r9700 has the VRAM of the
        // node-exporter-r9700.txt capture. The others are synthetic, by amdgpu_amdkfd.c's rule.
        assert_eq!(sysfs("sysfs-strix-halo"), Some(64_042));
        assert_eq!(sysfs("sysfs-r9700"), Some(32_624));
        assert_eq!(sysfs("sysfs-strix-halo-carve-out"), Some(98_304));
        assert_eq!(sysfs("sysfs-w7900-and-780m"), Some(32_000));
        assert_eq!(sysfs("sysfs-cpu"), None);
    }

    #[test]
    fn waits_read_as_seconds_minutes_or_hours() {
        assert_eq!(wait(Duration::from_millis(4)), "0s");
        assert_eq!(wait(Duration::from_millis(240)), "0.2s");
        assert_eq!(wait(Duration::from_millis(41_400)), "41s");
        assert_eq!(wait(Duration::from_millis(291_600)), "4m52s");
        assert_eq!(wait(Duration::from_secs(7300)), "2h01m");
    }

    #[test]
    fn a_request_s_time_reads_in_milliseconds_then_hundredths_of_a_second() {
        assert_eq!(timing(Duration::from_micros(400)), "<1ms");
        assert_eq!(timing(Duration::from_millis(1)), "1ms");
        assert_eq!(timing(Duration::from_micros(612_900)), "612ms");
        assert_eq!(timing(Duration::from_millis(999)), "999ms");
        assert_eq!(timing(Duration::from_millis(1_000)), "1.00s");
        assert_eq!(timing(Duration::from_millis(2_344)), "2.34s");
        assert_eq!(timing(Duration::from_millis(9_994)), "9.99s");
        assert_eq!(timing(Duration::from_millis(9_996)), "10s");
        assert_eq!(timing(Duration::from_millis(41_400)), "41s");
    }
}
