//! `l8s status`, `l8s env`, `l8s logs`, and `l8s forward`: what runs, how apps reach it, and why
//! it isn't ready.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use control::crd::{ENGINE_LABEL, EngineKind, Model, ModelDeployment, ResourceStatus};
use control::policy::Label;
use futures::{AsyncBufReadExt, StreamExt, TryStreamExt};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{ConfigMap, Node, Pod, Secret, Service};
use k8s_openapi::jiff::Timestamp;
use kube::api::{ListParams, LogParams};
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Api, Client, ResourceExt};
use tokio::net::TcpListener;
use x509_cert::der::Decode;

use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, ServerName};
use webpki::EndEntityCert;

use crate::cluster::checks::{self, Problem, Problems};
use crate::cluster::live::{self, Card, Lemonade, Memory, Queue};
use crate::cmd::install::Os;
use crate::cmd::people::table;
use crate::config::Settings;
use crate::host::rancher_desktop::RANCHER_DESKTOP_CONTEXT;
use crate::plan::{is_ready, is_rolled_out, write_private};
use crate::progress;

/// The `Ready` condition's message when it isn't `True`.
pub fn condition(status: Option<&ResourceStatus>, kind: &str) -> Result<(), String> {
    let found = status.into_iter().flat_map(|s| &s.conditions).find(|c| c.type_ == kind);
    match found {
        Some(c) if c.status == "True" => Ok(()),
        Some(c) => Err(c.message.clone()),
        None => Err("not yet seen by the gateway".to_owned()),
    }
}

/// Why `pod` isn't ready: its scheduling, or a container's waiting or last ending.
pub fn why_not_ready(pod: &Pod) -> Option<String> {
    let status = pod.status.as_ref()?;
    let unscheduled = status
        .conditions
        .iter()
        .flatten()
        .find(|c| c.type_ == "PodScheduled" && c.status == "False");
    if let Some(c) = unscheduled {
        return Some(format!(
            "not scheduled: {}",
            c.message.as_deref().unwrap_or("no reason given")
        ));
    }
    let containers = status
        .init_container_statuses
        .iter()
        .flatten()
        .chain(status.container_statuses.iter().flatten());
    for container in containers.filter(|c| !c.ready) {
        let state = container.state.as_ref();
        if let Some(waiting) = state.and_then(|s| s.waiting.as_ref()) {
            let reason = waiting.reason.as_deref().unwrap_or("waiting");
            let last = container
                .last_state
                .as_ref()
                .and_then(|s| s.terminated.as_ref())
                .and_then(|t| t.reason.as_deref())
                .map_or(String::new(), |r| format!(", last ended {r}"));
            let message = waiting.message.as_deref().map_or(String::new(), |m| format!(": {m}"));
            return Some(format!("{} {reason}{last}{message}", container.name));
        }
        if state.and_then(|s| s.running.as_ref()).is_some() {
            return Some(format!("{} is starting", container.name));
        }
    }
    None
}

/// Whether `deployment` asks for a replica and has rolled out to all it asks for.
pub fn is_serving(deployment: &Deployment) -> bool {
    deployment.spec.replicas.unwrap_or(1) > 0 && is_rolled_out(deployment)
}

/// Prints each part's table; exits 1 when one isn't ready, and 2 when it can't read the cluster.
pub async fn status(settings: &Settings) -> Result<ExitCode, String> {
    let read = async { tables(settings.client(false).await?, settings).await };
    match read.await {
        Ok((text, ready)) => {
            out!("{text}");
            Ok(ExitCode::from(u8::from(!ready)))
        }
        Err(e) => {
            eprintln!("l8s: {e}");
            Ok(ExitCode::from(2))
        }
    }
}

/// Each part's table, and whether every part is ready.
async fn tables(client: Client, settings: &Settings) -> Result<(String, bool), String> {
    let nodes = Api::<Node>::all(client.clone())
        .list(&ListParams::default())
        .await
        .map_err(|e| format!("listing Nodes: {e}"))?
        .items;
    let (lemonades, queues) = tokio::join!(
        live::lemonades(client.clone(), settings),
        live::queues(client.clone(), settings)
    );
    let lemonades = lemonades?;
    let (mut hosts, hosts_ready) = hosts(client.clone(), &nodes, &lemonades).await;
    hosts.push_str(&admission(&nodes, crate::cmd::node::admitted(client.clone()).await));
    let (parts, parts_ready) = parts(client.clone(), settings).await?;
    let (engines, engines_ready) = engines(client.clone(), settings, &lemonades, &queues).await?;
    let mut problems = checks::problems(client.clone(), settings, &nodes).await;
    let certificate = match gateway_secret(client, settings).await {
        Ok(None) => String::new(),
        Ok(Some((name, secret))) => secret
            .data
            .as_ref()
            .and_then(|data| data.get("tls.crt"))
            .ok_or_else(|| format!("Secret {name} has no tls.crt"))
            .and_then(|tls| certificate_line(&tls.0, secret.annotations(), &name, Timestamp::now()))
            .map_or_else(
                |e| format!("Gateway certificate: unknown, {e}\n"),
                |(line, problem)| {
                    problems.extend(problem);
                    line
                },
            ),
        Err(e) => format!("Gateway certificate: unknown, {e}\n"),
    };
    let failing = problems.iter().any(|p| p.failing);
    Ok((
        [hosts, parts, engines, certificate, Problems(&problems).to_string()]
            .into_iter()
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        hosts_ready && parts_ready && engines_ready && !failing,
    ))
}

/// What to say of the hosts that joined but no cluster admin admitted, of `nodes` and `admitted`,
/// the admitted hosts' admissions, or why they're unknown, such as to someone who can't read them.
fn admission(nodes: &[Node], admitted: Result<BTreeMap<String, crate::cmd::node::Admission>, String>) -> String {
    match admitted {
        Ok(admitted) => crate::cmd::node::unadmitted_note(&crate::cluster::kinds::unadmitted(nodes, &admitted))
            .map_or_else(String::new, |note| format!("{note}.\n")),
        Err(e) => format!("Admitted hosts: unknown, {e}\n"),
    }
}

/// Each host's table row, with its GPU memory from its Lemonade's pod, or else from node-exporter
/// there; then why any host's is unknown.
async fn hosts(
    client: Client,
    nodes: &[Node],
    lemonades: &BTreeMap<String, Result<Lemonade, String>>,
) -> (String, bool) {
    let mut ready = true;
    let memory = futures::future::join_all(nodes.iter().map(|node| {
        let name = node.metadata.name.clone().unwrap_or_default();
        let client = client.clone();
        async move {
            gpu_cards(client, &name, lemonades).await.map(|(cards, seen)| {
                if cards.is_empty() {
                    format!("none {seen}")
                } else {
                    Memory(&cards).to_string()
                }
            })
        }
    }))
    .await;
    let mut rows = vec![["HOST", "READY", "DEVICES", "GPU MEMORY USED"].map(str::to_owned)];
    let mut unknown = Vec::new();
    for (node, memory) in nodes.iter().zip(memory) {
        let devices = node
            .status
            .as_ref()
            .and_then(|s| s.allocatable.as_ref())
            .into_iter()
            .flatten()
            .filter(|(name, _)| name.contains('/') && !name.starts_with("hugepages"))
            .map(|(name, count)| format!("{name}: {}", count.0))
            .collect::<Vec<_>>()
            .join(", ");
        ready &= is_ready(node);
        let name = node.metadata.name.clone().unwrap_or_default();
        if let Some(Err(e)) = lemonades.get(&name) {
            unknown.push(format!("Lemonade on {name}: unknown, {e}\n"));
        }
        let memory = memory.unwrap_or_else(|e| {
            if let Some(e) = e {
                unknown.push(format!("GPU memory on {name}: unknown, {e}\n"));
            }
            "unknown".to_owned()
        });
        rows.push([
            name,
            if is_ready(node) { "yes" } else { "no" }.to_owned(),
            devices,
            memory,
        ]);
    }
    (table(&rows) + &unknown.concat(), ready)
}

/// The GPUs on the Node `node`, as its Lemonade's pod reads them, or else node-exporter there, with
/// where they were seen; or why neither read them, `None` when its Lemonade didn't answer, which
/// has a line of its own.
pub async fn gpu_cards(
    client: Client,
    node: &str,
    lemonades: &BTreeMap<String, Result<Lemonade, String>>,
) -> Result<(Vec<Card>, &'static str), Option<String>> {
    match lemonades.get(node) {
        Some(Ok(lemonade)) => Ok((lemonade.cards.clone(), "in Lemonade's pod")),
        found => match live::node_exporter(client, node).await {
            Ok(cards) => Ok((cards, "node-exporter sees")),
            Err(e) => Err(match found {
                Some(Err(_)) => None,
                _ => Some(format!("no Lemonade there; {e}")),
            }),
        },
    }
}

async fn parts(client: Client, settings: &Settings) -> Result<(String, bool), String> {
    let mut ready = true;
    let namespace = &settings.namespace;
    let deployments: Api<Deployment> = Api::namespaced(client.clone(), namespace);
    let pods: Api<Pod> = Api::namespaced(client.clone(), namespace);
    let mut rows = vec![["PART", "READY", "WHY NOT"].map(str::to_owned)];
    // One Lemonade, or with several hosts, one per host, each selecting its pods by its host.
    let lemonade = settings.selector("lemonade");
    let mut parts: Vec<(String, Deployment, String)> = deployments
        .list(&ListParams::default().labels(&lemonade))
        .await
        .map_err(|e| format!("listing Deployments: {e}"))?
        .items
        .into_iter()
        .map(
            |deployment| match deployment.labels().get("l8s.lemonade-server.ai/host").cloned() {
                Some(host) => (
                    format!("Lemonade on {host}"),
                    deployment,
                    format!("{lemonade},l8s.lemonade-server.ai/host={host}"),
                ),
                None => ("Lemonade".to_owned(), deployment, lemonade.clone()),
            },
        )
        .collect();
    parts.extend(replicas(&deployments, settings).await?);
    parts.sort_by(|a, b| a.0.cmp(&b.0));
    if parts.is_empty() {
        ready = false;
        rows.push([
            "Lemonade".to_owned(),
            "no".to_owned(),
            format!("not installed in {namespace}; l8s install installs it"),
        ]);
    }
    let gateway = format!("{}-gateway", settings.release);
    if let Some(deployment) = deployments
        .get_opt(&gateway)
        .await
        .map_err(|e| format!("reading Deployment {gateway}: {e}"))?
    {
        parts.push(("Gateway".to_owned(), deployment, settings.selector("gateway")));
    }
    for (part, deployment, pods_selector) in parts {
        let want = deployment.spec.replicas.unwrap_or(1);
        let have = deployment.status.as_ref().and_then(|s| s.ready_replicas).unwrap_or(0);
        let mut why = String::new();
        if !is_serving(&deployment) {
            ready = false;
            let listed = pods
                .list(&ListParams::default().labels(&pods_selector))
                .await
                .map_err(|e| format!("listing pods: {e}"))?;
            why = listed.iter().find_map(why_not_ready).unwrap_or_else(|| {
                if want == 0 {
                    "scaled to 0, as while models download".to_owned()
                } else {
                    "rolling out".to_owned()
                }
            });
        }
        rows.push([part, format!("{have}/{want}"), why]);
    }
    let download = format!("{}-download", settings.release);
    if let Some(job) = Api::<Job>::namespaced(client, namespace)
        .get_opt(&download)
        .await
        .map_err(|e| format!("reading Job {download}: {e}"))?
    {
        let status = job.status.unwrap_or_default();
        let (state, why) = if status.succeeded.unwrap_or(0) > 0 {
            ("done".to_owned(), String::new())
        } else if status.failed.unwrap_or(0) > 0 && status.active.unwrap_or(0) == 0 {
            ready = false;
            ("failed".to_owned(), "l8s logs download says why".to_owned())
        } else {
            ready = false;
            (
                "running".to_owned(),
                "l8s logs download -f shows its progress".to_owned(),
            )
        };
        rows.push(["Download".to_owned(), state, why]);
    }
    Ok((table(&rows), ready))
}

/// A release of replicas' parts: each engine's server, its Deployment, and its pods' labels.
async fn replicas(
    deployments: &Api<Deployment>,
    settings: &Settings,
) -> Result<Vec<(String, Deployment, String)>, String> {
    let replica = settings.selector("replica");
    Ok(deployments
        .list(&ListParams::default().labels(&replica))
        .await
        .map_err(|e| format!("listing Deployments: {e}"))?
        .items
        .into_iter()
        .map(|deployment| {
            let engine = deployment.labels().get(ENGINE_LABEL).cloned().unwrap_or_default();
            (
                format!("Replica {engine}"),
                deployment,
                format!("{replica},{ENGINE_LABEL}={engine}"),
            )
        })
        .collect())
}

/// The objects `api` lists, none when the cluster has no such kind, as without Lemonnetes's
/// custom resource definitions; any other failure, such as a refusal, is an error.
pub async fn list_kind<K>(api: &Api<K>, kinds: &str) -> Result<Vec<K>, String>
where
    K: Clone + serde::de::DeserializeOwned + std::fmt::Debug,
{
    match api.list(&ListParams::default()).await {
        Ok(listed) => Ok(listed.items),
        Err(kube::Error::Api(status)) if status.is_not_found() => Ok(Vec::new()),
        Err(e) => Err(format!("listing {kinds}: {e}")),
    }
}

async fn engines(
    client: Client,
    settings: &Settings,
    lemonades: &BTreeMap<String, Result<Lemonade, String>>,
    queues: &Result<BTreeMap<String, Queue>, String>,
) -> Result<(String, bool), String> {
    let (engines, models) = declared_engines(client.clone(), settings).await?;
    if engines.is_empty() {
        return Ok((String::new(), true));
    }
    let mut short = BTreeMap::new();
    let pods: Api<Pod> = Api::namespaced(client.clone(), &settings.namespace);
    let config_maps: Api<ConfigMap> = Api::namespaced(client, &settings.namespace);
    if let Ok(listed) = pods
        .list(&ListParams::default().labels(&settings.selector("lemonade")))
        .await
    {
        for pod in listed.items {
            let wanted = match control::defaults_of(&pod) {
                Some(name) => config_maps
                    .get_opt(name)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|m| m.annotations().get("l8s.lemonade-server.ai/memory-mib")?.parse().ok()),
                None => None,
            };
            if let (Some(node), Some(why)) = (
                pod.spec.as_ref().and_then(|s| s.node_name.clone()),
                short_of_memory_to_register(&pod, wanted),
            ) {
                short.insert(node, why);
            }
        }
    }
    Ok(engine_table(&engines, &models, lemonades, queues, &short))
}

/// The engines the install declares, and its Models, by their objects' names.
pub async fn declared_engines(
    client: Client,
    settings: &Settings,
) -> Result<(Vec<ModelDeployment>, BTreeMap<String, Model>), String> {
    let models = list_kind(&Api::<Model>::namespaced(client.clone(), &settings.namespace), "Models")
        .await?
        .into_iter()
        .filter_map(|m| Some((m.metadata.name.clone()?, m)))
        .collect();
    let engines = list_kind(
        &Api::<ModelDeployment>::namespaced(client, &settings.namespace),
        "ModelDeployments",
    )
    .await?;
    Ok((engines, models))
}

/// Why `pod`'s registrar holds back a new engine, if it does: the memory its engines need,
/// `wanted`, past what the kubelet has given it, as control annotates the pod.
pub fn short_of_memory_to_register(pod: &Pod, wanted: Option<u64>) -> Option<String> {
    let wanted = wanted?;
    let allocated: u64 = pod
        .annotations()
        .get("l8s.lemonade-server.ai/memory-allocated")
        .and_then(|a| a.parse().ok())
        .unwrap_or(0);
    if allocated >= wanted {
        return None;
    }
    let pending = pod
        .status
        .as_ref()
        .and_then(|s| s.conditions.as_ref())
        .and_then(|c| c.iter().find(|c| c.type_ == "PodResizePending"))
        .map_or_else(String::new, |c| {
            format!(
                "; the resize is {}{}",
                c.reason.as_deref().unwrap_or("pending").to_lowercase(),
                c.message.as_deref().map_or_else(String::new, |m| format!(": {m}"))
            )
        });
    Some(format!(
        "registering once Lemonade's pod has the {wanted} MiB its engines need; it has {allocated} MiB{pending}"
    ))
}

/// The tags of the keys `engine` serves, as control labels them: its trustedFor met with its
/// `model`'s approvedFor, in ascending order, or public for none.
pub fn engine_tags(engine: &ModelDeployment, model: Option<&Model>) -> String {
    let trusted = Label::new(&engine.spec.trusted_for);
    let label = match model {
        Some(model) => trusted.meet(&Label::new(&model.spec.approved_for)),
        None => trusted,
    }
    .to_string();
    if label.is_empty() { "public".to_owned() } else { label }
}

/// The engines' table, each on its host, from their `ModelDeployments` and their Models, with each
/// one's context, slots, and load from its host's Lemonade, or for a replica's engine, a server of
/// its own, its slots and readiness; and its requests from the gateway; then why any of those is
/// unknown; and whether every engine is ready.
fn engine_table(
    engines: &[ModelDeployment],
    models: &BTreeMap<String, Model>,
    lemonades: &BTreeMap<String, Result<Lemonade, String>>,
    queues: &Result<BTreeMap<String, Queue>, String>,
    short: &BTreeMap<String, String>,
) -> (String, bool) {
    let mut ready = true;
    let mut rows = vec![
        [
            "ENGINE",
            "HOST",
            "MODEL",
            "TAGS",
            "CONTEXT",
            "LOADED",
            "RUNNING",
            "WAITING",
            "LONGEST WAIT",
            "READY",
            "WHY NOT",
        ]
        .map(str::to_owned),
    ];
    let mut unknown = BTreeSet::new();
    for engine in engines {
        let name = engine.metadata.name.clone().unwrap_or_default();
        let mut why = condition(engine.status.as_ref(), "Ready");
        let unregistered = engine
            .status
            .iter()
            .flat_map(|s| &s.conditions)
            .any(|c| c.type_ == "Ready" && c.reason == "NotRegistered");
        if unregistered && let Some(short) = short.get(&engine.spec.node_name) {
            why = Err(short.clone());
        }
        ready &= why.is_ok();
        // A Lemonade that didn't answer is named under the hosts. A replica sets its own context,
        // and has loaded its model once it's ready.
        let replica = models
            .get(&engine.spec.model_name)
            .is_some_and(|m| m.spec.engine == EngineKind::Replica);
        let registered = if replica {
            Some(live::Registered {
                context: None,
                slots: engine.spec.slots.and_then(|s| u64::try_from(s).ok()),
                loaded: why.is_ok(),
            })
        } else {
            match lemonades.get(&engine.spec.node_name) {
                Some(Ok(lemonade)) => lemonade.engines.get(&name).copied(),
                _ => None,
            }
        };
        let known = |n: Option<u64>| n.map_or("?".to_owned(), |n| n.to_string());
        let queue = match queues {
            Ok(queues) => queues.get(&name).copied(),
            Err(e) => {
                unknown.insert(format!("Requests: unknown, {e}"));
                None
            }
        };
        rows.push([
            name,
            engine.spec.node_name.clone(),
            models
                .get(&engine.spec.model_name)
                .map_or_else(|| engine.spec.model_name.clone(), |m| m.spec.name.clone()),
            engine_tags(engine, models.get(&engine.spec.model_name)),
            if replica {
                "-".to_owned()
            } else {
                known(registered.and_then(|r| r.context))
            },
            registered
                .map_or("?", |r| if r.loaded { "yes" } else { "no" })
                .to_owned(),
            format!(
                "{}/{}",
                known(queue.map(|q| q.running)),
                known(registered.and_then(|r| r.slots))
            ),
            known(queue.map(|q| q.waiting)),
            queue.and_then(|q| q.longest_wait).map_or("?".to_owned(), live::wait),
            if why.is_ok() { "yes" } else { "no" }.to_owned(),
            why.err().unwrap_or_default(),
        ]);
    }
    let unknown: String = unknown.into_iter().map(|line| line + "\n").collect();
    (table(&rows) + &unknown, ready)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Shell {
    Sh,
    Powershell,
}

impl Shell {
    pub const fn default_for(os: Os) -> Self {
        match os {
            Os::Windows => Shell::Powershell,
            Os::Linux | Os::Other => Shell::Sh,
        }
    }

    /// A line that sets `name` to `value`.
    pub fn set(self, name: &str, value: &str) -> String {
        match self {
            Shell::Sh => format!("export {name}='{}'\n", value.replace('\'', r"'\''")),
            Shell::Powershell => {
                // PowerShell decodes a native command's output in the console's code page, and
                // Invoke-Expression runs each line alone, so all but printable ASCII goes as
                // [char] codes, which also leaves no quote but ' to double.
                let mut pieces: Vec<String> = Vec::new();
                for unit in value.encode_utf16() {
                    let Some(byte) = u8::try_from(unit).ok().filter(|b| (b' '..=b'~').contains(b)) else {
                        pieces.push(format!("[char]0x{unit:04X}"));
                        continue;
                    };
                    let text = if byte == b'\'' {
                        "''".to_owned()
                    } else {
                        char::from(byte).to_string()
                    };
                    match pieces.last_mut().filter(|last| last.ends_with('\'')) {
                        Some(quoted) => quoted.insert_str(quoted.len() - 1, &text),
                        None => pieces.push(format!("'{text}'")),
                    }
                }
                if pieces.first().is_none_or(|first| !first.starts_with('\'')) {
                    pieces.insert(0, "''".to_owned());
                }
                format!("$env:{name} = {}\n", pieces.join(" + "))
            }
        }
    }
}

/// The port the gateway's Service serves on, where `l8s forward` listens too.
pub fn service_port(service: &Service) -> u16 {
    service
        .spec
        .as_ref()
        .and_then(|s| s.ports.as_ref())
        .and_then(|p| p.first())
        .and_then(|p| u16::try_from(p.port).ok())
        .unwrap_or(13308)
}

/// The addresses the gateway's load balancer gives, as the Service's status lists them.
pub fn ingress_addresses(service: &Service) -> Vec<String> {
    service
        .status
        .as_ref()
        .and_then(|s| s.load_balancer.as_ref())
        .and_then(|lb| lb.ingress.as_ref())
        .into_iter()
        .flatten()
        .filter_map(|i| i.ip.clone().or_else(|| i.hostname.clone()))
        .collect()
}

/// The first of `addresses` that the certificate `leaf`, in PEM, names.
pub fn certified_address(leaf: &[u8], addresses: &[String]) -> Result<String, String> {
    let der = CertificateDer::pem_slice_iter(leaf)
        .next()
        .ok_or("the gateway's Secret holds no certificate")?
        .map_err(|e| format!("the gateway's certificate: {e:?}"))?;
    let certificate = EndEntityCert::try_from(&der).map_err(|e| format!("the gateway's certificate: {e}"))?;
    let mut named = Vec::new();
    for address in addresses {
        let Ok(name) = ServerName::try_from(address.as_str()) else {
            continue;
        };
        match certificate.verify_is_valid_for_subject_name(&name) {
            Ok(()) => return Ok(address.clone()),
            Err(webpki::Error::CertNotValidForName(context)) => {
                // webpki presents each name as its Debug form, such as DnsName("localhost").
                named = context
                    .presented
                    .iter()
                    .map(|n| {
                        n.strip_prefix("DnsName(\"")
                            .and_then(|n| n.strip_suffix("\")"))
                            .or_else(|| n.strip_prefix("IpAddress(")?.strip_suffix(')'))
                            .unwrap_or(n)
                            .to_owned()
                    })
                    .collect();
            }
            Err(e) => return Err(format!("the gateway's certificate: {e}")),
        }
    }
    Err(format!(
        "the gateway's certificate names {}, but none of its load balancer's addresses, {}; pass --gateway-url with an address it names",
        named.join(", "),
        addresses.join(", ")
    ))
}

/// The gateway's URL at `address`, an IP address or host name, and `port`.
pub fn gateway_url(address: &str, port: u16) -> String {
    match address.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => format!("https://[{v6}]:{port}/v1"),
        _ => format!("https://{address}:{port}/v1"),
    }
}

/// The Secret the gateway mounts its certificate from, with its name; none without a gateway.
async fn gateway_secret(client: Client, settings: &Settings) -> Result<Option<(String, Secret)>, String> {
    let namespace = &settings.namespace;
    let gateway = format!("{}-gateway", settings.release);
    let Some(deployment) = Api::<Deployment>::namespaced(client.clone(), namespace)
        .get_opt(&gateway)
        .await
        .map_err(|e| format!("reading Deployment {gateway}: {e}"))?
    else {
        return Ok(None);
    };
    let secret_name = deployment
        .spec
        .template
        .spec
        .iter()
        .flat_map(|p| p.volumes.iter().flatten())
        .find(|v| v.name == "tls")
        .and_then(|v| v.secret.as_ref()?.secret_name.clone())
        .ok_or_else(|| format!("{gateway} mounts no tls Secret"))?;
    let secret = Api::<Secret>::namespaced(client, namespace)
        .get(&secret_name)
        .await
        .map_err(|e| format!("reading the gateway's certificate from Secret {secret_name}: {e}"))?;
    Ok(Some((secret_name, secret)))
}

/// The gateway's Secret's `ca.crt`, the certificate apps trust, and `tls.crt`, the gateway's own.
pub async fn gateway_certificates(client: Client, settings: &Settings) -> Result<(Vec<u8>, Vec<u8>), String> {
    let (secret_name, secret) = gateway_secret(client, settings).await?.ok_or_else(|| {
        format!(
            "reading Deployment {}-gateway: it doesn't exist in {}",
            settings.release, settings.namespace
        )
    })?;
    let data = secret.data.unwrap_or_default();
    let field = |name: &str| {
        data.get(name)
            .map(|b| b.0.clone())
            .ok_or_else(|| format!("Secret {secret_name} has no {name}"))
    };
    Ok((field("ca.crt")?, field("tls.crt")?))
}

/// When the gateway's certificate, `tls` in PEM, expires, and when to renew it: from the chart's
/// annotation for its own certificate, or by cert-manager for one it issued; and its problem at
/// `now`, if it has one.
fn certificate_line(
    tls: &[u8],
    annotations: &BTreeMap<String, String>,
    secret: &str,
    now: Timestamp,
) -> Result<(String, Option<Problem>), String> {
    let der = CertificateDer::pem_slice_iter(tls)
        .next()
        .ok_or("tls.crt holds no certificate")?
        .map_err(|e| format!("tls.crt: {e:?}"))?;
    let certificate = x509_cert::Certificate::from_der(&der).map_err(|e| format!("tls.crt: {e}"))?;
    let date = |seconds: i64| {
        Timestamp::from_second(seconds)
            .map(|t| t.strftime("%Y-%m-%d").to_string())
            .map_err(|e| format!("tls.crt: {e}"))
    };
    let expires = certificate
        .tbs_certificate()
        .validity()
        .not_after
        .to_unix_duration()
        .as_secs();
    let expires = i64::try_from(expires).map_err(|e| e.to_string())?;
    let renew_after: Option<i64> = annotations
        .get("l8s.lemonade-server.ai/renew-after")
        .and_then(|a| a.parse().ok());
    let cert_manager = annotations.contains_key("cert-manager.io/certificate-name");
    let renew = if let Some(after) = renew_after {
        format!("; renew from {}", date(after)?)
    } else if cert_manager {
        "; cert-manager renews it".to_owned()
    } else {
        String::new()
    };
    Ok((
        format!("Gateway certificate: expires {}{renew}\n", date(expires)?),
        checks::certificate_problem(expires, renew_after, cert_manager, secret, now),
    ))
}

/// The certificate apps trust, the gateway's `ca.crt`, saved in l8s's directory unless
/// `dry_run`.
async fn save_ca(client: Client, settings: &Settings, dry_run: bool) -> Result<PathBuf, String> {
    let (ca, _) = gateway_certificates(client, settings)
        .await
        .map_err(|e| format!("{e}; ask your admin for it, and pass it with --ca"))?;
    let path = settings
        .cluster_dir()
        .join(format!("ca-{}-{}.pem", settings.namespace, settings.release));
    if dry_run {
        eprintln!("l8s: would save the certificate in {}", path.display());
        return Ok(path);
    }
    write_private(&path, &ca)?;
    Ok(path)
}

/// The key apps send: `user`'s saved one, else `L8S_KEY`'s, else the one saved, if one is.
pub fn saved_key(settings: &Settings, user: Option<&str>) -> Result<Option<String>, String> {
    let saved = settings.keys();
    let namespace = &settings.namespace;
    let read = |user: &str| match fs::read_to_string(saved.join(user)) {
        Ok(key) => Ok(Some(key.trim().to_owned())),
        Err(e) if e.kind() == ErrorKind::NotFound => Err(format!(
            "no key saved for {user} in {namespace}: l8s key create --user {user} saves one"
        )),
        Err(e) => Err(format!("{}: {e}", saved.join(user).display())),
    };
    if let Some(user) = user {
        return read(user);
    }
    if let Some(key) = std::env::var("L8S_KEY").ok().filter(|k| !k.is_empty()) {
        return Ok(Some(key));
    }
    let mut users: Vec<String> = fs::read_dir(&saved)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .collect();
    users.sort();
    match users.as_slice() {
        [] => Ok(None),
        [user] => read(user),
        _ => Err(format!(
            "keys are saved for several people, so pick one with --user: {}",
            users.join(", ")
        )),
    }
}

/// How long apps wait for K3s's load balancer to publish the gateway's address.
const LOAD_BALANCER_WAIT: std::time::Duration = std::time::Duration::from_mins(2);

/// Whether `service` is a load balancer whose address isn't published yet; a `NodePort` or
/// `ClusterIP` Service never gets one.
fn awaits_ingress(service: &Service) -> bool {
    service.spec.as_ref().and_then(|s| s.type_.as_deref()) == Some("LoadBalancer")
        && ingress_addresses(service).is_empty()
}

/// The gateway's URL as apps reach it, and whether that's at localhost only through `l8s forward`.
pub async fn app_url(settings: &Settings) -> Result<(String, bool), String> {
    if let Some(url) = &settings.gateway_url {
        return Ok((url.clone(), url.contains("://localhost:")));
    }
    let client = settings.client(false).await?;
    let services = Api::<Service>::namespaced(client.clone(), &settings.namespace);
    let read = || async {
        services
            .get(&settings.release)
            .await
            .map_err(|e| format!("reading Service {}: {e}", settings.release))
    };
    let mut service = read().await?;
    // K3s's ServiceLB, on the K3s l8s set up, publishes the address a little after the install.
    let deadline = std::time::Instant::now() + LOAD_BALANCER_WAIT;
    while settings.file.k3s.is_some() && awaits_ingress(&service) && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        service = read().await?;
    }
    let addresses = ingress_addresses(&service);
    let port = service_port(&service);
    if addresses.is_empty() {
        return Ok((gateway_url("localhost", port), true));
    }
    // Rancher Desktop serves its load balancers' ports at localhost itself.
    if settings.context_name().as_deref() == Some(RANCHER_DESKTOP_CONTEXT) {
        return Ok((gateway_url("localhost", port), false));
    }
    let (_, leaf) = gateway_certificates(client, settings).await?;
    Ok((gateway_url(&certified_address(&leaf, &addresses)?, port), false))
}

/// Lines that set what apps read: the gateway's URLs, for models and for tools, the key, and the
/// certificate to trust.
pub async fn env(settings: &Settings, shell: Shell, user: Option<String>, dry_run: bool) -> Result<String, String> {
    let key = saved_key(settings, user.as_deref())?;
    // PowerShell runs a person's next line after a failed one, so with no key, nothing is set.
    if key.is_none() && shell == Shell::Powershell {
        return Err(
            "no key for OPENAI_API_KEY: l8s key create --user <name> saves one, or set $env:L8S_KEY".to_owned(),
        );
    }
    let (url, forwarded) = app_url(settings).await?;
    let ca = match &settings.ca {
        Some(ca) => ca.clone(),
        None => save_ca(settings.client(false).await?, settings, dry_run).await?,
    };
    let ca = ca.display().to_string();
    let mut out = shell.set("OPENAI_BASE_URL", &url);
    let base = url.trim_end_matches('/');
    out.push_str(&shell.set(
        "L8S_MCP_URL",
        &format!("{}/mcp", base.strip_suffix("/v1").unwrap_or(base)),
    ));
    match key {
        Some(key) => out.push_str(&shell.set("OPENAI_API_KEY", &key)),
        None => eprintln!("l8s: no key for OPENAI_API_KEY: l8s key create --user <name> saves one, or set L8S_KEY"),
    }
    out.push_str(&shell.set("L8S_CA", &ca));
    out.push_str(&shell.set("NODE_EXTRA_CA_CERTS", &ca));
    if forwarded {
        eprintln!("l8s: apps reach the gateway at localhost while l8s forward runs");
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Part {
    Lemonade,
    Gateway,
    Download,
    /// A replica engine's server, in a release of replicas.
    Replica,
}

impl Part {
    /// The labels of this part's pods, and the container whose log is its own. Each GPU family's
    /// build Job shares the download Job's labels, so the download's pods are picked by their
    /// Job's name.
    pub fn pods(self, settings: &Settings) -> (String, &'static str) {
        match self {
            Part::Lemonade => (settings.selector("lemonade"), "lemonade"),
            Part::Gateway => (settings.selector("gateway"), "gateway"),
            Part::Download => (
                format!("batch.kubernetes.io/job-name={}-download", settings.release),
                "download",
            ),
            Part::Replica => (settings.selector("replica"), "server"),
        }
    }
}

/// The newest of `pods`, so a restart shows the new pod's log.
pub fn newest(pods: &[Pod]) -> Option<String> {
    pods.iter()
        .max_by(|a, b| a.metadata.creation_timestamp.cmp(&b.metadata.creation_timestamp))
        .and_then(|p| p.metadata.name.clone())
}

/// What `l8s logs` prints.
#[derive(Debug, clap::Args)]
pub struct Logs {
    #[arg(value_enum, default_value = "lemonade")]
    part: Part,
    /// Keep printing as the log grows.
    #[arg(long, short)]
    follow: bool,
    /// Only the last lines.
    #[arg(long)]
    tail: Option<i64>,
    /// The container's before its last restart, as after a crash or an out-of-memory kill.
    #[arg(long, short)]
    previous: bool,
    /// With several hosts, the Node whose pod's log to print.
    #[arg(long, value_name = "NODE")]
    host: Option<String>,
    /// With several replica engines, the one whose server's log to print.
    #[arg(long, value_name = "ENGINE")]
    engine: Option<String>,
}

pub async fn logs(client: Client, settings: &Settings, logs: &Logs) -> Result<(), String> {
    let Logs {
        part,
        follow,
        tail,
        previous,
        ref host,
        ref engine,
    } = *logs;
    let (mut selector, container) = part.pods(settings);
    if let Some(engine) = engine {
        selector = format!("{selector},{ENGINE_LABEL}={engine}");
    }
    let pods: Api<Pod> = Api::namespaced(client, &settings.namespace);
    let listed = pods
        .list(&ListParams::default().labels(&selector))
        .await
        .map_err(|e| format!("listing pods: {e}"))?
        .items;
    if part == Part::Lemonade && listed.is_empty() {
        let replicas = pods
            .list(&ListParams::default().labels(&settings.selector("replica")))
            .await
            .map_err(|e| format!("listing pods: {e}"))?;
        if !replicas.items.is_empty() {
            return Err(format!(
                "release {} runs no Lemonade, only replica engines: l8s logs replica prints a replica's",
                settings.release
            ));
        }
    }
    let pod = log_pod(&listed, host.as_deref(), container, &settings.namespace)?;
    let params = LogParams {
        container: Some(container.to_owned()),
        follow,
        tail_lines: tail,
        previous,
        ..LogParams::default()
    };
    let mut lines = pods
        .log_stream(&pod, &params)
        .await
        .map_err(|e| format!("reading {pod}'s log: {e}"))?
        .lines();
    while let Some(line) = lines.try_next().await.map_err(|e| e.to_string())? {
        outln!("{line}");
    }
    Ok(())
}

/// The newest of `pods` on `host`; with none given, Lemonade's on the one host it runs on, since each
/// host's says something else, and any other part's newest.
fn log_pod(pods: &[Pod], host: Option<&str>, container: &str, namespace: &str) -> Result<String, String> {
    let node = |pod: &Pod| pod.spec.as_ref().and_then(|s| s.node_name.clone());
    if container == "server" {
        let engines: BTreeSet<&str> = pods
            .iter()
            .filter_map(|p| p.labels().get(ENGINE_LABEL).map(String::as_str))
            .collect();
        if engines.len() > 1 {
            return Err(format!(
                "replicas run for engines {}; pass --engine",
                engines.into_iter().collect::<Vec<_>>().join(" and ")
            ));
        }
    }
    let hosts: BTreeSet<String> = pods.iter().filter_map(node).collect();
    if host.is_none() && container == "lemonade" && hosts.len() > 1 {
        let hosts: Vec<String> = hosts.into_iter().collect();
        return Err(format!(
            "{container} runs on {}: pick one with --host",
            hosts.join(" and ")
        ));
    }
    let on: Vec<Pod> = pods
        .iter()
        .filter(|pod| host.is_none_or(|host| node(pod).as_deref() == Some(host)))
        .cloned()
        .collect();
    newest(&on).ok_or_else(|| {
        format!(
            "no {container} pod{} in {namespace}: l8s status says why",
            host.map_or_else(String::new, |h| format!(" on {h}"))
        )
    })
}

/// Keeps in `failure` why the latest download pod not among `ended` failed: its files that differ
/// from their pins, and l8s's own lines, from its log. It watches rather than polls, since Helm's
/// rollback deletes a failed download Job's pods moments after they fail.
pub async fn download_failures(
    client: Client,
    settings: Settings,
    ended: BTreeSet<String>,
    failure: Arc<Mutex<Option<String>>>,
) {
    let (selector, container) = Part::Download.pods(&settings);
    let pods: Api<Pod> = Api::namespaced(client, &settings.namespace);
    let failed = watcher(pods.clone(), watcher::Config::default().labels(&selector))
        .default_backoff()
        .applied_objects()
        .filter_map(|pod| async move { pod.ok() })
        .filter(|pod| {
            let failed = pod.status.as_ref().and_then(|s| s.phase.as_deref()) == Some("Failed");
            let new = pod.metadata.name.as_ref().is_some_and(|n| !ended.contains(n));
            std::future::ready(failed && new)
        });
    let mut failed = std::pin::pin!(failed);
    while let Some(pod) = failed.next().await {
        let params = LogParams {
            container: Some(container.to_owned()),
            ..LogParams::default()
        };
        let Ok(log) = pods.logs(&pod.name_any(), &params).await else {
            continue;
        };
        // Lemonade's download progress rewrites its line with carriage returns.
        let lines: Vec<&str> = log
            .split(['\n', '\r'])
            .filter(|l| l.ends_with(": FAILED") || l.starts_with("l8s: "))
            .collect();
        if !lines.is_empty() {
            *progress::lock(&failure) = Some(format!("  {}\n", lines.join("\n  ")));
        }
    }
}

/// Serves the gateway on localhost's `port`, through the API server, until interrupted.
pub async fn forward(settings: &Settings, port: Option<u16>, dry_run: bool) -> Result<(), String> {
    if let (true, Some(port)) = (dry_run, port) {
        outln!(
            "would forward https://localhost:{port} to the gateway in {}",
            settings.namespace
        );
        return Ok(());
    }
    let client = settings.client(false).await?;
    let port = match port {
        Some(port) => port,
        None => service_port(
            &Api::<Service>::namespaced(client.clone(), &settings.namespace)
                .get(&settings.release)
                .await
                .map_err(|e| format!("reading Service {}: {e}", settings.release))?,
        ),
    };
    if dry_run {
        outln!(
            "would forward https://localhost:{port} to the gateway in {}",
            settings.namespace
        );
        return Ok(());
    }
    let pods: Api<Pod> = Api::namespaced(client, &settings.namespace);
    let mut serving = tokio::task::JoinSet::new();
    for listener in localhost(port).await? {
        serving.spawn(serve(listener, pods.clone(), settings.selector("gateway")));
    }
    eprintln!("l8s: forwarding https://localhost:{port} to the gateway; Ctrl-C stops");
    let Some(served) = serving.join_next().await else {
        return Ok(());
    };
    served.map_err(|e| e.to_string())?
}

/// Listeners on localhost's `port`: 127.0.0.1's, and `::1`'s where the host has IPv6.
async fn localhost(port: u16) -> Result<Vec<TcpListener>, String> {
    let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|e| format!("listening on 127.0.0.1:{port}: {e}"))?;
    // Windows tries ::1 first, and waits about 2 s on a refused connection before 127.0.0.1.
    match TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await {
        Ok(v6) => Ok(vec![v4, v6]),
        // Another program there would get the apps that try ::1 first.
        Err(e) if e.kind() == ErrorKind::AddrInUse => Err(format!("listening on [::1]:{port}: {e}")),
        Err(_) => Ok(vec![v4]),
    }
}

/// Sends each connection to `listener` to a running gateway pod, through the API server.
async fn serve(listener: TcpListener, pods: Api<Pod>, selector: String) -> Result<(), String> {
    loop {
        let (mut connection, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let pods = pods.clone();
        let selector = selector.clone();
        tokio::spawn(async move {
            let forwarded = async {
                let listed = pods
                    .list(&ListParams::default().labels(&selector).fields("status.phase=Running"))
                    .await
                    .map_err(|e| format!("forwarding a connection: listing the gateway's pods: {e}"))?;
                let pod = listed
                    .items
                    .first()
                    .and_then(|p| p.metadata.name.clone())
                    .ok_or("forwarding a connection: the gateway isn't running")?;
                let mut forwarder = pods
                    .portforward(&pod, &[13308])
                    .await
                    .map_err(|e| format!("forwarding a connection: opening a stream to {pod}: {e}"))?;
                let mut upstream = forwarder
                    .take_stream(13308)
                    .ok_or("forwarding a connection: no stream")?;
                relay(&mut connection, &mut upstream).await?;
                drop(upstream);
                forwarder
                    .join()
                    .await
                    .map_err(|e| format!("forwarding a connection: closing the stream to {pod}: {e}"))
            };
            if let Err(e) = forwarded.await {
                eprintln!("l8s: {e}");
            }
        });
    }
}

/// An I/O error of one end of a forwarded connection, named by `end`.
#[derive(Debug)]
struct Ended {
    end: &'static str,
    error: std::io::Error,
}

impl std::fmt::Display for Ended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.error)
    }
}

impl std::error::Error for Ended {}

/// One end of a forwarded connection, whose I/O errors are `Ended`, named `end`.
struct End<'a, S> {
    stream: &'a mut S,
    end: &'static str,
}

impl<S> End<'_, S> {
    fn named<T>(&self, poll: std::task::Poll<std::io::Result<T>>) -> std::task::Poll<std::io::Result<T>> {
        let end = self.end;
        poll.map(|done| done.map_err(|error| std::io::Error::new(error.kind(), Ended { end, error })))
    }
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for End<'_, S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let poll = std::pin::Pin::new(&mut *self.stream).poll_read(cx, buf);
        self.named(poll)
    }
}

impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for End<'_, S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let poll = std::pin::Pin::new(&mut *self.stream).poll_write(cx, buf);
        self.named(poll)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let poll = std::pin::Pin::new(&mut *self.stream).poll_flush(cx);
        self.named(poll)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let poll = std::pin::Pin::new(&mut *self.stream).poll_shutdown(cx);
        self.named(poll)
    }
}

/// Copies between `app`'s connection and `gateway`'s stream until both end, or says which of them
/// failed, and that the forwarder serves on.
async fn relay<A, G>(app: &mut A, gateway: &mut G) -> Result<(), String>
where
    A: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    G: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut app = End {
        stream: app,
        end: "the app's connection",
    };
    let mut gateway = End {
        stream: gateway,
        end: "the gateway's stream through the API server",
    };
    tokio::io::copy_bidirectional(&mut app, &mut gateway)
        .await
        .map(|_| ())
        .map_err(|e| {
            let how = if matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted) {
                "was reset"
            } else {
                "failed"
            };
            let end = e
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<Ended>())
                .map_or("the connection", |ended| ended.end);
            format!("{end} {how} ({e}): only that connection ended, and l8s keeps forwarding")
        })
}

/// A TLS client that trusts `ca`, in PEM, alone.
pub fn tls_config(ca: &[u8]) -> Result<rustls::ClientConfig, String> {
    let mut roots = rustls::RootCertStore::empty();
    for certificate in CertificateDer::pem_slice_iter(ca) {
        roots
            .add(certificate.map_err(|e| format!("the gateway's CA: {e:?}"))?)
            .map_err(|e| format!("the gateway's CA: {e}"))?;
    }
    Ok(
        rustls::ClientConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

#[cfg(test)]
mod tests {
    /// A connected pair of local TCP streams, the first as `relay` holds it, and its peer.
    async fn pair() -> (tokio::net::TcpStream, tokio::net::TcpStream) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let connecting = tokio::net::TcpStream::connect(listener.local_addr().unwrap());
        let (accepted, connected) = tokio::join!(listener.accept(), connecting);
        (accepted.unwrap().0, connected.unwrap())
    }

    #[tokio::test]
    async fn a_forwarded_connection_s_error_names_the_side_that_ended_it() {
        for (app_resets, said) in [
            (true, "the app's connection was reset ("),
            (false, "the gateway's stream through the API server was reset ("),
        ] {
            let ((mut app, app_peer), (mut gateway, gateway_peer)) = (pair().await, pair().await);
            let (reset, kept) = if app_resets {
                (app_peer, gateway_peer)
            } else {
                (gateway_peer, app_peer)
            };
            // A close with no linger sends a reset, as a peer that's killed or cut off does.
            reset.set_zero_linger().unwrap();
            drop(reset);
            let ended = relay(&mut app, &mut gateway).await.unwrap_err();
            drop(kept);
            assert!(ended.starts_with(said), "{ended}");
            assert!(
                ended.ends_with("): only that connection ended, and l8s keeps forwarding"),
                "{ended}"
            );
        }
    }

    use super::*;
    use crate::test_support::{engine, model};

    fn service(json: serde_json::Value) -> Service {
        serde_json::from_value(json).unwrap()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_forward_refuses_a_port_another_program_holds_on_ipv6_localhost() {
        let Ok(taken) = std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) else {
            return;
        };
        let port = taken.local_addr().unwrap().port();
        let refused = localhost(port).await.map(|listeners| listeners.len());
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.starts_with(&format!("listening on [::1]:{port}: "))),
            "{refused:?}"
        );
    }

    #[test]
    fn only_a_load_balancer_waits_for_its_address() {
        let service = |kind: &str, ingress: serde_json::Value| -> Service {
            serde_json::from_value(serde_json::json!({
                "spec": {"type": kind},
                "status": {"loadBalancer": {"ingress": ingress}}
            }))
            .unwrap()
        };
        assert!(awaits_ingress(&service("LoadBalancer", serde_json::json!([]))));
        assert!(!awaits_ingress(&service(
            "LoadBalancer",
            serde_json::json!([{"ip": "192.0.2.10"}])
        )));
        assert!(!awaits_ingress(&service("NodePort", serde_json::json!([]))));
        assert!(!awaits_ingress(&service("ClusterIP", serde_json::json!([]))));
    }

    #[test]
    fn a_replica_s_log_comes_from_its_engine_s_server_and_several_engines_need_one_named() {
        let replica = |name: &str, engine: &str| -> Pod {
            serde_json::from_value(serde_json::json!({
                "metadata": {"name": name, "creationTimestamp": "2026-12-18T00:00:00Z",
                             "labels": {"l8s.lemonade-server.ai/engine": engine}},
                "spec": {"nodeName": "host-1", "containers": []}
            }))
            .unwrap()
        };
        assert_eq!(
            log_pod(&[replica("chat-0", "chat")], None, "server", "l"),
            Ok("chat-0".to_owned())
        );
        assert_eq!(
            log_pod(
                &[replica("chat-0", "chat"), replica("code-0", "code")],
                None,
                "server",
                "l"
            ),
            Err("replicas run for engines chat and code; pass --engine".to_owned())
        );
    }

    #[test]
    fn logs_on_several_hosts_ask_which_one() {
        let several = [
            pod("lemonade-host-1", "host-1", "2026-12-07T00:00:00Z"),
            pod("lemonade-host-2", "host-2", "2026-12-07T00:01:00Z"),
        ];
        assert_eq!(
            log_pod(&several, None, "lemonade", "lemonade"),
            Err("lemonade runs on host-1 and host-2: pick one with --host".to_owned())
        );
        assert_eq!(
            log_pod(&several, Some("host-1"), "lemonade", "lemonade"),
            Ok("lemonade-host-1".to_owned())
        );
        assert_eq!(
            log_pod(&several[..1], None, "lemonade", "lemonade"),
            Ok("lemonade-host-1".to_owned())
        );
        // A gateway's replicas say the same, so its newest serves.
        assert_eq!(
            log_pod(&several, None, "gateway", "lemonade"),
            Ok("lemonade-host-2".to_owned())
        );
    }

    #[test]
    fn apps_reach_each_address_the_load_balancer_gives_on_the_service_s_port() {
        let balanced = service(serde_json::json!({
            "metadata": {"name": "lemonade"},
            "spec": {"type": "LoadBalancer", "ports": [{"name": "https", "port": 13310}]},
            "status": {"loadBalancer": {"ingress": [
                {"ip": "192.0.2.11", "ipMode": "VIP"}, {"ip": "2001:db8::10"}, {"hostname": "ai.example.com"}
            ]}}
        }));
        assert_eq!(service_port(&balanced), 13310);
        assert_eq!(
            ingress_addresses(&balanced),
            ["192.0.2.11", "2001:db8::10", "ai.example.com"]
        );
        let pending = service(serde_json::json!({
            "metadata": {"name": "lemonade"},
            "spec": {"type": "LoadBalancer", "ports": [{"port": 13308}]},
            "status": {"loadBalancer": {}}
        }));
        assert_eq!(ingress_addresses(&pending), Vec::<String>::new());
        assert_eq!(gateway_url("192.0.2.10", 13308), "https://192.0.2.10:13308/v1");
        assert_eq!(gateway_url("2001:db8::10", 13308), "https://[2001:db8::10]:13308/v1");
        assert_eq!(gateway_url("ai.example.com", 13308), "https://ai.example.com:13308/v1");
    }

    #[test]
    fn apps_reach_an_address_the_gateway_s_certificate_names() {
        let leaf = include_bytes!("../../tests/fixtures/gateway.pem");
        let given = |a: &[&str]| a.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            certified_address(leaf, &given(&["192.0.2.11", "192.0.2.10"])).unwrap(),
            "192.0.2.10"
        );
        assert_eq!(certified_address(leaf, &given(&["lemonade"])).unwrap(), "lemonade");
        assert_eq!(
            certified_address(leaf, &given(&["192.0.2.11", "198.51.100.7"])).unwrap_err(),
            "the gateway's certificate names lemonade, localhost, 127.0.0.1, 192.0.2.10, but none of its load balancer's addresses, 192.0.2.11, 198.51.100.7; pass --gateway-url with an address it names"
        );
    }

    #[test]
    fn a_part_scaled_to_0_or_not_yet_rolled_out_isnt_ready() {
        let deployment = |replicas: i32, observed: i64| -> Deployment {
            serde_json::from_value(serde_json::json!({
                "metadata": {"name": "lemonade", "generation": 4},
                "spec": {"replicas": replicas, "selector": {}, "template": {}},
                "status": {"observedGeneration": observed, "replicas": replicas,
                           "updatedReplicas": replicas, "readyReplicas": replicas,
                           "availableReplicas": replicas}
            }))
            .unwrap()
        };
        assert!(is_serving(&deployment(1, 4)));
        assert!(!is_serving(&deployment(0, 4)));
        assert!(!is_serving(&deployment(1, 3)));
    }

    fn pod(name: &str, node: &str, created: &str) -> Pod {
        serde_json::from_value(serde_json::json!({
            "metadata": {"name": name, "creationTimestamp": created},
            "spec": {"nodeName": node, "containers": []},
            "status": {"phase": "Running"}
        }))
        .unwrap()
    }

    #[test]
    fn the_download_s_log_is_its_job_s_own_pod_s_not_a_rocm_build_s() {
        let settings = crate::test_support::settings(crate::config::Flags::default(), "", "");
        assert_eq!(
            Part::Download.pods(&settings),
            ("batch.kubernetes.io/job-name=lemonade-download".to_owned(), "download")
        );
        assert_eq!(
            Part::Lemonade.pods(&settings),
            (
                "app.kubernetes.io/name=l8s,app.kubernetes.io/instance=lemonade,app.kubernetes.io/component=lemonade"
                    .to_owned(),
                "lemonade"
            )
        );
    }

    #[test]
    fn a_log_comes_from_the_newest_pod() {
        let pods = [
            pod("lemonade-a-1", "node-a", "2026-12-03T10:00:00Z"),
            pod("lemonade-a-2", "node-a", "2026-12-03T12:00:00Z"),
            pod("lemonade-b-1", "node-b", "2026-12-03T11:00:00Z"),
        ];
        assert_eq!(newest(&pods).as_deref(), Some("lemonade-a-2"));
        assert_eq!(newest(&[]), None);
    }

    #[test]
    fn each_shell_gets_its_own_quoting() {
        assert_eq!(Shell::Sh.set("A", "it's"), "export A='it'\\''s'\n");
        assert_eq!(Shell::Powershell.set("A", "it's"), "$env:A = 'it''s'\n");
        assert_eq!(
            Shell::Powershell.set("A", "it\u{2019}s; rm"),
            "$env:A = 'it' + [char]0x2019 + 's; rm'\n"
        );
        assert_eq!(
            Shell::Powershell.set("L8S_CA", r"C:\Users\José\AppData\Roaming\l8s\ca.pem"),
            r"$env:L8S_CA = 'C:\Users\Jos' + [char]0x00E9 + '\AppData\Roaming\l8s\ca.pem'".to_owned() + "\n"
        );
        assert_eq!(
            Shell::Powershell.set("A", "\u{1F34B}\n"),
            "$env:A = '' + [char]0xD83C + [char]0xDF4B + [char]0x000A\n"
        );
    }

    #[test]
    fn a_pending_pod_says_why_it_isnt_scheduled() {
        let pod: Pod = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "lemonade-0"},
            "status": {"phase": "Pending", "conditions": [{
                "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "message": "0/1 nodes are available: 1 Insufficient amd.com/gpu."
            }]}
        }))
        .unwrap();
        assert_eq!(
            why_not_ready(&pod).unwrap(),
            "not scheduled: 0/1 nodes are available: 1 Insufficient amd.com/gpu."
        );
        let crashing: Pod = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "lemonade-0"},
            "status": {"phase": "Running", "containerStatuses": [{
                "name": "lemonade", "ready": false, "restartCount": 3, "image": "i", "imageID": "",
                "state": {"waiting": {"reason": "CrashLoopBackOff", "message": "back-off 40s"}},
                "lastState": {"terminated": {"exitCode": 137, "reason": "OOMKilled"}}
            }]}
        }))
        .unwrap();
        assert_eq!(
            why_not_ready(&crashing).unwrap(),
            "lemonade CrashLoopBackOff, last ended OOMKilled: back-off 40s"
        );
    }

    #[test]
    fn the_gateway_s_certificate_says_when_it_expires_and_when_to_renew_it() {
        let leaf = include_bytes!("../../tests/fixtures/gateway.pem");
        let now = Timestamp::from_second(1_797_422_400).unwrap();
        let certificate_line = |tls: &[u8], annotations: &BTreeMap<String, String>| {
            certificate_line(tls, annotations, "lemonade-gateway-tls", now).map(|(line, problem)| {
                assert_eq!(problem, None);
                line
            })
        };
        let annotations = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect::<BTreeMap<_, _>>()
        };
        assert_eq!(
            certificate_line(
                leaf,
                &annotations(&[("l8s.lemonade-server.ai/renew-after", "4102444800")])
            )
            .unwrap(),
            "Gateway certificate: expires 2126-11-09; renew from 2100-01-01\n"
        );
        assert_eq!(
            certificate_line(
                leaf,
                &annotations(&[("cert-manager.io/certificate-name", "lemonade-gateway")])
            )
            .unwrap(),
            "Gateway certificate: expires 2126-11-09; cert-manager renews it\n"
        );
        assert_eq!(
            certificate_line(leaf, &BTreeMap::new()).unwrap(),
            "Gateway certificate: expires 2126-11-09\n"
        );
        assert_eq!(
            certificate_line(b"not a certificate", &BTreeMap::new()).unwrap_err(),
            "tls.crt holds no certificate"
        );
    }

    #[test]
    fn an_engine_s_tags_are_the_label_control_serves_it_at() {
        let tags = |trusted_for: &[&str], approved_for: &[&str]| {
            let engine = engine("lemonade-qwen-1", "host-1", "qwen-model", trusted_for, &[]);
            let models = BTreeMap::from([("qwen-model".to_owned(), model("Qwen3.6-35B-A3B", approved_for))]);
            let (listed, _) = engine_table(
                &[engine],
                &models,
                &BTreeMap::new(),
                &Ok(BTreeMap::new()),
                &BTreeMap::new(),
            );
            let row = listed.lines().nth(1).unwrap().to_owned();
            assert!(row.starts_with("lemonade-qwen-1  host-1  Qwen3.6-35B-A3B  "), "{row}");
            row.split_whitespace().nth(3).unwrap().to_owned()
        };
        assert_eq!(tags(&["legal", "finance"], &["finance", "legal"]), "finance,legal");
        assert_eq!(tags(&["legal", "finance"], &["finance"]), "finance");
        assert_eq!(tags(&["finance"], &["legal"]), "public");
    }

    #[test]
    fn each_engine_is_listed_on_its_host() {
        let engine = |name: &str, node: &str, ready: &str| {
            let ready = serde_json::json!({
                "type": "Ready", "status": ready, "reason": "r", "message": "loading",
                "lastTransitionTime": "2026-12-07T00:00:00Z"
            });
            engine(name, node, "qwen-model", &[], &[ready])
        };
        let models = BTreeMap::from([("qwen-model".to_owned(), model("Qwen3.6-35B-A3B", &[]))]);
        let engines = [
            engine("lemonade-qwen-1", "host-1", "True"),
            engine("lemonade-qwen-2", "host-5", "False"),
        ];
        let lemonades = BTreeMap::from([
            (
                "host-1".to_owned(),
                Ok(Lemonade {
                    cards: Vec::new(),
                    engines: BTreeMap::from([(
                        "lemonade-qwen-1".to_owned(),
                        live::Registered {
                            context: Some(131_072),
                            slots: Some(2),
                            loaded: true,
                        },
                    )]),
                }),
            ),
            (
                "host-5".to_owned(),
                Err("can't exec in lemonade-host-5-0: forbidden".to_owned()),
            ),
        ]);
        let queues = Ok(BTreeMap::from([(
            "lemonade-qwen-1".to_owned(),
            Queue {
                slots: Some(2),
                running: 2,
                waiting: 3,
                longest_wait: Some(std::time::Duration::from_secs(292)),
            },
        )]));
        let (listed, ready) = engine_table(&engines, &models, &lemonades, &queues, &BTreeMap::new());
        assert!(!ready);
        assert_eq!(
            listed,
            "ENGINE           HOST    MODEL            TAGS    CONTEXT  LOADED  RUNNING  WAITING  LONGEST WAIT  READY  WHY NOT\n\
             lemonade-qwen-1  host-1  Qwen3.6-35B-A3B  public  131072   yes     2/2      3        4m52s         yes\n\
             lemonade-qwen-2  host-5  Qwen3.6-35B-A3B  public  ?        ?       ?/?      ?        ?             no     loading\n"
        );
        let (listed, _) = engine_table(
            &engines,
            &models,
            &BTreeMap::new(),
            &Err("the gateway isn't running".to_owned()),
            &BTreeMap::new(),
        );
        assert!(
            listed.ends_with(
                "lemonade-qwen-1  host-1  Qwen3.6-35B-A3B  public  ?        ?       ?/?      ?        ?             yes\n\
                 lemonade-qwen-2  host-5  Qwen3.6-35B-A3B  public  ?        ?       ?/?      ?        ?             no     loading\n\
                 Requests: unknown, the gateway isn't running\n"
            ),
            "{listed}"
        );
    }

    #[test]
    fn an_engine_its_lemonade_holds_back_for_memory_says_so_and_not_its_pins() {
        let engine = engine(
            "lemonade-qwen",
            "host-1",
            "qwen-model",
            &[],
            &[serde_json::json!({
                "type": "Ready", "status": "False", "reason": "NotRegistered",
                "message": "the Lemonade at 10.0.0.9:13305 hasn't registered it: its pod's register container logs say why, such as its model's files not matching their pins",
                "lastTransitionTime": "2026-12-07T00:00:00Z"
            })],
        );
        let lemonade = |allocated: Option<&str>, pending: Option<&str>| -> Pod {
            serde_json::from_value(serde_json::json!({
                "metadata": {"name": "lemonade-0", "annotations": allocated
                    .map_or_else(|| serde_json::json!({}), |a| serde_json::json!({"l8s.lemonade-server.ai/memory-allocated": a}))},
                "status": {"conditions": pending.map_or_else(Vec::new, |reason| vec![serde_json::json!({
                    "type": "PodResizePending", "status": "True", "reason": reason,
                    "message": "Node didn't have enough capacity: memory"
                })])}
            }))
            .unwrap()
        };
        assert_eq!(
            short_of_memory_to_register(&lemonade(Some("4915"), None), Some(4915)),
            None
        );
        assert_eq!(short_of_memory_to_register(&lemonade(None, None), None), None);
        let short = short_of_memory_to_register(&lemonade(None, Some("Infeasible")), Some(4915)).unwrap();
        assert_eq!(
            short,
            "registering once Lemonade's pod has the 4915 MiB its engines need; it has 0 MiB; the resize is infeasible: Node didn't have enough capacity: memory"
        );
        let (listed, ready) = engine_table(
            &[engine],
            &BTreeMap::new(),
            &BTreeMap::new(),
            &Ok(BTreeMap::new()),
            &BTreeMap::from([("host-1".to_owned(), short.clone())]),
        );
        assert!(!ready);
        assert!(listed.lines().nth(1).unwrap().ends_with(&short), "{listed}");
        assert!(!listed.contains("pins"), "{listed}");
    }

    #[test]
    fn admission_someone_can_t_read_is_unknown_and_status_goes_on() {
        let forbidden =
            "reading ConfigMap kube-system/l8s-admitted-hosts: configmaps \"l8s-admitted-hosts\" is forbidden";
        assert_eq!(
            admission(&[], Err(forbidden.to_owned())),
            format!("Admitted hosts: unknown, {forbidden}\n")
        );
        let joined: Node = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "host-2", "annotations": {crate::host::hardware::HARDWARE: "{\"backend\":\"cpu\"}"}},
        }))
        .unwrap();
        assert!(
            admission(&[joined], Ok(BTreeMap::new())).starts_with("host-2 joined, but no cluster admin admitted it"),
        );
        assert_eq!(admission(&[], Ok(BTreeMap::new())), "");
    }
}
