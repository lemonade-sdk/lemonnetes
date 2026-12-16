//! `l8s install`: K3s, AMD's GPU device plugin, and the chart on Linux; Rancher Desktop and the
//! chart on Windows.

use std::fmt;
use std::fs;
use std::io::{ErrorKind, IsTerminal};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use k8s_openapi::api::core::v1::{Node, Secret};
use k8s_openapi::api::networking::v1::ServiceCIDR;
use kube::Api;
use kube::api::ListParams;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::{Chart, File, OPERATORS, RELEASE_VERSION, Settings};
use crate::models;
use crate::plan::{Input, Kube, Plan, Run, Step};
use crate::registry::{CA_CERT, Existing, REGISTRY_CA, REGISTRY_PORT, registries_steps};
use crate::status;

pub const K3S_VERSION: &str = "v1.37.2+k3s1";
/// K3s's install script at `K3S_VERSION`'s tag.
pub const K3S_INSTALL_SH_SHA256: &str =
    "ed01f89fd977bf20ac1516bbebf8370bf3ddbaa55dac8aba610956a4c78cc00b";
pub const K3S_IMAGES: &str = "/var/lib/rancher/k3s/agent/images";
pub const K3S_KUBECONFIG: &str = "/etc/rancher/k3s/k3s.yaml";
/// The K3s server's data, there once it has run, and its datastore, which `k3s-uninstall.sh` removes
/// with the cluster.
pub const K3S_SERVER: &str = "/var/lib/rancher/k3s/server";
/// A PID cap per pod, so a fork bomb in an agent or a sandbox can't take the host's PIDs.
pub const K3S_PID_CAP: &str = "pod-max-pids=4096";
/// The pods' and Services' networks, in 198.18.0.0/15, which RFC 2544 reserves for benchmarking: no
/// VPN or Wi-Fi hands a client an address there, so no client's replies take the host's route to them.
pub const K3S_NETWORKS: &str =
    "--cluster-cidr=198.18.0.0/16 --service-cidr=198.19.0.0/17 --cluster-dns=198.19.0.10";
/// The Kubernetes Rancher Desktop runs, as CI tests it.
pub const RANCHER_DESKTOP_KUBERNETES: &str = "1.37.1";
pub const RANCHER_DESKTOP_ENGINE: &str = "containerd";
pub const RANCHER_DESKTOP_CONTEXT: &str = "rancher-desktop";
/// How long Rancher Desktop may take to start, as CI allows it; its start can hang on Windows.
pub const RANCHER_DESKTOP_START: Duration = Duration::from_mins(6);
const DEVICE_PLUGIN_VERSION: &str = "0.22.0";
/// The device plugin's chart archive at `DEVICE_PLUGIN_VERSION`, as its Helm repository's index
/// lists it.
const DEVICE_PLUGIN_CHART_SHA256: &str =
    "791ada88f09b5159ad89f2c006b61079d075d020f924cafd5fe3e31712232695";
const DEVICE_PLUGIN_IMAGE_TAG: &str =
    "1.31.0.9@sha256:26212c665aab415019cfca7a7f1a5c495a306c1e1e03c88f67dfcfda8e81b6e5";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Linux,
    Windows,
    Other,
}

impl Os {
    pub const fn this() -> Self {
        if cfg!(target_os = "linux") {
            Os::Linux
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Other
        }
    }
}

/// What the plan depends on about this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub os: Os,
    /// Who keys are issued as, in `l8s:operators`.
    pub login: String,
    /// The group that may open the GPU's device files.
    pub render_gid: Option<u32>,
    /// The GPU memory engines may take, in MiB, for the chart's `gpuMemoryMiB`.
    pub gpu_memory_mib: Option<u64>,
    /// The address other hosts reach this one at, where l8s installs K3s: its route's source.
    pub address: Option<String>,
    /// K3s's registries.yaml here, where l8s installs K3s, which l8s adds its entries to.
    pub registries: Existing,
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    pub models: Vec<String>,
    pub cpu: bool,
    pub no_k3s: bool,
    pub gateway_image: Option<String>,
    pub image_archive: Option<PathBuf>,
    /// The groups that may open the GPU's device files on the cluster's node.
    pub device_groups: Vec<u32>,
    /// Values files for the chart, in Helm's order.
    pub values: Vec<PathBuf>,
    /// Lets an upgrade with `values` remove models and engines the release has.
    pub allow_removal: bool,
    /// The registry's host, as other hosts reach the K3s server, in place of its address.
    pub registry_host: Option<String>,
    /// The host kind the K3s server takes when values first give a one-host install `hostKinds`.
    pub server_kind: Option<String>,
    /// Run as several hosts, this one the first, from a fresh install, or from now on.
    pub several_hosts: SeveralHosts,
}

/// Whether `l8s install` runs as several hosts, and whether it asks before switching an install that
/// serves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SeveralHosts {
    #[default]
    No,
    Ask,
    Yes,
}

impl Options {
    /// Whether this `l8s install` asks for nothing but what hosts need: no models, devices, CPU,
    /// or images, which only a full install sets.
    fn serves_hosts_alone(&self) -> bool {
        self.models.is_empty()
            && !self.cpu
            && self.gateway_image.is_none()
            && self.image_archive.is_none()
            && self.device_groups.is_empty()
    }

    /// Installs Lemonnetes, or upgrades its release with `values` alone, or with `dry_run`, prints how.
    pub async fn run(&self, settings: &Settings, dry_run: bool) -> Result<(), String> {
        let k3s_server = Path::new(K3S_SERVER);
        // A plain install on a stopped K3s or Rancher Desktop goes on to the steps that start it.
        let bootstrap =
            !self.no_k3s && self.values.is_empty() && self.several_hosts == SeveralHosts::No;
        let existing =
            self.serves_hosts_alone() && on_release(self, settings, k3s_server, bootstrap)?;
        let hosts = existing && crate::grow::hosts_in_play(self, settings)?;
        if hosts
            && self.values.is_empty()
            && self.several_hosts == SeveralHosts::No
            && crate::grow::runs_on_hosts(settings)?
            && crate::grow::grow(self, settings).await?.is_none()
        {
            // Hosts as they are, from their labels, as after a host is removed.
            let plan = upgrade_with(settings, RELEASE_VERSION, std::iter::empty::<String>())?;
            if dry_run {
                print!("{plan}");
                return Ok(());
            }
            check_helm(&settings.helm)?;
            plan.run(settings).await?;
            eprintln!(
                "l8s: upgraded {} for its hosts as they are.",
                settings.release
            );
            return Ok(());
        }
        if hosts && let Some(grow) = crate::grow::grow(self, settings).await? {
            // Hosts that joined, labeled and served on, with nothing else to install.
            announce(&grow);
            if grow.switch && self.several_hosts != SeveralHosts::No && !dry_run {
                confirm(self.several_hosts == SeveralHosts::Yes)?;
            }
            let plan = crate::grow::plan(&grow, self, settings, RELEASE_VERSION)?;
            if dry_run {
                print!("{plan}");
                return Ok(());
            }
            check_helm(&settings.helm)?;
            plan.run(settings).await?;
            eprintln!("l8s: serving on {}.", hosts_of(&grow));
            return Ok(());
        }
        if upgrades(self, settings, k3s_server)? {
            check_helm(&settings.helm)?;
            let plan = upgrade(self, settings, RELEASE_VERSION)?;
            if self.values.is_empty() {
                eprintln!(
                    "l8s: {} already runs as several hosts, so there's nothing to switch.",
                    settings.release
                );
                return Ok(());
            }
            let plan = Removals::of(&plan, settings)?.allowed(plan, self.allow_removal)?;
            if dry_run {
                print!("{plan}");
                return Ok(());
            }
            plan.run(settings).await?;
            eprintln!("l8s: upgraded {} with the values given.", settings.release);
            return Ok(());
        }
        let (plan, installed) = plan(
            &Host::this(self, Path::new("/sys"))?,
            self,
            settings,
            RELEASE_VERSION,
        )?;
        if dry_run {
            print!("{plan}");
            if self.several_hosts != SeveralHosts::No {
                println!(
                    "\nThen, once it serves, l8s switches it to several hosts, this host the first, as l8s install --several-hosts does on an install that runs on one host."
                );
            }
            return Ok(());
        }
        check_helm(&installed.helm)?;
        if Os::this() == Os::Linux && !self.no_k3s && Path::new(K3S_SERVER).exists() {
            eprintln!(
                "l8s: K3s already runs here, so its installer restarts its server, which also reads the registry's configuration for hosts that join later: Kubernetes's API pauses while it restarts, and running pods keep serving."
            );
        }
        plan.run(&installed).await?;
        if self.several_hosts != SeveralHosts::No
            && let Some(grow) = crate::grow::grow(self, &installed).await?
        {
            announce(&grow);
            crate::grow::plan(&grow, self, &installed, RELEASE_VERSION)?
                .run(&installed)
                .await?;
        }
        eprintln!(
            "l8s: installed. Add a person with l8s user add <name>, give that person a key with l8s key create --user <name>, and connect apps with l8s env."
        );
        Ok(())
    }
}

/// The hosts `grow` labels, as l8s names them when they serve.
fn hosts_of(grow: &crate::grow::Grow) -> String {
    grow.labels
        .iter()
        .map(|(node, kind)| format!("{node}, a host of kind {kind}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Says what serving on hosts does: labeling joined hosts with their kinds, and on a one-host
/// install, switching it to several, with where its requests pause.
pub fn announce(grow: &crate::grow::Grow) {
    if !grow.switch {
        eprintln!(
            "l8s: labeling the hosts that joined, by their hardware's kinds, and upgrading to serve on them: {}. Hosts already serving pause nothing.",
            hosts_of(grow)
        );
        return;
    }
    eprintln!(
        "l8s: {server} serves alone, so l8s upgrades twice to run it as several hosts: first with the registry on {server}, then with {server} a host of kind {kind}{tags}. Requests pause twice, while the first upgrade restarts its Lemonade, as every one-host upgrade does, and while its host's own Lemonade loads its models{rocm}. Hosts that join after that join with no pause.",
        server = grow.server,
        kind = grow.kind,
        tags = if grow.server_tags.is_empty() {
            String::new()
        } else {
            format!(
                ", trusted for {}, whose engines it serves now",
                grow.server_tags.join(", ")
            )
        },
        rocm = if grow.rocm {
            ", after its ROCm build, which needs its GPU"
        } else {
            ""
        }
    );
}

/// Asks on the terminal before switching an install that serves to several hosts, unless `yes`.
fn confirm(yes: bool) -> Result<(), String> {
    if yes {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        return Err("l8s install --several-hosts pauses requests, as it says above: pass --yes to switch without asking".to_owned());
    }
    eprint!("Switch now? [y/N] ");
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    if matches!(answer.trim(), "y" | "Y" | "yes") {
        Ok(())
    } else {
        Err("not switched".to_owned())
    }
}

impl Host {
    /// This host, checked for what the install needs, with its GPU memory from `sysfs`.
    pub fn this(options: &Options, sysfs: &Path) -> Result<Self, String> {
        let os = Os::this();
        let variable = if os == Os::Windows {
            "USERNAME"
        } else {
            "USER"
        };
        let login = std::env::var(variable)
            .map_err(|_| format!("can't tell who you are: set {variable}"))?;
        let local_gpu = os == Os::Linux && !options.cpu && !options.no_k3s;
        if os == Os::Linux && !options.no_k3s {
            check_ptrace_scope()?;
        }
        let render_gid = if local_gpu && options.device_groups.is_empty() {
            Some(render_gid()?)
        } else {
            None
        };
        let address = if os == Os::Linux && !options.no_k3s && options.registry_host.is_none() {
            Some(route_source()?)
        } else {
            None
        };
        let registries = if os == Os::Linux && !options.no_k3s {
            Existing::this()?
        } else {
            Existing::default()
        };
        Ok(Self {
            os,
            login,
            render_gid,
            gpu_memory_mib: local_gpu
                .then(|| crate::live::gpu_memory_mib(sysfs))
                .flatten(),
            address,
            registries,
        })
    }
}

/// Rancher Desktop's settings: `rdctl list-settings`'s while it runs, else those it keeps in
/// `%LOCALAPPDATA%`, else none, before it first starts.
pub fn rancher_desktop_settings() -> Result<Option<Value>, String> {
    let listed = Command::new("rdctl")
        .arg("list-settings")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    if let Ok(output) = listed
        && output.status.success()
    {
        return serde_json::from_slice(&output.stdout)
            .map(Some)
            .map_err(|e| format!("rdctl list-settings: {e}"));
    }
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return Ok(None);
    };
    let path = Path::new(&local).join("rancher-desktop/settings.json");
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Refuses to start Rancher Desktop at settings that change its Kubernetes, which can remove its
/// workloads, or its container engine.
pub fn check_rancher_desktop(settings: Option<&Value>) -> Result<(), String> {
    let Some(settings) = settings else {
        return Ok(());
    };
    // Rancher Desktop's own defaults fill a settings.json that lacks them.
    let engine = settings
        .pointer("/containerEngine/name")
        .and_then(Value::as_str)
        .unwrap_or("moby");
    let on = settings
        .pointer("/kubernetes/enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let version = settings
        .pointer("/kubernetes/version")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut changes = Vec::new();
    if engine != RANCHER_DESKTOP_ENGINE {
        changes.push(format!(
            "its container engine from {engine} to {RANCHER_DESKTOP_ENGINE}"
        ));
    }
    if on && !version.is_empty() && version != RANCHER_DESKTOP_KUBERNETES {
        changes.push(format!(
            "its Kubernetes from {version} to {RANCHER_DESKTOP_KUBERNETES}, which can remove what runs there"
        ));
    }
    if changes.is_empty() {
        return Ok(());
    }
    Err(format!(
        "l8s install would change Rancher Desktop's settings: {}. To let it, set them yourself, with rdctl set --kubernetes.version={RANCHER_DESKTOP_KUBERNETES} --container-engine.name={RANCHER_DESKTOP_ENGINE} or in its Preferences, and run l8s install again; to install on Rancher Desktop's Kubernetes as it is, run l8s install --no-k3s --cpu",
        changes.join(", and ")
    ))
}

/// Refuses an install whose Helm doesn't run, before any step changes the host: K3s and Rancher
/// Desktop bring none of their own.
pub fn check_helm(helm: &Path) -> Result<(), String> {
    match Command::new(helm).arg("version").output() {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(format!(
            "{} version failed: {}",
            helm.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Err(e) => Err(format!(
            "l8s install runs Helm, and {} doesn't start ({e}): install Helm, as https://helm.sh/docs/intro/install/ says, or name it with --helm or L8S_HELM",
            helm.display()
        )),
    }
}

/// Refuses a host where `kernel.yama.ptrace_scope` is 0, where Lemonade's pod won't start.
pub fn check_ptrace_scope() -> Result<(), String> {
    let scope = fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope").unwrap_or_default();
    if scope.trim() == "0" {
        return Err("kernel.yama.ptrace_scope is 0, so an engine could read another engine's memory, and Lemonade's pod won't start: set it to 1 with sudo sysctl kernel.yama.ptrace_scope=1, and in /etc/sysctl.d to keep it".to_owned());
    }
    Ok(())
}

/// The network `K3S_NETWORKS` gives `flag`, such as `--cluster-cidr`.
pub fn k3s_network(flag: &str) -> &'static str {
    K3S_NETWORKS
        .split(' ')
        .find_map(|given| given.strip_prefix(flag)?.strip_prefix('='))
        .unwrap_or_default()
}

/// Whether `text`, an IPv4 address or `address/prefix`, lies in the IPv4 `range`, such as
/// `198.18.0.0/16`.
pub fn within(text: &str, range: &str) -> bool {
    let parse = |text: &str| -> Option<(u32, u32)> {
        let (address, prefix) = text.split_once('/').unwrap_or((text, "32"));
        let prefix = prefix.parse::<u32>().ok().filter(|p| *p <= 32)?;
        Some((u32::from(address.parse::<Ipv4Addr>().ok()?), prefix))
    };
    let (Some((address, prefix)), Some((network, length))) = (parse(text), parse(range)) else {
        return false;
    };
    let mask = u32::MAX.checked_shl(32 - length).unwrap_or(0);
    prefix >= length && address & mask == network
}

/// Whether every pod network of `nodes` and every network of `services`, the cluster's `ServiceCIDR`,
/// lies in `K3S_NETWORKS`'s.
pub fn on_k3s_networks(nodes: &[Node], services: &ServiceCIDR) -> bool {
    let services: Vec<&String> = services
        .spec
        .iter()
        .flat_map(|spec| spec.cidrs.iter().flatten())
        .collect();
    !services.is_empty()
        && services
            .iter()
            .all(|range| within(range, k3s_network("--service-cidr")))
        && nodes
            .iter()
            .flat_map(|node| {
                node.spec
                    .iter()
                    .flat_map(|spec| spec.pod_cidrs.iter().flatten())
            })
            .all(|range| within(range, k3s_network("--cluster-cidr")))
}

/// Refuses to install K3s where a cluster already answers at `installed`'s kubeconfig with pods or
/// Services outside `K3S_NETWORKS`'s networks, since K3s's installer would restart it on networks
/// it can't move to.
pub async fn check_k3s_networks(installed: &Settings) -> Result<(), String> {
    let Some(path) = installed.kubeconfig.as_ref().filter(|path| path.exists()) else {
        return Ok(());
    };
    let client = installed.client(false).await?;
    let nodes = match Api::<Node>::all(client.clone())
        .list(&ListParams::default())
        .await
    {
        Ok(nodes) => nodes.items,
        Err(e @ kube::Error::Api(_)) => return Err(format!("listing Nodes: {e}")),
        Err(_) => return Ok(()),
    };
    let services = Api::<ServiceCIDR>::all(client)
        .get("kubernetes")
        .await
        .map_err(|e| format!("reading ServiceCIDR kubernetes: {e}"))?;
    if on_k3s_networks(&nodes, &services) {
        return Ok(());
    }
    Err(format!(
        "the cluster at {} puts pods or Services outside {} and {}, the networks l8s install gives K3s, which can't move a cluster's: to install on it as it is, run l8s install --no-k3s; to move it, remove K3s and all it runs with sudo k3s-uninstall.sh, and run l8s install again",
        path.display(),
        k3s_network("--cluster-cidr"),
        k3s_network("--service-cidr")
    ))
}

/// This host's IPv4 address on its default route, as iproute2's `ip` reads it: where other hosts
/// reach the K3s server and its registry.
fn route_source() -> Result<String, String> {
    let output = Command::new("ip")
        .args(["-j", "-4", "route", "get", "192.0.2.1"])
        .output()
        .map_err(|e| {
            format!("ip, from iproute2, which l8s install reads this host's address with: {e}")
        })?;
    let routes: Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
    routes
        .pointer("/0/prefsrc")
        .and_then(Value::as_str)
        .filter(|_| output.status.success())
        .map(str::to_owned)
        .ok_or_else(|| "this host has no IPv4 default route, so l8s can't tell the address other hosts reach it at: name it with --registry-host".to_owned())
}

pub fn render_gid() -> Result<u32, String> {
    let output = Command::new("getent")
        .args(["group", "render"])
        .output()
        .map_err(|e| format!("getent: {e}"))?;
    String::from_utf8_lossy(&output.stdout)
        .split(':')
        .nth(2)
        .and_then(|gid| gid.trim().parse().ok())
        .ok_or_else(|| {
            "this host has no render group to open the GPU with; pass --cpu to run on the CPU"
                .to_owned()
        })
}

/// The install's steps, and the settings they install for, which reach the cluster through
/// the kubeconfig the steps leave; `settings` gives the namespace, release, chart, and cluster,
/// and `version` the release this l8s was built for, if any.
pub fn plan(
    host: &Host,
    options: &Options,
    settings: &Settings,
    version: Option<&str>,
) -> Result<(Plan, Settings), String> {
    let mut chosen = settings.chart(version)?;
    if Path::new(&chosen.reference).exists() {
        chosen.reference = std::path::absolute(&chosen.reference)
            .map_err(|e| format!("{}: {e}", chosen.reference))?
            .display()
            .to_string();
    }
    let Chart {
        reference: chart,
        version: chart_version,
        named,
    } = chosen;
    let k3s = !options.no_k3s && host.os == Os::Linux;
    let rancher_desktop = !options.no_k3s && host.os == Os::Windows;
    if host.os == Os::Other && !options.no_k3s {
        return Err("l8s installs K3s on Linux and Rancher Desktop on Windows; here, pass --no-k3s to install on the cluster your kubeconfig reaches".to_owned());
    }
    if options.image_archive.is_some() && !k3s {
        return Err("--image-archive loads an image into the K3s l8s installs on Linux; load it into your cluster yourself, as CONTRIBUTING's Run it from a clone shows".to_owned());
    }
    let cpu = options.cpu || rancher_desktop;
    let mut steps = Vec::new();
    let kubeconfig = settings
        .kubeconfig
        .as_ref()
        .map(std::path::absolute)
        .transpose()
        .map_err(|e| format!("the kubeconfig's path: {e}"))?;
    let mut file = File {
        kubeconfig,
        context: settings.context.clone(),
        namespace: Some(settings.namespace.clone()),
        release: Some(settings.release.clone()),
        chart: named.then(|| chart.clone()),
        chart_version: settings.chart_version.clone(),
        as_user: Some(host.login.clone()),
        as_groups: vec![OPERATORS.to_owned()],
        ..settings.file.clone()
    };
    if k3s {
        steps.push(Step::K3sNetworks);
        steps.extend(k3s_steps(
            settings,
            K3S_VERSION,
            before_k3s(host, options, settings)?,
            // A K3s of the same version restarts only when forced, and its containerd reads
            // registries.yaml only as it starts.
            &[
                format!(
                    "INSTALL_K3S_EXEC=--disable=traefik --secrets-encryption --flannel-backend=wireguard-native --embedded-registry --kubelet-arg={K3S_PID_CAP} {K3S_NETWORKS}"
                ),
                "INSTALL_K3S_FORCE_RESTART=true".to_owned(),
            ],
            None,
        ));
        let kubeconfig = settings.dirs.config.join("kubeconfig");
        let mut copy = Run::root(["cat", K3S_KUBECONFIG]);
        copy.stdout = Some(kubeconfig.clone());
        steps.push(Step::Run(copy));
        file.kubeconfig = Some(kubeconfig);
        file.context = None;
        steps.push(Step::Kube(Kube::EnableLb));
    }
    if rancher_desktop {
        steps.extend(rancher_desktop_steps(settings));
        file.context = Some(RANCHER_DESKTOP_CONTEXT.to_owned());
    }
    steps.push(Step::Write {
        path: settings.dirs.file(),
        file: Box::new(file.clone()),
    });
    let installed = Settings {
        kubeconfig: file.kubeconfig.clone(),
        context: file.context.clone(),
        chart: Some(chart.clone()),
        chart_version,
        file: file.clone(),
        ..settings.clone()
    };
    steps.extend(chart_steps(
        &installed,
        chart,
        options,
        (!cpu).then(|| {
            if options.device_groups.is_empty() {
                host.render_gid.filter(|_| k3s).into_iter().collect()
            } else {
                options.device_groups.clone()
            }
        }),
        host.gpu_memory_mib.filter(|_| k3s && !cpu),
    ));
    Ok((Plan(steps), installed))
}

/// Before K3s starts on its server: the registry's CA, made unless it's there, and K3s's
/// registries.yaml naming the registry at `options.registry_host` or `host`'s address, so a later
/// join needs no restart of the server; then the image archive for K3s to import, if any.
fn before_k3s(host: &Host, options: &Options, settings: &Settings) -> Result<Vec<Step>, String> {
    let registry = format!(
        "{}:{REGISTRY_PORT}",
        options
            .registry_host
            .as_deref()
            .or(host.address.as_deref())
            .ok_or("no address for the registry: name it with --registry-host")?
    );
    let mut ca = Run::root(["install", "-D", "-m", "0644", "/dev/stdin", REGISTRY_CA]);
    ca.stdin = Some(Input::File(settings.dirs.config.join(CA_CERT)));
    let mut steps = vec![
        Step::RegistryCa(settings.dirs.config.clone()),
        Step::Run(ca),
    ];
    steps.extend(registries_steps(&host.registries, &registry)?);
    if let Some(archive) = &options.image_archive {
        let mut import = Run::root([
            "install",
            "-D",
            "-m",
            "0600",
            "/dev/stdin",
            &format!("{K3S_IMAGES}/l8s-gateway.tar"),
        ]);
        import.stdin = Some(Input::File(archive.clone()));
        steps.push(Step::Run(import));
    }
    Ok(steps)
}

/// AMD's GPU device plugin, its chart and image at their pins, in kube-system on the cluster
/// `installed` reaches.
pub fn device_plugin_steps(installed: &Settings) -> Vec<Step> {
    let archive = installed
        .dirs
        .cache
        .join(format!("amd-gpu-{DEVICE_PLUGIN_VERSION}.tgz"));
    vec![
        Step::Run(Run::new([
            "curl".to_owned(),
            "-fsSL".to_owned(),
            "--create-dirs".to_owned(),
            "-o".to_owned(),
            archive.display().to_string(),
            format!(
                "https://github.com/ROCm/k8s-device-plugin/releases/download/amd-gpu-helm-{DEVICE_PLUGIN_VERSION}/amd-gpu-{DEVICE_PLUGIN_VERSION}.tgz"
            ),
        ])),
        Step::Check {
            path: archive.clone(),
            sha256: DEVICE_PLUGIN_CHART_SHA256,
        },
        Step::Helm(helm(
            installed,
            [
                "upgrade".to_owned(),
                "--install".to_owned(),
                "amd-gpu".to_owned(),
                archive.display().to_string(),
                "--set".to_owned(),
                format!("dp.image.tag={DEVICE_PLUGIN_IMAGE_TAG}"),
            ],
            "kube-system",
        )),
    ]
}

/// With `device_groups`, the device plugin and Lemonade on the GPU, else on the CPU, and the
/// chart, on the cluster `installed` reaches; empty groups keep the release's own, and on the GPU,
/// the release's `devices` and `backend` stay, such as a GPU named by product, else the chart's.
/// `gpu_memory_mib` is the GPU memory the chart checks the engines against.
fn chart_steps(
    installed: &Settings,
    chart: String,
    options: &Options,
    device_groups: Option<Vec<u32>>,
    gpu_memory_mib: Option<u64>,
) -> Vec<Step> {
    let mut steps = Vec::new();
    steps.push(Step::Kube(Kube::WaitNode));
    if device_groups.is_some() {
        steps.extend(device_plugin_steps(installed));
    }
    steps.extend(crd_steps(
        installed,
        &chart,
        installed.chart_version.as_ref(),
    ));
    steps.push(Step::Kube(Kube::Namespace(installed.namespace.clone())));
    let mut chart_args = vec![
        "upgrade".to_owned(),
        "--install".to_owned(),
        installed.release.clone(),
        chart,
    ];
    if let Some(version) = &installed.chart_version {
        chart_args.extend(["--version".to_owned(), version.clone()]);
    }
    chart_args.extend(
        ["--reset-then-reuse-values", "--timeout", "30m"]
            .into_iter()
            .map(str::to_owned),
    );
    let mut set = |key: &str, value: serde_json::Value| {
        chart_args.extend(["--set-json".to_owned(), format!("{key}={value}")]);
    };
    if !options.models.is_empty() {
        set("models", json!(options.models));
    }
    if let Some(image) = &options.gateway_image {
        set("gateway.image", json!(image));
    }
    if let Some(groups) = device_groups {
        if !groups.is_empty() {
            set("deviceGroups", json!(groups));
        }
        if let Some(mib) = gpu_memory_mib {
            set("gpuMemoryMiB", json!(mib));
        }
    } else {
        set("devices", json!({"amd.com/gpu": 0}));
        set("backend", json!("cpu"));
    }
    chart_args.extend(
        options
            .values
            .iter()
            .flat_map(|file| ["-f".to_owned(), file.display().to_string()]),
    );
    steps.push(Step::Helm(helm(
        installed,
        chart_args,
        &installed.namespace,
    )));
    steps.extend(rollout_steps(installed));
    steps
}

/// Waits for each Lemonade, then the gateway, if the release has one, then its engines, which
/// register once Lemonade's pod has their memory.
fn rollout_steps(installed: &Settings) -> [Step; 3] {
    [
        Step::Kube(Kube::Lemonades {
            namespace: installed.namespace.clone(),
            selector: installed.selector("lemonade"),
        }),
        Step::Kube(Kube::Rollout {
            namespace: installed.namespace.clone(),
            deployment: format!("{}-gateway", installed.release),
        }),
        Step::Kube(Kube::Engines {
            namespace: installed.namespace.clone(),
            selector: installed.selector("lemonade"),
        }),
    ]
}

/// The chart's custom resource definitions, applied before an install or upgrade, since Helm
/// installs them only on a first install.
fn crd_steps(installed: &Settings, chart: &str, version: Option<&String>) -> [Step; 2] {
    let crds = installed.dirs.cache.join("crds.yaml");
    let mut show = vec!["show".to_owned(), "crds".to_owned(), chart.to_owned()];
    if let Some(version) = version {
        show.extend(["--version".to_owned(), version.clone()]);
    }
    let mut show = helm(installed, show, &installed.namespace);
    show.stdout = Some(crds.clone());
    [Step::Helm(show), Step::Kube(Kube::Crds(crds))]
}

/// Whether `l8s install --values`, or `--several-hosts`, upgrades the release in place: it
/// exists, as `on_release` finds it.
pub fn upgrades(options: &Options, settings: &Settings, k3s_server: &Path) -> Result<bool, String> {
    Ok(
        (!options.values.is_empty() || options.several_hosts != SeveralHosts::No)
            && on_release(options, settings, k3s_server, false)?,
    )
}

/// Whether the release exists on the cluster l8s installed here before, or on the one the
/// kubeconfig reaches with `--no-k3s`. On a first run, or once `k3s-uninstall.sh` removed
/// `k3s_server`, the datastore of the K3s whose kubeconfig l8s keeps, the kubeconfig's cluster
/// isn't the one the install would make, so `helm status` never runs then. With `bootstrap`, a
/// cluster Helm can't connect to counts as no release, as `found` says.
fn on_release(
    options: &Options,
    settings: &Settings,
    k3s_server: &Path,
    bootstrap: bool,
) -> Result<bool, String> {
    let uninstalled = settings.kubeconfig.as_deref()
        == Some(settings.dirs.config.join("kubeconfig").as_path())
        && !k3s_server.exists();
    Ok(
        (options.no_k3s || (settings.dirs.file().exists() && !uninstalled))
            && found(
                helm_output(settings, &["status", &settings.release]),
                bootstrap,
            )?,
    )
}

/// Upgrades the existing release with `options.values` alone, from the chart and version it
/// already uses, keeping its other settings.
pub fn upgrade(
    options: &Options,
    settings: &Settings,
    version: Option<&str>,
) -> Result<Plan, String> {
    if !options.models.is_empty()
        || options.cpu
        || options.gateway_image.is_some()
        || options.image_archive.is_some()
        || !options.device_groups.is_empty()
    {
        return Err(format!(
            "release {} exists, so l8s install --values only upgrades it with those files; give its other settings in a values file, or run l8s install without --values",
            settings.release
        ));
    }
    upgrade_with(
        settings,
        version,
        options
            .values
            .iter()
            .flat_map(|file| ["-f".to_owned(), file.display().to_string()]),
    )
}

/// Upgrades the existing release with `values`, Helm's flags that set them, from the chart and
/// version it already uses, keeping its other settings.
pub fn upgrade_with(
    settings: &Settings,
    version: Option<&str>,
    values: impl IntoIterator<Item = String>,
) -> Result<Plan, String> {
    let mut chart = settings.chart(version)?;
    if Path::new(&chart.reference).exists() {
        chart.reference = std::path::absolute(&chart.reference)
            .map_err(|e| format!("{}: {e}", chart.reference))?
            .display()
            .to_string();
    }
    let mut steps = crd_steps(settings, &chart.reference, chart.version.as_ref()).to_vec();
    // The cluster, namespace, and release upgraded, an explicit --chart, named here or already in
    // config.json, and an explicit --version stay set after this upgrade, as after an install, so
    // later commands reach the same release with the same chart, not a saved or default one.
    steps.push(Step::Write {
        path: settings.dirs.file(),
        file: Box::new(File {
            kubeconfig: settings
                .kubeconfig
                .as_ref()
                .map(std::path::absolute)
                .transpose()
                .map_err(|e| format!("the kubeconfig's path: {e}"))?,
            context: settings.context.clone(),
            namespace: Some(settings.namespace.clone()),
            release: Some(settings.release.clone()),
            chart: chart.named.then(|| chart.reference.clone()),
            chart_version: settings.chart_version.clone(),
            ..settings.file.clone()
        }),
    });
    let mut args = vec![
        "upgrade".to_owned(),
        settings.release.clone(),
        chart.reference,
    ];
    if let Some(version) = &chart.version {
        args.extend(["--version".to_owned(), version.clone()]);
    }
    args.extend(
        ["--reset-then-reuse-values", "--timeout", "30m"]
            .into_iter()
            .map(str::to_owned),
    );
    args.extend(values);
    steps.push(Step::HelmUpgrade(helm(settings, args, &settings.namespace)));
    steps.extend(rollout_steps(settings));
    Ok(Plan(steps))
}

/// An object in a release's manifest, by kind and name.
#[derive(Deserialize)]
struct ManifestObject {
    kind: Option<String>,
    metadata: Option<ManifestMetadata>,
}

#[derive(Deserialize)]
struct ManifestMetadata {
    name: Option<String>,
}

/// The models a release's values declare, and the engines its manifest serves, that an upgrade
/// removes, each by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Removals {
    pub models: Vec<String>,
    pub engines: Vec<String>,
}

impl fmt::Display for Removals {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if !self.models.is_empty() {
            parts.push(format!("models {}", self.models.join(", ")));
        }
        if !self.engines.is_empty() {
            parts.push(format!("engines {}", self.engines.join(", ")));
        }
        write!(f, "{}", parts.join(" and "))
    }
}

impl Removals {
    /// What `plan`'s upgrade removes from the release `settings` name, from the release's values
    /// and manifest, and from Helm's server-side dry run of the same upgrade.
    pub fn of(plan: &Plan, settings: &Settings) -> Result<Self, String> {
        let upgrade = plan
            .upgrade()
            .ok_or("the plan has no one helm upgrade of the release")?;
        let (program, args) = upgrade.argv.split_first().ok_or("no helm")?;
        let output = Command::new(program)
            .args(args)
            .args(["--dry-run=server", "--output", "json"])
            .output()
            .map_err(|e| format!("{program}: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "{upgrade} --dry-run=server failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let new: Value = serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("helm upgrade --dry-run=server's release: {e}"))?;
        let values = models::release_values(settings)?;
        let manifest = helm_output(settings, &["get", "manifest", &settings.release])?;
        Self::between(&settings.release, &values, &manifest, &new)
    }

    /// The models in `values` but not in `new`'s config, and the engines in `manifest` but not in
    /// `new`'s, where `new` is a Helm release as `helm upgrade --output json` prints it.
    pub fn between(
        release: &str,
        values: &Value,
        manifest: &str,
        new: &Value,
    ) -> Result<Self, String> {
        let models = |values: &Value| -> Vec<String> {
            values["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|model| model.as_str().or_else(|| model["name"].as_str()))
                .map(str::to_owned)
                .collect()
        };
        let engines = |manifest: &str| -> Result<Vec<String>, String> {
            let objects: Vec<Option<ManifestObject>> = serde_saphyr::from_multiple(manifest)
                .map_err(|e| format!("the release's manifest: {e}"))?;
            Ok(objects
                .into_iter()
                .flatten()
                .filter(|object| object.kind.as_deref() == Some("ModelDeployment"))
                .filter_map(|object| object.metadata?.name)
                // Named release-engine-hash, where the hash is of the engine's spec.
                .filter_map(|name| {
                    let engine = name.strip_prefix(&format!("{release}-"))?;
                    Some(
                        engine
                            .rsplit_once('-')
                            .map_or(engine, |(engine, _)| engine)
                            .to_owned(),
                    )
                })
                .collect())
        };
        let new_manifest = new["manifest"]
            .as_str()
            .ok_or("helm upgrade --dry-run=server printed no manifest")?;
        let kept_models = models(&new["config"]);
        let kept_engines = engines(new_manifest)?;
        let mut removed = Self {
            models: models(values)
                .into_iter()
                .filter(|model| !kept_models.contains(model))
                .collect(),
            engines: engines(manifest)?
                .into_iter()
                .filter(|engine| !kept_engines.contains(engine))
                .collect(),
        };
        removed.models.sort();
        removed.models.dedup();
        removed.engines.sort();
        removed.engines.dedup();
        Ok(removed)
    }

    /// `plan`, saying what it removes, if `allow`; otherwise refuses a plan that removes anything.
    pub fn allowed(self, plan: Plan, allow: bool) -> Result<Plan, String> {
        if self.models.is_empty() && self.engines.is_empty() {
            return Ok(plan);
        }
        if !allow {
            return Err(format!(
                "this upgrade removes {self} from the release, since a values file's models and engines replace the release's: list the ones to keep in the file too, or pass --allow-removal to remove them"
            ));
        }
        let mut steps = vec![Step::Removes(self)];
        steps.extend(plan.0);
        Ok(Plan(steps))
    }
}

/// The label l8s puts on its `helm upgrade` of a release, with a value of its own for each upgrade.
pub const ATTEMPT: &str = "l8s-attempt";

/// The release's revisions, oldest first, as `helm history` lists them, or none if it can't.
fn revisions(settings: &Settings) -> Vec<Value> {
    helm_output(settings, &["history", &settings.release, "-o", "json"])
        .ok()
        .and_then(|history| serde_json::from_str(&history).ok())
        .unwrap_or_default()
}

/// What `recover` does after a failed upgrade, from the revision the upgrade made, if any, and
/// Helm's history of the release, oldest first.
#[derive(Debug, PartialEq, Eq)]
pub enum Recovery {
    /// Helm made no revision, as when it refused the upgrade, or another operation held the
    /// release, whose revisions a rollback would cut short.
    NoRevision,
    /// The revision Helm made isn't failed, so it's no failure of this upgrade's to undo.
    NotFailed { made: i64, status: String },
    /// Another operation made a newer revision, which a rollback would undo or cut short.
    Superseded { made: i64, newer: i64 },
    /// The revision failed, and no revision ever deployed.
    NoneDeployed,
    /// The revision failed: roll back to the last that deployed.
    RollBack { to: i64 },
}

/// What to do after an upgrade whose revision is `made`, with the release's `history` as `helm
/// history` lists it.
pub fn recovery(made: Option<i64>, history: &[Value]) -> Recovery {
    let Some(made) = made else {
        return Recovery::NoRevision;
    };
    if let Some(newer) = history
        .iter()
        .filter_map(|r| r["revision"].as_i64())
        .filter(|&revision| revision > made)
        .max()
    {
        return Recovery::Superseded { made, newer };
    }
    let status = history
        .iter()
        .find(|r| r["revision"].as_i64() == Some(made))
        .and_then(|r| r["status"].as_str())
        .unwrap_or("unknown");
    if status != "failed" {
        return Recovery::NotFailed {
            made,
            status: status.to_owned(),
        };
    }
    history
        .iter()
        .rev()
        .find(|r| r["status"] == "deployed")
        .and_then(|r| r["revision"].as_i64())
        .map_or(Recovery::NoneDeployed, |to| Recovery::RollBack { to })
}

/// After an upgrade, labeled with `attempt`, failed with `failed`: why its revision's download Job
/// failed, if it did, then a rollback to the last revision Helm deployed, which downloads that
/// revision's models and starts Lemonade on them, if Helm made a revision and marked it failed.
pub async fn recover(settings: &Settings, failed: String, attempt: &str) -> String {
    let mut message = failed;
    let client = settings.client(false).await.ok();
    let release = &settings.release;
    // Helm labels the Secret that records a revision with its upgrade's labels, and keeps them on
    // a later revision made from that one, so the lowest with this attempt's label is the one it
    // made.
    let mut made = None;
    if let Some(client) = &client
        && let Ok(secrets) = Api::<Secret>::namespaced(client.clone(), &settings.namespace)
            .list(
                &ListParams::default()
                    .labels(&format!("owner=helm,name={release},{ATTEMPT}={attempt}")),
            )
            .await
    {
        made = secrets
            .items
            .iter()
            .filter_map(|s| {
                s.metadata
                    .labels
                    .as_ref()?
                    .get("version")?
                    .parse::<i64>()
                    .ok()
            })
            .min();
    }
    if let (Some(client), Some(made)) = (client, made)
        && let Some(lines) = status::download_failure(client, settings, made).await
    {
        message.push_str("\nThe download Job failed:\n");
        message.push_str(&lines);
    }
    let revision = match recovery(made, &revisions(settings)) {
        Recovery::NoRevision => {
            message.push_str(
                "\nHelm made no new revision for this upgrade, so l8s rolls nothing back: fix what Helm says above, and run l8s again.",
            );
            return message;
        }
        Recovery::NotFailed { made, status } => {
            return format!(
                "{message}\nHelm's revision {made} is {status}, not failed, so l8s rolls nothing back; helm -n {} history {release} shows it.",
                settings.namespace
            );
        }
        Recovery::Superseded { made, newer } => {
            return format!(
                "{message}\nHelm's revision {made} failed, but another operation has since made revision {newer}, so l8s rolls nothing back; helm -n {} history {release} shows them.",
                settings.namespace
            );
        }
        Recovery::NoneDeployed => {
            message.push_str("\nHelm has no deployed revision to roll back to: fix the values, and run l8s install again.");
            return message;
        }
        Recovery::RollBack { to } => to,
    };
    // helm rollback acts on the release's latest revision, so the history is read again just before
    // it: another operation that began since then is still caught by Helm, which refuses a rollback
    // while a revision is pending, but one that finished in between isn't.
    if recovery(made, &revisions(settings)) != (Recovery::RollBack { to: revision }) {
        return format!(
            "{message}\nThe release changed after l8s read its history, so l8s rolls nothing back; helm -n {} history {release} shows what changed.",
            settings.namespace
        );
    }
    eprintln!("l8s: rolling {release} back to revision {revision}, the last that deployed");
    let rolled = match helm_output(
        settings,
        &[
            "rollback",
            release,
            &revision.to_string(),
            "--timeout",
            "30m",
        ],
    ) {
        Ok(_) => format!(
            "l8s rolled {release} back to revision {revision}, and Lemonade serves its models again once l8s status says so. Fix the values, and run l8s install again."
        ),
        Err(e) => format!(
            "Rolling back to revision {revision} failed too, so Lemonade may stay stopped: {e}\nRoll back by hand once that's fixed: {}",
            helm(
                settings,
                ["rollback".to_owned(), release.clone(), revision.to_string()],
                &settings.namespace
            )
        ),
    };
    message.push('\n');
    message.push_str(&rolled);
    message
}

/// Whether the release exists where `settings` point, as Helm sees it. `upgrades` only calls
/// this once a cluster is already expected to answer, so an error here, such as a lost API
/// server or an expired kubeconfig, is a real failure, not an absent release, and comes back as
/// one; only Helm's own "release: not found" does.
pub fn installed(settings: &Settings) -> Result<bool, String> {
    found(helm_output(settings, &["status", &settings.release]), false)
}

/// Whether `helm status` found the release, from its `status`; with `bootstrap`, a cluster Helm
/// can't connect to counts as none, as a stopped local K3s or Rancher Desktop is, which the
/// install then starts. Any other error, such as a refused credential, stays one.
fn found(status: Result<String, String>, bootstrap: bool) -> Result<bool, String> {
    match status {
        Ok(_) => Ok(true),
        Err(e) if e.contains("release: not found") => Ok(false),
        Err(e)
            if bootstrap
                && e.to_lowercase().contains("kubernetes cluster unreachable")
                && e.contains("dial tcp")
                && !["Unauthorized", "forbidden", "credentials"]
                    .iter()
                    .any(|refusal| e.contains(refusal)) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// Runs helm and returns what it printed.
pub fn helm_output(settings: &Settings, args: &[&str]) -> Result<String, String> {
    let run = helm(settings, args.iter().copied(), &settings.namespace);
    let (program, rest) = run.argv.split_first().ok_or("no helm")?;
    let output = Command::new(program)
        .args(rest)
        .output()
        .map_err(|e| format!("{program}: {e}; install Helm, or set L8S_HELM"))?;
    if output.status.success() {
        String::from_utf8(output.stdout).map_err(|e| e.to_string())
    } else {
        Err(format!(
            "{run} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Rancher Desktop's settings checked, then its Kubernetes started, with rdctl's output in a log in
/// l8s's cache, since rdctl hands its output handles on to Rancher Desktop, which keeps them.
fn rancher_desktop_steps(settings: &Settings) -> [Step; 2] {
    let mut start = Run::new([
        "rdctl".to_owned(),
        "start".to_owned(),
        "--no-modal-dialogs".to_owned(),
        "--kubernetes.enabled".to_owned(),
        format!("--kubernetes.version={RANCHER_DESKTOP_KUBERNETES}"),
        format!("--container-engine.name={RANCHER_DESKTOP_ENGINE}"),
        "--wait".to_owned(),
        format!(
            "--wait-timeout={}s",
            RANCHER_DESKTOP_START
                .saturating_sub(Duration::from_secs(30))
                .as_secs()
        ),
    ]);
    start.deadline = Some((
        RANCHER_DESKTOP_START,
        "Rancher Desktop may be stuck starting: quit it, run wsl --shutdown, and run l8s install again",
    ));
    start.log = Some(settings.dirs.cache.join("rdctl-start.log"));
    [Step::RancherDesktop, Step::Run(start)]
}

/// K3s's install script at `K3S_VERSION`, downloaded, then the steps `before` it, such as an image
/// for K3s to import as it starts, then the script checked and passed to root with `variables`,
/// such as `INSTALL_K3S_EXEC`, installing K3s `version`; with `deadline`, stopped after it.
pub fn k3s_steps(
    settings: &Settings,
    version: &str,
    before: impl IntoIterator<Item = Step>,
    variables: &[String],
    deadline: Option<(Duration, &'static str)>,
) -> Vec<Step> {
    let script = settings.dirs.cache.join("k3s-install.sh");
    let mut steps = vec![Step::Run(Run::new([
        "curl".to_owned(),
        "-fsSL".to_owned(),
        "--create-dirs".to_owned(),
        "-o".to_owned(),
        script.display().to_string(),
        format!("https://raw.githubusercontent.com/k3s-io/k3s/{K3S_VERSION}/install.sh"),
    ]))];
    steps.extend(before);
    let mut run = Run::root(
        ["env".to_owned(), format!("INSTALL_K3S_VERSION={version}")]
            .into_iter()
            .chain(variables.iter().cloned())
            .chain(["sh", "-s", "-"].map(str::to_owned)),
    );
    run.stdin = Some(Input::File(script));
    run.stdin_sha256 = Some(K3S_INSTALL_SH_SHA256);
    run.deadline = deadline;
    steps.push(Step::Run(run));
    steps
}

/// Helm with `args`, on the cluster `settings` names, in `namespace`.
pub fn helm(
    settings: &Settings,
    args: impl IntoIterator<Item = impl Into<String>>,
    namespace: &str,
) -> Run {
    let in_namespace = Settings {
        namespace: namespace.to_owned(),
        ..settings.clone()
    };
    Run::new(
        std::iter::once(settings.helm.display().to_string())
            .chain(args.into_iter().map(Into::into))
            .chain(in_namespace.helm_flags()),
    )
}

/// Whether `chart` is a chart directory, as in a clone of the repository.
pub fn is_local(chart: &str) -> bool {
    Path::new(chart).join("Chart.yaml").is_file()
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::config::{Dirs, Flags, RELEASED_CHART};
    use crate::plan::golden;
    use crate::test_support::FORK;

    #[test]
    fn the_wait_for_engines_selects_only_this_release_s_in_a_namespace_two_share() {
        let engines = |release: &str| {
            let installed = linux_settings(Flags {
                namespace: Some("shared".to_owned()),
                release: Some(release.to_owned()),
                ..local_chart()
            });
            rollout_steps(&installed)
                .into_iter()
                .find_map(|step| match step {
                    Step::Kube(Kube::Engines {
                        namespace,
                        selector,
                    }) => Some((namespace, selector)),
                    _ => None,
                })
                .unwrap()
        };
        let (alpha, beta) = (engines("alpha"), engines("beta"));
        assert_eq!(alpha.0, "shared");
        assert_eq!(beta.0, "shared");
        assert_eq!(
            alpha.1,
            "app.kubernetes.io/name=l8s,app.kubernetes.io/instance=alpha,app.kubernetes.io/component=lemonade"
        );
        assert_eq!(
            beta.1,
            "app.kubernetes.io/name=l8s,app.kubernetes.io/instance=beta,app.kubernetes.io/component=lemonade"
        );
    }

    #[test]
    fn a_failed_upgrade_rolls_back_only_the_failed_revision_it_made_to_the_last_deployed() {
        let history = |rows: &[(i64, &str)]| -> Vec<Value> {
            rows.iter()
                .map(|(revision, status)| serde_json::json!({"revision": revision, "status": status}))
                .collect()
        };
        let made_and_failed = history(&[(1, "superseded"), (2, "deployed"), (3, "failed")]);
        assert_eq!(recovery(None, &made_and_failed), Recovery::NoRevision);
        assert_eq!(
            recovery(Some(3), &made_and_failed),
            Recovery::RollBack { to: 2 }
        );
        // Another operation's revision, still pending, or one Helm hasn't recorded.
        let pending = history(&[(2, "deployed"), (3, "pending-upgrade")]);
        assert_eq!(
            recovery(Some(3), &pending),
            Recovery::NotFailed {
                made: 3,
                status: "pending-upgrade".to_owned()
            }
        );
        assert_eq!(
            recovery(Some(4), &pending),
            Recovery::NotFailed {
                made: 4,
                status: "unknown".to_owned()
            }
        );
        // The last deployed, not the newest, nor one only superseded.
        let several = history(&[
            (1, "superseded"),
            (2, "deployed"),
            (3, "failed"),
            (4, "failed"),
        ]);
        assert_eq!(recovery(Some(4), &several), Recovery::RollBack { to: 2 });
        // Another operator's revision after this attempt's failed one, pending or done: a rollback
        // would act on that newest one.
        assert!(!matches!(
            recovery(
                Some(3),
                &history(&[(2, "deployed"), (3, "failed"), (4, "pending-upgrade")])
            ),
            Recovery::RollBack { .. }
        ));
        for status in ["pending-upgrade", "deployed", "failed"] {
            assert_eq!(
                recovery(
                    Some(3),
                    &history(&[(2, "superseded"), (3, "failed"), (4, status)])
                ),
                Recovery::Superseded { made: 3, newer: 4 },
                "{status}"
            );
        }
        assert_eq!(
            recovery(Some(1), &history(&[(1, "failed")])),
            Recovery::NoneDeployed
        );
    }

    fn settings(flags: Flags, config: &str, cache: &str) -> Settings {
        Settings::resolve(
            flags,
            File::default(),
            Dirs {
                config: PathBuf::from(config),
                cache: PathBuf::from(cache),
            },
        )
    }

    fn linux() -> Host {
        Host {
            os: Os::Linux,
            login: "alice".to_owned(),
            render_gid: Some(992),
            gpu_memory_mib: Some(64_042),
            address: Some("192.0.2.10".to_owned()),
            registries: Existing::default(),
        }
    }

    fn local_chart() -> Flags {
        Flags {
            chart: Some("deploy/chart/lemonnetes".to_owned()),
            ..Flags::default()
        }
    }

    fn linux_settings(flags: Flags) -> Settings {
        settings(flags, "/home/alice/.config/l8s", "/home/alice/.cache/l8s")
    }

    // Only Linux builds a Linux plan; elsewhere its paths take that OS's separators.
    #[cfg(unix)]
    #[test]
    fn linux_installs_k3s_the_device_plugin_and_the_chart() {
        let options = Options {
            models: vec!["Qwen3-4B-Instruct-2507-GGUF".to_owned()],
            gateway_image: Some("l8s-gateway:dev".to_owned()),
            image_archive: Some(PathBuf::from("gateway.tar")),
            ..Options::default()
        };
        golden(
            "install-linux",
            &plan(&linux(), &options, &linux_settings(local_chart()), None)
                .unwrap()
                .0,
        );
    }

    #[test]
    fn a_cluster_is_on_k3s_s_networks_only_with_every_pod_and_service_network_there() {
        let nodes = |ranges: &[&[&str]]| -> Vec<Node> {
            ranges
                .iter()
                .map(|cidrs| serde_json::from_value(json!({"spec": {"podCIDRs": cidrs}})).unwrap())
                .collect()
        };
        let services = |cidrs: &[&str]| -> ServiceCIDR {
            serde_json::from_value(
                json!({"metadata": {"name": "kubernetes"}, "spec": {"cidrs": cidrs}}),
            )
            .unwrap()
        };
        let ours = services(&["198.19.0.0/17"]);
        assert!(on_k3s_networks(
            &nodes(&[&["198.18.0.0/24"], &["198.18.1.0/24"]]),
            &ours
        ));
        assert!(on_k3s_networks(&nodes(&[&[]]), &ours));
        assert!(!on_k3s_networks(
            &nodes(&[&["10.42.0.0/24"]]),
            &services(&["10.43.0.0/16"])
        ));
        assert!(!on_k3s_networks(
            &nodes(&[&["198.18.0.0/24"], &["10.42.1.0/24"]]),
            &ours
        ));
        assert!(!on_k3s_networks(
            &nodes(&[&["198.18.0.0/24"]]),
            &services(&["10.43.0.0/16"])
        ));
        assert!(!on_k3s_networks(
            &nodes(&[&["198.18.0.0/24"]]),
            &services(&["198.19.0.0/16"])
        ));
        assert!(!on_k3s_networks(
            &nodes(&[&["198.18.0.0/24", "fd00:42::/64"]]),
            &ours
        ));
        assert!(!on_k3s_networks(
            &nodes(&[&["198.18.0.0/24"]]),
            &services(&["198.19.0.0/17", "fd00:43::/112"])
        ));
        assert!(!on_k3s_networks(
            &nodes(&[&["198.18.0.0/24"]]),
            &services(&[])
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn k3s_installs_where_no_cluster_answers_at_the_kubeconfig() {
        let dir = std::env::temp_dir().join(format!("l8s-k3s-networks-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let kubeconfig = dir.join("kubeconfig");
        let installed = Settings {
            kubeconfig: Some(kubeconfig.clone()),
            ..linux_settings(local_chart())
        };
        check_k3s_networks(&installed).await.unwrap();
        fs::write(
            &kubeconfig,
            "apiVersion: v1\nkind: Config\nclusters: [{name: c, cluster: {server: \"https://127.0.0.1:1\"}}]\nusers: [{name: u, user: {token: t}}]\ncontexts: [{name: x, context: {cluster: c, user: u}}]\ncurrent-context: x\n",
        )
        .unwrap();
        check_k3s_networks(&installed).await.unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    fn released() -> Flags {
        Flags {
            chart: Some("oci://ghcr.io/lemonade-sdk/charts/lemonnetes".to_owned()),
            chart_version: Some("0.1.0-alpha".to_owned()),
            ..Flags::default()
        }
    }

    #[cfg(unix)]
    #[test]
    fn values_files_go_to_a_fresh_install_after_its_own_settings() {
        let options = Options {
            cpu: true,
            values: vec![
                PathBuf::from("/home/alice/tools.yaml"),
                PathBuf::from("/home/alice/docs-fetch.yaml"),
            ],
            ..Options::default()
        };
        golden(
            "install-values",
            &plan(&linux(), &options, &linux_settings(released()), None)
                .unwrap()
                .0,
        );
    }

    #[cfg(unix)]
    #[test]
    fn values_files_on_a_first_run_install_rather_than_upgrade_the_kubeconfig_s_cluster() {
        let options = Options {
            values: vec![PathBuf::from("tools.yaml")],
            ..Options::default()
        };
        let first = linux_settings(released());
        assert!(!first.dirs.file().exists());
        assert!(!upgrades(&options, &first, Path::new(K3S_SERVER)).unwrap());
    }

    /// After `k3s-uninstall.sh`, config.json still names the kubeconfig l8s copied from the removed
    /// K3s, whose server no longer answers; real Helm runs against it, so only the datastore's
    /// absence keeps the install from failing as unreachable.
    #[cfg(unix)]
    #[test]
    fn values_files_install_afresh_once_k3s_s_datastore_is_gone_whatever_config_json_says() {
        let cluster = UnreachableCluster::new();
        let dir = std::env::temp_dir().join(format!("l8s-uninstalled-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let kubeconfig = dir.join("kubeconfig");
        fs::copy(&cluster.0, &kubeconfig).unwrap();
        let file = File {
            kubeconfig: Some(kubeconfig),
            ..File::default()
        };
        file.write(&dir.join("config.json")).unwrap();
        let installed = Settings::resolve(
            Flags::default(),
            file,
            Dirs {
                config: dir.clone(),
                cache: dir.join("cache"),
            },
        );
        let options = Options {
            values: vec![PathBuf::from("upgrade.yaml")],
            ..Options::default()
        };
        let removed = dir.join("server");
        let fresh = {
            let _fork = FORK.lock().unwrap();
            upgrades(&options, &installed, &removed)
        };
        fs::create_dir_all(&removed).unwrap();
        let unreachable = {
            let _fork = FORK.lock().unwrap();
            upgrades(&options, &installed, &removed)
        };
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(fresh, Ok(false));
        let refused = unreachable.unwrap_err();
        assert!(refused.contains("cluster unreachable"), "{refused}");
    }

    #[cfg(unix)]
    #[test]
    fn values_files_upgrade_an_existing_release_from_its_own_chart_and_nothing_else() {
        let options = Options {
            values: vec![
                PathBuf::from("/home/alice/tools.yaml"),
                PathBuf::from("/home/alice/docs-fetch.yaml"),
            ],
            ..Options::default()
        };
        golden(
            "install-values-upgrade",
            &upgrade(&options, &linux_settings(released()), None).unwrap(),
        );
        let with_model = Options {
            models: vec!["Qwen3-0.6B-GGUF".to_owned()],
            ..options
        };
        assert_eq!(
            upgrade(&with_model, &linux_settings(released()), None).unwrap_err(),
            "release lemonade exists, so l8s install --values only upgrades it with those files; give its other settings in a values file, or run l8s install without --values"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_values_upgrade_has_exactly_one_upgrade_and_the_removal_check_reads_it() {
        let options = Options {
            values: vec![PathBuf::from("upgrade.yaml")],
            ..Options::default()
        };
        let upgraded = upgrade(&options, &linux_settings(released()), None).unwrap();
        let read = upgraded.upgrade().unwrap();
        assert_eq!(read.argv[1..3], ["upgrade", "lemonade"]);
        assert!(read.argv.contains(&"upgrade.yaml".to_owned()), "{read}");
        // A second one, which no plan has, leaves the check nothing to pick.
        let mut twice = upgraded.clone();
        twice.0.push(Step::HelmUpgrade(read.clone()));
        assert!(twice.upgrade().is_none());
        // An install's helm upgrade --install upgrades no existing release.
        let installing = Options {
            models: vec!["Qwen3-0.6B-GGUF".to_owned()],
            ..Options::default()
        };
        let (installed, _) =
            plan(&linux(), &installing, &linux_settings(released()), None).unwrap();
        assert!(installed.upgrade().is_none());
    }

    /// This host's own checks, on a Strix Halo's KFD files: a K3s install on its GPU reads them,
    /// with its device groups given or not, and one on the CPU doesn't.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_gpu_install_here_reads_the_gpu_memory_with_or_without_device_groups_given() {
        let sysfs = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sysfs-strix-halo");
        let given = Options {
            device_groups: vec![992],
            ..Options::default()
        };
        assert_eq!(
            Host::this(&given, &sysfs).unwrap().gpu_memory_mib,
            Some(64_042)
        );
        let cpu = Options {
            cpu: true,
            ..Options::default()
        };
        assert_eq!(Host::this(&cpu, &sysfs).unwrap().gpu_memory_mib, None);
        let elsewhere = Options {
            no_k3s: true,
            device_groups: vec![992],
            ..Options::default()
        };
        assert_eq!(Host::this(&elsewhere, &sysfs).unwrap().gpu_memory_mib, None);
    }

    #[test]
    fn an_upgrade_persists_an_explicit_chart_or_version_but_not_the_released_default() {
        let options = Options {
            values: vec![PathBuf::from("tools.yaml")],
            ..Options::default()
        };
        let named = upgrade(&options, &linux_settings(released()), None)
            .unwrap()
            .to_string();
        assert!(named.contains(
            r#"config.json: {"namespace":"lemonade","release":"lemonade","chart":"oci://ghcr.io/lemonade-sdk/charts/lemonnetes","chartVersion":"0.1.0-alpha"}"#
        ), "{named}");
        let unnamed = upgrade(
            &options,
            &linux_settings(Flags::default()),
            Some("0.1.0-alpha"),
        )
        .unwrap()
        .to_string();
        assert!(
            unnamed.contains(r#"config.json: {"namespace":"lemonade","release":"lemonade"}"#),
            "{unnamed}"
        );
    }

    #[test]
    fn an_upgrade_persists_the_cluster_namespace_and_release_it_upgraded() {
        let options = Options {
            values: vec![PathBuf::from("tools.yaml")],
            no_k3s: true,
            ..Options::default()
        };
        let elsewhere = Flags {
            kubeconfig: Some(PathBuf::from("cluster.yaml")),
            namespace: Some("ai".to_owned()),
            release: Some("custom".to_owned()),
            ..released()
        };
        let plan = upgrade(&options, &linux_settings(elsewhere), None)
            .unwrap()
            .to_string();
        assert!(
            plan.contains(r#""namespace":"ai","release":"custom""#),
            "{plan}"
        );
        assert!(plan.contains(r#"cluster.yaml","namespace""#), "{plan}");
        assert!(!plan.contains(r#""kubeconfig":"cluster.yaml""#), "{plan}");
    }

    /// A kubeconfig pointing at a closed local port, so Helm's real client genuinely cannot reach
    /// it; removed on drop, so a failed assertion still cleans it up.
    #[cfg(unix)]
    struct UnreachableCluster(PathBuf);

    #[cfg(unix)]
    impl UnreachableCluster {
        fn new() -> Self {
            static MADE: AtomicUsize = AtomicUsize::new(0);
            let port = TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            // A directory of its own, since tests in one process run several at once.
            let dir = std::env::temp_dir().join(format!(
                "l8s-install-unreachable-{}-{}",
                std::process::id(),
                MADE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir).unwrap();
            let path = dir.join("kubeconfig.yaml");
            fs::write(
                &path,
                format!(
                    "apiVersion: v1\nkind: Config\nclusters:\n- cluster:\n    server: https://127.0.0.1:{port}\n  name: l8s-test\ncontexts:\n- context:\n    cluster: l8s-test\n    user: l8s-test\n  name: l8s-test\ncurrent-context: l8s-test\nusers:\n- name: l8s-test\n  user: {{}}\n"
                ),
            )
            .unwrap();
            Self(path)
        }

        fn settings(&self) -> Settings {
            settings(
                Flags {
                    kubeconfig: Some(self.0.clone()),
                    ..Flags::default()
                },
                "/home/alice/.config/l8s",
                "/home/alice/.cache/l8s",
            )
        }
    }

    #[cfg(unix)]
    impl Drop for UnreachableCluster {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = fs::remove_dir_all(dir);
            }
        }
    }

    /// Real Helm, found on `PATH` as a real `l8s install` would, against a kubeconfig whose
    /// server refuses every connection, so this runs Helm's actual code path rather than a
    /// script standing in for it.
    #[cfg(unix)]
    #[test]
    fn a_helm_status_failure_other_than_not_found_is_an_error_not_an_absent_release() {
        let cluster = UnreachableCluster::new();
        let refused = {
            let _fork = FORK.lock().unwrap();
            installed(&cluster.settings())
        }
        .unwrap_err();
        assert!(refused.contains("cluster unreachable"), "{refused}");
    }

    #[cfg(unix)]
    #[test]
    fn a_plain_install_on_a_stopped_local_cluster_goes_on_to_start_it_and_a_refusal_stops_it() {
        // As Helm 4.3 says it.
        let down = Err("helm status lemonade failed: Error: kubernetes cluster unreachable: Get \"https://127.0.0.1:6443/version\": dial tcp 127.0.0.1:6443: connect: connection refused".to_owned());
        assert_eq!(found(down.clone(), true), Ok(false));
        assert!(
            found(down, false).is_err(),
            "--no-k3s or --values reach the cluster they name"
        );
        let refused = Err("helm status lemonade failed: Error: kubernetes cluster unreachable: the server has asked for the client to provide credentials".to_owned());
        assert!(found(refused, true).is_err());
        let forbidden = Err("helm status lemonade failed: Error: query: failed to query with labels: secrets is forbidden: User \"bob\" cannot list resource \"secrets\"".to_owned());
        assert!(found(forbidden, true).is_err());
        assert_eq!(
            found(Err("Error: release: not found".to_owned()), false),
            Ok(false)
        );
        assert_eq!(found(Ok("STATUS: deployed".to_owned()), false), Ok(true));
    }

    #[test]
    fn cpu_skips_the_device_plugin_and_runs_lemonade_on_the_cpu() {
        let options = Options {
            models: vec![
                "Qwen3-0.6B-GGUF".to_owned(),
                "Qwen3-4B-Instruct-2507-GGUF".to_owned(),
            ],
            cpu: true,
            ..Options::default()
        };
        let host = Host {
            render_gid: None,
            gpu_memory_mib: None,
            ..linux()
        };
        let released = Flags {
            chart: Some("oci://ghcr.io/lemonade-sdk/charts/lemonnetes".to_owned()),
            chart_version: Some("0.1.0-alpha".to_owned()),
            ..Flags::default()
        };
        golden(
            "install-linux-cpu",
            &plan(&host, &options, &linux_settings(released), None)
                .unwrap()
                .0,
        );
    }

    #[cfg(unix)]
    #[test]
    fn no_k3s_installs_on_the_cluster_the_kubeconfig_reaches() {
        let options = Options {
            no_k3s: true,
            ..Options::default()
        };
        let flags = Flags {
            kubeconfig: Some(PathBuf::from("/home/alice/kind.yaml")),
            namespace: Some("ai".to_owned()),
            ..local_chart()
        };
        golden(
            "install-no-k3s",
            &plan(&linux(), &options, &linux_settings(flags), None)
                .unwrap()
                .0,
        );
    }

    #[test]
    fn windows_starts_rancher_desktop_and_runs_on_the_cpu() {
        let host = Host {
            os: Os::Windows,
            login: "alice".to_owned(),
            render_gid: None,
            gpu_memory_mib: None,
            address: None,
            registries: Existing::default(),
        };
        let options = Options {
            models: vec!["Qwen3-4B-Instruct-2507-GGUF".to_owned()],
            gateway_image: Some("l8s-gateway:dev".to_owned()),
            ..Options::default()
        };
        let settings = settings(
            local_chart(),
            "C:/Users/alice/AppData/Roaming/l8s",
            // Backslashes, as on Windows, so a path l8s quotes for a shell is quoted on every OS.
            r"C:\Users\alice\AppData\Local\l8s",
        );
        golden(
            "install-windows",
            &plan(&host, &options, &settings, None).unwrap().0,
        );
    }

    #[test]
    fn the_steps_after_k3s_reach_the_cluster_through_its_kubeconfig() {
        let elsewhere = Flags {
            kubeconfig: Some(PathBuf::from("/home/alice/kind.yaml")),
            context: Some("kind-other".to_owned()),
            ..local_chart()
        };
        let (_, installed) = plan(
            &linux(),
            &Options::default(),
            &linux_settings(elsewhere),
            None,
        )
        .unwrap();
        assert_eq!(
            installed.kubeconfig,
            Some(Path::new("/home/alice/.config/l8s").join("kubeconfig"))
        );
        assert_eq!(installed.context, None);
    }

    #[test]
    fn a_remote_cluster_gets_the_groups_given_and_the_kubeconfig_s_full_path() {
        let options = Options {
            no_k3s: true,
            device_groups: vec![44],
            ..Options::default()
        };
        let relative = Flags {
            kubeconfig: Some(PathBuf::from("kind.yaml")),
            ..local_chart()
        };
        let (plan, installed) = plan(&linux(), &options, &linux_settings(relative), None).unwrap();
        assert!(plan.to_string().contains("--set-json 'deviceGroups=[44]'"));
        assert!(!plan.to_string().contains("992"));
        let recorded = installed.file.kubeconfig.unwrap();
        assert!(recorded.is_absolute() && recorded.ends_with("kind.yaml"));
    }

    #[test]
    fn rancher_desktop_starts_only_at_settings_that_keep_what_runs_there() {
        let settings = |engine: &str, on: bool, version: &str| {
            json!({
                "version": 17,
                "containerEngine": {"allowedImages": {"enabled": false, "patterns": []}, "name": engine},
                "kubernetes": {"version": version, "port": 6443, "enabled": on, "options": {"traefik": true, "flannel": true}}
            })
        };
        assert_eq!(check_rancher_desktop(None), Ok(()));
        let ok = |s: Value| check_rancher_desktop(Some(&s));
        assert_eq!(ok(settings("containerd", true, "1.37.1")), Ok(()));
        assert_eq!(ok(settings("containerd", false, "1.33.5")), Ok(()));
        assert_eq!(ok(settings("containerd", true, "")), Ok(()));
        assert!(
            ok(settings("containerd", true, "1.37.2"))
                .unwrap_err()
                .contains("its Kubernetes from 1.37.2 to 1.37.1")
        );
        assert!(
            ok(json!({"version": 17}))
                .unwrap_err()
                .contains("its container engine from moby to containerd")
        );
        let both = ok(settings("moby", true, "1.34.6")).unwrap_err();
        golden("install-rancher-desktop-changed", &format!("{both}\n"));
    }

    #[test]
    fn a_gpu_install_leaves_the_release_s_devices_and_backend_as_they_are() {
        // With devices: {amd.com/gpu-pro-w7900: 1} and backend: rocm kept by Helm, or an earlier
        // --cpu install's, a rerun without --cpu must set neither; a values file can.
        let gpu = plan(
            &linux(),
            &Options::default(),
            &linux_settings(local_chart()),
            None,
        )
        .unwrap()
        .0
        .to_string();
        assert!(!gpu.contains("devices"), "{gpu}");
        assert!(!gpu.contains("'backend="), "{gpu}");
        let cpu = Options {
            cpu: true,
            ..Options::default()
        };
        let cpu = plan(&linux(), &cpu, &linux_settings(local_chart()), None)
            .unwrap()
            .0
            .to_string();
        assert!(
            cpu.contains(r#"--set-json 'devices={"amd.com/gpu":0}'"#),
            "{cpu}"
        );
    }

    #[test]
    fn what_doesnt_apply_is_refused() {
        let archive = Options {
            image_archive: Some(PathBuf::from("gateway.tar")),
            no_k3s: true,
            ..Options::default()
        };
        assert!(plan(&linux(), &archive, &linux_settings(local_chart()), None).is_err());
        let mac = Host {
            os: Os::Other,
            ..linux()
        };
        assert!(
            plan(
                &mac,
                &Options::default(),
                &linux_settings(local_chart()),
                None
            )
            .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_released_l8s_installs_its_release_s_chart_on_linux() {
        let options = Options {
            models: vec!["Qwen3-4B-Instruct-2507-GGUF".to_owned()],
            ..Options::default()
        };
        golden(
            "install-linux-released",
            &plan(
                &linux(),
                &options,
                &linux_settings(Flags::default()),
                Some("0.1.0-alpha"),
            )
            .unwrap()
            .0,
        );
    }

    #[test]
    fn a_released_l8s_installs_its_release_s_chart_on_windows() {
        let host = Host {
            os: Os::Windows,
            login: "alice".to_owned(),
            render_gid: None,
            gpu_memory_mib: None,
            address: None,
            registries: Existing::default(),
        };
        let options = Options {
            models: vec!["Qwen3-4B-Instruct-2507-GGUF".to_owned()],
            ..Options::default()
        };
        let settings = settings(
            Flags::default(),
            "C:/Users/alice/AppData/Roaming/l8s",
            r"C:\Users\alice\AppData\Local\l8s",
        );
        golden(
            "install-windows-released",
            &plan(&host, &options, &settings, Some("0.1.0-alpha"))
                .unwrap()
                .0,
        );
    }

    #[test]
    fn config_json_keeps_a_named_chart_and_a_given_version_but_not_the_defaults() {
        let kept = |flags: Flags, release: &str| {
            let file = plan(
                &linux(),
                &Options::default(),
                &linux_settings(flags),
                Some(release),
            )
            .unwrap()
            .1
            .file;
            (file.chart, file.chart_version)
        };
        assert_eq!(kept(Flags::default(), "0.1.0-alpha"), (None, None));
        let version = Flags {
            chart_version: Some("0.1.1-alpha".to_owned()),
            ..Flags::default()
        };
        assert_eq!(
            kept(version, "0.1.0-alpha"),
            (None, Some("0.1.1-alpha".to_owned()))
        );
        let named = Flags {
            chart: Some(RELEASED_CHART.to_owned()),
            chart_version: Some("0.1.0-alpha".to_owned()),
            ..Flags::default()
        };
        assert_eq!(
            kept(named, "0.2.0-alpha"),
            (
                Some(RELEASED_CHART.to_owned()),
                Some("0.1.0-alpha".to_owned())
            )
        );
    }

    #[test]
    fn a_kept_version_holds_for_later_commands_and_a_newer_l8s_until_another_is_given() {
        let dirs = Dirs {
            config: PathBuf::from("/home/alice/.config/l8s"),
            cache: PathBuf::from("/home/alice/.cache/l8s"),
        };
        let upgrade = |flags: Flags, kept: &File, release: &str| {
            let settings = Settings::resolve(flags, kept.clone(), dirs.clone());
            let steps = plan(&linux(), &Options::default(), &settings, Some(release))
                .unwrap()
                .0
                .to_string();
            let (_, chart) = steps.split_once("upgrade --install lemonade ").unwrap();
            chart
                .split(" --reset-then-reuse-values")
                .next()
                .unwrap()
                .to_owned()
        };
        let version = File {
            chart_version: Some("0.1.1-alpha".to_owned()),
            ..File::default()
        };
        assert_eq!(
            upgrade(Flags::default(), &version, "0.1.0-alpha"),
            format!("{RELEASED_CHART} --version 0.1.1-alpha")
        );
        let named = File {
            chart: Some(RELEASED_CHART.to_owned()),
            chart_version: Some("0.1.0-alpha".to_owned()),
            ..File::default()
        };
        assert_eq!(
            upgrade(Flags::default(), &named, "0.2.0-alpha"),
            format!("{RELEASED_CHART} --version 0.1.0-alpha")
        );
        let given = Flags {
            chart_version: Some("0.2.0-alpha".to_owned()),
            ..Flags::default()
        };
        assert_eq!(
            upgrade(given, &named, "0.2.0-alpha"),
            format!("{RELEASED_CHART} --version 0.2.0-alpha")
        );
    }

    /// The chart as real Helm renders it with `values`, on the CPU on one node.
    #[cfg(unix)]
    fn rendered(values: &Value) -> String {
        let chart = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes");
        let output = {
            let _fork = FORK.lock().unwrap();
            Command::new("helm")
                .arg("template")
                .arg("lemonade")
                .arg(&chart)
                .args(["--kube-version", "1.37.0", "--set", "node=host-1"])
                .args(["--set", "gateway.image=l8s-gateway:test", "--set-json"])
                .arg(r#"gateway.apiServer={"cidrs":["198.19.0.1/32"],"ports":[6443]}"#)
                .args(["--set-json", &format!("models={}", values["models"])])
                .args(["--set-json", &format!("engines={}", values["engines"])])
                .args([
                    "--set",
                    "backend=cpu",
                    "--set-json",
                    r#"devices={"amd.com/gpu":0}"#,
                ])
                .output()
                .unwrap()
        };
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    /// Real Helm renders both releases, as `helm get manifest` and `helm upgrade --dry-run` give them.
    #[cfg(unix)]
    #[test]
    fn a_values_file_that_leaves_out_a_model_removes_it_and_its_engine_and_l8s_refuses_it() {
        let old =
            json!({"models": ["Qwen3-0.6B-GGUF", "Qwen3-Embedding-0.6B-GGUF"], "engines": []});
        let release = |values: &Value| json!({"config": values, "manifest": rendered(values)});
        let only_new = json!({"models": ["Qwen3-Embedding-0.6B-GGUF"], "engines": []});
        let removed =
            Removals::between("lemonade", &old, &rendered(&old), &release(&only_new)).unwrap();
        assert_eq!(removed.models, ["Qwen3-0.6B-GGUF"]);
        assert_eq!(removed.engines, ["qwen3-0-6b-gguf-cbe189"]);
        let refused = removed.clone().allowed(Plan::default(), false).unwrap_err();
        assert_eq!(
            refused,
            "this upgrade removes models Qwen3-0.6B-GGUF and engines qwen3-0-6b-gguf-cbe189 from the release, since a values file's models and engines replace the release's: list the ones to keep in the file too, or pass --allow-removal to remove them"
        );
        let allowed = removed.allowed(Plan::default(), true).unwrap().to_string();
        assert!(
            allowed.contains("[check] the upgrade removes models Qwen3-0.6B-GGUF and engines qwen3-0-6b-gguf-cbe189, as --allow-removal allows"),
            "{allowed}"
        );
        // A new model, and a changed engine under the same name, remove nothing.
        let more = json!({"models": ["Qwen3-0.6B-GGUF", "Qwen3-Embedding-0.6B-GGUF", "Llama-3.2-3B-Instruct-GGUF"], "engines": []});
        let kept = Removals::between("lemonade", &old, &rendered(&old), &release(&more)).unwrap();
        assert_eq!(kept, Removals::default());
        let engine = |ctx: u32| json!({"models": ["Qwen3-0.6B-GGUF"], "engines": [{"name": "chat", "model": "Qwen3-0.6B-GGUF", "tags": [], "ctxSize": ctx}]});
        let changed = Removals::between(
            "lemonade",
            &engine(4096),
            &rendered(&engine(4096)),
            &release(&engine(8192)),
        )
        .unwrap();
        assert_eq!(changed, Removals::default());
    }

    #[cfg(unix)]
    #[test]
    fn an_install_without_helm_stops_before_it_starts() {
        let refused = {
            let _fork = FORK.lock().unwrap();
            check_helm(Path::new("/nonexistent/l8s-test/helm"))
        }
        .unwrap_err();
        golden("install-no-helm", &format!("{refused}\n"));
    }

    #[test]
    fn a_development_build_names_its_chart() {
        let refused = plan(
            &linux(),
            &Options::default(),
            &linux_settings(Flags::default()),
            None,
        )
        .unwrap_err();
        golden("install-development-build", &format!("{refused}\n"));
    }
}
