//! `l8s node token` and `l8s join`: a new Linux host joins the K3s server's cluster as a K3s agent,
//! with K3s's own token, bundled with what the host needs from the server before K3s starts.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::IsTerminal;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use aws_lc_rs::digest::{SHA256, digest};
use k8s_openapi::api::core::v1::Node;
use k8s_openapi::api::networking::v1::ServiceCIDR;
use k8s_openapi::jiff::{SignedDuration, Span, SpanRelativeTo};
use kube::Api;
use kube::api::ListParams;
use rustls_pki_types::CertificateDer;
use rustls_pki_types::pem::PemObject;
use serde::{Deserialize, Serialize};
use x509_cert::der::Decode;

use crate::config::Settings;
use crate::hardware::{HARDWARE, Report};
use crate::install::{
    AmdGpu, GpuIsolation, K3S_BINARY, K3S_DATA, Os, Panic, Proxy, check_panic, check_ptrace_scope,
    gpu_isolation_note, gpu_isolation_ours, k3s_network, k3s_steps, kernel_before, kernel_record,
    on_k3s_networks, panic_unit_here, render_gid, root_file, systemd,
};
use crate::plan::{Plan, Run, Step};
use crate::registry::{Existing, REGISTRIES, REGISTRY_CA, registries_steps};

/// K3s's token, which the agent reads at every start, so it stays.
pub const TOKEN_FILE: &str = "/etc/rancher/k3s/join-token";
pub const TIMESYNCD: &str = "/etc/systemd/timesyncd.conf.d/l8s.conf";
const UFW: &str = "/etc/ufw/ufw.conf";
/// The flags of `K3S_NETWORKS` naming the pods' and Services' networks, which ufw must let in, as
/// K3s's requirements say, with each one's ufw comment.
pub const K3S_RANGES: [(&str, &str); 2] = [
    ("--cluster-cidr", "K3s pods"),
    ("--service-cidr", "K3s services"),
];
/// The interfaces those networks' traffic reaches this host on: K3s's bridge, from its own pods,
/// and flannel's tunnel, from other hosts' pods, decrypted; a packet claiming a pod's address on
/// any other, such as the LAN's, is forged.
const K3S_INTERFACES: [&str; 2] = ["cni0", "flannel-wg"];
/// The ports the other hosts reach this one on, by K3s's inbound rules for the cluster
/// `l8s install` and the playbook make: flannel's `wireguard-native` backend, the kubelet, which
/// metrics-server reaches, and the embedded registry's peer router and supervisor; with each
/// port's protocol and ufw comment.
pub const K3S_PORTS: [(&str, &str, &str); 3] = [
    ("51820", "udp", "K3s WireGuard"),
    ("10250", "tcp", "K3s kubelet"),
    ("5001,6443", "tcp", "K3s embedded registry"),
];
/// How long `l8s node token` waits for a new Node's pod range.
const POD_RANGE_WAIT: Duration = Duration::from_mins(2);
/// How long K3s's install script may take to download K3s and start its agent, and then the agent to
/// register its Node: it keeps trying a server it can't reach or a token it's refused.
const JOIN_DEADLINE: Duration = Duration::from_mins(10);
/// Why a join stopped at `JOIN_DEADLINE`.
const JOIN_STUCK: &str = "K3s's agent hasn't joined, and keeps trying: sudo journalctl -u k3s-agent, or on OpenRC /var/log/k3s-agent.log, says why";

/// What `l8s node token` prints and `l8s join` reads, as one line of JSON.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JoinToken {
    /// The registry, as the K3s server's registries.yaml names it, such as
    /// `server.example.lan:30500`; its host serves K3s on port 6443.
    pub registry: String,
    /// The K3s version the server runs, which the new host installs.
    pub k3s: String,
    /// K3s's token: `K10`, the SHA-256 of the cluster's CA, which K3s's agent checks the server
    /// against, then a bootstrap token.
    pub token: String,
    /// The registry's CA, in PEM.
    pub registry_ca: String,
    /// The cluster's pods and Services take addresses only in `K3S_NETWORKS`'s networks.
    pub on_k3s_networks: bool,
    /// The Node `l8s node add` made this token for; `l8s join` refuses another name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A random ID `l8s join` writes on the Node it joins, `JOIN_ID`, so `l8s node add` knows the
    /// Node came through this token.
    pub join_id: String,
}

/// The annotation `l8s join` writes on its host's Node: its token's `join_id`.
pub const JOIN_ID: &str = "l8s.lemonade-server.ai/join-id";

impl JoinToken {
    /// The join token in `text`, refusing anything `l8s join` couldn't pass to root as it is.
    pub fn parse(text: &str) -> Result<Self, String> {
        let token: Self = serde_json::from_str(text.trim())
            .map_err(|e| format!("that isn't a join token from l8s node token: {e}"))?;
        registry_host(&token.registry)?;
        check_k3s_version(&token.k3s)?;
        let k3s_token = token
            .token
            .strip_prefix("K10")
            .and_then(|t| t.split_once("::"));
        let only = |text: &str, chars: &[u8]| text.bytes().all(|b| chars.contains(&b));
        let well_formed = k3s_token.is_some_and(|(hash, bootstrap)| {
            hash.len() == 64
                && only(hash, b"0123456789abcdef")
                && bootstrap.split_once('.').is_some_and(|(id, secret)| {
                    id.len() == 6
                        && secret.len() == 16
                        && only(id, b"0123456789abcdefghijklmnopqrstuvwxyz")
                        && only(secret, b"0123456789abcdefghijklmnopqrstuvwxyz")
                })
        });
        if !well_formed {
            return Err(
                "the join token's K3s token isn't one k3s token create makes: K10, the cluster CA's SHA-256 in lowercase hex, ::, then a bootstrap token, 6 and 16 lowercase letters or digits joined by a dot".to_owned(),
            );
        }
        check_ca(token.registry_ca.as_bytes())?;
        if token.join_id.len() != 32 || !token.join_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(
                "the join token's joinId isn't 32 hex digits, as l8s node token makes it"
                    .to_owned(),
            );
        }
        if let Some(name) = &token.name {
            check_node_name(name)?;
        }
        Ok(token)
    }
}

/// The host of `registry`, a `host:port`, refusing anything else.
fn registry_host(registry: &str) -> Result<&str, String> {
    let refused =
        || format!("{registry} isn't a registry's host:port, such as server.example.lan:30500");
    let (host, port) = registry.rsplit_once(':').ok_or_else(refused)?;
    let host_ok = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(ip) => ip.parse::<Ipv6Addr>().is_ok(),
        None => is_host_name(host),
    };
    let port_ok =
        port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|p| p != 0);
    if !host_ok || !port_ok {
        return Err(refused());
    }
    Ok(host)
}

/// Whether `text` is a DNS name or IPv4 address, safe as one word in a file or a URL.
fn is_host_name(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with(['-', '.'])
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

fn check_k3s_version(version: &str) -> Result<(), String> {
    let k3s = version.starts_with('v')
        && version.contains("+k3s")
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b));
    if k3s {
        Ok(())
    } else {
        Err(format!(
            "{version} isn't a K3s version, such as v1.37.2+k3s1: l8s join joins K3s clusters"
        ))
    }
}

/// Refuses a Node name Kubernetes wouldn't take: a DNS subdomain of lowercase letters, digits, '-',
/// and '.'.
pub fn check_node_name(name: &str) -> Result<(), String> {
    let fits = !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    if fits {
        Ok(())
    } else {
        Err(format!(
            "{name} isn't a Node name Kubernetes takes: lowercase letters, digits, '-', and '.'"
        ))
    }
}

/// Refuses a registry CA that isn't certificates alone.
fn check_ca(pem: &[u8]) -> Result<(), String> {
    if String::from_utf8_lossy(pem).contains("PRIVATE KEY") {
        return Err(format!(
            "the registry's CA holds a private key, which belongs off the cluster: keep only the certificate in {REGISTRY_CA}"
        ));
    }
    let mut certificates = 0;
    for der in CertificateDer::pem_slice_iter(pem) {
        let der = der.map_err(|e| format!("the registry's CA: {e:?}"))?;
        x509_cert::Certificate::from_der(&der).map_err(|e| format!("the registry's CA: {e}"))?;
        certificates += 1;
    }
    if certificates == 0 {
        return Err("the registry's CA holds no certificate".to_owned());
    }
    Ok(())
}

/// A join token's lifetime, such as `30m`: whole seconds, at least one.
pub fn ttl(text: &str) -> Result<SignedDuration, String> {
    let duration = text
        .parse::<Span>()
        .and_then(|span| span.to_duration(SpanRelativeTo::days_are_24_hours()))
        .map_err(|e| format!("{text}: {e}"))?;
    if duration < SignedDuration::from_secs(1) || duration.subsec_nanos() != 0 {
        return Err(format!(
            "{text}: a join token lasts a whole number of seconds, at least one"
        ));
    }
    Ok(duration)
}

#[derive(Deserialize)]
struct Registries {
    #[serde(default)]
    configs: BTreeMap<String, Option<RegistryConfig>>,
}

#[derive(Deserialize)]
struct RegistryConfig {
    tls: Option<RegistryTls>,
}

#[derive(Deserialize)]
struct RegistryTls {
    ca_file: Option<String>,
}

/// The one registry `registries`, a K3s server's registries.yaml, trusts with `REGISTRY_CA`.
pub fn registry_of(registries: &str) -> Result<String, String> {
    let parsed: Registries =
        serde_saphyr::from_str(registries).map_err(|e| format!("{REGISTRIES}: {e}"))?;
    let mut ours = parsed.configs.into_iter().filter_map(|(registry, config)| {
        (config?.tls?.ca_file.as_deref() == Some(REGISTRY_CA)).then_some(registry)
    });
    match (ours.next(), ours.next()) {
        (Some(registry), None) => Ok(registry),
        (None, _) => Err(format!(
            "{REGISTRIES} names no registry whose CA is {REGISTRY_CA}: set up the K3s server as several-hosts.md step 2 says"
        )),
        (Some(_), Some(_)) => Err(format!(
            "{REGISTRIES} names several registries whose CA is {REGISTRY_CA}, so l8s can't tell which is the K3s server's"
        )),
    }
}

/// The one kubeconfig l8s and `k3s token create` both read: the one `settings` names, else the one
/// file `kubeconfig_env`, `KUBECONFIG`, names, else `~/.kube/config` in `home`, as l8s reads it.
/// Left to choose, k3s reads /etc/rancher/k3s/k3s.yaml first.
fn one_kubeconfig(
    settings: &Settings,
    kubeconfig_env: Option<&OsStr>,
    home: Option<&Path>,
) -> Result<PathBuf, String> {
    if settings.context.is_some() {
        return Err(
            "k3s token create uses the kubeconfig's current context, so run l8s node token without a context".to_owned(),
        );
    }
    if let Some(path) = &settings.kubeconfig {
        return Ok(path.clone());
    }
    let listed: Vec<PathBuf> = kubeconfig_env.map_or_else(Vec::new, |paths| {
        std::env::split_paths(paths)
            .filter(|path| !path.as_os_str().is_empty())
            .collect()
    });
    match listed.as_slice() {
        [] => home
            .map(|home| home.join(".kube").join("config"))
            .ok_or_else(|| "no home directory holds ~/.kube/config: name the kubeconfig with --kubeconfig".to_owned()),
        [path] => Ok(path.clone()),
        _ => Err(
            "KUBECONFIG names several files, and k3s token create reads one: name it with --kubeconfig".to_owned(),
        ),
    }
}

#[derive(Deserialize)]
struct Route {
    dev: String,
    prefsrc: String,
    gateway: Option<String>,
}

#[derive(Deserialize)]
struct Link {
    addr_info: Vec<LinkAddress>,
}

#[derive(Deserialize)]
struct LinkAddress {
    local: String,
    prefixlen: u32,
}

/// The IPv4 network, such as `192.168.1.0/24`, of this host's own address `address`, as iproute2's
/// `ip` reads it: on the K3s server, the hosts' LAN, from which they pull from its registry.
pub fn own_network(address: &str) -> Result<String, String> {
    let ip: Ipv4Addr = address.parse().map_err(|_| {
        format!("{address} isn't an IPv4 address of this host's, so l8s can't tell the hosts' network: set registry.clients in your values")
    })?;
    let output = Command::new("ip")
        .args(["-j", "-4", "addr", "show"])
        .output()
        .map_err(|e| format!("ip, from iproute2, which l8s reads this host's network with: {e}"))?;
    let links: Vec<Link> =
        serde_json::from_slice(&output.stdout).map_err(|e| format!("ip -j -4 addr show: {e}"))?;
    let length = links
        .iter()
        .flat_map(|link| &link.addr_info)
        .find(|info| info.local == address)
        .map(|info| info.prefixlen)
        .filter(|length| *length <= 32)
        .ok_or_else(|| {
            format!(
                "no network of this host's holds {address}: set registry.clients in your values"
            )
        })?;
    let mask = u32::MAX.checked_shl(32 - length).unwrap_or(0);
    Ok(format!("{}/{length}", Ipv4Addr::from(u32::from(ip) & mask)))
}

/// The IPv4 network, such as `192.168.1.0/24`, this host shares with the K3s server at `server`,
/// as iproute2's `ip` reads it: the hosts' LAN, which ufw lets reach K3s's ports.
fn lan(server: &str) -> Result<String, String> {
    let host = server.trim_start_matches('[').trim_end_matches(']');
    let address = (host, 6443)
        .to_socket_addrs()
        .map_err(|e| format!("{server}: {e}"))?
        .find(SocketAddr::is_ipv4)
        .ok_or_else(|| {
            format!("{server} has no IPv4 address, and l8s join lets only IPv4 through ufw")
        })?
        .ip();
    let ip = |args: &[&str]| -> Result<String, String> {
        let output = Command::new("ip")
            .args(["-j", "-4"])
            .args(args)
            .output()
            .map_err(|e| format!("ip, from iproute2, which l8s join reads the LAN with: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "ip {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let routes: Vec<Route> = serde_json::from_str(&ip(&["route", "get", &address.to_string()])?)
        .map_err(|e| format!("ip route get {address}: {e}"))?;
    let route = routes
        .into_iter()
        .next()
        .ok_or_else(|| format!("ip route get {address} found no route"))?;
    if let Some(gateway) = route.gateway {
        return Err(format!(
            "this host reaches the K3s server, {address}, through the gateway {gateway}, so l8s join can't tell which addresses the other hosts have, to let through ufw: turn ufw off, or join a host on the server's LAN"
        ));
    }
    let links: Vec<Link> = serde_json::from_str(&ip(&["addr", "show", "dev", &route.dev])?)
        .map_err(|e| format!("ip addr show dev {}: {e}", route.dev))?;
    let source: Ipv4Addr = route
        .prefsrc
        .parse()
        .map_err(|e| format!("{}: {e}", route.prefsrc))?;
    let length = links
        .iter()
        .flat_map(|link| &link.addr_info)
        .find(|info| info.local == route.prefsrc)
        .map(|info| info.prefixlen)
        .filter(|length| *length <= 32)
        .ok_or_else(|| format!("{} holds no address {}", route.dev, route.prefsrc))?;
    let mask = u32::MAX.checked_shl(32 - length).unwrap_or(0);
    Ok(format!(
        "{}/{length}",
        Ipv4Addr::from(u32::from(source) & mask)
    ))
}

/// `k3s token create`, as you, on the cluster `kubeconfig` reaches, for a token that works for
/// `ttl`.
fn token_command(kubeconfig: &Path, ttl: SignedDuration) -> Run {
    Run::new([
        "k3s".to_owned(),
        "token".to_owned(),
        "create".to_owned(),
        "--ttl".to_owned(),
        format!("{}s", ttl.as_secs()),
        "--description".to_owned(),
        "l8s join".to_owned(),
        "--kubeconfig".to_owned(),
        kubeconfig.display().to_string(),
    ])
}

/// On the K3s server, on a release on one host, switches it to several hosts first, then prints a
/// join token that works for `ttl`, then on standard error what to do with it, or with `dry_run`,
/// how l8s would.
pub async fn node_token(
    settings: &Settings,
    ttl: SignedDuration,
    dry_run: bool,
) -> Result<(), String> {
    crate::node::switch_first(settings, "a host", dry_run).await?;
    let Some(token) = issue(settings, ttl, None, dry_run).await? else {
        return Ok(());
    };
    println!(
        "{}",
        serde_json::to_string(&token).map_err(|e| e.to_string())?
    );
    eprintln!(
        "l8s: this join token works for {ttl:#}. Copy it to the new host in a file only you may read, such as join-token, and there run: l8s join --name <node> --token-file join-token. Then delete the file on both hosts."
    );
    Ok(())
}

/// A join token that works for `ttl`, for Node `name` if given, from `k3s token create` on the
/// cluster `settings` reach; with `dry_run`, none, once l8s prints how it would make it.
pub async fn issue(
    settings: &Settings,
    ttl: SignedDuration,
    name: Option<&str>,
    dry_run: bool,
) -> Result<Option<JoinToken>, String> {
    if Os::this() != Os::Linux {
        return Err("l8s node token runs on the K3s server, a Linux host".to_owned());
    }
    let read = |path: &str| fs::read_to_string(path).map_err(|e| format!("{path}: {e}"));
    let registry = registry_of(&crate::registry::read_root(REGISTRIES)?.ok_or_else(|| {
        format!("{REGISTRIES}: not there: run l8s install on the K3s server first")
    })?)?;
    let registry_ca = read(REGISTRY_CA)?;
    check_ca(registry_ca.as_bytes())?;
    let kubeconfig = one_kubeconfig(
        settings,
        std::env::var_os("KUBECONFIG").as_deref(),
        std::env::home_dir().as_deref(),
    )?;
    let settings = &Settings {
        kubeconfig: Some(kubeconfig.clone()),
        ..settings.clone()
    };
    let client = settings.client(false).await?;
    let k3s = client
        .apiserver_version()
        .await
        .map_err(|e| format!("reading the cluster's version: {e}"))?
        .git_version;
    check_k3s_version(&k3s)?;
    let started = std::time::Instant::now();
    let nodes = loop {
        let nodes = Api::<Node>::all(client.clone())
            .list(&ListParams::default())
            .await
            .map_err(|e| format!("listing Nodes: {e}"))?
            .items;
        let ranged = nodes.iter().all(|node| {
            node.spec
                .as_ref()
                .and_then(|spec| spec.pod_cidrs.as_ref())
                .is_some_and(|ranges| !ranges.is_empty())
        });
        if ranged || started.elapsed() > POD_RANGE_WAIT {
            break nodes;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    let services = Api::<ServiceCIDR>::all(client)
        .get("kubernetes")
        .await
        .map_err(|e| format!("reading ServiceCIDR kubernetes: {e}"))?;
    let on_k3s_networks = on_k3s_networks(&nodes, &services);
    let create = token_command(&kubeconfig, ttl);
    if dry_run {
        print!("{}", Plan(vec![Step::Run(create)]));
        println!(
            "\nThen l8s prints the join token: K3s's token, with registry {registry}, K3s {k3s}, and the registry's CA, SHA-256 {}.",
            hex::encode(digest(&SHA256, registry_ca.as_bytes()))
        );
        return Ok(None);
    }
    let (program, args) = create.argv.split_first().ok_or("no k3s")?;
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {e}; run l8s node token on the K3s server"))?;
    if !output.status.success() {
        return Err(format!(
            "{create} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let mut id = [0_u8; 16];
    aws_lc_rs::rand::fill(&mut id).map_err(|e| format!("a random join ID: {e}"))?;
    let token = JoinToken {
        registry,
        k3s,
        token: String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        registry_ca,
        on_k3s_networks,
        name: name.map(str::to_owned),
        join_id: hex::encode(id),
    };
    JoinToken::parse(&serde_json::to_string(&token).map_err(|e| e.to_string())?).map(Some)
}

/// What `l8s join` depends on about this host.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each says whether K3s, ufw, or a file l8s writes is on the host"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewHost {
    pub os: Os,
    /// K3s is already here.
    pub k3s: bool,
    /// ufw is on.
    pub ufw: bool,
    /// The unit from an earlier `--no-panic-reboot` is here.
    pub panic_unit: bool,
    /// This host's amdgpu GPUs.
    pub gpus: Vec<AmdGpu>,
    /// The udev rule l8s writes for GPU isolation is here, as l8s wrote it.
    pub gpu_isolation_ours: bool,
    /// The kernel's settings the kubelet changes, before any l8s install or join here changed them.
    pub kernel_before: Option<String>,
    /// The proxy this host reaches the internet through, if any.
    pub proxy: Option<Proxy>,
    /// What it reports of its hardware on its Node once it joins.
    pub report: Report,
    /// K3s's registries.yaml here, which l8s adds its entries to.
    pub registries: Existing,
}

impl NewHost {
    pub fn this() -> Result<Self, String> {
        let os = Os::this();
        if os == Os::Linux {
            check_ptrace_scope()?;
        }
        Ok(Self {
            os,
            k3s: Path::new(K3S_DATA).exists() || Path::new(K3S_BINARY).exists(),
            ufw: fs::read_to_string(UFW)
                .is_ok_and(|conf| conf.lines().any(|line| line.trim() == "ENABLED=yes")),
            panic_unit: os == Os::Linux && panic_unit_here(),
            gpus: AmdGpu::all(Path::new("/sys")),
            gpu_isolation_ours: os == Os::Linux && gpu_isolation_ours(Path::new("/")),
            kernel_before: (os == Os::Linux)
                .then(|| kernel_before(Path::new("/")))
                .flatten(),
            proxy: Proxy::from_env(),
            report: Report::this(Path::new("/sys"), render_gid().ok()),
            registries: Existing::this()?,
        })
    }

    /// Refuses a host `l8s join` doesn't set up, a Node `name` Kubernetes wouldn't take, and a
    /// `time_server` that isn't one host.
    pub fn check(&self, name: &str, time_server: Option<&str>) -> Result<(), String> {
        match self.os {
            Os::Linux => {}
            Os::Windows => {
                return Err("a Windows host can't join yet: K3s's agent runs on Linux, and Windows nodes, with k3s.exe, are issue 82 (https://github.com/lemonade-sdk/lemonnetes/issues/82)".to_owned());
            }
            Os::Other => return Err("l8s join joins a Linux host".to_owned()),
        }
        if self.k3s {
            return Err(format!(
                "K3s is already on this host ({K3S_DATA} or {K3S_BINARY} exists), and l8s join sets up a host without it. To join this host anew, remove K3s first with k3s-agent-uninstall.sh, or k3s-uninstall.sh on a K3s server, which delete its pods and data"
            ));
        }
        let labels_ok = name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
        if name.len() > 253 || !labels_ok {
            return Err(format!(
                "{name} can't name a Node: use lowercase letters, digits, and -, such as host-2"
            ));
        }
        if time_server.is_some_and(|host| !is_host_name(host)) {
            return Err(
                "--time-server takes one time server's DNS name or IPv4 address".to_owned(),
            );
        }
        Ok(())
    }
}

/// ufw's rules for K3s: its networks, on its own interfaces, and its ports from `lan`, the hosts'
/// LAN.
fn ufw_steps(lan: &str) -> Vec<Step> {
    let mut steps: Vec<Step> = K3S_RANGES
        .into_iter()
        .flat_map(|(flag, comment)| {
            K3S_INTERFACES.map(|interface| {
                Step::Run(Run::root([
                    "ufw",
                    "allow",
                    "in",
                    "on",
                    interface,
                    "from",
                    k3s_network(flag),
                    "to",
                    "any",
                    "comment",
                    comment,
                ]))
            })
        })
        .collect();
    steps.extend(K3S_PORTS.map(|(port, protocol, comment)| {
        Step::Run(Run::root([
            "ufw", "allow", "from", lan, "to", "any", "port", port, "proto", protocol, "comment",
            comment,
        ]))
    }));
    steps
}

/// The steps that join this host, as `NewHost::check` allows, to the cluster `token` names, as
/// Node `name`, with `time_server`, if any, for its clock, and with ufw on, letting in K3s's
/// networks, and its ports from `lan`, the hosts' LAN; the registry's entries go into `host`'s
/// registries.yaml as it is, and a kernel panic then does as `panic` says on `host`, and its GPUs
/// run one process at a time as `gpu_isolation` says.
pub fn plan(
    token: &JoinToken,
    name: &str,
    time_server: Option<&str>,
    lan: Option<&str>,
    (panic, gpu_isolation): (Panic, GpuIsolation),
    host: &NewHost,
    settings: &Settings,
) -> Result<Plan, String> {
    let server = registry_host(&token.registry)?;
    let registry = &token.registry;
    let mut before = vec![root_file(
        REGISTRY_CA,
        "0644",
        token.registry_ca.clone(),
        format!(
            "the registry's CA, SHA-256 {}",
            hex::encode(digest(&SHA256, token.registry_ca.as_bytes()))
        ),
    )];
    before.extend(registries_steps(&host.registries, registry)?);
    before.push(root_file(
        TOKEN_FILE,
        "0600",
        token.token.clone(),
        "K3s's token, from the join token".to_owned(),
    ));
    if let Some(time_server) = time_server {
        before.push(root_file(
            TIMESYNCD,
            "0644",
            format!("[Time]\nNTP={time_server}\n"),
            format!("timesyncd's NTP={time_server}"),
        ));
        before.push(Step::Run(Run::root([
            "systemctl",
            "restart",
            "systemd-timesyncd",
        ])));
    }
    if let Some(lan) = lan {
        if !token.on_k3s_networks {
            return Err(format!(
                "this cluster's pods or Services take addresses outside {}, the networks l8s install and the several-hosts playbook give K3s, and the only ones l8s join lets through ufw: with ufw off, l8s join changes no rules, and you let the cluster's networks and K3s's ports through yourself",
                K3S_RANGES.map(|(flag, _)| k3s_network(flag)).join(" and ")
            ));
        }
        before.extend(ufw_steps(lan));
    }
    before.extend(kernel_record(host.kernel_before.as_deref()));
    before.extend(panic.steps("k3s-agent", host.panic_unit));
    before.extend(gpu_isolation.steps(&host.gpus, host.gpu_isolation_ours)?);
    let mut steps = k3s_steps(
        settings,
        &token.k3s,
        before,
        &[
            format!("K3S_URL=https://{server}:6443"),
            format!("K3S_TOKEN_FILE={TOKEN_FILE}"),
            format!(
                "INSTALL_K3S_EXEC=agent --node-name={name} {}",
                panic.kubelet_flags()
            ),
        ],
        Some((JOIN_DEADLINE, JOIN_STUCK)),
        host.proxy
            .as_ref()
            .map(|proxy| (proxy, std::slice::from_ref(&server))),
    );
    steps.extend(registered(token, name, &host.report)?);
    Ok(Plan(steps))
}

/// Once the agent runs: waiting for its Node `name` to register, then reporting `report`, and the
/// token's join ID, on it.
/// The shell that waits for Node `$1` to register, saying why every 30 s itself, since a line l8s
/// redraws would draw over sudo's password prompt; with `quiet`, as `--quiet` asks, silently.
fn registration_wait(quiet: bool) -> String {
    let get = format!(
        r#"{K3S_BINARY} kubectl --kubeconfig={K3S_DATA}/agent/kubelet.kubeconfig get node "$1""#
    );
    if quiet {
        return format!("until {get} > /dev/null 2>&1; do sleep 2; done");
    }
    format!(
        r#"start=$(date +%s); n=0; until said=$({get} 2>&1); do [ $((n % 15)) -ne 0 ] || echo "l8s: $(date -u +%Y-%m-%dT%H:%M:%SZ) $(($(date +%s) - start))s waiting for Node $1 to register: $(printf "%s\n" "$said" | tail -n 1)"; n=$((n + 1)); sleep 2; done"#
    )
}

fn registered(token: &JoinToken, name: &str, report: &Report) -> Result<[Step; 2], String> {
    // Under OpenRC, K3s's install script returns once the agent starts, before it registers.
    let mut registered = Run::root([
        "sh".to_owned(),
        "-c".to_owned(),
        registration_wait(crate::progress::QUIET.load(std::sync::atomic::Ordering::Relaxed)),
        "sh".to_owned(),
        name.to_owned(),
    ]);
    registered.deadline = Some((JOIN_DEADLINE, JOIN_STUCK));
    // With the kubelet's own credential, which may annotate only its own Node.
    let report = Step::Run(Run::root([
        K3S_BINARY.to_owned(),
        "kubectl".to_owned(),
        format!("--kubeconfig={K3S_DATA}/agent/kubelet.kubeconfig"),
        "annotate".to_owned(),
        "--overwrite".to_owned(),
        "node".to_owned(),
        name.to_owned(),
        format!("{JOIN_ID}={}", token.join_id),
        format!(
            "{HARDWARE}={}",
            serde_json::to_string(report).map_err(|e| e.to_string())?
        ),
    ]));
    Ok([Step::Run(registered), report])
}

/// Joins this host as Node `name`, with the join token in `token_file` or on standard input, or
/// with `dry_run`, prints how.
pub async fn join(
    settings: &Settings,
    name: &str,
    token_file: Option<PathBuf>,
    time_server: Option<&str>,
    (panic, gpu_isolation): (Panic, GpuIsolation),
    dry_run: bool,
) -> Result<(), String> {
    let host = NewHost::this()?;
    if gpu_isolation == GpuIsolation::On
        && let Some(note) = gpu_isolation_note(&host.gpus)
    {
        eprintln!("l8s: {note}");
    }
    host.check(name, time_server)?;
    check_panic(panic, systemd())?;
    let text = if let Some(path) = token_file {
        fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?
    } else {
        if std::io::stdin().is_terminal() {
            eprintln!("Paste the join token from l8s node token, then press Ctrl-D:");
        }
        std::io::read_to_string(std::io::stdin()).map_err(|e| e.to_string())?
    };
    let token = JoinToken::parse(&text)?;
    if let Some(other) = token.name.as_deref().filter(|other| *other != name) {
        return Err(format!(
            "this join token is for Node {other}, as l8s node add made it, not {name}: join with --name {other}, or ask for a token for {name}"
        ));
    }
    host.report.check(name)?;
    let lan = if host.ufw {
        Some(lan(registry_host(&token.registry)?)?)
    } else {
        None
    };
    let plan = plan(
        &token,
        name,
        time_server,
        lan.as_deref(),
        (panic, gpu_isolation),
        &host,
        settings,
    )?;
    if dry_run {
        print!("{plan}");
        return Ok(());
    }
    plan.run(settings).await?;
    eprintln!("{}", joined(name, &host.report, token.name.is_some()));
    Ok(())
}

/// What `l8s join` says once host `name` joined, with its hardware `report`, through a token `l8s
/// node add` made, which then finishes, or `l8s node token`, after which `l8s node admit` does.
fn joined(name: &str, report: &Report, added: bool) -> String {
    let hardware = match (&report.family, report.gpu_memory_mib) {
        (Some(family), Some(mib)) => format!("a {family} GPU with {mib} MiB for engines"),
        (None, Some(mib)) => format!("GPUs with {mib} MiB for engines"),
        _ => "no GPU, so its engines run on the CPU".to_owned(),
    };
    let next = if added {
        "l8s node add, on the server, now labels it and starts serving on it".to_owned()
    } else {
        format!(
            "on the server, run l8s node admit {name}, which admits it and starts serving on it, then l8s node trust {name} <tag> for each tag whose data it may see"
        )
    };
    format!("l8s: joined as {name}, reporting {hardware}; {next}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registration_wait_says_why_unless_quiet() {
        let said = registration_wait(false);
        assert!(said.contains(r#"echo "l8s: "#), "{said}");
        let quiet = registration_wait(true);
        assert!(!quiet.contains("echo"), "{quiet}");
        assert!(
            quiet.starts_with("until /usr/local/bin/k3s kubectl"),
            "{quiet}"
        );
        assert!(quiet.ends_with("; do sleep 2; done"), "{quiet}");
    }
    use crate::config::{Dirs, File, Flags};
    use crate::install::KERNEL_DEFAULTS;
    use crate::plan::{Input, golden};
    use std::path::PathBuf;

    fn halo() -> Report {
        Report::this(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sysfs-strix-halo"),
            Some(992),
        )
    }

    #[test]
    fn a_joined_host_hears_what_it_reported_and_what_finishes_it_on_the_server() {
        assert_eq!(
            joined("host-2", &halo(), true),
            "l8s: joined as host-2, reporting a gfx1151 GPU with 64042 MiB for engines; l8s node add, on the server, now labels it and starts serving on it."
        );
        let cpu = Report::this(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sysfs-cpu"),
            None,
        );
        assert_eq!(
            joined("host-3", &cpu, false),
            "l8s: joined as host-3, reporting no GPU, so its engines run on the CPU; on the server, run l8s node admit host-3, which admits it and starts serving on it, then l8s node trust host-3 <tag> for each tag whose data it may see."
        );
    }

    #[test]
    fn a_token_names_its_join_id_and_any_node_it_s_for() {
        let mut bad = serde_json::to_value(token()).unwrap();
        bad["joinId"] = "short".into();
        assert!(
            JoinToken::parse(&bad.to_string())
                .err()
                .unwrap_or_default()
                .contains("joinId")
        );
        let mut named = serde_json::to_value(token()).unwrap();
        named["name"] = "Host_2".into();
        assert!(
            JoinToken::parse(&named.to_string())
                .err()
                .unwrap_or_default()
                .contains("Node name")
        );
        named["name"] = "host-2".into();
        assert_eq!(
            JoinToken::parse(&named.to_string())
                .unwrap()
                .name
                .as_deref(),
            Some("host-2")
        );
    }

    const CA: &str = include_str!("../tests/fixtures/gateway.pem");

    fn settings(flags: Flags) -> Settings {
        Settings::resolve(
            flags,
            File::default(),
            Dirs {
                config: PathBuf::from("/home/alice/.config/l8s"),
                cache: PathBuf::from("/home/alice/.cache/l8s"),
            },
        )
    }

    fn token() -> JoinToken {
        JoinToken::parse(
            &serde_json::json!({
                "registry": "server.example.lan:30500",
                "k3s": "v1.37.1+k3s1",
                "token": format!("K10{}::abcdef.0123456789abcdef", "0a".repeat(32)),
                "registryCa": CA,
                "onK3sNetworks": true,
                "joinId": "01234567890123456789012345678901",
            })
            .to_string(),
        )
        .unwrap()
    }

    fn linux() -> NewHost {
        NewHost {
            os: Os::Linux,
            k3s: false,
            ufw: false,
            panic_unit: false,
            gpus: vec![AmdGpu {
                device: PathBuf::from("/sys/class/drm/card1/device"),
                partitions: Some(Ok(1)),
                cleaner: true,
            }],
            gpu_isolation_ours: false,
            kernel_before: Some(KERNEL_DEFAULTS.to_owned()),
            proxy: None,
            report: halo(),
            registries: Existing::default(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_host_joins_as_an_agent_at_the_server_s_version_with_the_registry_s_files_first() {
        let plan = plan(
            &token(),
            "host-2",
            None,
            None,
            (Panic::Reboot, GpuIsolation::On),
            &linux(),
            &settings(Flags::default()),
        )
        .unwrap();
        golden("join-linux", &plan);
        assert!(!plan.to_string().contains("abcdef"), "{plan}");
    }

    #[cfg(unix)]
    #[test]
    fn ufw_lets_in_k3s_s_networks_and_ports_from_the_lan_and_timesyncd_takes_the_time_server() {
        let plan = plan(
            &token(),
            "host-3",
            Some("server.example.lan"),
            Some("192.168.1.0/24"),
            (Panic::Reboot, GpuIsolation::On),
            &linux(),
            &settings(Flags::default()),
        )
        .unwrap();
        golden("join-linux-ufw-time", &plan);
    }

    #[cfg(unix)]
    #[test]
    fn a_shared_machine_joins_hanging_on_a_panic() {
        let plan = plan(
            &token(),
            "host-2",
            None,
            None,
            (Panic::Hang, GpuIsolation::On),
            &linux(),
            &settings(Flags::default()),
        )
        .unwrap();
        golden("join-linux-no-panic-reboot", &plan);
    }

    #[test]
    fn a_host_left_hanging_on_a_panic_by_an_earlier_join_reboots_once_joined_without_it() {
        let earlier = NewHost {
            panic_unit: true,
            kernel_before: Some(KERNEL_DEFAULTS.to_owned()),
            ..linux()
        };
        let joined = plan(
            &token(),
            "host-2",
            None,
            None,
            (Panic::Reboot, GpuIsolation::On),
            &earlier,
            &settings(Flags::default()),
        )
        .unwrap()
        .to_string();
        assert!(joined.contains("sudo systemctl disable --now l8s-no-panic-reboot.service"));
        assert!(joined.contains("--protect-kernel-defaults"));
    }

    #[cfg(unix)]
    #[test]
    fn a_host_joins_isolating_its_gpus_unless_told_not_to_which_removes_only_l8s_s_rule() {
        let joined = |gpu_isolation, host: &NewHost| {
            plan(
                &token(),
                "host-2",
                None,
                None,
                (Panic::Reboot, gpu_isolation),
                host,
                &settings(Flags::default()),
            )
            .unwrap()
            .to_string()
        };
        let isolated = joined(GpuIsolation::On, &linux());
        assert!(
            isolated.contains("sudo tee /sys/class/drm/card1/device/enforce_isolation < [1]"),
            "{isolated}"
        );
        let ours = NewHost {
            gpu_isolation_ours: true,
            ..linux()
        };
        golden(
            "join-linux-no-gpu-isolation",
            &joined(GpuIsolation::Off, &ours),
        );
        let admin_s = joined(GpuIsolation::Off, &linux());
        assert!(!admin_s.contains("enforce_isolation"), "{admin_s}");
    }

    #[cfg(unix)]
    #[test]
    fn behind_a_proxy_a_host_joins_reaching_the_server_directly() {
        let host = NewHost {
            proxy: Some(crate::install::Proxy {
                https: "http://proxy.example.lan:3128".to_owned(),
                http: Some("http://proxy.example.lan:3128".to_owned()),
                no: Vec::new(),
                addresses: Vec::new(),
            }),
            ..linux()
        };
        let plan = plan(
            &token(),
            "host-2",
            None,
            None,
            (Panic::Reboot, GpuIsolation::On),
            &host,
            &settings(Flags::default()),
        )
        .unwrap();
        golden("join-linux-proxy", &plan);
        assert!(plan.to_string().contains(",server.example.lan"), "{plan}");
    }

    #[test]
    fn ufw_refuses_a_cluster_outside_k3s_s_networks() {
        let other = JoinToken {
            on_k3s_networks: false,
            ..token()
        };
        let refused = plan(
            &other,
            "host-3",
            None,
            Some("192.168.1.0/24"),
            (Panic::Reboot, GpuIsolation::On),
            &linux(),
            &settings(Flags::default()),
        )
        .unwrap_err();
        assert!(
            refused.contains("198.18.0.0/16 and 198.19.0.0/17"),
            "{refused}"
        );
        assert!(
            plan(
                &other,
                "host-3",
                None,
                None,
                (Panic::Reboot, GpuIsolation::On),
                &linux(),
                &settings(Flags::default())
            )
            .is_ok()
        );
    }

    /// A cluster upgraded in place from v0.1.0 keeps K3s's default networks, as `l8s node token`
    /// reads them from its Node and its `kubernetes` `ServiceCIDR`.
    #[test]
    fn ufw_refuses_a_cluster_upgraded_in_place_on_k3s_s_default_networks() {
        let node: Node =
            serde_json::from_value(serde_json::json!({"spec": {"podCIDRs": ["10.42.0.0/24"]}}))
                .unwrap();
        let services: ServiceCIDR = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "kubernetes"},
            "spec": {"cidrs": ["10.43.0.0/16"]}
        }))
        .unwrap();
        let upgraded = JoinToken {
            on_k3s_networks: on_k3s_networks(&[node], &services),
            ..token()
        };
        let refused = plan(
            &upgraded,
            "host-2",
            None,
            Some("192.168.1.0/24"),
            (Panic::Reboot, GpuIsolation::On),
            &linux(),
            &settings(Flags::default()),
        )
        .unwrap_err();
        assert_eq!(
            refused,
            "this cluster's pods or Services take addresses outside 198.18.0.0/16 and 198.19.0.0/17, the networks l8s install and the several-hosts playbook give K3s, and the only ones l8s join lets through ufw: with ufw off, l8s join changes no rules, and you let the cluster's networks and K3s's ports through yourself"
        );
        assert!(
            plan(
                &upgraded,
                "host-2",
                None,
                None,
                (Panic::Reboot, GpuIsolation::On),
                &linux(),
                &settings(Flags::default())
            )
            .is_ok()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_lan_is_the_network_of_the_address_this_host_reaches_the_server_from() {
        assert_eq!(lan("127.0.0.1"), Ok("127.0.0.0/8".to_owned()));
        assert_eq!(lan("localhost"), Ok("127.0.0.0/8".to_owned()));
        assert!(lan("[::1]").unwrap_err().contains("IPv4"));
        assert!(lan("192.0.2.1").is_err());
    }

    #[test]
    fn the_registry_s_configuration_is_the_playbook_s_for_the_server_s_registry() {
        let plan = plan(
            &token(),
            "host-2",
            None,
            None,
            (Panic::Reboot, GpuIsolation::On),
            &linux(),
            &settings(Flags::default()),
        )
        .unwrap();
        let written = plan
            .0
            .iter()
            .find_map(|step| match step {
                Step::Run(Run {
                    argv,
                    stdin: Some(Input::Bytes { bytes, .. }),
                    ..
                }) if argv.last().map(String::as_str) == Some(REGISTRIES) => {
                    Some(String::from_utf8(bytes.clone()).unwrap())
                }
                _ => None,
            })
            .unwrap();
        let playbook = include_str!("../../../docs/playbooks/several-hosts.md")
            .replace('\r', "")
            .replace("$server:30500", "server.example.lan:30500")
            .replace("\n   ", "\n");
        assert!(playbook.contains(&written), "{written}");
        assert_eq!(registry_of(&written).unwrap(), "server.example.lan:30500");
    }

    #[test]
    fn the_server_s_registry_is_the_one_its_registries_yaml_trusts_with_the_ca() {
        let refused = registry_of("mirrors:\n  \"*\":\n").unwrap_err();
        assert!(refused.contains("step 2"), "{refused}");
        let other = "configs:\n  \"a:5000\":\n    tls:\n      ca_file: /etc/ssl/a.crt\n  \"b:30500\":\n    tls:\n      ca_file: /etc/rancher/k3s/l8s-registry-ca.crt\n  \"c:443\":\n";
        assert_eq!(registry_of(other).unwrap(), "b:30500");
        // l8s reads only strings from registries.yaml, so the quoted and plain booleans and numbers
        // K3s's own fields take, in configs and mirrors, pass through serde-saphyr 3 as they are.
        let typed = "mirrors:\n  \"b:30500\":\n    endpoint: [\"https://b:30500\"]\nconfigs:\n  \"b:30500\":\n    tls:\n      ca_file: \"/etc/rancher/k3s/l8s-registry-ca.crt\"\n      insecure_skip_verify: \"false\"\n    auth:\n      timeout: \"30\"\n  \"c:443\":\n    tls:\n      insecure_skip_verify: false\n";
        assert_eq!(registry_of(typed).unwrap(), "b:30500");
    }

    #[test]
    fn windows_and_a_host_with_k3s_are_refused() {
        let windows = NewHost {
            os: Os::Windows,
            ..linux()
        };
        let refused = windows.check("host-2", None).unwrap_err();
        golden("join-windows", &format!("{refused}\n"));
        let k3s = NewHost {
            k3s: true,
            ..linux()
        };
        let refused = k3s.check("host-2", None).unwrap_err();
        assert!(refused.contains("k3s-agent-uninstall.sh"), "{refused}");
    }

    #[test]
    fn what_root_would_take_as_it_is_is_refused() {
        for name in [
            "Host-2",
            "host 2",
            "-host",
            "host_2",
            "",
            "a;b",
            &"a".repeat(64),
        ] {
            assert!(linux().check(name, None).is_err(), "{name}");
        }
        assert_eq!(linux().check("host-2.lab", Some("192.168.1.10")), Ok(()));
        assert!(linux().check("host-2", Some("ntp; reboot")).is_err());
        let with = |field: &str, value: &str| {
            let mut json = serde_json::to_value(token()).unwrap();
            json[field] = serde_json::json!(value);
            JoinToken::parse(&json.to_string())
        };
        for refused in [
            "server.example.lan",
            "server example:30500",
            "server.example.lan:99999",
            "server.example.lan:0",
            "server.example.lan:+80",
            "server.example.lan:",
            "[::::]:30500",
            "[fd00::1:30500",
            "fd00::1:30500",
        ] {
            assert!(with("registry", refused).is_err(), "{refused}");
        }
        for taken in [
            "server.example.lan:65535",
            "192.168.1.10:30500",
            "[fd00::1]:30500",
        ] {
            assert!(with("registry", taken).is_ok(), "{taken}");
        }
        assert!(with("k3s", "v1.37.2").is_err());
        assert!(with("k3s", "v1.37.2+k3s1; reboot").is_err());
        let hash = "0a".repeat(32);
        for refused in [
            "K10abc::def".to_owned(),
            format!("K10{hash}::a b"),
            format!("K10{hash}::not-a-token"),
            format!("K10{hash}::server:0123456789abcdef"),
            format!("K10{hash}::ABCDEF.0123456789abcdef"),
            format!("K10{hash}::abcde.0123456789abcdef"),
            format!("K10{hash}::abcdef.0123456789abcdef0"),
            format!("K10{hash}::abcdef_0123456789abcdef"),
            format!("K10{}::abcdef.0123456789abcdef", "0A".repeat(32)),
            "abcdef.0123456789abcdef".to_owned(),
        ] {
            assert!(with("token", &refused).is_err(), "{refused}");
        }
        assert!(with("registryCa", "not a certificate").is_err());
        let key = format!("{CA}{}", include_str!("../tests/fixtures/gateway.key"));
        assert!(
            with("registryCa", &key)
                .err()
                .unwrap()
                .contains("private key")
        );
        assert!(JoinToken::parse("{\"registry\": \"a:1\", \"extra\": 1}").is_err());
    }

    #[test]
    fn a_token_lasts_whole_seconds_and_k3s_gets_them_in_seconds() {
        assert!(ttl("0s").is_err());
        assert!(ttl("1.5s").is_err());
        let create = token_command(Path::new("/home/alice/.kube/config"), ttl("30m").unwrap());
        assert_eq!(
            create.to_string(),
            "k3s token create --ttl 1800s --description 'l8s join' --kubeconfig /home/alice/.kube/config"
        );
    }

    #[test]
    fn k3s_reads_the_kubeconfig_l8s_reads_not_its_own_k3s_yaml() {
        let home = Some(Path::new("/home/alice"));
        let given = settings(Flags {
            kubeconfig: Some(PathBuf::from("/home/alice/.config/l8s/kubeconfig")),
            ..Flags::default()
        });
        let env = |paths: &str| Some(OsStr::new(paths).to_owned());
        assert_eq!(
            one_kubeconfig(&given, env("/home/alice/kind.yaml").as_deref(), home),
            Ok(PathBuf::from("/home/alice/.config/l8s/kubeconfig"))
        );
        let unset = settings(Flags::default());
        assert_eq!(
            one_kubeconfig(&unset, env("/home/alice/kind.yaml").as_deref(), home),
            Ok(PathBuf::from("/home/alice/kind.yaml"))
        );
        for kubeconfig in [None, env("")] {
            assert_eq!(
                one_kubeconfig(&unset, kubeconfig.as_deref(), home),
                Ok(PathBuf::from("/home/alice/.kube/config"))
            );
        }
        assert!(one_kubeconfig(&unset, None, None).is_err());
        let several = std::env::join_paths(["/home/alice/a.yaml", "/home/alice/b.yaml"]).unwrap();
        let refused = one_kubeconfig(&unset, Some(&several), home).unwrap_err();
        assert!(refused.contains("--kubeconfig"), "{refused}");
        let context = settings(Flags {
            context: Some("other".to_owned()),
            ..Flags::default()
        });
        assert!(one_kubeconfig(&context, None, home).is_err());
    }
}
